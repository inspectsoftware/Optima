//! BOOST (Views/BoostView.xaml, ViewModels/BoostViewModel.cs): the master dial, live 1s readout
//! (6 hero tiles, processor/memory flow bars, 60s game CPU sparkline, per-process held-back CPU
//! shares), and the six boost cards (Priority guard, Memory cleaner, Timer resolution, Background,
//! Cores, Graphics).
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use optima_core::boost::{readout, standby_cleaner, timer_resolution};
use optima_core::health::clock::{at_offset, wall};
use optima_core::json::{Stamp, unix_ticks_now};
use optima_core::launch::{
    BackgroundDemotionStatus, GameExtrasStatus, PriorityGuardStatus, TimerResolutionStatus, WifiScanStatus,
};
use optima_core::models::{
    AppSettings, DEFAULT_DEMOTE_PROCESS_NAMES, GpuInfo, GpuVendor, HardwareMetrics, ProcessPriorityLevel, ProcessStateSnapshot, TweakStatus,
    tweak_catalog,
};
use optima_core::monitoring::GamePresence;
use optima_win::monitoring::{StandbyCleanerState, StandbyCleanerStatus};
use optima_win::native::process::{self, ProcessHandle};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::shell::Shell;
use crate::{BoostAdapter, BoostFlow, BoostHeldRow, BoostRung, BoostState, BoostTile, MainWindow};

const STANDBY_TEXT: &str = "Ticked, and waiting for the master switch above.";
const DASH: &str = "—";
const GB: f64 = 1024.0 * 1024.0 * 1024.0;
const PURGE_WINDOW_TICKS: i64 = 30 * 60 * 10_000_000;
const FREED_SHOWN_TICKS: i64 = 5 * 60 * 10_000_000;
const PRIORITY_OPTIONS: [&str; 4] = ["Unchanged", "Normal", "AboveNormal", "High"];
const RUNG_NAMES: [&str; 4] = ["Unchanged", "Normal", "Above", "High"];

fn is_working_state(s: &str) -> bool {
    matches!(s, "HOLDING" | "RUNNING" | "ACTIVE" | "WATCHING" | "AWAKE" | "SET")
}

/// ProcessHandle wraps a Win32 kernel HANDLE; safe to keep in a Mutex across threads.
struct SendHandle(ProcessHandle);
unsafe impl Send for SendHandle {}

struct SampleEntry {
    handle: Option<SendHandle>,
    cpu: Option<Duration>,
    start: Option<Stamp>,
}

struct CpuSampler {
    entries: HashMap<i32, SampleEntry>,
    sampled_at: Option<Instant>,
}

impl Default for CpuSampler {
    fn default() -> Self {
        Self { entries: HashMap::new(), sampled_at: None }
    }
}

impl CpuSampler {
    fn clear(&mut self) {
        self.entries.clear();
        self.sampled_at = None;
    }

    fn sample(&mut self, demoted: &[ProcessStateSnapshot], processors: i32) -> Vec<(ProcessStateSnapshot, Option<f64>)> {
        let mut result = Vec::with_capacity(demoted.len());
        let now_inst = Instant::now();
        let elapsed_ticks = self
            .sampled_at
            .map(|prev| now_inst.saturating_duration_since(prev).as_nanos() as i64 / 100)
            .unwrap_or(0);
        self.sampled_at = Some(now_inst);

        let active_pids: HashSet<i32> = demoted.iter().map(|p| p.process_id).collect();
        self.entries.retain(|pid, _| active_pids.contains(pid));

        for proc_snap in demoted {
            let pid = proc_snap.process_id;
            let needs_open = match self.entries.get(&pid) {
                None => true,
                Some(e) => match (&e.start, &proc_snap.start_time) {
                    (Some(a), Some(b)) => !process::same_instant(a, b),
                    (None, None) => false,
                    _ => true,
                },
            };

            if needs_open {
                let mut handle = process::open_query(pid).map(SendHandle);
                if let (Some(h), Some(expected)) = (&handle, &proc_snap.start_time) {
                    let actual = process::start_time(*h.0);
                    if !actual.as_ref().is_some_and(|a| process::same_instant(a, expected)) {
                        handle = None;
                    }
                }
                self.entries.insert(pid, SampleEntry { handle, cpu: None, start: proc_snap.start_time.clone() });
            }

            let Some(entry) = self.entries.get_mut(&pid) else { continue };
            if let Some(h) = &entry.handle
                && process::has_exited(*h.0)
            {
                entry.handle = None;
            }
            let now_cpu = entry.handle.as_ref().and_then(|h| process::total_processor_time(*h.0));
            let before_cpu = entry.cpu;
            entry.cpu = now_cpu;

            if entry.handle.is_some() {
                let pct = match (now_cpu, before_cpu) {
                    (Some(now), Some(before)) if elapsed_ticks > 0 => {
                        let cpu_ticks = now.as_nanos() as i64 / 100 - before.as_nanos() as i64 / 100;
                        Some(readout::cpu_percent(cpu_ticks, elapsed_ticks, processors))
                    }
                    _ => None,
                };
                result.push((proc_snap.clone(), pct));
            }
        }
        result
    }
}

fn format_thousands(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + usize::from(neg));
    if neg {
        out.push('-');
    }
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_ms_short(ms: f64) -> String {
    // C# `ToString("0.###", InvariantCulture)`.
    let s = format!("{ms:.3}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_string()
}

fn format_ms_tile(ms: f64) -> String {
    // C# `(ms >= WindowsTickMs ? Math.Round(ms, 1) : ms).ToString("0.0##")`.
    let v = if ms >= readout::WINDOWS_TICK_MS { (ms * 10.0).round() / 10.0 } else { ms };
    let s = format!("{v:.3}");
    let mut out = s.trim_end_matches('0').to_string();
    if out.ends_with('.') {
        out.push('0');
    }
    out
}

fn format_mb_or_gb(mb: i64) -> String {
    if mb >= 1024 {
        format!("{:.1} GB", mb as f64 / 1024.0)
    } else {
        format!("{} MB", format_thousands(mb))
    }
}

fn format_hh_mm(stamp: Option<&Stamp>, fallback: &str) -> String {
    let Some(ticks) = stamp.and_then(|s| s.unix_ticks()) else {
        return fallback.to_string();
    };
    let local = at_offset(ticks, crate::win::local_offset(ticks));
    let w = wall(&local);
    w.time.get(..5).unwrap_or(fallback).to_string()
}

fn parse_demotion_names(text: &str) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for raw in text.split(['\r', '\n', ',', ';']) {
        let mut s = raw.trim();
        if s.len() >= 4 && s[s.len() - 4..].eq_ignore_ascii_case(".exe") {
            s = &s[..s.len() - 4];
        }
        if !s.is_empty() && seen.insert(s.to_ascii_lowercase()) {
            out.push(s.to_string());
            if out.len() >= 64 {
                break;
            }
        }
    }
    out
}

fn parse_threshold(text: &str) -> Option<i32> {
    let v: i32 = text.trim().parse().ok()?;
    if v < 0 {
        return None;
    }
    Some(standby_cleaner::clamp_threshold(v))
}

fn unmeasured_flow() -> BoostFlow {
    BoostFlow {
        note: "not measured yet".into(),
        game: 0.0,
        game_label: SharedString::new(),
        held: 0.0,
        held_label: SharedString::new(),
        other: 0.0,
        other_label: SharedString::new(),
        standby: 0.0,
        standby_label: SharedString::new(),
        freed: 0.0,
        freed_label: SharedString::new(),
        idle: 1.0,
        idle_label: "measured while this window is open".into(),
    }
}

struct BoostPageState {
    ui: slint::Weak<MainWindow>,
    shell: Rc<Shell>,
    live: Arc<AtomicBool>,
    sampler: Arc<Mutex<CpuSampler>>,
    processors: i32,

