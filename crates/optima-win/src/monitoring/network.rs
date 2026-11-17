//! Network quality during a session (Network/NetworkQualityMonitor.cs): a passive ping loop, one
//! ICMP echo a second, round-robin over the game's own servers when they answer pings, else over
//! the reference host from the settings. Observation only. Also the game's remote endpoints from
//! the IPv4 TCP table (WindowsEndpointDiscovery.cs).

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::Networking::WinSock::AF_INET;

use optima_core::abstractions::{Handler, NetworkQualityMonitor as NetworkQualityMonitorTrait, RemoteEndpointSource};
use optima_core::configuration::SettingsService;
use optima_core::error::{Cancel, Result};
use optima_core::models::{NetworkQualitySample, NetworkQualityStats};
use optima_core::network::is_public_unicast;
use optima_core::statistics::NetworkQualityCalculator;

const PING_INTERVAL: Duration = Duration::from_secs(1);
const REDISCOVER_INTERVAL: Duration = Duration::from_secs(60);
const PING_TIMEOUT_MS: u32 = 1000;
const MAX_TARGETS: usize = 3;
/// Ceiling on the candidates probed in one discovery sweep, so a long TCP table cannot sweep for seconds.
const MAX_CANDIDATES: usize = 12;
/// A reader that hears nothing for a few seconds takes the measurement for stopped.
const HEARTBEAT: Duration = Duration::from_secs(3);

/// One ICMP echo (IcmpSendEcho2, as System.Net.NetworkInformation.Ping sends it: 32 bytes of data):
/// the round trip in ms, or none when nothing came back in time.
// shortcut: IPv4 only (Icmp6SendEcho2 not ported); an IPv6 reference host reads as all lost.
pub fn ping(target: IpAddr, timeout_ms: u32) -> Option<f64> {
    let IpAddr::V4(v4) = target else { return None };
    const DATA: [u8; 32] = *b"abcdefghijklmnopqrstuvwabcdefghi";
    // SAFETY: the reply buffer (8-byte aligned) holds a reply, the data and room for an ICMP error;
    // the handle is closed before returning.
    unsafe {
        let handle: HANDLE = IcmpCreateFile().ok()?;
        let mut reply = [0u64; (size_of::<ICMP_ECHO_REPLY>() + DATA.len() + 8 + 64) / 8];
        let replies = IcmpSendEcho2(
            handle,
            None,
            None,
            None,
            u32::from_ne_bytes(v4.octets()),
            DATA.as_ptr().cast(),
            DATA.len() as u16,
            None,
            reply.as_mut_ptr().cast(),
            size_of_val(&reply) as u32,
            timeout_ms,
        );
        let _ = IcmpCloseHandle(handle);
        let echo = &*(reply.as_ptr() as *const ICMP_ECHO_REPLY);
        (replies > 0 && echo.Status == 0).then_some(echo.RoundTripTime as f64)
    }
}

/// The remote addresses of the given processes' established IPv4 TCP connections that can be a
/// game server (public unicast), each once, in table order.
pub struct TcpEndpointSource;

impl RemoteEndpointSource for TcpEndpointSource {
    fn remote_endpoints(&self, process_ids: &[i32]) -> Result<Vec<IpAddr>> {
        let mut found: Vec<IpAddr> = Vec::new();
        for row in tcp_table() {
            let address = IpAddr::V4(Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()));
            if row.dwState == MIB_TCP_STATE_ESTAB.0 as u32
                && process_ids.contains(&(row.dwOwningPid as i32))
                && is_public_unicast(address)
                && !found.contains(&address)
            {
                found.push(address);
            }
        }
        Ok(found)
    }
}

/// The IPv4 TCP table with owning pids; empty when it cannot be read.
fn tcp_table() -> Vec<MIB_TCPROW_OWNER_PID> {
    // SAFETY: a size query, then a buffer (8-byte aligned) of that size, read only up to its row count.
    unsafe {
        let mut bytes = 0u32;
        let _ = GetExtendedTcpTable(None, &mut bytes, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_ALL, 0);
        if bytes == 0 {
            return Vec::new();
        }
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
        if GetExtendedTcpTable(Some(buffer.as_mut_ptr().cast()), &mut bytes, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_ALL, 0) != 0 {
            return Vec::new();
        }
        let table = &*(buffer.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
        std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize).to_vec()
    }
}

/// Probes the candidates at once and keeps the first responders in candidate order. One at a time
/// this cost the full timeout per silent candidate: seconds before measurement started.
fn probe_candidates(candidates: &[IpAddr]) -> Vec<IpAddr> {
    let answered: Vec<Option<IpAddr>> = std::thread::scope(|s| {
        let probes: Vec<_> = candidates.iter().take(MAX_CANDIDATES).map(|c| s.spawn(move || ping(*c, PING_TIMEOUT_MS).map(|_| *c))).collect();
        probes.into_iter().map(|p| p.join().ok().flatten()).collect()
    });
    answered.into_iter().flatten().take(MAX_TARGETS).collect()
}

