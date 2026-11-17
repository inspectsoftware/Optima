//! Driver latency (DriverLatency.cs): which driver ran the kernel's deferred work over a scan, and
//! what that means for the player. A DPC or ISR holds its core until it ends, and whatever the game
//! wanted to run there waits: a single one past a millisecond is a stutter or a dropped sound, and
//! the driver that ran it is almost always one that wants updating or rolling back.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::models::{DiagnosticResult, DiagnosticStatus};
use crate::text;

/// One driver's share over a latency scan, in microseconds: the longest single DPC and ISR it ran,
/// and all the time its routines took together. Crosses the helper's pipe in camelCase.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverLatency {
    pub driver: String,
    pub longest_dpc_us: f64,
    pub longest_isr_us: f64,
    pub total_us: f64,
    pub count: i64,
}

impl DriverLatency {
    pub fn new(driver: &str, longest_dpc_us: f64, longest_isr_us: f64, total_us: f64, count: i64) -> Self {
        Self { driver: driver.into(), longest_dpc_us, longest_isr_us, total_us, count }
    }

    /// The longer of the two: either one holds every other thread on that core until it ends.
    pub fn longest_us(&self) -> f64 {
        self.longest_dpc_us.max(self.longest_isr_us)
    }
}

/// .NET writes the computed `LongestUs` too.
impl Serialize for DriverLatency {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Written<'a> {
            driver: &'a str,
            longest_dpc_us: f64,
            longest_isr_us: f64,
            total_us: f64,
            count: i64,
            longest_us: f64,
        }
        Written {
            driver: &self.driver,
            longest_dpc_us: self.longest_dpc_us,
            longest_isr_us: self.longest_isr_us,
            total_us: self.total_us,
            count: self.count,
            longest_us: self.longest_us(),
        }
        .serialize(s)
    }
}

#[derive(Default)]
struct Routine {
    longest_dpc: f64,
    longest_isr: f64,
    total: f64,
    count: i64,
}

/// Adds up the DPC and ISR events of a kernel trace and says which driver ran them. The trace names
/// a routine by its address only, so the loaded drivers are recorded beside them (from the image
/// events the same trace carries), and the addresses are matched to drivers once the trace is
/// over: the events do not promise that a driver's image event comes before its first DPC.
#[derive(Default)]
pub struct DriverLatencyTally {
    modules: Vec<(u64, u64, String)>,
    routines: IndexMap<u64, Routine>,
}

impl DriverLatencyTally {
    /// The lowest kernel address on x64. A user program's image loads are in the trace too, and
    /// none of them runs a DPC.
    pub const KERNEL_SPACE_START: u64 = 0xFFFF_8000_0000_0000;

    /// The name for routines outside every image the trace recorded. It is not a file, so it is
    /// never named as one.
    pub const UNKNOWN_DRIVER: &'static str = "unknown";

    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_module(&mut self, image_base: u64, size: i64, file_name: &str) {
        if image_base < Self::KERNEL_SPACE_START || size <= 0 || file_name.trim().is_empty() {
            return;
        }
        self.modules.push((image_base, image_base.wrapping_add(size as u64), file_name_of(file_name).to_string()));
    }

    pub fn add_dpc(&mut self, routine: u64, microseconds: f64) {
        self.add(routine, microseconds, false);
    }

    pub fn add_isr(&mut self, routine: u64, microseconds: f64) {
        self.add(routine, microseconds, true);
    }

    /// The drivers that ran anything, the one with the longest single call first.
    pub fn rank(&self, top: usize) -> Vec<DriverLatency> {
        let mut modules: Vec<&(u64, u64, String)> = self.modules.iter().collect();
        modules.sort_by_key(|m| m.0);
        let mut drivers: Vec<DriverLatency> = Vec::new();
        for (&address, routine) in &self.routines {
            // The last image that starts at or below the address, when the address is inside it.
            let at = modules.partition_point(|m| m.0 <= address);
            let name = match at.checked_sub(1).map(|i| modules[i]) {
                Some((_, end, driver)) if address < *end => driver.as_str(),
                _ => Self::UNKNOWN_DRIVER,
            };
            match drivers.iter_mut().find(|d| text::eq_ignore_case(&d.driver, name)) {
                Some(so) => {
                    so.longest_dpc_us = so.longest_dpc_us.max(routine.longest_dpc);
                    so.longest_isr_us = so.longest_isr_us.max(routine.longest_isr);
                    so.total_us += routine.total;
                    so.count += routine.count;
                }
                None => drivers.push(DriverLatency::new(name, routine.longest_dpc, routine.longest_isr, routine.total, routine.count)),
            }
        }
        drivers.sort_by(|a, b| b.longest_us().total_cmp(&a.longest_us()).then(b.total_us.total_cmp(&a.total_us)));
        drivers.truncate(top);
        drivers
    }