    // Stored switches / controls mirrored locally for instant UI recomputation.
    boost_on: bool,
    game_priority: String,
    priority_guard_enabled: bool,
    cleaner_enabled: bool,
    timer_enabled: bool,
    timer_choice: String,
    demotion_enabled: bool,
    wifi_scan_paused: bool,
    keep_cores_awake: bool,
    core_placement: bool,
    power_floor: bool,
    gpu_high_performance: bool,
    gpu_priority_high: bool,

    // Card pill states cached for header working count & tiles.
    guard_state_text: String,
    cleaner_state_text: String,
    timer_state_text: String,
    demotion_state_text: String,

    // Live readout caches.
    metrics: Option<HardwareMetrics>,
    held_back: Option<Vec<(ProcessStateSnapshot, Option<f64>)>>,
    game_share_history: VecDeque<f64>,
    adapters: Option<Vec<GpuInfo>>,
}

impl BoostPageState {
    fn armed_mask(&self) -> i32 {
        (i32::from(self.priority_guard_enabled))
            | (i32::from(self.cleaner_enabled) << 1)
            | (i32::from(self.timer_enabled) << 2)
            | (i32::from(self.demotion_enabled || self.wifi_scan_paused) << 3)
            | (i32::from(self.keep_cores_awake || self.core_placement || self.power_floor) << 4)
            | (i32::from(self.gpu_high_performance || self.gpu_priority_high) << 5)
    }

    fn feature_count(&self) -> u32 {
        self.armed_mask().count_ones()
    }

    fn summary_text(&self) -> String {
        match self.feature_count() {
            0 => "nothing ticked below yet".into(),
            n => format!("{n} of 6 ticked below"),
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<BoostPageState>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut BoostPageState) -> R) -> Option<R> {
    STATE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

fn window() -> Option<MainWindow> {
    STATE.with(|cell| cell.borrow().as_ref().and_then(|p| p.ui.upgrade()))
}

fn state(ui: &MainWindow) -> BoostState<'_> {
    ui.global::<BoostState>()
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let settings = shell.ctx.settings.get();
    let processors = std::thread::available_parallelism().map(|n| n.get() as i32).unwrap_or(1);
    let game_priority = if PRIORITY_OPTIONS.iter().any(|p| *p == settings.game_priority) {
        settings.game_priority.clone()
    } else {
        "Unchanged".into()
    };
    let timer_choice = if timer_resolution::CHOICES.iter().any(|c| *c == settings.boost_timer_resolution) {
        settings.boost_timer_resolution.clone()
    } else {
        timer_resolution::ONE_MILLISECOND.into()
    };

    let live = Arc::new(AtomicBool::new(false));
    let sampler = Arc::new(Mutex::new(CpuSampler::default()));

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(BoostPageState {
            ui: ui.as_weak(),
            shell: shell.clone(),
            live: live.clone(),
            sampler: sampler.clone(),
            processors,
            boost_on: settings.boost_enabled,
            game_priority: game_priority.clone(),
            priority_guard_enabled: settings.boost_priority_guard_enabled,
            cleaner_enabled: settings.boost_standby_cleaner_enabled,
            timer_enabled: settings.boost_timer_resolution_enabled,
            timer_choice: timer_choice.clone(),
            demotion_enabled: settings.boost_demote_background_enabled,
            wifi_scan_paused: settings.boost_wifi_scan_paused,
            keep_cores_awake: settings.boost_keep_cores_awake,
            core_placement: settings.boost_core_placement,
            power_floor: settings.boost_power_floor,
            gpu_high_performance: settings.boost_gpu_high_performance,
            gpu_priority_high: settings.boost_gpu_priority_high,
            guard_state_text: "OFF".into(),
            cleaner_state_text: "OFF".into(),
            timer_state_text: "OFF".into(),
            demotion_state_text: "OFF".into(),
            metrics: None,
            held_back: None,
            game_share_history: VecDeque::with_capacity(60),
            adapters: None,
        });
    });

    // Populate initial control values.
    let g = state(ui);
    g.set_boost_on(settings.boost_enabled);
    g.set_guard_enabled(settings.boost_priority_guard_enabled);
    let prio_idx = PRIORITY_OPTIONS.iter().position(|p| *p == game_priority).unwrap_or(0) as i32;
    g.set_priority_index(prio_idx);
    g.set_cleaner_enabled(settings.boost_standby_cleaner_enabled);
    g.set_free_below(settings.boost_standby_free_below_mb.to_string().into());
    g.set_standby_above(settings.boost_standby_above_mb.to_string().into());
    g.set_timer_enabled(settings.boost_timer_resolution_enabled);
    let timer_idx = timer_resolution::CHOICES.iter().position(|c| *c == timer_choice).unwrap_or(0) as i32;
    g.set_timer_index(timer_idx);
    let build = shell.ctx.timer_resolution.windows_build();
    g.set_timer_global_available(timer_resolution::reach_for(build) == timer_resolution::TimerResolutionReach::OwnProcessUnlessGlobalSwitch);
    g.set_timer_global_on(shell.ctx.timer_resolution.global_requests_enabled());
    g.set_demotion_enabled(settings.boost_demote_background_enabled);
    g.set_demotion_names(settings.boost_demote_process_names.join("\r\n").into());
    g.set_wifi_paused(settings.boost_wifi_scan_paused);
    g.set_keep_cores_awake(settings.boost_keep_cores_awake);
    g.set_core_placement(settings.boost_core_placement);
    g.set_power_floor(settings.boost_power_floor);
    g.set_gpu_high_performance(settings.boost_gpu_high_performance);
    g.set_gpu_priority_high(settings.boost_gpu_priority_high);
    g.set_processor_flow(unmeasured_flow());
    g.set_memory_flow(unmeasured_flow());
    g.set_cleaner_standby_text(format!("standby {DASH}").into());
    g.set_cleaner_free_text(format!("free {DASH}").into());

    // Wire callbacks.
    g.on_toggle_boost(|| {
        let next = with(|p| !p.boost_on).unwrap_or(false);
        switch_boost(next, next);
    });
    g.on_guard_toggled(|v| {
        with(|p| p.priority_guard_enabled = v);
        persist_guard();
    });
    g.on_priority_chosen(|idx| {
        if let Some(opt) = PRIORITY_OPTIONS.get(idx as usize) {
            with(|p| p.game_priority = (*opt).to_string());
            persist_guard();
        }
    });
    g.on_cleaner_toggled(|v| {
        with(|p| p.cleaner_enabled = v);
        persist_cleaner(v);
    });
    g.on_thresholds_edited(|| persist_cleaner(false));
    g.on_purge_now(purge_now);
    g.on_start_helper(start_helper);
    g.on_timer_toggled(|v| {
        with(|p| p.timer_enabled = v);
        persist_timer();
    });
    g.on_timer_chosen(|idx| {
        if let Some(opt) = timer_resolution::CHOICES.get(idx as usize) {
            with(|p| p.timer_choice = (*opt).to_string());
            persist_timer();
        }
    });
    g.on_timer_global_toggled(apply_global_timer_switch);
    g.on_demotion_toggled(|v| {
        with(|p| p.demotion_enabled = v);
        persist_demotion();
    });
    g.on_names_edited(|_| persist_demotion());
    g.on_reset_names(|| {
        if let Some(ui) = window() {
            state(&ui).set_demotion_names(DEFAULT_DEMOTE_PROCESS_NAMES.join("\r\n").into());
            persist_demotion();
        }
    });
    g.on_wifi_toggled(|v| {
        with(|p| p.wifi_scan_paused = v);
        persist_wifi();
    });
    g.on_extras_toggled(|| {
        if let Some(ui) = window() {
            let g = state(&ui);
            with(|p| {
                p.keep_cores_awake = g.get_keep_cores_awake();
                p.core_placement = g.get_core_placement();
                p.power_floor = g.get_power_floor();
                p.gpu_high_performance = g.get_gpu_high_performance();
                p.gpu_priority_high = g.get_gpu_priority_high();
            });
            persist_extras();
        }
    });

    // Subscribe to all six Boost services and presence.
    shell.ctx.priority_guard.add_status_handler(Box::new(|s| {
        let s = s.clone();
        let _ = slint::invoke_from_event_loop(move || {
            show_guard(&s);
            refresh_readout();
        });
    }));
    shell.ctx.standby_cleaner.add_status_handler(Box::new(|s| {
        let s = s.clone();
        let _ = slint::invoke_from_event_loop(move || {
            show_cleaner(&s);
            refresh_readout();
        });
    }));
    shell.ctx.timer_service.add_status_handler(Box::new(|s| {
        let s = s.clone();
        let _ = slint::invoke_from_event_loop(move || {
            show_timer(&s);
            refresh_readout();
        });
    }));
    shell.ctx.demotion.add_status_handler(Box::new(|s| {
        let s = s.clone();
        let _ = slint::invoke_from_event_loop(move || {
            show_demotion(&s);
            refresh_readout();
        });
    }));
    shell.ctx.extras.add_status_handler(Box::new(|s| {
        let s = s.clone();
        let _ = slint::invoke_from_event_loop(move || {
            show_extras(&s);
            refresh_readout();
        });
    }));
    shell.ctx.wifi.add_status_handler(Box::new(|s| {
        let s = s.clone();
        let _ = slint::invoke_from_event_loop(move || {
            show_wifi(&s);
            refresh_readout();
        });
    }));
    shell.ctx.presence.add_presence_handler(Box::new(|_| {
        let _ = slint::invoke_from_event_loop(refresh_readout);
    }));

    // Live hardware + held-back sampling only while BOOST is on screen.
    let demotion_for_metrics = Arc::downgrade(&shell.ctx.demotion);
    shell.ctx.hardware.add_metrics_handler(Box::new(move |metrics| {
        if !live.load(Ordering::Relaxed) {
            return;
        }
        let metrics = *metrics;
        let held_back = demotion_for_metrics.upgrade().map(|d| {
            let demoted = d.status().demoted;
            sampler.lock().unwrap_or_else(|e| e.into_inner()).sample(&demoted, processors)
        });
        let _ = slint::invoke_from_event_loop(move || on_metrics(metrics, held_back));
    }));

    shell.on_page_shown("BOOST", |on_screen| {
        set_live(on_screen);
        if let Some(ui) = window() {
            state(&ui).set_on_screen(on_screen);
        }
    });

    // Initial render + adapter load + timer sync.
    show_all();
    load_adapters(shell);
    shell.background(|ctx| ctx.timer_service.sync(), |_, _| {});

    // Settings "Boost at start": arm Boost without asking for UAC.
    if settings.boost_at_start && !settings.boost_enabled {
        let _ = slint::invoke_from_event_loop(|| switch_boost(true, false));
    }
}

