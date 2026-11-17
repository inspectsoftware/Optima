//! A deterministic synthetic FPS source for tests and developer mode (Metrics/MockMetricsProvider.cs):
//! a base FPS with mild noise and occasional stutter spikes, one second of frames per tick, so the
//! percentile maths has something realistic to chew on.

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use optima_core::abstractions::PerformanceMetricsProvider;
use optima_core::error::{Cancel, Result};
use optima_core::models::SessionStats;
use optima_core::statistics::frametime_stats;

/// SplitMix64: seeded, so a run is the same every time. (Not .NET's Random: the numbers differ
/// from 0.8.8's mock, the shape does not.)
struct Random(u64);

impl Random {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as f64 / (u64::MAX as f64 + 1.0)
    }
}

struct Frames {
    random: Random,
    frametimes: Vec<f64>,
    fps_samples: Vec<f64>,
    base_fps: f64,
}

impl Frames {
    /// One second of frames.
    fn tick(&mut self) {
        let target = 1000.0 / self.base_fps;
        let (mut produced, mut frames) = (0.0, 0);
        while produced < 1000.0 {
            let mut frame = target * (0.9 + self.random.next_f64() * 0.2);
            if self.random.next_f64() < 0.01 {
                frame *= 3.0;
            }
            self.frametimes.push(frame);
            produced += frame;
            frames += 1;
        }
        self.fps_samples.push(frames as f64);
    }
}

pub struct MockMetricsProvider {
    frames: Arc<Mutex<Frames>>,
    ticker: Mutex<Option<(Cancel, JoinHandle<()>)>>,
}

impl Default for MockMetricsProvider {
    fn default() -> Self {
        Self::new(1337)
    }
}

impl MockMetricsProvider {
    pub fn new(seed: u64) -> Self {
        let frames = Frames { random: Random(seed), frametimes: Vec::new(), fps_samples: Vec::new(), base_fps: 180.0 };
        Self { frames: Arc::new(Mutex::new(frames)), ticker: Mutex::new(None) }
    }

    pub fn set_base_fps(&self, fps: f64) {
        self.frames.lock().unwrap().base_fps = fps;
    }
}

impl PerformanceMetricsProvider for MockMetricsProvider {
    fn name(&self) -> &str {
        "Mock metrics"
    }

    fn is_available(&self) -> Result<bool> {
        Ok(true)
    }

    fn start(&self, _process_ids: &[i32]) -> Result<()> {
        {
            let mut f = self.frames.lock().unwrap();
            f.frametimes.clear();
            f.fps_samples.clear();
        }
        self.stop();
        let cancel = Cancel::new();
        let (frames, stop) = (self.frames.clone(), cancel.clone());
        let ticker = std::thread::spawn(move || {
            while stop.sleep(Duration::from_secs(1)) {
                frames.lock().unwrap().tick();
            }
        });
        *self.ticker.lock().unwrap() = Some((cancel, ticker));
        Ok(())
    }

    fn stop(&self) {
        if let Some((cancel, ticker)) = self.ticker.lock().unwrap().take() {
            cancel.cancel();
            let _ = ticker.join();
        }
    }

    fn session_stats(&self) -> SessionStats {
        frametime_stats(&self.frames.lock().unwrap().frametimes)
    }

    fn fps_samples(&self) -> Vec<f64> {
        self.frames.lock().unwrap().fps_samples.clone()
    }
}

impl Drop for MockMetricsProvider {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tick_is_one_second_of_frames_near_the_base_rate() {
        let mock = MockMetricsProvider::default();
        for _ in 0..5 {
            mock.frames.lock().unwrap().tick();
        }
        let fps = mock.fps_samples();
        assert_eq!(fps.len(), 5);
        assert!(fps.iter().all(|f| (150.0..=200.0).contains(f)), "{fps:?}");
        let stats = mock.session_stats();
        assert!(stats.has_data() && stats.one_percent_low_fps < stats.average_fps);
        // The same seed gives the same run.
        let again = MockMetricsProvider::default();
        (0..5).for_each(|_| again.frames.lock().unwrap().tick());
        assert_eq!(again.fps_samples(), fps);
    }

    #[test]
    fn start_ticks_once_a_second_until_stopped() {
        let mock = MockMetricsProvider::default();
        mock.start(&[1]).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while mock.fps_samples().is_empty() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        mock.stop();
        let ticks = mock.fps_samples().len();
        assert!(ticks >= 1, "no tick");
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(mock.fps_samples().len(), ticks, "no tick after the stop");
    }
}
