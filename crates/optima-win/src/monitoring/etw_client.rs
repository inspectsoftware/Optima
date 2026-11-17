//! FPS and frametimes from the elevated helper's ETW present trace (Metrics/EtwMetricsProviderClient.cs):
//! the app asks the helper to start and stop the capture, collects its once-a-second "etwSample"
//! events meanwhile, and keeps the helper's final statistics at the stop.

use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use tracing::{info, warn};

use optima_core::abstractions::{ElevationBroker, ElevationStartFailure, PerformanceMetricsProvider};
use optima_core::configuration::SettingsService;
use optima_core::error::{Cancel, Error, Result};
use optima_core::ipc::{IpcArgs, IpcCommand, IpcRequest};
use optima_core::models::SessionStats;
use optima_core::statistics::frametime_stats;

use crate::elevation::Deadline;

#[derive(Default)]
struct Capture {
    live_fps: Vec<f64>,
    live_frametimes: Vec<f64>,
    final_stats: Option<SessionStats>,
    final_fps: Option<Vec<f64>>,
    running: bool,
}

pub struct EtwMetricsProviderClient {
    elevation: Arc<dyn ElevationBroker>,
    settings: Arc<SettingsService>,
    capture: Arc<Mutex<Capture>>,
    helper_start: Mutex<Option<JoinHandle<()>>>,
}

fn parse_f64(data: &IpcArgs, key: &str) -> f64 {
    data.get(key).and_then(|t| t.trim().parse().ok()).unwrap_or(0.0)
}

fn parse_i32(data: &IpcArgs, key: &str) -> i32 {
    data.get(key).and_then(|t| t.trim().parse().ok()).unwrap_or(0)
}

impl EtwMetricsProviderClient {
    pub fn new(elevation: Arc<dyn ElevationBroker>, settings: Arc<SettingsService>) -> Self {
        let capture = Arc::new(Mutex::new(Capture::default()));
        // Weak: the broker keeps its handlers for good, this client may go first.
        let listening: Weak<Mutex<Capture>> = Arc::downgrade(&capture);
        elevation.add_event_handler(Box::new(move |event| {
            if event.kind != "etwSample" {
                return;
            }
            let Some(capture) = listening.upgrade() else { return };
            let mut c = capture.lock().unwrap();
            if c.running {
                c.live_fps.push(parse_f64(&event.data, "fps"));
                c.live_frametimes.push(parse_f64(&event.data, "frametimeMs"));
            }
        }));
        Self { elevation, settings, capture, helper_start: Mutex::new(None) }
    }

    /// Starts the elevated helper when capture is going to want it. Called at the click that starts
    /// a session, which is where the administrator prompt belongs: capture itself only starts once
    /// the game is on screen, and a prompt raised then lands on top of the game. Never fails (a
    /// session starts just as well without capture) and returns at once; `start` waits for it, so
    /// capture is decided by the answer to this prompt and not by the one before it.
    pub fn ensure_helper(&self) {
        let (elevation, settings) = (self.elevation.clone(), self.settings.clone());
        let attempt = std::thread::spawn(move || match settings.get() {
            Ok(s) if s.enable_frametime_capture && !s.use_mock_metrics_provider && !elevation.is_connected() => {
                if let Err(e) = elevation.ensure_started(&Cancel::new()) {
                    warn!(error = %e, "The elevated helper could not be started ahead of the session");
                }
            }
            Ok(_) => {}
            Err(e) => warn!(error = %e, "The elevated helper could not be started ahead of the session"),
        });
        *self.helper_start.lock().unwrap() = Some(attempt);
    }

    /// Waits for the last `ensure_helper` to have its answer.
    fn wait_for_helper_start(&self, cancel: &Cancel) -> Result<()> {
        loop {
            if self.helper_start.lock().unwrap().as_ref().is_none_or(JoinHandle::is_finished) {
                return Ok(());
            }
            if !cancel.sleep(Duration::from_millis(50)) {
                return Err(Error::Cancelled);
            }
        }
    }
}

impl PerformanceMetricsProvider for EtwMetricsProviderClient {
    fn name(&self) -> &str {
        "ETW present statistics"
    }

    fn is_available(&self) -> Result<bool> {
        Ok(self.settings.get()?.enable_frametime_capture)
    }

    fn start(&self, process_ids: &[i32]) -> Result<()> {
        if process_ids.is_empty() {
            return Err(Error::other("At least one process id is required."));
        }
        // The click that started the session already asked, and may still be waiting for its
        // answer. A no there is not answered by asking again now, over the game; the session runs
        // without capture.
        self.wait_for_helper_start(&Cancel::new())?;
        if !self.elevation.is_connected() && self.elevation.last_start_failure() == ElevationStartFailure::Declined {
            return Err(Error::other("The administrator prompt was declined, so frametime capture is off for this session."));
        }
        if !self.elevation.ensure_started(&Cancel::new())? {
            return Err(Error::other("The elevated helper is required for frametime capture and was not started."));
        }

        let pids: Vec<String> = process_ids.iter().map(i32::to_string).collect();
        let response = self.elevation.send(IpcRequest::new(IpcCommand::StartEtw).arg("pids", pids.join(",")), &Cancel::new())?;
        if !response.success {
            return Err(Error::other(format!("Frametime capture could not start: {}", response.error)));
        }
        *self.capture.lock().unwrap() = Capture { running: true, ..Capture::default() };
        info!("Frametime capture started for candidate PIDs {}", pids.join(", "));
        Ok(())
    }