fn set_live(on: bool) {
    let changed = with(|p| {
        let prev = p.live.swap(on, Ordering::SeqCst);
        if prev == on {
            return false;
        }
        if on {
            p.metrics = p.shell.ctx.hardware.latest();
        } else {
            p.sampler.lock().unwrap_or_else(|e| e.into_inner()).clear();
            p.held_back = None;
            p.game_share_history.clear();
        }
        true
    });
    if changed == Some(true) && on {
        show_all();
    }
}

fn on_metrics(metrics: HardwareMetrics, held_back: Option<Vec<(ProcessStateSnapshot, Option<f64>)>>) {
    let Some(demotion_status) = with(|p| {
        if !p.live.load(Ordering::Relaxed) {
            return None;
        }
        p.metrics = Some(metrics);
        p.held_back = held_back;
        if p.shell.ctx.presence.current() != GamePresence::NotRunning {
            if p.game_share_history.len() >= 60 {
                p.game_share_history.pop_front();
            }
            p.game_share_history.push_back(metrics.game_cpu_percent);
        }
        Some(p.shell.ctx.demotion.status())
    })
    .flatten() else {
        return;
    };
    show_demotion(&demotion_status);
    refresh_readout();
}

fn load_adapters(shell: &Rc<Shell>) {
    shell.background(
        |ctx| {
            ctx.system_info.inventory().ok().map(|inv| {
                inv.gpus
                    .into_iter()
                    .filter(|g| !g.name.to_ascii_lowercase().contains("virtual"))
                    .collect::<Vec<_>>()
            })
        },
        |_, adapters| {
            if let Some(list) = adapters {
                with(|p| p.adapters = Some(list));
                refresh_readout();
            }
        },
    );
}

fn switch_boost(on: bool, allow_prompt: bool) {
    let Some(shell) = with(|p| {
        p.boost_on = on;
        p.shell.clone()
    }) else {
        return;
    };
    if let Some(ui) = window() {
        state(&ui).set_boost_on(on);
    }
    show_all();

    shell.background(
        move |ctx| {
            if let Err(e) = ctx.settings.update(|s| AppSettings { boost_enabled: on, ..s }) {
                tracing::warn!(error = %e, "Switching Boost failed");
            }
            ctx.priority_guard.check_now();
            ctx.timer_service.sync();
            ctx.demotion.sync();
            ctx.extras.sync();
            ctx.wifi.sync();
            ctx.standby_cleaner.sync(allow_prompt, &ctx.stopping);
            ctx.settings.get().boost_enabled
        },
        |ui, actual| {
            with(|p| p.boost_on = actual);
            state(ui).set_boost_on(actual);
            show_all();
        },
    );
}

fn persist_guard() {
    let Some((shell, prio, enabled)) = with(|p| (p.shell.clone(), p.game_priority.clone(), p.priority_guard_enabled)) else {
        return;
    };
    show_all();
    shell.background(
        move |ctx| {
            if let Err(e) = ctx.settings.update(|s| AppSettings {
                game_priority: prio,
                boost_priority_guard_enabled: enabled,
                ..s
            }) {
                tracing::warn!(error = %e, "Saving priority guard settings failed");
            }
            ctx.priority_guard.check_now();
        },
        |_, _| {},
    );
}

fn persist_cleaner(allow_prompt: bool) {
    let Some(ui) = window() else { return };
    let g = state(&ui);
    let free_raw = g.get_free_below().to_string();
    let standby_raw = g.get_standby_above().to_string();
    let free_below = parse_threshold(&free_raw);
    let standby_above = parse_threshold(&standby_raw);
    let Some((shell, enabled)) = with(|p| (p.shell.clone(), p.cleaner_enabled)) else { return };
    show_all();
    shell.background(
        move |ctx| {
            let saved = ctx.settings.update(|s| AppSettings {
                boost_standby_cleaner_enabled: enabled,
                boost_standby_free_below_mb: free_below.unwrap_or(s.boost_standby_free_below_mb),
                boost_standby_above_mb: standby_above.unwrap_or(s.boost_standby_above_mb),
                ..s
            });
            if let Err(e) = &saved {
                tracing::warn!(error = %e, "Saving memory cleaner settings failed");
            }
            ctx.standby_cleaner.sync(allow_prompt, &ctx.stopping);
            ctx.settings.get()
        },
        |ui, saved| {
            let g = state(ui);
            g.set_free_below(saved.boost_standby_free_below_mb.to_string().into());
            g.set_standby_above(saved.boost_standby_above_mb.to_string().into());
        },
    );
}

fn start_helper() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    state(&ui).set_cleaner_busy(true);
    shell.background(
        |ctx| ctx.standby_cleaner.sync(true, &ctx.stopping),
        |ui, ()| {
            state(ui).set_cleaner_busy(false);
        },
    );
}