    fn add(&mut self, address: u64, microseconds: f64, isr: bool) {
        if microseconds.is_nan() || microseconds < 0.0 {
            return;
        }
        let routine = self.routines.entry(address).or_default();
        if isr {
            routine.longest_isr = routine.longest_isr.max(microseconds);
        } else {
            routine.longest_dpc = routine.longest_dpc.max(microseconds);
        }
        routine.total += microseconds;
        routine.count += 1;
    }
}

/// The file only: the trace gives "\SystemRoot\System32\drivers\x.sys" or a drive path, and the folder says nothing.
fn file_name_of(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

pub mod driver_latency_scan {
    use super::*;

    pub const CHECK_NAME: &str = "Driver Latency";
    pub const HIGH_CODE: &str = "DRIVER_LATENCY_HIGH";
    pub const ELEVATED_CODE: &str = "DRIVER_LATENCY_ELEVATED";

    /// A single call this long is a hitch you can feel: the issue.
    pub const HIGH_US: f64 = 1000.0;

    /// Long enough to note, not long enough to blame for a stutter.
    pub const ELEVATED_US: f64 = 500.0;

    pub fn to_result(drivers: &[DriverLatency], seconds: u32) -> DiagnosticResult {
        if drivers.is_empty() {
            return DiagnosticResult {
                reason: format!("Windows recorded no DPC or ISR in {seconds} seconds, so there is nothing to rank."),
                ..DiagnosticResult::new(CHECK_NAME, DiagnosticStatus::Skipped)
            };
        }

        let details = drivers.iter().map(describe).collect::<Vec<_>>().join("\n");
        // The first of equals, as MaxBy picks it.
        let first_max = |key: fn(&DriverLatency) -> f64| drivers.iter().reduce(|best, d| if key(d) > key(best) { d } else { best }).expect("not empty");
        let worst = first_max(DriverLatency::longest_us);
        let busiest = first_max(|d| d.total_us);
        let busiest_line = format!("Most time in all: {}, {} over {seconds} seconds.", busiest.driver, us(busiest.total_us));
        if worst.longest_us() <= ELEVATED_US {
            return DiagnosticResult {
                reason: format!(
                    "No driver held a core for more than {} at once. The longest was {}, {}. {busiest_line}",
                    us(ELEVATED_US),
                    worst.driver,
                    us(worst.longest_us())
                ),
                details,
                issue_code: Some(HIGH_CODE.into()),
                ..DiagnosticResult::new(CHECK_NAME, DiagnosticStatus::Pass)
            };
        }

        let high = worst.longest_us() > HIGH_US;
        let limit = if high { HIGH_US } else { ELEVATED_US };
        let named: Vec<&str> = drivers
            .iter()
            .filter(|d| d.longest_us() > limit && d.driver != DriverLatencyTally::UNKNOWN_DRIVER)
            .map(|d| d.driver.as_str())
            .collect();
        // Only the routines no recorded image owns got that far: there is no file to tell the
        // player about, so say so instead of asking them to update a driver called "unknown".
        let update = if named.is_empty() {
            "The scan could not tell which driver it was. Update your drivers from the maker of each device, or roll back one that changed lately ".to_string()
        } else {
            format!("Update {} from the maker of the device, or roll it back if the trouble started with an update ", named.join(", "))
        };
        let who = if worst.driver == DriverLatencyTally::UNKNOWN_DRIVER { "A driver the scan could not name" } else { &worst.driver };
        let kind = if worst.longest_isr_us >= worst.longest_dpc_us { "ISR" } else { "DPC" };
        let weight = if high {
            ", long enough to cause a stutter or a crackle."
        } else {
            ". Not enough for a stutter on its own, worth knowing."
        };
        DiagnosticResult {
            reason: format!("{who} ran a single {kind} of {}{weight} {busiest_line}", us(worst.longest_us())),
            recommended_fix: update + "(Device Manager > the device > Driver). Wi-Fi, audio, RGB and storage drivers are the usual causes.",
            details,
            issue_code: Some((if high { HIGH_CODE } else { ELEVATED_CODE }).into()),
            ..DiagnosticResult::new(CHECK_NAME, DiagnosticStatus::Warning)
        }
    }

    /// The result, and a pass for the code it does not carry: a scan that finds only a note now
    /// closes the issue an earlier scan opened, and the other way round. A skipped scan says nothing.
    pub fn reports(result: &DiagnosticResult) -> Vec<DiagnosticResult> {
        let mut reports = vec![result.clone()];
        if result.status == DiagnosticStatus::Skipped {
            return reports;
        }
        for code in [HIGH_CODE, ELEVATED_CODE] {
            if result.issue_code.as_deref() != Some(code) {
                reports.push(DiagnosticResult { status: DiagnosticStatus::Pass, issue_code: Some(code.into()), ..result.clone() });
            }
        }
        reports
    }

    fn describe(d: &DriverLatency) -> String {
        format!(
            "{}: longest DPC {}, longest ISR {}, {} in all over {} calls",
            d.driver,
            us(d.longest_dpc_us),
            us(d.longest_isr_us),
            us(d.total_us),
            d.count
        )
    }

    /// `ToString("0")`: rounded half away from zero.
    fn us(microseconds: f64) -> String {
        format!("{} us", microseconds.round() as i64)
    }

}

#[cfg(test)]
mod tests {
    use super::driver_latency_scan::*;
    use super::*;
    use crate::health::IssueSeverity;
    use crate::health::log_rules::severity_for;

    const NDIS: u64 = 0xFFFF_F800_1000_0000;
    const AUDIO: u64 = 0xFFFF_F800_2000_0000;

    fn two_drivers() -> DriverLatencyTally {
        let mut tally = DriverLatencyTally::new();
        tally.add_module(NDIS, 0x10000, r"\SystemRoot\System32\drivers\ndis.sys");
        tally.add_module(AUDIO, 0x10000, r"C:\Windows\System32\drivers\RTKVHD64.sys");
        tally
    }

    fn codes(reports: &[DiagnosticResult]) -> Vec<(DiagnosticStatus, &str)> {
        reports.iter().map(|r| (r.status, r.issue_code.as_deref().unwrap_or_default())).collect()
    }

    #[test]
    fn routines_are_named_by_the_driver_whose_image_holds_them_and_added_up_per_driver() {
        let mut tally = two_drivers();
        tally.add_dpc(NDIS + 0x100, 40.0);
        tally.add_dpc(NDIS + 0x200, 120.0);
        tally.add_isr(NDIS + 0x100, 15.0);
        tally.add_dpc(AUDIO + 0x50, 300.0);

        let ranked = tally.rank(10);

        assert_eq!(ranked.iter().map(|d| d.driver.as_str()).collect::<Vec<_>>(), ["RTKVHD64.sys", "ndis.sys"]);
        assert_eq!(ranked[1], DriverLatency::new("ndis.sys", 120.0, 15.0, 175.0, 3));
    }

    #[test]
    fn an_event_before_its_drivers_image_is_still_named_because_addresses_are_matched_at_the_end() {
        let mut tally = DriverLatencyTally::new();
        tally.add_dpc(NDIS + 4, 10.0);
        tally.add_module(NDIS, 0x100, "ndis.sys");

        let ranked = tally.rank(10);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].driver, "ndis.sys");
    }

    #[test]
    fn an_address_outside_every_image_is_unknown_and_user_mode_images_are_ignored() {
        let mut tally = two_drivers();
        tally.add_module(0x7FF6_0000_0000, 0x1000_0000, r"C:\Games\game.exe");
        tally.add_dpc(NDIS + 0x10000, 50.0);
        tally.add_dpc(0x7FF6_0000_0010, 60.0);
        tally.add_dpc(0xFFFF_F800_0000_0000, 70.0);

        assert_eq!(tally.rank(10), [DriverLatency::new("unknown", 70.0, 0.0, 180.0, 3)]);
    }

    #[test]
    fn ranking_puts_the_longest_single_call_first_ties_broken_by_total_time_and_keeps_the_top_ones() {
        let mut tally = DriverLatencyTally::new();
        for i in 0..12u64 {
            let image = 0xFFFF_F800_0000_0000 + i * 0x10000;
            tally.add_module(image, 0x10000, &format!("d{i}.sys"));
            tally.add_isr(image, if i == 3 { 900.0 } else { 100.0 });
            tally.add_dpc(image + 1, i as f64);
        }

        let ranked = tally.rank(5);

        assert_eq!(ranked.len(), 5);
        assert_eq!(ranked[0].driver, "d3.sys");
        assert_eq!(ranked[1..].iter().map(|d| d.driver.as_str()).collect::<Vec<_>>(), ["d11.sys", "d10.sys", "d9.sys", "d8.sys"]);
    }

    #[test]
    fn negative_or_missing_durations_are_dropped() {
        let mut tally = two_drivers();
        tally.add_dpc(NDIS, -5.0);
        tally.add_isr(NDIS, f64::NAN);

        assert!(tally.rank(10).is_empty());
    }

    #[test]
    fn no_events_is_skipped_and_raises_nothing() {
        let result = to_result(&[], 10);

        assert_eq!((result.status, result.issue_code.clone()), (DiagnosticStatus::Skipped, None));
        assert_eq!(reports(&result), [result]);
    }

    #[test]
    fn everything_under_500_us_passes_names_the_longest_and_the_busiest_and_closes_both_issues() {
        let result = to_result(&[DriverLatency::new("ndis.sys", 480.0, 20.0, 9000.0, 100), DriverLatency::new("dxgkrnl.sys", 100.0, 0.0, 20000.0, 900)], 10);

        assert_eq!(result.status, DiagnosticStatus::Pass);
        assert!(result.reason.contains("ndis.sys, 480 us"));
        assert!(result.reason.contains("Most time in all: dxgkrnl.sys, 20000 us"));
        assert!(result.details.contains("ndis.sys: longest DPC 480 us, longest ISR 20 us, 9000 us in all over 100 calls"));
        assert_eq!(codes(&reports(&result)), [(DiagnosticStatus::Pass, HIGH_CODE), (DiagnosticStatus::Pass, ELEVATED_CODE)]);
    }

    #[test]
    fn over_500_us_is_a_note_that_closes_the_high_issue() {
        let result = to_result(&[DriverLatency::new("RTKVHD64.sys", 650.0, 0.0, 3000.0, 10)], 10);

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Warning, Some(ELEVATED_CODE)));
        assert!(result.reason.contains("RTKVHD64.sys ran a single DPC of 650 us"));
        assert!(result.recommended_fix.contains("Update RTKVHD64.sys"));
        assert_eq!(severity_for(ELEVATED_CODE, IssueSeverity::Warning), IssueSeverity::Note);
        assert_eq!(codes(&reports(&result)), [(DiagnosticStatus::Warning, ELEVATED_CODE), (DiagnosticStatus::Pass, HIGH_CODE)]);
    }

    #[test]
    fn over_1000_us_is_the_issue_naming_every_driver_past_it_and_what_usually_helps() {
        let result = to_result(
            &[
                DriverLatency::new("Netwtw10.sys", 400.0, 2400.0, 8000.0, 50),
                DriverLatency::new("storport.sys", 1100.0, 0.0, 5000.0, 40),
                DriverLatency::new("ndis.sys", 700.0, 0.0, 100.0, 4),
            ],
            10,
        );

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Warning, Some(HIGH_CODE)));
        assert!(result.reason.contains("Netwtw10.sys ran a single ISR of 2400 us"));
        assert!(result.reason.contains("stutter"));
        assert!(result.recommended_fix.contains("Update Netwtw10.sys, storport.sys from"));
        assert!(!result.recommended_fix.contains("ndis.sys"));
        assert!(result.recommended_fix.contains("Wi-Fi, audio, RGB and storage drivers"));
        assert_eq!(severity_for(HIGH_CODE, IssueSeverity::Warning), IssueSeverity::Warning);
        assert_eq!(reports(&result)[1].issue_code.as_deref(), Some(ELEVATED_CODE));
    }

    #[test]
    fn an_unknown_driver_past_the_limit_is_never_named_as_a_file_and_the_fix_says_it_could_not_tell() {
        let alone = to_result(&[DriverLatency::new(DriverLatencyTally::UNKNOWN_DRIVER, 1500.0, 0.0, 3000.0, 20)], 10);
        let beside = to_result(
            &[DriverLatency::new(DriverLatencyTally::UNKNOWN_DRIVER, 1500.0, 0.0, 3000.0, 20), DriverLatency::new("storport.sys", 1100.0, 0.0, 5000.0, 40)],
            10,
        );

        assert_eq!(alone.issue_code.as_deref(), Some(HIGH_CODE));
        assert!(alone.reason.starts_with("A driver the scan could not name ran a single DPC of 1500 us"));
        assert!(alone.recommended_fix.starts_with("The scan could not tell which driver it was."));
        assert!(!alone.recommended_fix.contains("Update unknown"));
        assert!(beside.recommended_fix.starts_with("Update storport.sys from"));
    }

    #[test]
    fn the_ranking_crosses_the_pipe_intact() {
        let sent = vec![DriverLatency::new("ndis.sys", 120.5, 15.0, 175.0, 3)];

        let json = serde_json::to_string(&sent).unwrap();

        assert!(json.contains("\"longestDpcUs\":120.5") && json.contains("\"longestUs\":120.5"), "{json}");
        assert_eq!(serde_json::from_str::<Vec<DriverLatency>>(&json).unwrap(), sent);
    }
}