struct Inner {
    endpoints: Arc<dyn RemoteEndpointSource>,
    settings: Arc<SettingsService>,
    calculator: Mutex<NetworkQualityCalculator>,
    latest: Mutex<Option<NetworkQualitySample>>,
    /// The last sample handed to the handlers and when: a ping that has not moved is not worth a repaint.
    published: Mutex<Option<(NetworkQualitySample, Instant)>>,
    handlers: Mutex<Vec<Handler<NetworkQualitySample>>>,
}

pub struct NetworkQualityMonitor {
    inner: Arc<Inner>,
    loop_thread: Mutex<Option<(Cancel, JoinHandle<()>)>>,
}

impl NetworkQualityMonitor {
    pub fn new(endpoints: Arc<dyn RemoteEndpointSource>, settings: Arc<SettingsService>) -> Self {
        Self {
            inner: Arc::new(Inner {
                endpoints,
                settings,
                calculator: Mutex::new(NetworkQualityCalculator::default()),
                latest: Mutex::new(None),
                published: Mutex::new(None),
                handlers: Mutex::new(Vec::new()),
            }),
            loop_thread: Mutex::new(None),
        }
    }
}

impl Inner {
    fn run(&self, process_ids: &[i32], cancel: &Cancel) {
        let (mut targets, mut reference_mode) = (Vec::new(), false);
        let mut last_discovery: Option<Instant> = None;
        let mut index = 0usize;
        while !cancel.is_cancelled() {
            if last_discovery.is_none_or(|at| at.elapsed() > REDISCOVER_INTERVAL) {
                (targets, reference_mode) = self.discover_targets(process_ids);
                last_discovery = Some(Instant::now());
            }
            if !targets.is_empty() {
                let target = targets[index % targets.len()];
                index += 1;
                let rtt = ping(target, PING_TIMEOUT_MS);
                let sample = {
                    let mut calculator = self.calculator.lock().unwrap();
                    calculator.add_result(rtt);
                    NetworkQualitySample {
                        ping_ms: calculator.average_ping_ms(),
                        jitter_ms: calculator.jitter_ms(),
                        packet_loss_pct: calculator.packet_loss_pct(),
                        target: target.to_string(),
                        is_reference_host: reference_mode,
                    }
                };
                *self.latest.lock().unwrap() = Some(sample.clone());
                // Handlers post to the UI thread for every sample, and a steady connection reports the
                // same numbers second after second; only a real change is published.
                if self.has_changed(&sample) {
                    for handler in self.handlers.lock().unwrap().iter() {
                        handler(&sample);
                    }
                }
            }
            if !cancel.sleep(PING_INTERVAL) {
                break;
            }
        }
    }

    /// Against the last sample published, not the last measured: compared tick to tick, a ping
    /// that drifts by less than a millisecond a second was never published at all. Rounded values
    /// are compared, so sub-millisecond noise stays quiet; and at least every few seconds regardless.
    fn has_changed(&self, sample: &NetworkQualitySample) -> bool {
        let mut published = self.published.lock().unwrap();
        let changed = match &*published {
            None => true,
            Some((previous, at)) => {
                at.elapsed() >= HEARTBEAT
                    || (previous.ping_ms - sample.ping_ms).abs() >= 1.0
                    || (previous.jitter_ms - sample.jitter_ms).abs() >= 1.0
                    || (previous.packet_loss_pct - sample.packet_loss_pct).abs() >= 1.0
                    || previous.is_reference_host != sample.is_reference_host
                    || previous.target != sample.target
            }
        };
        if changed {
            *published = Some((sample.clone(), Instant::now()));
        }
        changed
    }

    fn discover_targets(&self, process_ids: &[i32]) -> (Vec<IpAddr>, bool) {
        let responders = match self.endpoints.remote_endpoints(process_ids) {
            Ok(candidates) => probe_candidates(&candidates),
            Err(e) => {
                debug!(error = %e, "Endpoint discovery failed");
                Vec::new()
            }
        };
        if !responders.is_empty() {
            let list: Vec<String> = responders.iter().map(IpAddr::to_string).collect();
            info!("Measuring game endpoints: {}", list.join(", "));
            return (responders, false);
        }

        let host = match self.settings.get() {
            Ok(s) => s.network_reference_host,
            Err(e) => {
                warn!(error = %e, "Settings unreadable; no reference host to measure");
                return (Vec::new(), true);
            }
        };
        if let Ok(address) = host.parse::<IpAddr>() {
            return (vec![address], true);
        }
        match (host.as_str(), 0).to_socket_addrs() {
            Ok(addresses) => {
                let usable: Vec<IpAddr> = addresses.map(|a| a.ip()).filter(IpAddr::is_ipv4).take(1).collect();
                (usable, true)
            }
            Err(e) => {
                warn!(error = %e, "Reference host {host} could not be resolved");
                (Vec::new(), true)
            }
        }
    }
}

