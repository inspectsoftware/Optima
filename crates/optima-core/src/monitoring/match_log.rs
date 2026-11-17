//! Read-only tail of Google Play Games' logcat file (AndroidSerial.log) for the Critical Ops load
//! lines "[LoadTiming] MENU -> GAMEPLAY (Raid)" and "[LoadTiming] GAMEPLAY -> MENU (Menu)"
//! (MatchLogTailer.cs). It only reads the file GPG writes on its own; nothing touches the game's
//! process or traffic.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;

use crate::json::Stamp;

const TAIL_BYTES: u64 = 64;
const TICKS_PER_SECOND: i64 = 10_000_000;

static HEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?<time>\d\d-\d\d \d\d:\d\d:\d\d\.\d{3})\s+(?<pid>\d+)\s+\d+\s").unwrap());
static SUBMIT_EVENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\sI Singular: ApiManager \[api\] - api = com\.singular\.sdk\.internal\.ApiSubmitEvent\s*$").unwrap()
});
static UNITY_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\S+ \S+\s+\d+\s+\d+ [VDIWEF] Unity\s*:").unwrap());
static TOTAL_SECONDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\):\s*total (?<s>[\d.]+) s").unwrap());
// The map is capped and limited to plain characters: it goes onto a public card.
static LOAD_TIMING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[LoadTiming\]\s*(?<from>[A-Z_]+)\s*->\s*(?<to>[A-Z_]+)\s*\((?<map>[A-Za-z0-9 _'-]{0,32})\)").unwrap()
});

/// Which playlist a match belongs to. The game never names it; Ranked is inferred from an analytics
/// event the game sends as a ranked match starts loading, and everything else is Casual, which
/// covers TDM, casual defuse and custom alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    Unknown,
    Ranked,
    Casual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchPhase {
    /// No load line seen since the tailer started.
    Unknown,
    InMenu,
    InMatch,
}

/// Where the player is inside the game, as read from its own load lines. `since` is in unix ticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchState {
    pub phase: MatchPhase,
    pub map: String,
    pub mode: MatchMode,
    pub since: Option<i64>,
}

impl MatchState {
    pub const NONE: MatchState = MatchState { phase: MatchPhase::Unknown, map: String::new(), mode: MatchMode::Unknown, since: None };
}

pub struct MatchLogTailer {
    path: PathBuf,
    max_bytes_per_poll: u64,
    /// None: never read, so the next poll only finds the end.
    offset: Option<u64>,
    tail: Vec<u8>,
    // Ranked inference, all in logcat time (the lines carry month-day and time, no year).
    game_pid: Option<String>,
    last_submit_event: Option<i64>,
    last_menu: Option<i64>,
    state: MatchState,
}

impl MatchLogTailer {
    /// The C# default cap is 256 KiB a poll.
    pub fn new(path: impl Into<PathBuf>, max_bytes_per_poll: u64) -> Self {
        Self {
            path: path.into(),
            max_bytes_per_poll,
            offset: None,
            tail: Vec::new(),
            game_pid: None,
            last_submit_event: None,
            last_menu: None,
            state: MatchState::NONE,
        }
    }

    pub fn state(&self) -> &MatchState {
        &self.state
    }

    /// Forgets the position and the state, so the next poll starts again from the end.
    pub fn reset(&mut self) {
        self.offset = None;
        self.tail.clear();
        self.game_pid = None;
        self.last_submit_event = None;
        self.last_menu = None;
        self.state = MatchState::NONE;
    }

    /// Reads what was appended since the last poll; true when the state changed. `now` is in unix
    /// ticks. A missing or unreadable file is quiet.
    pub fn poll(&mut self, now: i64) -> bool {
        self.try_poll(now).unwrap_or(false)
    }

