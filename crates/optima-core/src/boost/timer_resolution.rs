//! The Windows-version rules for timer resolution (TimerResolutionPolicy.cs), from Microsoft's
//! documentation of timeBeginPeriod and SetProcessInformation; testable against builds this
//! machine does not run.

/// How far a timer resolution request made by one process reaches on a given Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerResolutionReach {
    /// Before Windows 10 2004: the finest request of any process applies to every process.
    SystemWide,
    /// Windows 10 2004 to 22H2: a request applies to the process that made it, and nothing switches that off.
    OwnProcessOnly,
    /// Windows 11: per process as well, but GlobalTimerResolutionRequests in the registry brings
    /// the system-wide rule back.
    OwnProcessUnlessGlobalSwitch,
}

pub const PER_PROCESS_BUILD: i32 = 19041;
pub const WINDOWS_11_BUILD: i32 = 22000;

pub const ONE_MILLISECOND: &str = "1.0";
pub const HALF_MILLISECOND: &str = "0.5";

pub const CHOICES: [&str; 2] = [ONE_MILLISECOND, HALF_MILLISECOND];

pub fn reach_for(windows_build: i32) -> TimerResolutionReach {
    match windows_build {
        b if b < PER_PROCESS_BUILD => TimerResolutionReach::SystemWide,
        b if b < WINDOWS_11_BUILD => TimerResolutionReach::OwnProcessOnly,
        _ => TimerResolutionReach::OwnProcessUnlessGlobalSwitch,
    }
}

/// Whether a resolution held by Optima also applies to the game's process.
pub fn hold_reaches_game(windows_build: i32, global_switch_on: bool) -> bool {
    match reach_for(windows_build) {
        TimerResolutionReach::SystemWide => true,
        TimerResolutionReach::OwnProcessUnlessGlobalSwitch => global_switch_on,
        TimerResolutionReach::OwnProcessOnly => false,
    }
}

/// The choice as Windows counts it: units of 100 nanoseconds.
pub fn to_hundred_nanoseconds(choice: Option<&str>) -> u32 {
    if choice == Some(HALF_MILLISECOND) { 5_000 } else { 10_000 }
}

/// What this Windows does with the request, in the words the BOOST page shows.
pub fn describe(windows_build: i32, global_switch_on: bool) -> &'static str {
    match reach_for(windows_build) {
        TimerResolutionReach::SystemWide => {
            "This Windows applies the finest timer any program asks for to every program, so what Optima holds reaches the game."
        }
        TimerResolutionReach::OwnProcessOnly => {
            "Windows 10 from version 2004 keeps a timer request inside the program that made it, and has no switch to change that. \
             What Optima holds here cannot reach the game; the game's own request stays in effect. Leave this off unless you want to try it."
        }
        _ if global_switch_on => {
            "Windows 11 keeps a timer request inside the program that made it, but the system-wide switch below is on, \
             so what Optima holds reaches the game (after the restart that switch needs)."
        }
        _ => {
            "Windows 11 keeps a timer request inside the program that made it. Optima still makes sure the game's own request \
             is honoured even when Windows would ignore it. For Optima's hold to reach the game, turn on the system-wide switch below."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reach_of_a_request_follows_the_windows_build() {
        use TimerResolutionReach::*;
        for (build, expected) in [
            (18363, SystemWide),                   // Windows 10 1909
            (19041, OwnProcessOnly),               // Windows 10 2004
            (19045, OwnProcessOnly),               // Windows 10 22H2
            (22000, OwnProcessUnlessGlobalSwitch), // Windows 11 21H2
            (26100, OwnProcessUnlessGlobalSwitch), // Windows 11 24H2
        ] {
            assert_eq!(reach_for(build), expected, "{build}");
        }
    }

    #[test]
    fn optimas_hold_reaches_the_game_only_where_windows_allows_it() {
        for (build, global, expected) in [
            (18363, false, true),
            (19045, false, false),
            (19045, true, false), // Windows 10 2004+ has no switch that changes it
            (22631, false, false),
            (22631, true, true),
        ] {
            assert_eq!(hold_reaches_game(build, global), expected, "{build} {global}");
        }
    }

    #[test]
    fn the_choice_becomes_windows_units() {
        assert_eq!(to_hundred_nanoseconds(Some("1.0")), 10_000);
        assert_eq!(to_hundred_nanoseconds(Some("0.5")), 5_000);
        assert_eq!(to_hundred_nanoseconds(None), 10_000);
    }
}
