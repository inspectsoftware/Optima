//! The curated Windows tweak catalog (TweakCatalog in Tweaks.cs) and the session-scoped one
//! (SessionTweakCatalog in SessionTweaks.cs).

use std::sync::LazyLock;

use super::tweaks::TweakHive::{CurrentUser, LocalMachine};
use super::tweaks::TweakValueKind::{Dword, String as Text};
use super::tweaks::{TweakDefinition, TweakHive, TweakRisk, TweakValue, TweakValueKind};

pub const GLOBAL_TIMER_REQUESTS_ID: &str = "global-timer-requests";

// shortcut: TimerResolutionPolicy.Windows11Build; use the Boost module's constant once it is ported.
const WINDOWS_11_BUILD: i32 = 22000;

/// "KeyPath::ValueName", the key the saved originals are filed under.
pub fn value_key(value: &TweakValue) -> String {
    value.key()
}

/// The tweak with this id (ordinal), from the persistent catalog.
pub fn find(id: &str) -> Option<&'static TweakDefinition> {
    all().iter().find(|t| t.id == id)
}

/// The persistent catalog on PERFORMANCE.
pub fn all() -> &'static [TweakDefinition] {
    &CATALOG
}

/// The session-scoped catalog: applied when a session starts and restored when it ends, like
/// profile settings. Each entry is a `TweakDefinition` so the registry engine can apply and
/// restore it.
pub fn session_all() -> &'static [TweakDefinition] {
    &SESSION_CATALOG
}

pub fn session_find(id: &str) -> Option<&'static TweakDefinition> {
    session_all().iter().find(|t| t.id == id)
}

fn tweak(id: &str, name: &str, category: &str, what: &str, benefit: &str, downside: &str, values: Vec<TweakValue>) -> TweakDefinition {
    TweakDefinition {
        id: id.into(),
        name: name.into(),
        category: category.into(),
        what_it_changes: what.into(),
        potential_benefit: benefit.into(),
        potential_downside: downside.into(),
        risk: TweakRisk::Safe,
        requires_restart: false,
        min_windows_build: 0,
        values,
    }
}

fn value(
    hive: TweakHive,
    key_path: &str,
    value_name: &str,
    kind: TweakValueKind,
    enabled: &str,
    default: Option<&str>,
) -> TweakValue {
    TweakValue {
        hive,
        key_path: key_path.into(),
        value_name: value_name.into(),
        kind,
        enabled_data: enabled.into(),
        default_data: default.map(Into::into),
    }
}

