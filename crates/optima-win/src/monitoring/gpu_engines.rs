//! GPU utilization without NVML (GpuEngineCounters.cs): the documented "GPU Engine" performance
//! counters, read through PDH as one snapshot of every 3D engine instance per tick. Utilization is
//! busy time over wall time since the last snapshot, summed over the instances.

use std::collections::HashMap;

use windows::Win32::System::Performance::*;
use windows::core::{HSTRING, PCWSTR};

const COUNTER_PATH: &str = r"\GPU Engine(*)\Utilization Percentage";
/// Lowercase: instance names are compared without case.
const ENGINE_SUFFIX: &str = "engtype_3d";
const PDH_MORE_DATA: u32 = 0x8000_07D2;

/// Per instance: the raw busy counter and its timestamp, both in 100 ns.
pub type Snapshot = HashMap<String, (i64, i64)>;

pub struct GpuEngineCounters {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    previous: Snapshot,
}

// SAFETY: a PDH query is used by one thread at a time (the monitor's sampler lock).
unsafe impl Send for GpuEngineCounters {}

impl GpuEngineCounters {
    /// None when this PC has no GPU Engine counters (the PDH status is the error).
    pub fn open() -> Result<Self, u32> {
        let mut query = PDH_HQUERY::default();
        let mut counter = PDH_HCOUNTER::default();
        // SAFETY: out pointers to locals; the query is closed on failure or on drop.
        unsafe {
            let status = PdhOpenQueryW(PCWSTR::null(), 0, &mut query);
            if status != 0 {
                return Err(status);
            }
            let status = PdhAddEnglishCounterW(query, &HSTRING::from(COUNTER_PATH), 0, &mut counter);
            if status != 0 {
                PdhCloseQuery(query);
                return Err(status);
            }
        }
        Ok(Self { query, counter, previous: Snapshot::new() })
    }

    /// Utilization since the last call, 0-100 (0 on the first).
    pub fn sample(&mut self) -> Result<f64, u32> {
        let snapshot = self.read()?;
        let (utilization, next) = compute(&self.previous, &snapshot);
        self.previous = next;
        Ok(utilization)
    }

    fn read(&self) -> Result<Vec<(String, i64, i64)>, u32> {
        // SAFETY: the buffer is the size PDH asked for, 8-byte aligned, and read only up to `count`.
        unsafe {
            let status = PdhCollectQueryData(self.query);
            if status != 0 {
                return Err(status);
            }
            let (mut bytes, mut count) = (0u32, 0u32);
            let status = PdhGetRawCounterArrayW(self.counter, &mut bytes, &mut count, None);
            if status != PDH_MORE_DATA {
                return if status == 0 { Ok(Vec::new()) } else { Err(status) };
            }
            let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
            let items = buffer.as_mut_ptr() as *mut PDH_RAW_COUNTER_ITEM_W;
            let status = PdhGetRawCounterArrayW(self.counter, &mut bytes, &mut count, Some(items));
            if status != 0 {
                return Err(status);
            }
            let items = std::slice::from_raw_parts(items, count as usize);
            Ok(items
                .iter()
                .filter_map(|item| {
                    let name = item.szName.to_string().ok()?;
                    if !name.to_ascii_lowercase().ends_with(ENGINE_SUFFIX) {
                        return None;
                    }
                    // A 100 ns timer counter: SecondValue is its time base (the sample's
                    // TimeStamp100nSec), FirstValue the busy time.
                    Some((name, item.RawValue.FirstValue, item.RawValue.SecondValue))
                })
                .collect())
        }
    }
}

impl Drop for GpuEngineCounters {
    fn drop(&mut self) {
        // SAFETY: opened in `open`, closed once.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// The utilization between two snapshots and the snapshot to measure the next one against. An
/// instance seen for the first time, or with no time passed, adds nothing.
pub fn compute(previous: &Snapshot, current: &[(String, i64, i64)]) -> (f64, Snapshot) {
    let mut next = Snapshot::new();
    let mut sum = 0.0;
    for (instance, raw, timestamp) in current {
        next.insert(instance.clone(), (*raw, *timestamp));
        if let Some(&(raw_before, stamp_before)) = previous.get(instance)
            && *timestamp > stamp_before
            && *raw >= raw_before
        {
            sum += 100.0 * (raw - raw_before) as f64 / (timestamp - stamp_before) as f64;
        }
    }
    (sum.clamp(0.0, 100.0), next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(items: &[(&str, i64, i64)]) -> Vec<(String, i64, i64)> {
        items.iter().map(|(n, r, t)| (n.to_string(), *r, *t)).collect()
    }

    fn previous(items: &[(&str, i64, i64)]) -> Snapshot {
        items.iter().map(|(n, r, t)| (n.to_string(), (*r, *t))).collect()
    }

    #[test]
    fn the_first_snapshot_reports_zero_and_remembers_every_instance() {
        let (utilization, next) = compute(&Snapshot::new(), &snap(&[("pid_100_engtype_3D", 5_000_000, 10_000_000), ("pid_200_engtype_3D", 1_000_000, 10_000_000)]));
        assert_eq!(utilization, 0.0);
        assert_eq!(next.len(), 2);
        assert_eq!(next["pid_100_engtype_3D"], (5_000_000, 10_000_000));
    }

    #[test]
    fn the_second_snapshot_sums_busy_time_over_wall_time_across_instances() {
        // One second of wall time in 100 ns units; engine 100 was busy 30 %, engine 200 for 25 %.
        let before = previous(&[("pid_100_engtype_3D", 0, 0), ("pid_200_engtype_3D", 0, 0)]);
        let (utilization, _) = compute(&before, &snap(&[("pid_100_engtype_3D", 3_000_000, 10_000_000), ("pid_200_engtype_3D", 2_500_000, 10_000_000)]));
        assert!((utilization - 55.0).abs() < 1e-6, "{utilization}");
    }

    #[test]
    fn new_instances_and_stalled_timestamps_contribute_nothing() {
        let before = previous(&[("pid_100_engtype_3D", 1_000_000, 10_000_000)]);
        let (utilization, next) = compute(
            &before,
            &snap(&[
                ("pid_100_engtype_3D", 2_000_000, 10_000_000), // no wall time elapsed
                ("pid_300_engtype_3D", 9_000_000, 10_000_000), // first sighting
            ]),
        );
        assert_eq!(utilization, 0.0);
        assert_eq!(next.len(), 2);
    }

    #[test]
    fn the_sum_is_clamped_to_one_hundred_percent() {
        let before = previous(&[("a_engtype_3D", 0, 0), ("b_engtype_3D", 0, 0)]);
        let (utilization, _) = compute(&before, &snap(&[("a_engtype_3D", 10_000_000, 10_000_000), ("b_engtype_3D", 10_000_000, 10_000_000)]));
        assert_eq!(utilization, 100.0);
    }

    // Read-only: this PC's GPU Engine counters, twice.
    #[test]
    fn this_pcs_counters_give_a_percentage() {
        let Ok(mut counters) = GpuEngineCounters::open() else { return };
        assert_eq!(counters.sample().unwrap(), 0.0);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let utilization = counters.sample().unwrap();
        assert!((0.0..=100.0).contains(&utilization), "{utilization}");
        assert!(!counters.previous.is_empty(), "a PC with a GPU has 3D engine instances");
    }
}