impl NetworkQualityMonitorTrait for NetworkQualityMonitor {
    fn latest(&self) -> Option<NetworkQualitySample> {
        self.inner.latest.lock().unwrap().clone()
    }

    fn add_sample_handler(&self, handler: Handler<NetworkQualitySample>) {
        self.inner.handlers.lock().unwrap().push(handler);
    }

    fn start(&self, process_ids: &[i32]) -> Result<()> {
        let mut running = self.loop_thread.lock().unwrap();
        if running.is_some() {
            return Ok(());
        }
        *self.inner.calculator.lock().unwrap() = NetworkQualityCalculator::default();
        *self.inner.published.lock().unwrap() = None;
        let cancel = Cancel::new();
        let (inner, stop, pids) = (self.inner.clone(), cancel.clone(), process_ids.to_vec());
        *running = Some((cancel, std::thread::spawn(move || inner.run(&pids, &stop))));
        Ok(())
    }

    fn stop(&self) -> Option<NetworkQualityStats> {
        let (cancel, thread) = self.loop_thread.lock().unwrap().take()?;
        cancel.cancel();
        let _ = thread.join();
        *self.inner.latest.lock().unwrap() = None;
        let aggregate = self.inner.calculator.lock().unwrap().session_aggregate();
        aggregate.has_data().then_some(aggregate)
    }
}

impl Drop for NetworkQualityMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fakes::temp_settings;
    use std::sync::mpsc;

    struct Endpoints(Vec<IpAddr>);

    impl RemoteEndpointSource for Endpoints {
        fn remote_endpoints(&self, _process_ids: &[i32]) -> Result<Vec<IpAddr>> {
            Ok(self.0.clone())
        }
    }

    const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    #[test]
    fn localhost_answers_a_ping() {
        assert!(ping(LOCALHOST, PING_TIMEOUT_MS).is_some_and(|rtt| rtt < 100.0));
        assert_eq!(ping("::1".parse().unwrap(), PING_TIMEOUT_MS), None);
    }

    #[test]
    fn the_games_endpoints_are_measured_when_they_answer() {
        let (settings, _) = temp_settings();
        let monitor = NetworkQualityMonitor::new(Arc::new(Endpoints(vec![LOCALHOST])), settings);
        let (tx, samples) = mpsc::channel();
        let tx = Mutex::new(tx);
        monitor.add_sample_handler(Box::new(move |s| {
            let _ = tx.lock().unwrap().send(s.clone());
        }));

        monitor.start(&[1]).unwrap();
        let first = samples.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((first.target.as_str(), first.is_reference_host, first.packet_loss_pct), ("127.0.0.1", false, 0.0));
        assert!(monitor.latest().is_some());

        let stats = monitor.stop().expect("a ping was measured");
        assert!(stats.sample_count >= 1 && stats.packet_loss_pct == 0.0, "{stats:?}");
        assert_eq!(monitor.latest(), None);
        assert_eq!(monitor.stop(), None, "stopped already");
    }

    #[test]
    fn without_endpoints_the_reference_host_is_measured() {
        let (settings, _) = temp_settings();
        settings.update(|s| optima_core::models::AppSettings { network_reference_host: "127.0.0.1".into(), ..s }).unwrap();
        let inner = NetworkQualityMonitor::new(Arc::new(Endpoints(Vec::new())), settings).inner.clone();
        assert_eq!(inner.discover_targets(&[1]), (vec![LOCALHOST], true));
    }

    #[test]
    fn a_steady_ping_is_published_only_on_a_change_or_the_heartbeat() {
        let (settings, _) = temp_settings();
        let inner = NetworkQualityMonitor::new(Arc::new(Endpoints(Vec::new())), settings).inner.clone();
        let sample = |ping_ms: f64| NetworkQualitySample { ping_ms, target: "1.1.1.1".into(), ..Default::default() };
        assert!(inner.has_changed(&sample(20.0)));
        assert!(!inner.has_changed(&sample(20.6)));
        assert!(inner.has_changed(&sample(21.0)));
        inner.published.lock().unwrap().as_mut().unwrap().1 -= HEARTBEAT;
        assert!(inner.has_changed(&sample(21.0)));
    }

    // Read-only: this PC's TCP table, filtered to this test process (which has no connections).
    #[test]
    fn the_tcp_table_can_be_read() {
        assert!(TcpEndpointSource.remote_endpoints(&[std::process::id() as i32]).unwrap().is_empty());
        let _ = tcp_table();
    }
}