fn purge_now() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    state(&ui).set_cleaner_busy(true);
    shell.background(
        |ctx| ctx.standby_cleaner.purge_now(&ctx.stopping),
        |ui, res| {
            let g = state(ui);
            g.set_cleaner_busy(false);
            let msg = match res {
                Ok(Some(mb)) => format!("Purged now · {} MB of standby memory released", format_thousands(mb)),
                Ok(None) => "The purge did not run: the helper was not started or refused it. See the log on the Debug page.".into(),
                Err(e) => {
                    tracing::warn!(error = %e, "Purge now failed");
                    "The purge failed. See the log on the Debug page.".into()
                }
            };
            g.set_cleaner_detail(msg.into());
        },
    );
}

fn persist_timer() {
    let Some((shell, enabled, choice)) = with(|p| (p.shell.clone(), p.timer_enabled, p.timer_choice.clone())) else {
        return;
    };
    show_all();
    shell.background(
        move |ctx| {
            if let Err(e) = ctx.settings.update(|s| AppSettings {
                boost_timer_resolution_enabled: enabled,
                boost_timer_resolution: choice,
                ..s
            }) {
                tracing::warn!(error = %e, "Saving timer resolution settings failed");
            }
            ctx.timer_service.sync();
        },
        |_, _| {},
    );
}

fn apply_global_timer_switch(enable: bool) {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        move |ctx| {
            let res = ctx.tweaks.set_enabled(tweak_catalog::GLOBAL_TIMER_REQUESTS_ID, enable);
            let fallback = ctx.timer_resolution.global_requests_enabled();
            ctx.timer_service.sync();
            (res, fallback)
        },
        move |ui, (res, fallback)| {
            let g = state(ui);
            match res {
                Ok(st) => {
                    let applied = st.status == TweakStatus::Enabled;
                    let msg = if applied == enable {
                        if enable {
                            "Switched on. It takes effect after a Windows restart."
                        } else {
                            "Switched off. It takes effect after a Windows restart."
                        }
                    } else {
                        "Windows did not accept the change (the admin prompt was declined, or the helper refused it)."
                    };
                    g.set_timer_global_text(msg.into());
                    if applied != enable {
                        g.set_timer_global_on(applied);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Changing system-wide timer switch failed");
                    g.set_timer_global_text("The change failed. See the log on the Debug page.".into());
                    g.set_timer_global_on(fallback);
                }
            }
        },
    );
}

fn persist_demotion() {
    let Some(ui) = window() else { return };
    let names = parse_demotion_names(&state(&ui).get_demotion_names());
    let Some((shell, enabled)) = with(|p| (p.shell.clone(), p.demotion_enabled)) else { return };
    show_all();
    shell.background(
        move |ctx| {
            if let Err(e) = ctx.settings.update(|s| AppSettings {
                boost_demote_background_enabled: enabled,
                boost_demote_process_names: names,
                ..s
            }) {
                tracing::warn!(error = %e, "Saving background demotion settings failed");
            }
            ctx.demotion.sync();
        },
        |_, _| {},
    );
}

fn persist_wifi() {
    let Some((shell, paused)) = with(|p| (p.shell.clone(), p.wifi_scan_paused)) else { return };
    show_all();
    shell.background(
        move |ctx| {
            if let Err(e) = ctx.settings.update(|s| AppSettings { boost_wifi_scan_paused: paused, ..s }) {
                tracing::warn!(error = %e, "Saving Wi-Fi scan setting failed");
            }
            ctx.wifi.sync();
        },
        |_, _| {},
    );
}

fn persist_extras() {
    let Some((shell, cores, placement, floor, gpu, gpu_prio)) = with(|p| {
        (
            p.shell.clone(),
            p.keep_cores_awake,
            p.core_placement,
            p.power_floor,
            p.gpu_high_performance,
            p.gpu_priority_high,
        )
    }) else {
        return;
    };
    show_all();
    shell.background(
        move |ctx| {
            if let Err(e) = ctx.settings.update(|s| AppSettings {
                boost_keep_cores_awake: cores,
                boost_core_placement: placement,
                boost_power_floor: floor,
                boost_gpu_high_performance: gpu,
                boost_gpu_priority_high: gpu_prio,
                ..s
            }) {
                tracing::warn!(error = %e, "Saving game extras failed");
            }
            ctx.extras.sync();
        },
        |_, _| {},
    );
}

fn show_all() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    show_guard(&shell.ctx.priority_guard.status());
    show_cleaner(&shell.ctx.standby_cleaner.status());
    show_timer(&shell.ctx.timer_service.status());
    show_demotion(&shell.ctx.demotion.status());
    show_extras(&shell.ctx.extras.status());
    show_wifi(&shell.ctx.wifi.status());
    refresh_readout();
}

fn show_guard(status: &PriorityGuardStatus) {
    let Some(ui) = window() else { return };
    let Some((state_text, detail)) = with(|p| {
        let (st, dt) = if !p.boost_on && p.priority_guard_enabled {
            ("STANDBY".to_string(), STANDBY_TEXT.to_string())
        } else if !status.enabled && !p.priority_guard_enabled {
            ("OFF".into(), "The guard is off. A session started with PLAY still applies the priority below.".into())
        } else if status.wanted == ProcessPriorityLevel::Unchanged && p.game_priority == "Unchanged" {
            ("IDLE".into(), "No priority is chosen, so there is nothing to keep. Pick one below.".into())
        } else if status.session_owned {
            ("SESSION".into(), "The running Optima session is keeping the priority itself; the guard takes over when it ends.".into())
        } else if status.process_count == 0 {
            ("ARMED".into(), "Waiting for the game. The priority is applied within seconds of it starting, however it was started.".into())
        } else {
            let since = format_hh_mm(status.guarding_since.as_ref(), "now");
            let procs = if status.process_count == 1 { "1 game process".into() } else { format!("{} game processes", status.process_count) };
            let corr = match status.corrections {
                0 => "never had to correct it".into(),
                1 => "corrected it once".into(),
                n => format!("corrected it {n} times"),
            };
            ("HOLDING".into(), format!("{:?} on {procs} since {since} · {corr}", status.wanted))
        };
        p.guard_state_text = st.clone();
        (st, dt)
    }) else {
        return;
    };
    let g = state(&ui);
    g.set_guard_state(state_text.into());
    g.set_guard_detail(detail.into());
}

fn show_cleaner(status: &StandbyCleanerStatus) {
    let Some(ui) = window() else { return };
    let Some((needs_helper, st, mem, dt)) = with(|p| {
        if !p.boost_on && p.cleaner_enabled {
            p.cleaner_state_text = "STANDBY".into();
            return (false, "STANDBY".to_string(), None, format!("{STANDBY_TEXT} Purge now still works on its own."));
        }
        let needs = status.state == StandbyCleanerState::WaitingForHelper;
        let st = match status.state {
            StandbyCleanerState::Running => "RUNNING",
            StandbyCleanerState::WaitingForGame => "ARMED",
            StandbyCleanerState::WaitingForHelper => "NEEDS HELPER",
            StandbyCleanerState::Off => "OFF",
        }
        .to_string();
        let mem = match (status.free_mb, status.standby_mb) {
            (Some(free), Some(standby)) => Some(format!("free {} MB · standby {} MB", format_thousands(free), format_thousands(standby))),
            _ => Some(String::new()),
        };
        let dt = match status.state {
            StandbyCleanerState::Off => "The cleaner is off. Purge now still works on its own.".into(),
            StandbyCleanerState::WaitingForGame => "Waiting for the game. It only watches memory while Critical Ops is on screen.".into(),
            StandbyCleanerState::WaitingForHelper => "The game is running but the elevated helper is not, and the cleaner does not raise an admin prompt from the background. Start it here, or press PLAY next time.".into(),
            StandbyCleanerState::Running => {
                if status.tally.purges == 0 {
                    "Watching. Nothing has needed purging yet.".into()
                } else {
                    let s = if status.tally.purges == 1 { "" } else { "s" };
                    let last = format_hh_mm(status.last_purge_at.as_ref(), "?");
                    format!(
                        "Purged {} time{s} this run · last at {last}, {} MB released",
                        status.tally.purges,
                        format_thousands(status.last_freed_mb)
                    )
                }
            }
        };
        p.cleaner_state_text = st.clone();
        (needs, st, mem, dt)
    }) else {
        return;
    };
    let g = state(&ui);
    g.set_cleaner_needs_helper(needs_helper);
    g.set_cleaner_state(st.into());
    if let Some(m) = mem {
        g.set_cleaner_memory(m.into());
    }
    g.set_cleaner_detail(dt.into());
}

