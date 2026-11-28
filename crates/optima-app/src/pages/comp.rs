//! COMP (Views/CompView.xaml, ViewModels/CompViewModel.cs): gear checks for competitive play —
//! network ping + Wi-Fi link, raw mouse polling rate & DPI check, key timing & display scale,
//! and live hardware load / NVIDIA GPU temperature.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::net::{IpAddr, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use optima_core::models::HardwareMetrics;
use slint::{ComponentHandle, Timer, TimerMode};

use crate::shell::Shell;
use crate::{CompState, MainWindow};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PING_COUNT: usize = 10;
const PING_TIMEOUT_MS: u32 = 1500;
const PING_GAP: Duration = Duration::from_millis(250);
const MAX_KEY_INTERVALS: usize = 50;

struct KeyTimer {
    clock: Instant,
    last_ms: Option<f64>,
    intervals: VecDeque<f64>,
}

impl Default for KeyTimer {
    fn default() -> Self {
        Self { clock: Instant::now(), last_ms: None, intervals: VecDeque::new() }
    }
}

impl KeyTimer {
    fn record(&mut self) -> Option<String> {
        let now = self.clock.elapsed().as_secs_f64() * 1000.0;
        let result = self.last_ms.and_then(|last| self.record_interval(now - last));
        self.last_ms = Some(now);
        result
    }

    fn record_interval(&mut self, interval_ms: f64) -> Option<String> {
        if !(0.0..2000.0).contains(&interval_ms) {
            return None;
        }
        if self.intervals.len() >= MAX_KEY_INTERVALS {
            self.intervals.pop_front();
        }
        self.intervals.push_back(interval_ms);
        let min = self.intervals.iter().copied().fold(f64::INFINITY, f64::min);
        let tail_count = self.intervals.len().min(5);
        let tail_avg = self.intervals.iter().rev().take(tail_count).sum::<f64>() / tail_count as f64;
        let repeat_rate = 1000.0 / tail_avg.max(1.0);
        Some(format!("last {interval_ms:.0} ms · min {min:.0} ms · hold a key: repeat about {repeat_rate:.0} keys/s"))
    }
}

/// Formats the ping test summary from successful round-trip times and loss count.
pub fn format_ping_summary(target: &str, times: &[f64], lost: usize) -> String {
    if times.is_empty() {
        return format!("no replies from {target} ({lost}/{PING_COUNT} lost)");
    }
    let avg = times.iter().sum::<f64>() / times.len() as f64;
    let jitter = if times.len() > 1 {
        times.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (times.len() - 1) as f64
    } else {
        0.0
    };
    let min = times.iter().copied().fold(f64::INFINITY, f64::min);
    let max = times.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    format!("{avg:.0} ms avg · {jitter:.1} ms jitter · {}% loss · {min:.0}-{max:.0} ms range", lost * 10)
}

/// Parses `netsh wlan show interfaces` output into Comp's single-line Wi-Fi summary.
pub fn parse_wifi_output(output: &str) -> String {
    let grab = |label: &str| -> Option<String> {
        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.len() >= label.len() && trimmed[..label.len()].eq_ignore_ascii_case(label) {
                if let Some(colon) = trimmed.find(':') {
                    let rest = trimmed[colon + 1..].trim();
                    if !rest.is_empty() {
                        return Some(rest.to_string());
                    }
                }
            }
        }
        None
    };
    let Some(ssid) = grab("SSID") else {
        return "no wireless interface connected (wired connections do not appear here)".into();
    };
    let signal = grab("Signal").unwrap_or_else(|| "?".into());
    let radio = grab("Radio type").unwrap_or_else(|| "?".into());
    let rx = grab("Receive rate (Mbps)").unwrap_or_else(|| "?".into());
    let tx = grab("Transmit rate (Mbps)").unwrap_or_else(|| "?".into());
    format!("{ssid} · signal {signal} · {radio} · {rx}/{tx} Mbps")
}

/// Computes DPI from raw mouse counts and distance typed in centimeters ("10,5" or "10.5").
pub fn compute_dpi_text(distance_text: &str, counts: i64) -> String {
    let parsed = distance_text.trim().replace(',', ".").parse::<f64>().ok();
    let Some(cm) = parsed.filter(|v| v.is_finite() && *v > 0.0) else {
        return "enter the distance you moved, in centimeters".into();
    };
    if counts < 100 {
        return "move the mouse a longer straight line first (left to right)".into();
    }
    let inches = cm / 2.54;
    format!("about {:.0} DPI ({counts} counts over {cm:.1} cm)", counts as f64 / inches)
}

pub fn format_thermal(temp_c: Option<f64>, load_pct: f64) -> String {
    let t = temp_c.map_or_else(|| "n/a".to_string(), |v| format!("{v:.0}°C"));
    format!("{t} · {load_pct:.0}% load")
}