    fn try_poll(&mut self, now: i64) -> io::Result<bool> {
        if !self.path.is_file() {
            return Ok(false);
        }
        // std opens with read, write and delete sharing, so GPG keeps writing and rotating.
        let mut file = File::open(&self.path)?;
        let length = file.metadata()?.len();

        let Some(mut offset) = self.offset else {
            // First read: history before Optima looked is an old match, not this one.
            self.move_to(&mut file, length)?;
            return Ok(false);
        };

        // Rotation renames the file away and starts a new one. Every AndroidSerial.log begins with
        // the same U-Boot banner, so the head says nothing; the bytes just before our offset do: a
        // shorter file, or different bytes there, mean this is not the file we were following.
        if length < offset || read_before(&mut file, offset)? != self.tail {
            self.move_to(&mut file, 0)?;
            offset = 0;
        }

        let start = offset.max(length.saturating_sub(self.max_bytes_per_poll));
        let skip_first_line = start > offset; // jumped into the middle of a line
        if start >= length {
            return Ok(false);
        }

        file.seek(SeekFrom::Start(start))?;
        let mut buffer = vec![0; (length - start) as usize];
        file.read_exact(&mut buffer)?;

        // Only whole lines are consumed; a line still being written is read again next poll.
        let Some(last_newline) = buffer.iter().rposition(|b| *b == b'\n') else {
            if skip_first_line {
                self.move_to(&mut file, length)?;
            }
            return Ok(false);
        };
        self.move_to(&mut file, start + last_newline as u64 + 1)?;

        let text = String::from_utf8_lossy(&buffer[..last_newline]);
        let before = self.state.clone();
        for line in text.split('\n').skip(usize::from(skip_first_line)) {
            self.apply(line, now);
        }
        Ok(before != self.state)
    }

    /// Applies one log line to the state; public so the parse is testable alone.
    pub fn apply(&mut self, line: &str, now: i64) {
        let head = HEAD.captures(line);
        let at = head.as_ref().and_then(|h| parse_log_time(&h["time"], now));
        let pid = head.as_ref().map(|h| h["pid"].to_string());
        if pid.is_some() && UNITY_TAG.is_match(line) {
            // Any line the game writes names its process, so a watch that starts mid-session still
            // knows whose analytics events to trust before the first load line.
            self.game_pid.clone_from(&pid);
        }

        if line.contains("ApiSubmitEvent") {
            // The game's analytics SDK. Only its own process counts; other apps use the SDK too.
            if SUBMIT_EVENT.is_match(line) && pid.is_some() && pid == self.game_pid {
                self.last_submit_event = at;
            }
            return;
        }

        if !line.contains("[LoadTiming]") {
            return;
        }
        let Some(m) = LOAD_TIMING.captures(line) else { return };
        let to = &m["to"];
        if to.eq_ignore_ascii_case("GAMEPLAY") {
            let mode = self.mode_of(line, at);
            self.state = MatchState { phase: MatchPhase::InMatch, map: m["map"].trim().to_string(), mode, since: Some(now) };
        } else if to.eq_ignore_ascii_case("MENU") {
            self.last_menu = at;
            self.state = MatchState { phase: MatchPhase::InMenu, since: Some(now), ..MatchState::NONE };
        }
    }

    /// Ranked when the game sent an analytics event within 15 s before (or 1 s after) the match
    /// began loading, and after it last returned to the menu. On the owner's logs (Oct 2026: 8
    /// ranked, 11 casual starts) that separated them every time; the menu guard drops the event a
    /// finished match sends just before it ends. The game logs no mode name, so a game update can
    /// break this.
    fn mode_of(&self, line: &str, at: Option<i64>) -> MatchMode {
        let seconds = TOTAL_SECONDS.captures(line).and_then(|t| t["s"].parse::<f64>().ok());
        let (Some(at), Some(seconds)) = (at, seconds) else { return MatchMode::Unknown };
        // TimeSpan.FromSeconds truncates to whole ticks.
        let load_start = at - (seconds * TICKS_PER_SECOND as f64) as i64;
        match self.last_submit_event {
            Some(ev)
                if ev >= load_start - 15 * TICKS_PER_SECOND
                    && ev <= load_start + TICKS_PER_SECOND
                    && self.last_menu.is_none_or(|menu| ev > menu) =>
            {
                MatchMode::Ranked
            }
            _ => MatchMode::Casual,
        }
    }