fn show_timer(status: &TimerResolutionStatus) {
    let Some(ui) = window() else { return };
    let Some((windows_text, st, dt)) = with(|p| {
        let win_txt = timer_resolution::describe(
            p.shell.ctx.timer_resolution.windows_build(),
            p.shell.ctx.timer_resolution.global_requests_enabled(),
        )
        .to_string();
        let now = format_ms_short(status.current_ms);
        let (st, dt) = if !p.boost_on && p.timer_enabled {
            ("STANDBY".to_string(), STANDBY_TEXT.to_string())
        } else {
            let clock = format!("Windows' clock is at {now} ms, the finest any program asks for.");
            if !status.enabled {
                ("OFF".into(), format!("Not holding anything. {clock}"))
            } else if !status.holding {
                ("ARMED".into(), format!("Waiting for the game. {clock}"))
            } else {
                let asked = format_ms_short(status.requested_ms);
                let applied = status.applied_ms.map(format_ms_short).unwrap_or_else(|| "?".into());
                let reach = if status.reaches_game { "this reaches the game" } else { "on this Windows it stays inside Optima" };
                ("HOLDING".into(), format!("Asked for {asked} ms; Windows' clock is at {applied} ms · {reach}"))
            }
        };
        p.timer_state_text = st.clone();
        (win_txt, st, dt)
    }) else {
        return;
    };
    let g = state(&ui);
    g.set_timer_windows(windows_text.into());
    g.set_timer_state(st.into());
    g.set_timer_detail(dt.into());
}

fn show_demotion(status: &BackgroundDemotionStatus) {
    let Some(ui) = window() else { return };
    let Some((st, dt)) = with(|p| {
        let (st, dt) = if !p.boost_on && p.demotion_enabled {
            ("STANDBY".to_string(), STANDBY_TEXT.to_string())
        } else if !status.enabled {
            ("OFF".into(), "Background programs are left as they are.".into())
        } else if !status.game_on_screen {
            ("ARMED".into(), "Waiting for the game. Nothing is demoted until Critical Ops is on screen.".into())
        } else {
            let (processes, programs) = match &p.held_back {
                Some(list) => {
                    let unique: HashSet<String> = list.iter().map(|(pr, _)| pr.process_name.to_ascii_lowercase()).collect();
                    (list.len(), unique.len())
                }
                None => (status.process_count, status.program_count),
            };
            let st = if processes == 0 { "WATCHING" } else { "ACTIVE" }.to_string();
            let dt = if processes == 0 {
                "None of the listed programs is running right now.".into()
            } else {
                format!(
                    "{processes} process{} of {programs} program{} demoted · put back when the game leaves",
                    if processes == 1 { "" } else { "es" },
                    if programs == 1 { "" } else { "s" }
                )
            };
            (st, dt)
        };
        p.demotion_state_text = st.clone();
        (st, dt)
    }) else {
        return;
    };
    let _ = st;
    state(&ui).set_demotion_detail(dt.into());
}

fn show_wifi(status: &WifiScanStatus) {
    let Some(ui) = window() else { return };
    let Some(dt) = with(|p| {
        if !p.boost_on && p.wifi_scan_paused {
            STANDBY_TEXT.to_string()
        } else if !status.enabled {
            "Off. Windows looks for other Wi-Fi networks about once a minute, as usual.".into()
        } else if !status.game_on_screen {
            "Waiting for the game.".into()
        } else if !status.has_wifi {
            "This PC has no Wi-Fi, so there is nothing to pause.".into()
        } else if status.interfaces.is_empty() {
            "Not connected over Wi-Fi, so there is nothing to pause.".into()
        } else {
            let parts: Vec<String> = status
                .interfaces
                .iter()
                .map(|i| {
                    let desc = match (i.streaming_mode, i.scan_paused) {
                        (true, true) => "scans paused, streaming mode on",
                        (false, true) => "scans paused (Windows refused streaming mode)",
                        (true, false) => "streaming mode on (Windows refused the scan pause)",
                        (false, false) => "Windows refused both",
                    };
                    format!("{}: {desc}", i.name)
                })
                .collect();
            format!("{} · let go when the game leaves", parts.join(" · "))
        }
    }) else {
        return;
    };
    state(&ui).set_wifi_detail(dt.into());
}

