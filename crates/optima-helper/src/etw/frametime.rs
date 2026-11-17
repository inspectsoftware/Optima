//! External frametime capture (EtwFrametimeCollector.cs): a real-time session on the DXGI provider
//! records the Present events of a set of candidate process ids, the PresentMon approach, and
//! publishes one "etwSample" per interval from the candidate that presented most.

use std::collections::HashSet;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tracing::{info, warn};
use windows::Win32::System::Diagnostics::Etw::EVENT_RECORD;

use optima_core::error::Cancel;
use optima_core::ipc::{IpcArgs, IpcEvent};
use optima_core::statistics::{PresentWindowAggregator, frametime_stats};

use super::{Clock, DXGI_PROVIDER, PRESENT_EVENT_IDS, Session};
use crate::executor::Publish;

pub const SESSION_NAME: &str = "Optima-PresentTrace";

/// Windows filters by at most 8 process ids; with more candidates the callback filters alone.
const MAX_FILTERED_PIDS: usize = 8;

/// Cap on events waiting to be aggregated. A present stream is a few hundred to a few thousand
/// events a second, so this is only reachable if a producer misbehaves; a flood then costs a bounded
/// amount of memory instead of the capture growing without one.
const MAX_PENDING_EVENTS: usize = 100_000;

/// The candidate's present, when the record is one: (process id, QPC timestamp).
pub fn present_of(record: &EVENT_RECORD, candidates: &HashSet<u32>) -> Option<(u32, i64)> {
    let header = &record.EventHeader;
    (header.ProviderId == DXGI_PROVIDER && PRESENT_EVENT_IDS.contains(&header.EventDescriptor.Id) && candidates.contains(&header.ProcessId))
        .then_some((header.ProcessId, header.TimeStamp))
}

struct Aggregation {
    aggregator: Mutex<PresentWindowAggregator>,
    pending: Mutex<Receiver<(u32, f64)>>,
}

impl Aggregation {
    fn drain(&self, aggregator: &mut PresentWindowAggregator) {
        for (pid, ms) in self.pending.lock().unwrap().try_iter() {
            aggregator.record_present(pid, ms);
        }
    }
}

pub struct EtwFrametimeCollector {
    session: Session,
    aggregation: Arc<Aggregation>,
    stop_sampling: Cancel,
    sampler: Option<JoinHandle<()>>,
}

impl EtwFrametimeCollector {
    /// Starts the session and the sample timer. A session that fails to start is stopped again by
    /// the drop of what was built.
    pub fn start(candidate_pids: &[u32], interval_ms: u32, publish: Publish) -> io::Result<Self> {
        let candidates: HashSet<u32> = candidate_pids.iter().copied().collect();
        let mut session = Session::start(SESSION_NAME, 8, 0)?;
        let filter: &[u32] = if candidate_pids.len() <= MAX_FILTERED_PIDS { candidate_pids } else { &[] };
        session.enable_provider(&DXGI_PROVIDER, &PRESENT_EVENT_IDS, filter)?;
        let shown: Vec<String> = filter.iter().map(u32::to_string).collect();
        info!(
            "ETW present trace enabled, pid filter: {}",
            if filter.is_empty() { "none (too many candidates)".to_string() } else { shown.join(",") }
        );

        // The callback only queues: the sampler owns the aggregator, so nothing the ETW thread does
        // waits on the sample being built.
        let (tx, rx): (SyncSender<(u32, f64)>, _) = mpsc::sync_channel(MAX_PENDING_EVENTS);
        let clock = Clock::now();
        let dropped = AtomicU32::new(0);
        session.process(
            "EtwPresentTrace",
            Box::new(move |record| {
                let Some((pid, timestamp)) = present_of(record, &candidates) else { return };
                if let Err(TrySendError::Full(_)) = tx.try_send((pid, clock.ms(timestamp)))
                    && dropped.fetch_add(1, Ordering::Relaxed) == 0
                {
                    warn!("More than {MAX_PENDING_EVENTS} present events are waiting; dropping events until the next sample");
                }
            }),
        )?;

        let aggregation = Arc::new(Aggregation {
            aggregator: Mutex::new(PresentWindowAggregator::new(candidate_pids, interval_ms as f64)),
            pending: Mutex::new(rx),
        });
        let stop_sampling = Cancel::new();
        let (a, stop) = (aggregation.clone(), stop_sampling.clone());
        let sampler = std::thread::spawn(move || {
            while stop.sleep(Duration::from_millis(interval_ms as u64)) {
                let sample = {
                    let mut aggregator = a.aggregator.lock().unwrap();
                    a.drain(&mut aggregator);
                    aggregator.complete_window()
                };
                if let Some(s) = sample {
                    publish(IpcEvent {
                        kind: "etwSample".into(),
                        data: args(&[
                            ("fps", format!("{:.1}", s.fps)),
                            ("frametimeMs", format!("{:.3}", s.average_frametime_ms)),
                            ("pid", s.process_id.to_string()),
                        ]),
                    });
                }
            }
        });
        Ok(Self { session, aggregation, stop_sampling, sampler: Some(sampler) })
    }