    fn move_to(&mut self, file: &mut File, offset: u64) -> io::Result<()> {
        self.offset = Some(offset);
        self.tail = read_before(file, offset)?;
        Ok(())
    }
}

/// Up to TAIL_BYTES bytes ending at `offset`: what identifies the file we follow.
fn read_before(file: &mut File, offset: u64) -> io::Result<Vec<u8>> {
    let mut tail = vec![0; TAIL_BYTES.min(offset) as usize];
    file.seek(SeekFrom::Start(offset - tail.len() as u64))?;
    file.read_exact(&mut tail)?;
    Ok(tail)
}

/// "MM-dd HH:mm:ss.fff" in the year of `now`, as ticks of a clock with no zone (logcat's own).
// shortcut: logcat has no year; a match loading across New Year's midnight reads as Casual.
fn parse_log_time(text: &str, now: i64) -> Option<i64> {
    let stamp = Stamp(format!("{}-{text}", &Stamp::from_unix_ticks(now).0[..4]));
    let ticks = stamp.unix_ticks()?;
    // TryParseExact refuses a date that does not exist (02-30, 24:00); a round trip finds them.
    (Stamp::from_unix_ticks(ticks).0.get(..19)? == stamp.0.get(..19)?.replacen(' ', "T", 1)).then_some(ticks)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::configuration::store::tests::TempDir;

    const NOW: i64 = 1_793_131_200 * TICKS_PER_SECOND; // 2026-10-27 20:00 UTC
    const MINUTE: i64 = 60 * TICKS_PER_SECOND;
    const CAP: u64 = 256 * 1024;

    const MATCH_START: &str = "10-27 20:00:00.000  1234  1260 I Unity   : [LoadTiming] MENU -> GAMEPLAY (Raid): total 8.71 s\n";
    const MATCH_END: &str = "10-27 20:09:00.000  1234  1260 I Unity   : [LoadTiming] GAMEPLAY -> MENU (Menu): total 2.10 s\n";

    struct Fixture {
        dir: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self { dir: TempDir::new("tailer") }
        }

        fn log(&self) -> PathBuf {
            self.dir.0.join("AndroidSerial.log")
        }

        fn write(&self, text: &str) {
            fs::write(self.log(), text).unwrap();
        }

        fn append(&self, text: &str) {
            use std::io::Write;
            fs::OpenOptions::new().append(true).open(self.log()).unwrap().write_all(text.as_bytes()).unwrap();
        }

        fn tailer(&self) -> MatchLogTailer {
            MatchLogTailer::new(self.log(), CAP)
        }
    }

    #[test]
    fn load_lines_are_parsed() {
        for (line, phase, map) in [
            ("I Unity   : [LoadTiming] MENU -> GAMEPLAY (Raid): total 8.71 s", MatchPhase::InMatch, "Raid"),
            ("I Unity   : [LoadTiming] MENU -> GAMEPLAY (Village): total 9 s", MatchPhase::InMatch, "Village"),
            ("I Unity   : [LoadTiming] GAMEPLAY -> MENU (Menu): total 2 s", MatchPhase::InMenu, ""),
            ("I Unity   : [LoadTiming] LANDINGPAGE -> MENU (Menu): total 1 s", MatchPhase::InMenu, ""),
            ("I Unity   : [LoadTiming] START -> LANDINGPAGE (Menu): total 4 s", MatchPhase::Unknown, ""),
            ("I Unity   : HSMWaitForMatchResult: OnStateEnter", MatchPhase::Unknown, ""),
        ] {
            let mut tailer = MatchLogTailer::new("unused.log", CAP);
            tailer.apply(line, NOW);
            assert_eq!((tailer.state().phase, tailer.state().map.as_str(), tailer.state().mode), (phase, map, MatchMode::Unknown), "{line}");
        }
    }

    #[test]
    fn the_first_read_skips_history_then_follows_new_lines() {
        let f = Fixture::new();
        f.write(&format!("boot noise\n{MATCH_START}{MATCH_END}{MATCH_START}"));
        let mut tailer = f.tailer();

        assert!(!tailer.poll(NOW));
        assert_eq!(tailer.state().phase, MatchPhase::Unknown);

        f.append(&MATCH_START.replace("Raid", "Heat"));
        assert!(tailer.poll(NOW));
        assert_eq!(
            *tailer.state(),
            MatchState { phase: MatchPhase::InMatch, map: "Heat".into(), mode: MatchMode::Casual, since: Some(NOW) }
        );

        f.append(MATCH_END);
        assert!(tailer.poll(NOW + 9 * MINUTE));
        assert_eq!(tailer.state().phase, MatchPhase::InMenu);

        assert!(!tailer.poll(NOW + 10 * MINUTE));
    }

    #[test]
    fn a_half_written_line_waits_for_its_end() {
        let f = Fixture::new();
        f.write("start\n");
        let mut tailer = f.tailer();
        tailer.poll(NOW);

        f.append(&MATCH_START[..40]);
        assert!(!tailer.poll(NOW));

        f.append(&MATCH_START[40..]);
        assert!(tailer.poll(NOW));
        assert_eq!(tailer.state().map, "Raid");
    }

    #[test]
    fn a_rotated_file_is_read_from_its_start() {
        let f = Fixture::new();
        f.write(&format!("{}\n", "x".repeat(4000)));
        let mut tailer = f.tailer();
        tailer.poll(NOW);

        // GPG renames the full file away and starts a fresh, shorter one.
        fs::rename(f.log(), f.dir.0.join("AndroidSerial-bkup-20261027-0001.log")).unwrap();
        f.write(MATCH_START);

        assert!(tailer.poll(NOW));
        assert_eq!(tailer.state().map, "Raid");
    }

    #[test]
    fn a_rotated_file_that_outgrew_the_old_offset_is_still_noticed() {
        let f = Fixture::new();
        f.write("old head line\n");
        let mut tailer = f.tailer();
        tailer.poll(NOW);

        fs::remove_file(f.log()).unwrap();
        f.write(&format!("new head line, longer than before\n{MATCH_START}"));

        assert!(tailer.poll(NOW));
        assert_eq!(tailer.state().phase, MatchPhase::InMatch);
    }

    #[test]
    fn a_rotated_file_with_the_same_boot_banner_is_still_noticed() {
        // Every real AndroidSerial.log starts with the same U-Boot banner, so the head cannot tell files apart.
        const BANNER: &str = "\n\n\n\nU-Boot 2023.04-23704-g981ae56d1b-ab10287685 (Jun 08 2023 - 00:00:00)\n";
        let f = Fixture::new();
        f.write(&format!("{BANNER}short old session\n"));
        let mut tailer = f.tailer();
        tailer.poll(NOW);

        fs::remove_file(f.log()).unwrap();
        f.write(&format!("{BANNER}a new boot, already longer than the old file was\n{MATCH_START}"));

        assert!(tailer.poll(NOW));
        assert_eq!(tailer.state().map, "Raid");
    }

    #[test]
    fn a_poll_reads_at_most_its_cap_and_only_whole_lines() {
        let f = Fixture::new();
        f.write("start\n");
        let mut tailer = MatchLogTailer::new(f.log(), 200);
        tailer.poll(NOW);

        // An old match far behind the cap is skipped; the newest line inside it is read.
        f.append(&format!("{MATCH_START}{}\n{MATCH_END}", "y".repeat(1000)));

        assert!(tailer.poll(NOW));
        assert_eq!(tailer.state().phase, MatchPhase::InMenu);
    }

    #[test]
    fn reset_forgets_the_state_and_starts_from_the_end_again() {
        let f = Fixture::new();
        f.write("start\n");
        let mut tailer = f.tailer();
        tailer.poll(NOW);
        f.append(MATCH_START);
        tailer.poll(NOW);

        tailer.reset();
        f.append(MATCH_START);

        assert_eq!(*tailer.state(), MatchState::NONE);
        assert!(!tailer.poll(NOW));
        assert_eq!(tailer.state().phase, MatchPhase::Unknown);
    }

    #[test]
    fn a_missing_file_is_quiet() {
        let f = Fixture::new();
        let mut tailer = f.tailer();

        assert!(!tailer.poll(NOW));
        assert!(!tailer.poll(NOW));
    }

    // Shapes and timings from the owner's logs: the game's analytics event lands as a ranked match
    // starts loading; the load line follows "total" seconds later.
    const SUBMIT: &str = "10-26 22:17:06.780  2289  2400 I Singular: ApiManager [api] - api = com.singular.sdk.internal.ApiSubmitEvent";
    const RANKED_LOAD: &str = "10-26 22:17:21.017  2289  2350 I Unity   : [LoadTiming] MENU -> GAMEPLAY (Village): total 14.05 s, 845 frames";
    const MENU: &str = "10-26 22:06:35.100  2289  2350 I Unity   : [LoadTiming] GAMEPLAY -> MENU (Menu): total 1.91 s, 127 frames";

    fn applied(lines: &[&str]) -> MatchState {
        let mut tailer = MatchLogTailer::new("unused.log", CAP);
        for line in lines {
            tailer.apply(line, NOW);
        }
        tailer.state().clone()
    }

    #[test]
    fn an_analytics_event_as_the_load_begins_means_ranked() {
        let state = applied(&[MENU, SUBMIT, RANKED_LOAD]);
        assert_eq!(state.mode, MatchMode::Ranked);
        assert_eq!(state.map, "Village");
    }

    #[test]
    fn no_event_near_the_load_is_casual_and_other_processes_do_not_count() {
        // Same time, but another app's process.
        let other = SUBMIT.replace("  2289  2400", "  1515  2400");
        assert_eq!(applied(&[MENU, &other, RANKED_LOAD]).mode, MatchMode::Casual);
    }

    #[test]
    fn the_event_a_finished_match_sends_before_the_menu_is_not_ranked() {
        // The previous match's end event falls inside the 15 s window of the next load, but before
        // the return to the menu, so it belongs to the old match.
        let state = applied(&[
            MENU,
            "10-26 22:06:25.000  2289  2400 I Singular: ApiManager [api] - api = com.singular.sdk.internal.ApiSubmitEvent",
            "10-26 22:06:35.200  2289  2350 I Unity   : [LoadTiming] GAMEPLAY -> MENU (Menu): total 1.91 s",
            "10-26 22:06:54.000  2289  2350 I Unity   : [LoadTiming] MENU -> GAMEPLAY (Heat): total 13.33 s",
        ]);
        assert_eq!(state.mode, MatchMode::Casual);
    }

    #[test]
    fn a_watch_started_mid_session_learns_the_game_from_any_of_its_lines() {
        let state = applied(&[
            "10-26 22:16:50.000  2289  2350 W Unity   : InternalEmblemDefinition.Load: Already loading emblem_022_15, ignoring",
            SUBMIT,
            RANKED_LOAD,
        ]);
        assert_eq!(state.mode, MatchMode::Ranked);
    }

    #[test]
    fn a_date_that_does_not_exist_has_no_time() {
        assert!(parse_log_time("10-26 22:17:06.780", NOW).is_some());
        assert_eq!(parse_log_time("02-30 22:17:06.780", NOW), None);
        assert_eq!(parse_log_time("10-26 24:00:00.000", NOW), None);
    }
}