pub fn format_display_scale(scale: f32) -> String {
    let s = f64::from(scale).max(0.5);
    format!("{:.0}% ({:.0} DPI)", s * 100.0, s * 96.0)
}

fn resolve_target(host: &str) -> Result<IpAddr, String> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err("enter a host or IP address first".into());
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(ip);
    }
    let mut addrs = (trimmed, 0).to_socket_addrs().map_err(|e| e.to_string())?;
    let all: Vec<IpAddr> = addrs.by_ref().map(|a| a.ip()).collect();
    all.iter().copied().find(IpAddr::is_ipv4).or_else(|| all.first().copied()).ok_or_else(|| "host could not be resolved".into())
}

struct Page {
    shell: Rc<Shell>,
    latest_hw: Arc<Mutex<Option<HardwareMetrics>>>,
    ping_busy: bool,
    mouse_active: bool,
    key_timer: KeyTimer,
    tick: Timer,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGE.with(|p| p.borrow_mut().as_mut().map(f))
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let latest_hw: Arc<Mutex<Option<HardwareMetrics>>> = Arc::new(Mutex::new(shell.ctx.hardware.latest()));
    {
        let latest = latest_hw.clone();
        shell.ctx.hardware.add_metrics_handler(Box::new(move |m| {
            *latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.clone());
        }));
    }

    let ref_host = shell.ctx.settings.get().network_reference_host;
    let g = ui.global::<CompState>();
    g.set_ping_target(ref_host.into());

    PAGE.with(|p| {
        *p.borrow_mut() = Some(Page {
            shell: shell.clone(),
            latest_hw,
            ping_busy: false,
            mouse_active: false,
            key_timer: KeyTimer::default(),
            tick: Timer::default(),
        });
    });

    g.on_run_ping_test(run_ping_test);
    g.on_refresh_wifi(refresh_wifi);
    g.on_toggle_mouse_meter(toggle_mouse_meter);
    g.on_reset_mouse_counts(reset_mouse_counts);
    g.on_compute_dpi(compute_dpi);
    g.on_test_key_down(|| {
        let Some((ui, text)) = with(|p| (p.shell.ui.upgrade(), p.key_timer.record())) else { return };
        if let (Some(ui), Some(text)) = (ui, text) {
            ui.global::<CompState>().set_key_interval_result(text.into());
        }
    });

    let weak = ui.as_weak();
    shell.on_page_shown("COMP", move |on_screen| {
        if on_screen {
            if let Some(ui) = weak.upgrade() {
                ui.global::<CompState>().set_display_scale_text(format_display_scale(ui.window().scale_factor()).into());
            }
            refresh_live();
            with(|p| {
                if !p.tick.running() {
                    p.tick.start(TimerMode::Repeated, Duration::from_millis(250), refresh_live);
                }
            });
        } else {
            // Stop both the timer and the raw mouse meter when leaving COMP so mouse reports are
            // not handled off-page (CompView.xaml.cs OnUnloaded).
            with(|p| {
                p.tick.stop();
                if p.mouse_active {
                    p.shell.ctx.raw_mouse.stop();
                    p.mouse_active = false;
                    if let Some(ui) = p.shell.ui.upgrade() {
                        ui.global::<CompState>().set_mouse_meter_active(false);
                    }
                }
            });
        }
    });
}

fn refresh_live() {
    let Some((ui, mouse_active, raw_mouse, hw)) = with(|p| {
        (
            p.shell.ui.upgrade(),
            p.mouse_active,
            p.shell.ctx.raw_mouse,
            p.latest_hw.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        )
    }) else {
        return;
    };
    let Some(ui) = ui else { return };
    let g = ui.global::<CompState>();
    if mouse_active {
        g.set_mouse_counts(raw_mouse.counts().to_string().into());
        let hz = raw_mouse.polling_rate_hz();
        g.set_mouse_polling_rate(if hz > 0.0 { format!("{hz:.0} Hz") } else { "move the mouse...".into() }.into());
    }
    if let Some(m) = hw {
        g.set_cpu_thermal_text(format_thermal(None, m.cpu_utilization_percent).into());
        g.set_gpu_thermal_text(format_thermal(m.gpu_temperature_celsius, m.gpu_utilization_percent).into());
    }
}