fn show_extras(status: &GameExtrasStatus) {
    let Some(ui) = window() else { return };
    let Some((cores, placement, floor, gpu, gpu_prio)) = with(|p| {
        let cores = if !p.boost_on && p.keep_cores_awake {
            STANDBY_TEXT.to_string()
        } else if !status.cores_enabled {
            "Off. Windows parks cores as the active power plan says.".into()
        } else if status.cores_held {
            "Every core is being kept awake · the plan's own setting comes back when the game leaves".into()
        } else if status.cores_already_awake {
            "The active power plan already keeps every core awake, so there is nothing to change.".into()
        } else {
            "Waiting for the game.".into()
        };

        let placement = if !p.boost_on && p.core_placement {
            STANDBY_TEXT.to_string()
        } else if !status.placement_enabled {
            "Off. Windows spreads the game over every core.".into()
        } else if status.placement_unsupported {
            "Not on this PC yet: its processors are in more than one group (over 64), or Windows did not list them.".into()
        } else if let Some(plan) = &status.placement {
            if !plan.narrows() {
                format!("Nothing to choose: {}.", plan.reason)
            } else if status.placement_applied {
                let mut s = format!("The game runs on {} of {} cores · {}.", plan.cores, plan.total_cores, plan.reason);
                if status.programs_on_spare_cores > 0 {
                    s.push_str(&format!(" {} held-back program process(es) kept on the other cores.", status.programs_on_spare_cores));
                }
                if status.placement_corrections > 0 {
                    s.push_str(&format!(" Put back {} time(s) after something changed it.", status.placement_corrections));
                }
                if status.placement_pinned_threads > 0 {
                    s.push_str(&format!(
                        " {} of the game's threads are pinned by the emulator to cores outside it, and Windows follows that pin.",
                        status.placement_pinned_threads
                    ));
                }
                s
            } else {
                "Windows refused to place the game. Optima tries again at the next match.".into()
            }
        } else {
            "Waiting for the game.".into()
        };

        let floor = if !p.boost_on && p.power_floor {
            STANDBY_TEXT.to_string()
        } else if !status.power_floor_enabled {
            "Off. The processor clocks down and USB devices sleep as the active power plan says.".into()
        } else if status.power_floor_held {
            "Full processor speed on mains and USB devices kept awake · the plan's own settings come back when the game leaves".into()
        } else if status.power_floor_already_set {
            "The active power plan already does both, so there is nothing to change.".into()
        } else {
            "Waiting for the game.".into()
        };

        let gpu = if !p.boost_on && p.gpu_high_performance {
            STANDBY_TEXT.to_string()
        } else if !status.gpu_enabled {
            "Off. The game's graphics adapter is as Windows Settings has it.".into()
        } else if status.gpu_applied {
            let exe = status
                .game_path
                .as_deref()
                .and_then(|gp| Path::new(gp).file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            format!("Set for {exe} · Windows reads it the next time the game starts")
        } else {
            "It will be set the first time Optima sees the game running, because that is how it learns where the game is installed.".into()
        };

        let gpu_prio = if !p.boost_on && p.gpu_priority_high {
            STANDBY_TEXT.to_string()
        } else if !status.gpu_priority_enabled {
            "Off. The game's work on the graphics card waits its turn like any program's.".into()
        } else if status.gpu_priority_raised > 0 {
            "High GPU priority on the game's emulator · its own setting comes back when the game leaves".into()
        } else if status.gpu_priority_refused {
            "Windows refused it for the game's emulator on this account, so nothing was changed.".into()
        } else if status.gpu_priority_already_high {
            "The game's emulator already has high GPU priority, so there is nothing to change.".into()
        } else {
            "Waiting for the game.".into()
        };

        (cores, placement, floor, gpu, gpu_prio)
    }) else {
        return;
    };
    let g = state(&ui);
    g.set_cores_detail(cores.into());
    g.set_placement_detail(placement.into());
    g.set_power_floor_detail(floor.into());
    g.set_gpu_detail(gpu.into());
    g.set_gpu_priority_detail(gpu_prio.into());
}

fn refresh_readout() {
    let Some(ui) = window() else { return };
    with(|p| {
        let g = state(&ui);
        let mask = p.armed_mask();
        let feat_count = p.feature_count();
        g.set_armed_mask(mask);
        g.set_summary(p.summary_text().into());

        if !p.live.load(Ordering::Relaxed) {
            return;
        }

        let ctx = &p.shell.ctx;
        let guard = ctx.priority_guard.status();
        let cleaner = ctx.standby_cleaner.status();
        let timer = ctx.timer_service.status();
        let demotion = ctx.demotion.status();
        let extras = ctx.extras.status();
        let wifi = ctx.wifi.status();
        let presence = ctx.presence.current();
        let game_running = presence != GamePresence::NotRunning;
        let processors = p.processors;

        let cores_state = if !p.keep_cores_awake && !p.core_placement && !p.power_floor {
            "OFF"
        } else if !p.boost_on {
            "STANDBY"
        } else if extras.placement_applied {
            "ACTIVE"
        } else if extras.cores_held || extras.cores_already_awake || extras.power_floor_held || extras.power_floor_already_set {
            "AWAKE"
        } else {
            "ARMED"
        };

        let background_state: &str = if !p.demotion_enabled && !p.wifi_scan_paused {
            "OFF"
        } else if !p.boost_on {
            "STANDBY"
        } else if p.demotion_enabled && is_working_state(&p.demotion_state_text) {
            &p.demotion_state_text
        } else if p.wifi_scan_paused && wifi.held() {
            "HOLDING"
        } else if !p.demotion_enabled && wifi.game_on_screen {
            "IDLE"
        } else {
            "ARMED"
        };

        let gpu_state = if !p.gpu_high_performance && !p.gpu_priority_high {
            "OFF"
        } else if !p.boost_on {
            "STANDBY"
        } else if p.gpu_priority_high && extras.gpu_priority_raised > 0 {
            "ACTIVE"
        } else if p.gpu_high_performance && extras.gpu_applied {
            "SET"
        } else {
            "WAITING"
        };

        g.set_cores_state(cores_state.into());
        g.set_background_state(background_state.into());
        g.set_gpu_state(gpu_state.into());

        let working = [
            p.guard_state_text.as_str(),
            p.cleaner_state_text.as_str(),
            p.timer_state_text.as_str(),
            background_state,
            cores_state,
            gpu_state,
        ]
        .into_iter()
        .filter(|s| is_working_state(s))
        .count();

        let phase = if !p.boost_on {
            "OFF"
        } else if presence == GamePresence::InGame {
            "ENGAGED"
        } else {
            "ARMED"
        };
        let header = match phase {
            "OFF" => format!("OFF · {feat_count} of 6 ticked"),
            "ARMED" => format!("ARMED · {feat_count} of 6 ticked · waiting for Critical Ops"),
            _ => format!("ENGAGED · {working} of {feat_count} working · Critical Ops on screen"),
        };
        g.set_phase(phase.into());
        g.set_engaged(phase == "ENGAGED");
        g.set_header_status(header.into());

        // Held-back programs table.
        let held_count = p.held_back.as_ref().map_or(demotion.process_count, Vec::len);
        let mut grouped: HashMap<String, (String, usize, Option<f64>)> = HashMap::new();
        if let Some(list) = &p.held_back {
            for (pr, cpu) in list {
                let key = pr.process_name.to_ascii_lowercase();
                let entry = grouped.entry(key).or_insert_with(|| (pr.process_name.clone(), 0, None));
                entry.1 += 1;
                if let Some(c) = cpu {
                    *entry.2.get_or_insert(0.0) += *c;
                }
            }
        }
        let mut programs: Vec<(String, usize, Option<f64>)> = grouped.into_values().collect();
        programs.sort_by(|a, b| {
            b.2.unwrap_or(-1.0)
                .partial_cmp(&a.2.unwrap_or(-1.0))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()))
        });
        let held_back_cpu: f64 = programs.iter().filter_map(|p| p.2).sum();
        let held_back_read = programs.iter().any(|p| p.2.is_some());
        let scale = programs.iter().filter_map(|p| p.2).fold(0.0f64, f64::max).max(1.0);

        let held_rows: Vec<BoostHeldRow> = programs
            .iter()
            .take(4)
            .map(|(name, count, cpu)| BoostHeldRow {
                name: name.clone().into(),
                count: format!("×{count}").into(),
                cpu_text: cpu.map_or_else(|| DASH.into(), |c| format!("{c:.1}%")).into(),
                cpu: cpu.unwrap_or(0.0) as f32,
                scale: scale as f32,
            })
            .collect();
        let held_empty = if !programs.is_empty() {
            ""
        } else if !p.demotion_enabled {
            "Switched off. Background programs run as usual."
        } else if !p.boost_on {
            "Boost is off, so nothing is held back."
        } else if !demotion.game_on_screen {
            "Nothing is held back until Critical Ops is on screen."
        } else if held_count == 0 {
            "None of the listed programs is running."
        } else {
            "Reading what they use. The first figures arrive within two seconds."
        };
        g.set_held_rows(ModelRc::new(VecModel::from(held_rows)));
        g.set_held_empty(held_empty.into());

        // Processor flow.
        let game_cpu = if game_running { p.metrics.map_or(0.0, |m| m.game_cpu_percent) } else { 0.0 };
        if let Some(m) = p.metrics {
            let cpu = readout::split_processor(m.cpu_utilization_percent, game_cpu, held_back_cpu);
            let note = if game_running {
                format!("game {:.0}% · busy {:.0}%", cpu.game, m.cpu_utilization_percent)
            } else {
                format!("busy {:.0}% · no game", m.cpu_utilization_percent)
            };
            g.set_processor_flow(BoostFlow {
                note: note.into(),
                game: cpu.game.max(0.0) as f32,
                game_label: format!("COPS {:.0}%", cpu.game).into(),
                held: cpu.held_back.max(0.0) as f32,
                held_label: format!("{:.1}%", cpu.held_back).into(),
                other: cpu.other.max(0.0) as f32,
                other_label: format!("other {:.0}%", cpu.other).into(),
                standby: 0.0,
                standby_label: SharedString::new(),
                freed: 0.0,
                freed_label: SharedString::new(),
                idle: cpu.idle.max(0.0) as f32,
                idle_label: "idle".into(),
            });
        } else {
            g.set_processor_flow(unmeasured_flow());
        }

        // Memory flow + purge ticks.
        let now_ticks = unix_ticks_now();
        let standby_mb = (cleaner.state == StandbyCleanerState::Running).then_some(cleaner.standby_mb).flatten();
        if let Some(r) = p.metrics.filter(|m| m.ram_total_bytes > 0) {
            let freed_mb = if standby_mb.is_some()
                && cleaner
                    .last_purge_at
                    .as_ref()
                    .and_then(|s| s.unix_ticks())
                    .is_some_and(|at| now_ticks - at < FREED_SHOWN_TICKS)
            {
                cleaner.last_freed_mb
            } else {
                0
            };
            let mem = readout::split_memory(
                r.ram_total_bytes,
                r.ram_used_bytes,
                if game_running { r.game_ram_bytes } else { 0 },
                standby_mb,
                freed_mb,
            );
            let total_gb = r.ram_total_bytes as f64 / GB;
            let sz = |share: f64| format!("{:.1} GB", share / 100.0 * total_gb);
            let note = if cleaner.tally.total_freed_mb > 0 {
                format!("{} freed this run", format_mb_or_gb(cleaner.tally.total_freed_mb))
            } else {
                format!("{total_gb:.0} GB in all")
            };
            g.set_memory_flow(BoostFlow {
                note: note.into(),
                game: mem.game.max(0.0) as f32,
                game_label: format!("COPS {}", sz(mem.game)).into(),
                held: 0.0,
                held_label: SharedString::new(),
                other: mem.other.max(0.0) as f32,
                other_label: format!("in use {}", sz(mem.other)).into(),
                standby: mem.standby.max(0.0) as f32,
                standby_label: format!("standby {}", sz(mem.standby)).into(),
                freed: mem.freed.max(0.0) as f32,
                freed_label: "freed".into(),
                idle: mem.free.max(0.0) as f32,
                idle_label: format!("{}{}", if standby_mb.is_none() { "available " } else { "free " }, sz(mem.free)).into(),
            });
            g.set_cleaner_standby_text(
                standby_mb
                    .map_or_else(|| format!("standby {DASH}"), |s| format!("standby {}", format_mb_or_gb(s)))
                    .into(),
            );
            let free_txt = if let (Some(_), Some(free)) = (standby_mb, cleaner.free_mb) {
                format!("free {}", format_mb_or_gb(free))
            } else {
                let avail = r.ram_total_bytes.saturating_sub(r.ram_used_bytes) / (1024 * 1024);
                format!("available {}", format_mb_or_gb(avail as i64))
            };
            g.set_cleaner_free_text(free_txt.into());
        } else {
            g.set_memory_flow(unmeasured_flow());
            g.set_cleaner_standby_text(format!("standby {DASH}").into());
            g.set_cleaner_free_text(format!("free {DASH}").into());
        }

        let purge_ticks: Vec<f32> = cleaner
            .tally
            .recent
            .iter()
            .filter_map(|at| at.unix_ticks())
            .filter(|&at| at <= now_ticks && now_ticks - at < PURGE_WINDOW_TICKS)
            .map(|at| (1.0 - (now_ticks - at) as f64 / PURGE_WINDOW_TICKS as f64).clamp(0.0, 1.0) as f32)
            .collect();
        g.set_purge_ticks(ModelRc::new(VecModel::from(purge_ticks)));

        // Game CPU share sparkline.
        let share_vals: Vec<f32> = p.game_share_history.iter().map(|v| *v as f32).collect();
        let share_text = if !game_running {
            "Critical Ops is not running".into()
        } else if p.metrics.is_none() {
            "not measured yet".into()
        } else if p.game_share_history.is_empty() {
            format!("now {game_cpu:.0}%")
        } else {
            let peak = p.game_share_history.iter().copied().fold(0.0f64, f64::max);
            format!("now {game_cpu:.0}% · peak {peak:.0}%")
        };
        g.set_game_share(ModelRc::new(VecModel::from(share_vals)));
        g.set_game_share_text(share_text.into());

        // Priority ladder rungs.
        let holding = p.guard_state_text == "HOLDING";
        let rungs: Vec<BoostRung> = PRIORITY_OPTIONS
            .iter()
            .enumerate()
            .map(|(i, opt)| {
                let chosen = *opt == p.game_priority;
                BoostRung { name: RUNG_NAMES[i].into(), height: (18 + 12 * i) as f32, chosen, lit: holding && chosen }
            })
            .collect();
        g.set_rungs(ModelRc::new(VecModel::from(rungs)));

        // Timer comb.
        let tick_now = readout::timer_tick_ms(timer.holding, timer.requested_ms, timer.current_ms, timer.reaches_game);
        let other_program = if timer.current_ms > 0.0 && timer.current_ms < tick_now * 0.9 {
            format!(" · another program asks for {} ms", format_ms_tile(timer.current_ms))
        } else {
            String::new()
        };
        let comb_ms = if timer.holding || timer.current_ms > 0.0 { tick_now } else { 0.0 };
        g.set_timer_held_live(timer.holding);
        g.set_timer_held_text(
            if comb_ms <= 0.0 {
                format!("now {DASH}")
            } else {
                format!("{}{} ms", if timer.holding { "held " } else { "now " }, format_ms_tile(comb_ms))
            }
            .into(),
        );
        g.set_timer_comb_ms(comb_ms as f32);

        // Cores cells.
        let awake = p.boost_on && (extras.cores_held || extras.cores_already_awake);
        let (core_cells, cores_cells_text) = if let (true, true, Some(placed)) = (p.boost_on, extras.placement_applied, &extras.placement) {
            let mut cells = vec![false; processors.max(0) as usize];
            for &logical in &placed.logical_processors {
                if let Ok(idx) = usize::try_from(logical)
                    && idx < cells.len()
                {
                    cells[idx] = true;
                }
            }
            let txt = format!(
                "game on {} of {processors} logical processors{}",
                placed.cpu_set_ids.len(),
                if awake { " · all awake" } else { "" }
            );
            (cells, txt)
        } else {
            let cells = vec![awake; processors.max(0) as usize];
            let txt = if awake {
                format!("all {processors} logical processors awake")
            } else {
                format!("{processors} logical processors · which are parked is not read")
            };
            (cells, txt)
        };
        g.set_core_cells(ModelRc::new(VecModel::from(core_cells)));
        g.set_cores_cells_text(cores_cells_text.into());

        // Graphics adapters.
        let adapters: Vec<BoostAdapter> = p
            .adapters
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|a| {
                let single = p.adapters.as_ref().is_some_and(|v| v.len() == 1);
                let tag = if single {
                    "the only adapter"
                } else {
                    match a.vendor {
                        GpuVendor::Nvidia => "NVIDIA",
                        GpuVendor::Amd => "AMD",
                        GpuVendor::Intel => "Intel",
                        GpuVendor::Unknown => "",
                    }
                };
                BoostAdapter { name: a.name.clone().into(), tag: tag.into() }
            })
            .collect();
        g.set_adapters(ModelRc::new(VecModel::from(adapters)));
        let gpu_pref_set = p.boost_on && extras.gpu_applied;
        let gpu_pref_text = if gpu_pref_set
            && let Some(path) = extras.game_path.as_deref().filter(|s| !s.is_empty())
        {
            let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            format!("High performance for {name}")
        } else if p.gpu_high_performance && p.boost_on {
            "Not set yet: the game has not been seen running".into()
        } else {
            "Not set by Boost: as Windows Settings has it".into()
        };
        g.set_gpu_pref_set(gpu_pref_set);
        g.set_gpu_pref_text(gpu_pref_text.into());

        // The six hero tiles.
        let tile_cpu = match p.metrics {
            None => BoostTile {
                kicker: "CPU TO THE GAME".into(),
                value: DASH.into(),
                unit: SharedString::new(),
                line: "read once a second while this page is open".into(),
                bar: 0.0,
                live: false,
            },
            Some(_) if !game_running => BoostTile {
                kicker: "CPU TO THE GAME".into(),
                value: DASH.into(),
                unit: SharedString::new(),
                line: "Critical Ops is not running".into(),
                bar: 0.0,
                live: false,
            },
            Some(m) => BoostTile {
                kicker: "CPU TO THE GAME".into(),
                value: format!("{game_cpu:.0}").into(),
                unit: "%".into(),
                line: format!("of the whole processor · {:.0}% busy in all", m.cpu_utilization_percent).into(),
                bar: game_cpu as f32,
                live: true,
            },
        };

        let tile_held = if !p.demotion_enabled {
            BoostTile {
                kicker: "PROGRAMS HELD BACK".into(),
                value: DASH.into(),
                unit: SharedString::new(),
                line: "switched off · they run as usual".into(),
                bar: 0.0,
                live: false,
            }
        } else if !p.boost_on {
            BoostTile {
                kicker: "PROGRAMS HELD BACK".into(),
                value: DASH.into(),
                unit: SharedString::new(),
                line: "Boost is off".into(),
                bar: 0.0,
                live: false,
            }
        } else if !demotion.game_on_screen {
            BoostTile {
                kicker: "PROGRAMS HELD BACK".into(),
                value: DASH.into(),
                unit: SharedString::new(),
                line: "waiting for Critical Ops".into(),
                bar: 0.0,
                live: false,
            }
        } else {
            let line = if held_count == 0 {
                "none of the listed programs is running".into()
            } else if held_back_read {
                format!("{held_back_cpu:.1}% of the processor left to them")
            } else {
                "reading what they use".into()
            };
            BoostTile {
                kicker: "PROGRAMS HELD BACK".into(),
                value: held_count.to_string().into(),
                unit: if held_count == 1 { "process" } else { "processes" }.into(),
                line: line.into(),
                bar: held_back_cpu as f32,
                live: true,
            }
        };

        let tile_mem = if cleaner.tally.purges > 0 || cleaner.state == StandbyCleanerState::Running {
            let line = if cleaner.tally.purges == 0 {
                "watching · nothing has needed purging yet".into()
            } else {
                format!(
                    "{} purge{} this run · last {}",
                    cleaner.tally.purges,
                    if cleaner.tally.purges == 1 { "" } else { "s" },
                    format_hh_mm(cleaner.last_purge_at.as_ref(), "?")
                )
            };
            let bar = p
                .metrics
                .filter(|m| m.ram_total_bytes > 0)
                .map_or(0.0, |m| 100.0 * (cleaner.tally.total_freed_mb as f64) * 1024.0 * 1024.0 / m.ram_total_bytes as f64);
            BoostTile {
                kicker: "MEMORY RECLAIMED".into(),
                value: format_thousands(cleaner.tally.total_freed_mb).into(),
                unit: "MB".into(),
                line: line.into(),
                bar: bar as f32,
                live: cleaner.state == StandbyCleanerState::Running,
            }
        } else {
            let line = if !p.cleaner_enabled {
                "switched off · the standby list is left alone"
            } else if !p.boost_on {
                "Boost is off"
            } else if cleaner.state == StandbyCleanerState::WaitingForHelper {
                "the helper is not running"
            } else {
                "waiting for Critical Ops"
            };
            BoostTile {
                kicker: "MEMORY RECLAIMED".into(),
                value: DASH.into(),
                unit: SharedString::new(),
                line: line.into(),
                bar: 0.0,
                live: false,
            }
        };

        let tile_timer = if timer.holding {
            let finer = readout::finer_by(tick_now);
            let finer_txt = {
                let s = format!("{finer:.1}");
                s.strip_suffix(".0").unwrap_or(&s).to_string()
            };
            BoostTile {
                kicker: "TIMER RESOLUTION".into(),
                value: format_ms_tile(tick_now).into(),
                unit: "ms".into(),
                line: format!(
                    "{finer_txt}× finer than Windows' 15.6 ms{}{other_program}",
                    if timer.reaches_game { "" } else { " · inside Optima only" }
                )
                .into(),
                bar: (100.0 * (1.0 - tick_now / readout::WINDOWS_TICK_MS)) as f32,
                live: true,
            }
        } else if timer.current_ms > 0.0 {
            BoostTile {
                kicker: "TIMER RESOLUTION".into(),
                value: format_ms_tile(tick_now).into(),
                unit: "ms".into(),
                line: format!(
                    "{} · nothing held{other_program}",
                    if timer.reaches_game { "Windows' tick now" } else { "Windows' default tick" }
                )
                .into(),
                bar: 0.0,
                live: false,
            }
        } else {
            BoostTile {
                kicker: "TIMER RESOLUTION".into(),
                value: DASH.into(),
                unit: SharedString::new(),
                line: "not read yet".into(),
                bar: 0.0,
                live: false,
            }
        };

        let tile_cores = if awake {
            BoostTile {
                kicker: "CORES AWAKE".into(),
                value: processors.to_string().into(),
                unit: format!("/ {processors}").into(),
                line: if extras.cores_held {
                    "parking off · the plan's own value returns after"
                } else {
                    "the power plan already keeps them awake"
                }
                .into(),
                bar: 100.0,
                live: extras.cores_held,
            }
        } else {
            let line = if !p.keep_cores_awake {
                "switched off · Windows parks idle cores"
            } else if !p.boost_on {
                "Boost is off"
            } else {
                "waiting for Critical Ops"
            };
            BoostTile {
                kicker: "CORES AWAKE".into(),
                value: DASH.into(),
                unit: format!("/ {processors}").into(),
                line: line.into(),
                bar: 0.0,
                live: false,
            }
        };

        let tile_priority = if holding {
            let wanted_label = match guard.wanted {
                ProcessPriorityLevel::AboveNormal => "Above normal".to_string(),
                other => format!("{other:?}"),
            };
            let rank = match guard.wanted {
                ProcessPriorityLevel::Normal => 1.0,
                ProcessPriorityLevel::AboveNormal => 2.0,
                ProcessPriorityLevel::High => 3.0,
                _ => 0.0,
            };
            let corr = if guard.corrections == 0 {
                "no corrections needed".into()
            } else {
                format!("{} correction{}", guard.corrections, if guard.corrections == 1 { "" } else { "s" })
            };
            BoostTile {
                kicker: "GAME PRIORITY".into(),
                value: wanted_label.into(),
                unit: SharedString::new(),
                line: format!("held since {} · {corr}", format_hh_mm(guard.guarding_since.as_ref(), "now")).into(),
                bar: (100.0 * rank / 3.0) as f32,
                live: true,
            }
        } else {
            let line = match p.guard_state_text.as_str() {
                "OFF" => "switched off".into(),
                "STANDBY" => "Boost is off".into(),
                "IDLE" => "no priority chosen".into(),
                "SESSION" => "kept by the running Optima session".into(),
                _ => format!("{} once Critical Ops starts", p.game_priority),
            };
            BoostTile {
                kicker: "GAME PRIORITY".into(),
                value: DASH.into(),
                unit: SharedString::new(),
                line: line.into(),
                bar: 0.0,
                live: false,
            }
        };

        g.set_tiles(ModelRc::new(VecModel::from(vec![tile_cpu, tile_held, tile_mem, tile_timer, tile_cores, tile_priority])));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demotion_names_split_strip_exe_and_dedupe() {
        let parsed = parse_demotion_names("chrome.exe\r\nCHROME, discord; firefox.EXE\n\n  ");
        assert_eq!(parsed, vec!["chrome", "discord", "firefox"]);
    }

    #[test]
    fn numbers_format_like_csharp_invariant() {
        assert_eq!(format_thousands(0), "0");
        assert_eq!(format_thousands(1024), "1,024");
        assert_eq!(format_thousands(1_234_567), "1,234,567");
        assert_eq!(format_ms_tile(15.625), "15.6");
        assert_eq!(format_ms_tile(1.0), "1.0");
        assert_eq!(format_ms_tile(0.5), "0.5");
        assert_eq!(format_ms_tile(0.496), "0.496");
        assert_eq!(format_mb_or_gb(512), "512 MB");
        assert_eq!(format_mb_or_gb(2048), "2.0 GB");
    }
}