    /// A stop the helper does not answer within 10 s leaves the capture "running", so the next
    /// stop asks again (C# threw here; the trait's stop returns nothing, so it is logged).
    fn stop(&self) {
        {
            let mut c = self.capture.lock().unwrap();
            if !c.running {
                return;
            }
            c.running = false;
        }
        let deadline = Deadline::after(Duration::from_secs(10));
        let response = match self.elevation.send(IpcRequest::new(IpcCommand::StopEtw), &deadline.cancel) {
            Ok(response) => response,
            Err(e) => {
                // The helper may still be capturing.
                self.capture.lock().unwrap().running = true;
                warn!(error = %e, "Frametime capture did not stop");
                return;
            }
        };
        if !response.success {
            warn!("Frametime capture stop reported: {}", response.error);
            return;
        }
        let data = &response.data;
        let stats = SessionStats {
            sample_count: parse_i32(data, "sampleCount"),
            average_fps: parse_f64(data, "averageFps"),
            one_percent_low_fps: parse_f64(data, "onePercentLowFps"),
            point_one_percent_low_fps: parse_f64(data, "pointOnePercentLowFps"),
            average_frametime_ms: parse_f64(data, "averageFrametimeMs"),
            p95_frametime_ms: parse_f64(data, "p95FrametimeMs"),
            p99_frametime_ms: parse_f64(data, "p99FrametimeMs"),
        };
        let mut c = self.capture.lock().unwrap();
        c.final_fps = Some(match data.get("fpsSamples").filter(|j| !j.is_empty()) {
            Some(joined) => joined.split(',').map(|s| s.trim().parse().unwrap_or(0.0)).collect(),
            None => c.live_fps.clone(),
        });
        c.final_stats = Some(stats);
        info!("Frametime capture stopped ({} frames)", stats.sample_count);
    }

    fn session_stats(&self) -> SessionStats {
        let c = self.capture.lock().unwrap();
        c.final_stats.unwrap_or_else(|| frametime_stats(&c.live_frametimes))
    }

    fn fps_samples(&self) -> Vec<f64> {
        let c = self.capture.lock().unwrap();
        c.final_fps.clone().unwrap_or_else(|| c.live_fps.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fakes::{FakeBroker, temp_settings};
    use optima_core::ipc::IpcEvent;
    use optima_core::models::AppSettings;

    fn create() -> (EtwMetricsProviderClient, Arc<FakeBroker>, Arc<SettingsService>) {
        let broker = Arc::new(FakeBroker::default());
        let (settings, _) = temp_settings();
        (EtwMetricsProviderClient::new(broker.clone(), settings.clone()), broker, settings)
    }

    #[test]
    fn a_declined_prompt_is_not_raised_again_when_capture_starts() {
        let (capture, broker, _) = create();
        *broker.last_failure.lock().unwrap() = ElevationStartFailure::Declined;

        assert!(matches!(capture.start(&[4242]), Err(Error::Other(_))));
        assert_eq!(broker.prompts(), 0);
    }

    #[test]
    fn the_helper_is_asked_for_ahead_only_when_capture_will_use_it() {
        let (capture, broker, settings) = create();

        capture.ensure_helper();
        capture.wait_for_helper_start(&Cancel::new()).unwrap();
        assert_eq!(broker.prompts(), 1);

        // Already there, or capture switched off: nothing to ask for.
        broker.set_connected(true);
        capture.ensure_helper();
        capture.wait_for_helper_start(&Cancel::new()).unwrap();
        broker.set_connected(false);
        settings.save(AppSettings { enable_frametime_capture: false, ..AppSettings::default() }).unwrap();
        capture.ensure_helper();
        capture.wait_for_helper_start(&Cancel::new()).unwrap();
        assert_eq!(broker.prompts(), 1);
    }

    #[test]
    fn live_samples_count_while_running_and_the_helpers_totals_win_at_the_stop() {
        let (capture, broker, _) = create();
        broker.set_connected(true);
        let sample = |fps: &str, ms: &str| IpcEvent { kind: "etwSample".into(), data: [("fps".to_string(), fps.to_string()), ("frametimeMs".to_string(), ms.to_string())].into_iter().collect() };

        broker.raise(sample("100", "10"));
        assert!(capture.fps_samples().is_empty(), "not running yet");
        capture.start(&[4242, 77]).unwrap();
        assert_eq!(broker.sent()[0].args["pids"], "4242,77");
        broker.raise(sample("100", "10"));
        broker.raise(sample("50", "20"));
        assert_eq!(capture.fps_samples(), [100.0, 50.0]);
        assert_eq!(capture.session_stats().sample_count, 2);

        *broker.reply.lock().unwrap() = [("sampleCount", "900"), ("averageFps", "144.5"), ("fpsSamples", "144,145")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        capture.stop();
        assert_eq!(capture.session_stats().sample_count, 900);
        assert_eq!(capture.session_stats().average_fps, 144.5);
        assert_eq!(capture.fps_samples(), [144.0, 145.0]);
        assert_eq!(broker.sent()[1].command, IpcCommand::StopEtw);
    }
}
