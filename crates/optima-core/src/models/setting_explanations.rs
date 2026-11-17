//! Per-setting disclosure for the profile editor (SettingExplanation.cs): what it changes, the
//! benefit, the downside, and whether it needs a restart or administrator rights.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingExplanation {
    pub setting_key: &'static str,
    pub title: &'static str,
    pub what_it_changes: &'static str,
    pub potential_benefit: &'static str,
    pub potential_downside: &'static str,
    pub requires_restart: bool,
    pub requires_administrator: bool,
}

/// SettingExplanations.All
pub static ALL: &[SettingExplanation] = &[
    SettingExplanation {
        setting_key: "powerPlan",
        title: "Windows power plan",
        what_it_changes: "Switches the active Windows power scheme (e.g. High Performance) for the session, restoring the previous plan when the game exits.",
        potential_benefit: "Prevents CPU frequency dips and core parking, improving frametime consistency.",
        potential_downside: "Higher power draw and heat; on laptops, noticeably shorter battery life.",
        requires_restart: false,
        requires_administrator: false,
    },
    SettingExplanation {
        setting_key: "priority",
        title: "Process priority",
        what_it_changes: "Raises the scheduling priority of the Google Play Games emulator process while the game runs.",
        potential_benefit: "The game gets CPU time ahead of background apps, reducing stutter under load.",
        potential_downside: "Background tasks (downloads, recording, voice chat) may become less responsive.",
        requires_restart: false,
        requires_administrator: false,
    },
    SettingExplanation {
        setting_key: "powerThrottling",
        title: "Power throttling (EcoQoS)",
        what_it_changes: "Opts the game processes out of Windows power throttling for the session.",
        potential_benefit: "Stops Windows from parking the game on efficiency cores or reducing its clocks.",
        potential_downside: "Slightly higher power use; mostly relevant on hybrid-core CPUs and laptops.",
        requires_restart: false,
        requires_administrator: false,
    },
    SettingExplanation {
        setting_key: "cpuAffinity",
        title: "CPU affinity",
        what_it_changes: "Restricts the emulator process to a chosen set of CPU cores.",
        potential_benefit: "Can keep the game on fast physical cores and away from noisy neighbours.",
        potential_downside: "A wrong mask starves the game of cores and *reduces* performance. Leave at 0 (unchanged) unless you know your CPU topology.",
        requires_restart: false,
        requires_administrator: false,
    },
    SettingExplanation {
        setting_key: "virtualDisplay",
        title: "Virtual display",
        what_it_changes: "Switches the installed virtual display on at PLAY, before the game starts, at the Display page's resolution and refresh rate, and off again when the game closes. Your monitor stays the main screen.",
        potential_benefit: "Unlocks refresh rates and resolutions your physical monitor does not expose (e.g. 240 Hz), letting the game render on a high-refresh target.",
        potential_downside: "A brief display flicker when the display comes on and goes off again. The previous display layout is restored automatically when the session ends.",
        requires_restart: false,
        requires_administrator: true,
    },
    SettingExplanation {
        setting_key: "cleanupProcesses",
        title: "Background application cleanup",
        what_it_changes: "Closes the specific applications you listed (and only those) before launching the game.",
        potential_benefit: "Frees RAM, CPU and GPU cycles from overlays, updaters and RGB software.",
        potential_downside: "The closed applications stay closed, so anything unsaved in them is lost. Nothing is ever closed unless you explicitly added it to the list.",
        requires_restart: false,
        requires_administrator: false,
    },
    SettingExplanation {
        setting_key: "frametimeCapture",
        title: "Frametime capture (ETW)",
        what_it_changes: "Starts an external Windows Event Tracing session that records the game's frame presentation statistics. Nothing is injected into the game.",
        potential_benefit: "Real FPS, 1% low and frametime percentiles on the dashboard and in session history.",
        potential_downside: "Requires the elevated helper (one UAC prompt); negligible CPU overhead.",
        requires_restart: false,
        requires_administrator: true,
    },
];