static CATALOG: LazyLock<Vec<TweakDefinition>> = LazyLock::new(|| {
    vec![
        tweak(
            "game-dvr-off",
            "Game DVR background recording off",
            "capture",
            "Turns off the Xbox Game Bar background recording (Game DVR) that continuously captures gameplay so 'record that' can work.",
            "Removes a constant encode and disk load while playing; one of the most common stutter sources.",
            "Win+G instant replay and background capture stop working until re-enabled.",
            vec![
                value(CurrentUser, r"System\GameConfigStore", "GameDVR_Enabled", Dword, "0", Some("1")),
                value(CurrentUser, r"SOFTWARE\Microsoft\Windows\CurrentVersion\GameDVR", "AppCaptureEnabled", Dword, "0", Some("1")),
            ],
        ),
        TweakDefinition {
            risk: TweakRisk::Moderate,
            ..tweak(
                "fse-optimizations-off",
                "Fullscreen optimizations off (global)",
                "capture",
                "Tells Windows not to apply its fullscreen-optimization presentation layer to games, system-wide.",
                "Some systems get more consistent frame pacing in native fullscreen games.",
                "Mostly affects native fullscreen titles; the Google Play Games emulator window benefits less. Alt-Tab out of native fullscreen games can get slower.",
                vec![
                    value(CurrentUser, r"System\GameConfigStore", "GameDVR_FSEBehaviorMode", Dword, "2", None),
                    value(CurrentUser, r"System\GameConfigStore", "GameDVR_HonorUserFSEBehaviorMode", Dword, "1", None),
                    value(CurrentUser, r"System\GameConfigStore", "GameDVR_DXGIHonorFSEWindowsCompatible", Dword, "1", None),
                    value(CurrentUser, r"System\GameConfigStore", "GameDVR_EFSEFeatureFlags", Dword, "0", None),
                ],
            )
        },
        tweak(
            "game-mode-on",
            "Windows Game Mode on",
            "cpu scheduling",
            "Explicitly enables Windows Game Mode, which holds back Windows Update activity and driver installs while a game has focus.",
            "Fewer background interruptions in the middle of a match.",
            "Game Mode is usually already on; the explicit value just removes the ambiguity.",
            vec![
                value(CurrentUser, r"Software\Microsoft\GameBar", "AutoGameModeEnabled", Dword, "1", None),
            ],
        ),
        TweakDefinition {
            risk: TweakRisk::Moderate,
            ..tweak(
                "priority-separation",
                "Foreground CPU priority boost",
                "cpu scheduling",
                "Sets Win32PrioritySeparation to 0x26 (38): the foreground application gets long, fixed CPU scheduling slices instead of the default short variable ones.",
                "The focused game gets steadier CPU time against background processes.",
                "Background work slows down while any window is focused; heavy multitaskers may prefer the Windows default.",
                vec![
                    value(LocalMachine, r"SYSTEM\CurrentControlSet\Control\PriorityControl", "Win32PrioritySeparation", Dword, "38", Some("2")),
                ],
            )
        },
        TweakDefinition {
            risk: TweakRisk::Moderate,
            requires_restart: true,
            ..tweak(
                "system-responsiveness",
                "Multimedia CPU reservation off",
                "cpu scheduling",
                "Sets SystemResponsiveness to 0: the multimedia class scheduler stops reserving 20% of the CPU for background activity while games or audio run.",
                "Game and audio threads can use the full CPU instead of 80% of it.",
                "Background tasks can starve under sustained full load; audio glitches are possible on very busy systems.",
                vec![
                    value(LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile", "SystemResponsiveness", Dword, "0", Some("20")),
                ],
            )
        },
        TweakDefinition {
            risk: TweakRisk::Moderate,
            ..tweak(
                "games-task-priority",
                "MMCSS games task boost",
                "cpu scheduling",
                "Raises the scheduling class the multimedia scheduler assigns to threads registered under its 'Games' task (priority, scheduling category and storage I/O priority).",
                "Games that register with MMCSS get scheduled ahead of normal background work.",
                "Only affects games that actually register with MMCSS; many titles, and the Android emulator, do not.",
                vec![
                    value(LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile\Tasks\Games", "GPU Priority", Dword, "8", Some("8")),
                    value(LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile\Tasks\Games", "Priority", Dword, "6", Some("2")),
                    value(LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile\Tasks\Games", "Scheduling Category", Text, "High", Some("Medium")),
                    value(LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile\Tasks\Games", "SFIO Priority", Text, "High", Some("Normal")),
                ],
            )
        },
        TweakDefinition {
            risk: TweakRisk::Moderate,
            ..tweak(
                "power-throttling-off",
                "System-wide power throttling off",
                "cpu scheduling",
                "Disables Windows EcoQoS power throttling for every process on the system, not just the game.",
                "Nothing gets parked on efficiency cores or clocked down, including the emulator's helper processes the per-session profile toggle cannot reach.",
                "Noticeably shorter battery life on laptops. The launch profile already un-throttles the game itself per session.",
                vec![
                    value(LocalMachine, r"SYSTEM\CurrentControlSet\Control\Power\PowerThrottling", "PowerThrottlingOff", Dword, "1", None),
                ],
            )
        },
        TweakDefinition {
            risk: TweakRisk::Moderate,
            requires_restart: true,
            min_windows_build: WINDOWS_11_BUILD,
            ..tweak(
                GLOBAL_TIMER_REQUESTS_ID,
                "System-wide timer resolution requests",
                "cpu",
                "Sets GlobalTimerResolutionRequests to 1: the finest timer any program asks for applies to every program again, as it did before Windows 10 version 2004.",
                "The timer BOOST holds while the game runs reaches the game, instead of staying inside Optima.",
                "Any program asking for a fine timer now raises it for the whole system, which costs some battery life and idle power. Windows 11 only. Needs a restart.",
                vec![
                    value(LocalMachine, r"SYSTEM\CurrentControlSet\Control\Session Manager\kernel", "GlobalTimerResolutionRequests", Dword, "1", None),
                ],
            )
        },
        TweakDefinition {
            risk: TweakRisk::Moderate,
            requires_restart: true,
            ..tweak(
                "hags-on",
                "Hardware-accelerated GPU scheduling",
                "gpu",
                "Sets HwSchMode to 2: the GPU manages its own work queue instead of the CPU-side scheduler batching for it.",
                "Slightly lower render latency on modern NVIDIA/AMD GPUs; required for DLSS frame generation.",
                "Driver dependent: a few game/driver combinations stutter with it on. Turn it back off if a game misbehaves. Needs a restart.",
                vec![
                    value(LocalMachine, r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers", "HwSchMode", Dword, "2", Some("1")),
                ],
            )
        },
        TweakDefinition {
            risk: TweakRisk::Moderate,
            requires_restart: true,
            ..tweak(
                "network-throttling-off",
                "Network throttling off",
                "network",
                "Sets NetworkThrottlingIndex to 0xFFFFFFFF, disabling the multimedia network throttle that caps packet processing at 10 packets per millisecond while media plays.",
                "Lower and steadier ping in online games on fast connections.",
                "The throttle exists to shield audio playback from network interrupt load; rare audio crackle is possible under heavy traffic.",
                vec![
                    value(LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile", "NetworkThrottlingIndex", Dword, "4294967295", Some("10")),
                ],
            )
        },
        tweak(
            "mouse-accel-off",
            "Mouse acceleration off",
            "input",
            "Turns off 'Enhance pointer precision' at the registry level: cursor distance depends only on how far the mouse physically moves.",
            "Consistent aim; the same hand motion always covers the same distance.",
            "Takes effect at the next sign-in. The desktop cursor may feel slower until sensitivity is adjusted.",
            vec![
                value(CurrentUser, r"Control Panel\Mouse", "MouseSpeed", Text, "0", Some("1")),
                value(CurrentUser, r"Control Panel\Mouse", "MouseThreshold1", Text, "0", Some("6")),
                value(CurrentUser, r"Control Panel\Mouse", "MouseThreshold2", Text, "0", Some("10")),
            ],
        ),
        tweak(
            "accessibility-hotkeys-off",
            "Accessibility hotkeys off",
            "input",
            "Disables the Sticky Keys (5x Shift), Toggle Keys and Filter Keys activation shortcuts.",
            "No accessibility popup stealing focus mid-game after rapid Shift presses.",
            "The features stay available in Windows Settings; only the surprise keyboard activation is off. Takes effect at the next sign-in.",
            vec![
                value(CurrentUser, r"Control Panel\Accessibility\StickyKeys", "Flags", Text, "506", Some("510")),
                value(CurrentUser, r"Control Panel\Accessibility\ToggleKeys", "Flags", Text, "58", Some("62")),
                value(CurrentUser, r"Control Panel\Accessibility\Keyboard Response", "Flags", Text, "122", Some("126")),
            ],
        ),
        tweak(
            "menu-show-delay-off",
            "Instant menus",
            "shell",
            "Removes the 400 ms delay Windows waits before opening menus.",
            "The desktop feels snappier.",
            "Cosmetic only, and applies at the next sign-in. Menus can flash open while mousing across them.",
            vec![
                value(CurrentUser, r"Control Panel\Desktop", "MenuShowDelay", Text, "0", Some("400")),
            ],
        ),
        tweak(
            "transparency-off",
            "Window transparency off",
            "shell",
            "Disables the acrylic/transparency effects on the taskbar, Start menu and system surfaces.",
            "Removes constant GPU compositing work, freeing a little GPU headroom.",
            "Windows looks flatter.",
            vec![
                value(CurrentUser, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Themes\Personalize", "EnableTransparency", Dword, "0", Some("1")),
            ],
        ),
    ]
});

static SESSION_CATALOG: LazyLock<Vec<TweakDefinition>> = LazyLock::new(|| {
    vec![
        tweak(
            "session-gamebar-off",
            "Xbox Game Bar off for the session",
            "session",
            "Disables the Game Bar controller while the session runs (GameDVR_Enabled), restoring the previous value on exit.",
            "The Win+G overlay cannot steal focus mid-match.",
            "Win+G and instant replay do not respond while the session runs.",
            vec![
                value(CurrentUser, r"System\GameConfigStore", "GameDVR_Enabled", Dword, "0", Some("1")),
            ],
        ),
        TweakDefinition {
            risk: TweakRisk::Moderate,
            ..tweak(
                "session-fse-off",
                "Fullscreen optimizations off (session)",
                "session",
                "Applies the global fullscreen-optimization opt-out only while the session runs, then restores it.",
                "More consistent frame pacing for the duration of the session.",
                "Alt-Tab out of native fullscreen games can get slower until the session ends.",
                vec![
                    value(CurrentUser, r"System\GameConfigStore", "GameDVR_FSEBehaviorMode", Dword, "2", None),
                    value(CurrentUser, r"System\GameConfigStore", "GameDVR_HonorUserFSEBehaviorMode", Dword, "1", None),
                ],
            )
        },
    ]
});
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_stable_slugs() {
        let ids: Vec<&str> = all().iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), ids.len());
        for id in ids {
            assert!(!id.is_empty() && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'), "{id}");
        }
    }

    #[test]
    fn every_tweak_carries_full_disclosure_text() {
        for t in all() {
            assert!(!t.name.trim().is_empty());
            assert!(!t.category.trim().is_empty());
            assert!(!t.what_it_changes.trim().is_empty());
            assert!(!t.potential_benefit.trim().is_empty());
            assert!(!t.potential_downside.trim().is_empty());
            assert!(!t.values.is_empty());
        }
    }

    #[test]
    fn dword_data_parses_as_unsigned() {
        for v in all().iter().flat_map(|t| &t.values).filter(|v| v.kind == TweakValueKind::Dword) {
            assert!(v.enabled_data.parse::<u32>().is_ok(), "{}: '{}'", value_key(v), v.enabled_data);
            if let Some(d) = &v.default_data {
                assert!(d.parse::<u32>().is_ok(), "{}: '{d}'", value_key(v));
            }
        }
    }

    #[test]
    fn key_paths_are_relative_hive_paths() {
        for v in all().iter().flat_map(|t| &t.values) {
            assert!(!v.key_path.starts_with('\\'));
            assert!(!crate::text::contains_ignore_case(&v.key_path, "HKEY"));
            assert!(!v.value_name.trim().is_empty());
        }
    }

    #[test]
    fn value_keys_are_unique_within_each_tweak() {
        for t in all() {
            let keys: std::collections::HashSet<String> = t.values.iter().map(value_key).collect();
            assert_eq!(keys.len(), t.values.len(), "{}", t.id);
        }
    }

    #[test]
    fn elevation_flag_matches_hives() {
        for t in all() {
            assert_eq!(t.requires_elevation(), t.values.iter().any(|v| v.hive == TweakHive::LocalMachine));
        }
    }

    #[test]
    fn find_resolves_every_id_and_rejects_unknown() {
        for t in all() {
            assert!(std::ptr::eq(t, find(&t.id).unwrap()));
        }
        assert!(find("not-a-tweak").is_none());
        assert!(session_find("session-fse-off").is_some() && find("session-fse-off").is_none());
    }
}