fn run_ping_test() {
    let Some((shell, target)) = with(|p| {
        if p.ping_busy {
            return None;
        }
        p.ping_busy = true;
        let ui = p.shell.ui.upgrade()?;
        let g = ui.global::<CompState>();
        g.set_ping_busy(true);
        g.set_ping_result("pinging...".into());
        Some((p.shell.clone(), g.get_ping_target().to_string()))
    })
    .flatten() else {
        return;
    };

    shell.background(
        move |ctx| {
            let ip = match resolve_target(&target) {
                Ok(ip) => ip,
                Err(e) => return format!("ping test failed: {e}"),
            };
            let mut times = Vec::with_capacity(PING_COUNT);
            let mut lost = 0usize;
            for _ in 0..PING_COUNT {
                if ctx.stopping.is_cancelled() {
                    break;
                }
                match optima_win::monitoring::network::ping(ip, PING_TIMEOUT_MS) {
                    Some(rtt) => times.push(rtt),
                    None => lost += 1,
                }
                if !ctx.stopping.sleep(PING_GAP) {
                    break;
                }
            }
            format_ping_summary(target.trim(), &times, lost)
        },
        |ui, result| {
            with(|p| p.ping_busy = false);
            let g = ui.global::<CompState>();
            g.set_ping_busy(false);
            g.set_ping_result(result.into());
        },
    );
}

fn refresh_wifi() {
    let Some(shell) = with(|p| {
        if let Some(ui) = p.shell.ui.upgrade() {
            ui.global::<CompState>().set_wifi_result("checking...".into());
        }
        p.shell.clone()
    }) else {
        return;
    };

    shell.background(
        |_| match Command::new("netsh").args(["wlan", "show", "interfaces"]).creation_flags(CREATE_NO_WINDOW).output() {
            Ok(out) => parse_wifi_output(&String::from_utf8_lossy(&out.stdout)),
            Err(e) => format!("wifi readout failed: {e}"),
        },
        |ui, text| {
            ui.global::<CompState>().set_wifi_result(text.into());
        },
    );
}

fn toggle_mouse_meter() {
    with(|p| {
        let Some(ui) = p.shell.ui.upgrade() else { return };
        let g = ui.global::<CompState>();
        if p.mouse_active {
            p.shell.ctx.raw_mouse.stop();
            p.mouse_active = false;
            g.set_mouse_meter_active(false);
            return;
        }
        p.shell.ctx.raw_mouse.start();
        p.mouse_active = p.shell.ctx.raw_mouse.active();
        g.set_mouse_meter_active(p.mouse_active);
        if !p.mouse_active {
            g.set_mouse_polling_rate("raw input registration failed".into());
        }
    });
}

fn reset_mouse_counts() {
    with(|p| {
        p.shell.ctx.raw_mouse.reset();
        if let Some(ui) = p.shell.ui.upgrade() {
            let g = ui.global::<CompState>();
            g.set_mouse_counts("0".into());
            g.set_dpi_result("".into());
        }
    });
}

fn compute_dpi() {
    with(|p| {
        let Some(ui) = p.shell.ui.upgrade() else { return };
        let g = ui.global::<CompState>();
        let distance = g.get_dpi_distance().to_string();
        let counts = p.shell.ctx.raw_mouse.counts();
        g.set_dpi_result(compute_dpi_text(&distance, counts).into());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_summary_formats_stats_and_total_loss() {
        assert_eq!(format_ping_summary("1.1.1.1", &[], 10), "no replies from 1.1.1.1 (10/10 lost)");
        assert_eq!(
            format_ping_summary("1.1.1.1", &[20.0, 24.0, 22.0], 1),
            "22 ms avg · 3.0 ms jitter · 10% loss · 20-24 ms range"
        );
    }

    #[test]
    fn wifi_parser_reads_netsh_output() {
        let sample = "\
    Name                   : Wi-Fi\r\n\
    SSID                   : HomeNet5G\r\n\
    BSSID                  : aa:bb:cc:dd:ee:ff\r\n\
    Radio type             : 802.11ax\r\n\
    Receive rate (Mbps)    : 1201\r\n\
    Transmit rate (Mbps)   : 1201\r\n\
    Signal                 : 92%\r\n";
        assert_eq!(parse_wifi_output(sample), "HomeNet5G · signal 92% · 802.11ax · 1201/1201 Mbps");
        assert!(parse_wifi_output("There is 1 interface on the system:\n    State : disconnected").contains("no wireless interface"));
    }

    #[test]
    fn dpi_math_accepts_comma_and_rejects_short_moves() {
        assert!(compute_dpi_text("0", 500).contains("centimeters"));
        assert!(compute_dpi_text("10", 50).contains("longer straight line"));
        assert_eq!(compute_dpi_text("2,54", 800), "about 800 DPI (800 counts over 2.5 cm)");
    }

    #[test]
    fn key_timer_tracks_min_and_repeat_rate() {
        let mut kt = KeyTimer::default();
        assert_eq!(kt.record_interval(3000.0), None);
        let first = kt.record_interval(40.0).unwrap();
        assert!(first.contains("last 40 ms · min 40 ms"));
        let second = kt.record_interval(20.0).unwrap();
        assert!(second.contains("last 20 ms · min 20 ms"));
    }
}