    /// Stops the capture and returns its statistics, as the StopEtw answer carries them.
    pub fn stop(mut self) -> IpcArgs {
        self.halt();
        let mut aggregator = self.aggregation.aggregator.lock().unwrap();
        // The tail of the capture still sits in the queue: the last sample window never drained it
        // because the session stopped first.
        self.aggregation.drain(&mut aggregator);
        summary(&aggregator)
    }

    fn halt(&mut self) {
        self.stop_sampling.cancel();
        if let Some(sampler) = self.sampler.take() {
            let _ = sampler.join();
        }
        self.session.stop();
    }
}

impl Drop for EtwFrametimeCollector {
    fn drop(&mut self) {
        self.halt();
    }
}

fn args(pairs: &[(&str, String)]) -> IpcArgs {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// The capture's statistics. Rust's float `Display` is the shortest text that reads back exactly,
/// as .NET's "R".
fn summary(aggregator: &PresentWindowAggregator) -> IpcArgs {
    let result = aggregator.complete();
    let stats = frametime_stats(&result.frametimes_ms);
    let fps: Vec<String> = result.fps_samples.iter().map(|s| format!("{s:.1}")).collect();
    args(&[
        ("sampleCount", stats.sample_count.to_string()),
        ("averageFps", stats.average_fps.to_string()),
        ("onePercentLowFps", stats.one_percent_low_fps.to_string()),
        ("pointOnePercentLowFps", stats.point_one_percent_low_fps.to_string()),
        ("averageFrametimeMs", stats.average_frametime_ms.to_string()),
        ("p95FrametimeMs", stats.p95_frametime_ms.to_string()),
        ("p99FrametimeMs", stats.p99_frametime_ms.to_string()),
        ("fpsSamples", fps.join(",")),
        ("dominantPid", result.dominant_process_id.to_string()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::etw::tests::record;
    use windows::core::GUID;

    #[test]
    fn only_the_candidates_present_events_count() {
        let candidates: HashSet<u32> = [4242].into();
        let mut none = [];
        assert_eq!(present_of(&record(DXGI_PROVIDER, 42, 0, 4242, 99, &mut none), &candidates), Some((4242, 99)));
        assert_eq!(present_of(&record(DXGI_PROVIDER, 55, 0, 4242, 7, &mut none), &candidates), Some((4242, 7)));
        assert_eq!(present_of(&record(DXGI_PROVIDER, 46, 0, 4242, 7, &mut none), &candidates), None, "not a present");
        assert_eq!(present_of(&record(DXGI_PROVIDER, 42, 0, 77, 7, &mut none), &candidates), None, "not a candidate");
        assert_eq!(present_of(&record(GUID::from_u128(1), 42, 0, 4242, 7, &mut none), &candidates), None, "another provider");
    }

    /// A recorded-style capture: 60 Hz presents for 3 s from the game, 1 Hz from a launcher.
    #[test]
    fn the_summary_is_what_the_app_reads_at_the_stop() {
        let clock = Clock { start: 0, frequency: 10_000_000.0 };
        let mut aggregator = PresentWindowAggregator::new(&[4242, 77], 1000.0);
        let mut samples = Vec::new();
        for second in 0..3i64 {
            for frame in 0..60i64 {
                let ts = second * 10_000_000 + frame * 166_667;
                aggregator.record_present(4242, clock.ms(ts));
            }
            aggregator.record_present(77, clock.ms(second * 10_000_000));
            samples.push(aggregator.complete_window().unwrap());
        }
        assert_eq!(samples[1].process_id, 4242);
        assert_eq!(format!("{:.1}", samples[1].fps), "60.0");

        let data = summary(&aggregator);
        let keys: Vec<&str> = data.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "sampleCount",
                "averageFps",
                "onePercentLowFps",
                "pointOnePercentLowFps",
                "averageFrametimeMs",
                "p95FrametimeMs",
                "p99FrametimeMs",
                "fpsSamples",
                "dominantPid"
            ]
        );
        assert_eq!(data["dominantPid"], "4242");
        assert_eq!(data["sampleCount"], "179");
        assert_eq!(data["fpsSamples"], "59.0,60.0,60.0");
        let fps: f64 = data["averageFps"].parse().unwrap();
        assert!((fps - 60.0).abs() < 0.5, "{fps}");
    }

    // Starts a real DXGI session: needs administrator rights. By hand only.
    #[test]
    #[ignore]
    fn a_live_capture_starts_and_stops() {
        let collector = EtwFrametimeCollector::start(&[std::process::id()], 250, Arc::new(|_| {})).unwrap();
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(collector.stop()["sampleCount"], "0");
    }
}
