//! PERFORMANCE (Views/PerformanceView.xaml, ViewModels/PerformanceViewModel.cs): the live system
//! load, the hardware inventory and virtualization facts, network quality, the session tweaks, the
//! Windows tweak catalog and profile editing.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use optima_core::abstractions::TweakState;
use optima_core::error::Error;
use optima_core::models::{
    AppSettings, HardwareMetrics, LaunchProfile, NetworkQualitySample, PerformanceProfile, PowerPlanKind, ProcessPriorityLevel, SystemInventory,
    TweakRisk, TweakStatus, setting_explanations,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::shell::Shell;
use crate::{MainWindow, PerfExplanation, PerfInfoRow, PerfMonitorRow, PerfProfileRow, PerfTweakRow, PerformanceState};

const HISTORY_LENGTH: usize = 120;
const NETWORK_STALENESS: Duration = Duration::from_secs(5);
pub const NETWORK_IDLE_TEXT: &str = "not measuring · starts with a game session";
const GB: f64 = 1024.0 * 1024.0 * 1024.0;

/// What the monitor threads leave for the page: kept whether or not the page is open, so the
/// traces cover the last two minutes the moment it opens.
#[derive(Default)]
struct Live {
    cpu: VecDeque<f64>,
    gpu: VecDeque<f64>,
    ram: VecDeque<f64>,
    latest: Option<HardwareMetrics>,
    network: Option<(String, Instant)>,
}

fn append(series: &mut VecDeque<f64>, value: f64) {
    if series.len() >= HISTORY_LENGTH {
        series.pop_front();
    }
    series.push_back(value);
}

/// The SYSTEM LOAD texts of one hardware reading (OnMetrics).
#[derive(Debug, Clone, PartialEq)]
pub struct LoadReadout {
    pub cpu: f64,
    pub gpu: f64,
    pub ram: f64,
    pub cpu_text: String,
    pub gpu_text: String,
    pub ram_text: String,
    pub gpu_temp_text: String,
    pub game_load_text: String,
}

pub fn load_readout(m: &HardwareMetrics) -> LoadReadout {
    let ram = if m.ram_total_bytes > 0 { 100.0 * m.ram_used_bytes as f64 / m.ram_total_bytes as f64 } else { 0.0 };
    let mut parts = Vec::new();
    if m.game_cpu_percent > 0.0 {
        parts.push(format!("game cpu {:.0}%", m.game_cpu_percent));
    }
    if m.game_ram_bytes > 0 {
        parts.push(format!("game ram {:.1} GB", m.game_ram_bytes as f64 / GB));
    }
    LoadReadout {
        cpu: m.cpu_utilization_percent,
        gpu: m.gpu_utilization_percent,
        ram,
        cpu_text: format!("{:.0}%", m.cpu_utilization_percent),
        gpu_text: format!("{:.0}%", m.gpu_utilization_percent),
        ram_text: format!("{:.1} / {:.0} GB", m.ram_used_bytes as f64 / GB, m.ram_total_bytes as f64 / GB),
        // 1.0.0 reads the temperature of NVIDIA cards only (no LibreHardwareMonitor).
        gpu_temp_text: m.gpu_temperature_celsius.map_or_else(|| "not available".to_string(), |t| format!("{t:.0}°C")),
        game_load_text: parts.join(" · "),
    }
}

pub fn network_text(sample: &NetworkQualitySample) -> String {
    let suffix = if sample.is_reference_host { " [ REF HOST ] link quality".to_string() } else { format!(" · {}", sample.target) };
    format!("{:.0} ms · {:.1} ms jitter · {:.1}% loss{suffix}", sample.ping_ms, sample.jitter_ms, sample.packet_loss_pct)
}

pub fn tri(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "Enabled",
        Some(false) => "Disabled",
        None => "Unknown",
    }
}

pub fn hardware_rows(inventory: &SystemInventory) -> Vec<(String, String)> {
    let mut rows = vec![("CPU".to_string(), format!("{} ({}C/{}T)", inventory.cpu_name, inventory.cpu_cores, inventory.cpu_threads))];
    for gpu in &inventory.gpus {
        let vram = if gpu.vram_bytes > 0 { format!(", {:.0} GB VRAM", gpu.vram_bytes as f64 / GB) } else { String::new() };
        rows.push((format!("GPU ({:?})", gpu.vendor), format!("{}, driver {}{vram}", gpu.name, gpu.driver_version)));
    }
    rows.push(("RAM".into(), format!("{:.0} GB", inventory.total_ram_bytes as f64 / GB)));
    rows.push(("Windows".into(), inventory.windows_version.clone()));
    rows
}

pub fn virtualization_rows(inventory: &SystemInventory) -> Vec<(String, String)> {
    let v = &inventory.virtualization;
    [
        ("Firmware virtualization", v.firmware_virtualization_enabled),
        ("Hypervisor running", v.hypervisor_present),
        ("Hyper-V feature", v.hyper_v_feature_enabled),
        ("Virtual Machine Platform", v.virtual_machine_platform_enabled),
        ("Windows Hypervisor Platform", v.windows_hypervisor_platform_enabled),
    ]
    .into_iter()
    .map(|(label, value)| (label.to_string(), tri(value).to_string()))
    .collect()
}

/// The tweaks grouped by category, in the order each category first appears (GroupBy).
pub fn grouped(states: Vec<TweakState>) -> Vec<TweakState> {
    let mut categories: Vec<String> = Vec::new();
    for s in &states {
        if !categories.contains(&s.definition.category) {
            categories.push(s.definition.category.clone());
        }
    }
    let mut out = Vec::with_capacity(states.len());
    for c in &categories {
        out.extend(states.iter().filter(|s| &s.definition.category == c).cloned());
    }
    out
}

/// OptimaException's line: the title and the first suggested fix.
fn friendly(e: &Error) -> Option<String> {
    match e {
        Error::Optima(f) => Some(format!("{} {}", f.title, f.suggested_fixes.first().map_or("", String::as_str))),
        _ => None,
    }
}

pub fn toggled_message(name: &str, enabled: bool, requires_restart: bool) -> String {
    if enabled {
        format!("'{name}' enabled.{}", if requires_restart { " Takes full effect after a Windows restart." } else { "" })
    } else {
        format!("'{name}' disabled; original values restored.")
    }
}

pub fn reverted_message(reverted: usize) -> String {
    if reverted == 0 { "No tweaks are enabled.".into() } else { format!("Reverted {reverted} tweak(s) to original values.") }
}

fn status_code(status: TweakStatus) -> i32 {
    match status {
        TweakStatus::Disabled => 0,
        TweakStatus::Enabled => 1,
        TweakStatus::Mixed => 2,
    }
}

fn tweak_row(s: &TweakState, first_of_category: bool) -> PerfTweakRow {
    let d = &s.definition;
    PerfTweakRow {
        category: if first_of_category { d.category.to_uppercase().into() } else { SharedString::new() },
        name: d.name.as_str().into(),
        changes: d.what_it_changes.as_str().into(),
        benefit: d.potential_benefit.as_str().into(),
        downside: d.potential_downside.as_str().into(),
        status: status_code(s.status),
        admin: d.requires_elevation(),
        restart: d.requires_restart,
        moderate: d.risk == TweakRisk::Moderate,
    }
}

fn info_model(rows: Vec<(String, String)>) -> ModelRc<PerfInfoRow> {
    ModelRc::new(VecModel::from(rows.into_iter().map(|(l, v)| PerfInfoRow { label: l.into(), value: v.into() }).collect::<Vec<_>>()))
}

fn floats(series: &VecDeque<f64>) -> ModelRc<f32> {
    ModelRc::new(VecModel::from(series.iter().map(|v| *v as f32).collect::<Vec<_>>()))
}

struct Page {
    shell: Rc<Shell>,
    live: Arc<Mutex<Live>>,
    staleness: Timer,
    tweaks: Vec<TweakState>,
    tweak_model: Rc<VecModel<PerfTweakRow>>,
    busy: bool,
    profiles: Vec<LaunchProfile>,
    selected: Option<usize>,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGE.with(|p| p.borrow_mut().as_mut().map(f))
}

fn ui() -> Option<MainWindow> {
    with(|p| p.shell.ui.upgrade()).flatten()
}

fn state(ui: &MainWindow) -> PerformanceState<'_> {
    ui.global::<PerformanceState>()
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let live: Arc<Mutex<Live>> = Arc::default();
    let on_screen = Arc::new(AtomicBool::new(false));
    let tweak_model = Rc::new(VecModel::default());
    let g = state(ui);
    g.set_tweaks(ModelRc::from(tweak_model.clone()));
    g.set_power_plan_options(ModelRc::new(VecModel::from(PowerPlanKind::ALL.iter().map(|k| SharedString::from(k.name())).collect::<Vec<_>>())));
    g.set_priority_options(ModelRc::new(VecModel::from(ProcessPriorityLevel::ALL.iter().map(|k| SharedString::from(k.name())).collect::<Vec<_>>())));
    g.set_explanations(ModelRc::new(VecModel::from(
        setting_explanations::ALL
            .iter()
            .map(|e| PerfExplanation {
                title: e.title.into(),
                changes: e.what_it_changes.into(),
                benefit: e.potential_benefit.into(),
                downside: e.potential_downside.into(),
                restart: e.requires_restart,
                admin: e.requires_administrator,
            })
            .collect::<Vec<_>>(),
    )));

    // The monitors call back on their own threads for the life of the process; the page is told
    // only while it is on screen (the hardware monitor itself runs only while the window shows).
    {
        let (live, on_screen, weak) = (live.clone(), on_screen.clone(), ui.as_weak());
        shell.ctx.hardware.add_metrics_handler(Box::new(move |m| {
            {
                let mut l = live.lock().unwrap_or_else(|e| e.into_inner());
                let r = load_readout(m);
                append(&mut l.cpu, r.cpu);
                append(&mut l.gpu, r.gpu);
                append(&mut l.ram, r.ram);
                l.latest = Some(*m);
            }
            if on_screen.load(Ordering::SeqCst) {
                let _ = weak.upgrade_in_event_loop(|ui| show_load(&ui));
            }
        }));
    }
    {
        let (live, on_screen, weak) = (live.clone(), on_screen.clone(), ui.as_weak());
        shell.ctx.network.add_sample_handler(Box::new(move |sample| {
            live.lock().unwrap_or_else(|e| e.into_inner()).network = Some((network_text(sample), Instant::now()));
            if on_screen.load(Ordering::SeqCst) {
                let _ = weak.upgrade_in_event_loop(|_| show_network());
            }
        }));
    }

    PAGE.with(|p| {
        *p.borrow_mut() = Some(Page {
            shell: shell.clone(),
            live,
            staleness: Timer::default(),
            tweaks: Vec::new(),
            tweak_model,
            busy: false,
            profiles: Vec::new(),
            selected: None,
        })
    });

    g.on_refresh_system(refresh_system);
    g.on_reload_tweaks(reload_tweaks);
    g.on_toggle_tweak(|i| toggle_tweak(i as usize));
    g.on_disable_all_tweaks(disable_all_tweaks);
    g.on_session_game_bar_changed(|on| persist_session_tweak(move |s| AppSettings { session_tweak_game_bar_off: on, ..s }));
    g.on_session_fse_changed(|on| persist_session_tweak(move |s| AppSettings { session_tweak_fse_off: on, ..s }));
    g.on_select_profile(|i| select_profile(Some(i as usize)));
    g.on_save_profile(save_profile);
    g.on_delete_profile(delete_profile);
    g.on_export_profile(export_profile);
    g.on_import_profile(import_profile);

    let weak = ui.as_weak();
    shell.on_page_shown("PERFORMANCE", move |shown| {
        on_screen.store(shown, Ordering::SeqCst);
        if let Some(ui) = weak.upgrade() {
            state(&ui).set_on_screen(shown);
        }
        if shown {
            show_load_now();
            show_network();
            initialize();
        } else {
            with(|p| p.staleness.stop());
        }
    });
}

fn show_load_now() {
    if let Some(ui) = ui() {
        show_load(&ui);
    }
}

fn show_load(ui: &MainWindow) {
    let Some(live) = with(|p| p.live.clone()) else { return };
    let l = live.lock().unwrap_or_else(|e| e.into_inner());
    let g = state(ui);
    if let Some(m) = l.latest {
        let r = load_readout(&m);
        g.set_cpu_percent(r.cpu as f32);
        g.set_gpu_percent(r.gpu as f32);
        g.set_ram_percent(r.ram as f32);
        g.set_cpu_text(r.cpu_text.into());
        g.set_gpu_text(r.gpu_text.into());
        g.set_ram_text(r.ram_text.into());
        g.set_gpu_temp_text(r.gpu_temp_text.into());
        g.set_game_load_text(r.game_load_text.into());
    }
    g.set_cpu_history(floats(&l.cpu));
    g.set_gpu_history(floats(&l.gpu));
    g.set_ram_history(floats(&l.ram));
}

/// The network line, and the 2 s check that puts the idle text back once samples stop.
fn show_network() {
    let Some(win) = ui() else { return };
    let Some(live) = with(|p| p.live.clone()) else { return };
    let current = live.lock().unwrap_or_else(|e| e.into_inner()).network.clone();
    let fresh = current.filter(|(_, at)| at.elapsed() <= NETWORK_STALENESS);
    state(&win).set_network_status(fresh.as_ref().map_or(NETWORK_IDLE_TEXT, |(t, _)| t.as_str()).into());
    if fresh.is_some() {
        with(|p| {
            if !p.staleness.running() {
                p.staleness.start(TimerMode::Repeated, Duration::from_secs(2), || {
                    let stale = with(|p| p.live.lock().unwrap_or_else(|e| e.into_inner()).network.as_ref().is_none_or(|(_, at)| at.elapsed() > NETWORK_STALENESS));
                    if stale == Some(true) {
                        if let Some(win) = ui() {
                            state(&win).set_network_status(NETWORK_IDLE_TEXT.into());
                        }
                        with(|p| p.staleness.stop());
                    }
                });
            }
        });
    }
}

/// InitializeAsync: what the page shows, read again each time it opens.
fn initialize() {
    refresh_system();
    reload_profiles(|_| {});
    reload_tweaks();
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| ctx.settings.get(),
        |ui, s| {
            let g = state(ui);
            g.set_session_game_bar_off(s.session_tweak_game_bar_off);
            g.set_session_fse_off(s.session_tweak_fse_off);
        },
    );
}

// ---- hardware, virtualization, monitors -----------------------------------------------------

fn refresh_system() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| {
            let inventory = ctx.system_info.inventory();
            (inventory, ctx.settings.get().display_overrides)
        },
        |ui, (inventory, overrides)| {
            let inventory = match inventory {
                Ok(i) => i,
                Err(e) => return tracing::warn!(error = %e, "Reading the hardware inventory failed"),
            };
            let g = state(ui);
            set_if_changed(&g.get_hardware_rows(), hardware_rows(&inventory), |rows| g.set_hardware_rows(info_model(rows)));
            set_if_changed(&g.get_virtualization_rows(), virtualization_rows(&inventory), |rows| g.set_virtualization_rows(info_model(rows)));
            let displays: Vec<PerfMonitorRow> = inventory
                .displays
                .iter()
                .map(|d| PerfMonitorRow {
                    device: d.device_name.as_str().into(),
                    name: crate::status::custom_name(d, &overrides).unwrap_or_else(|| d.friendly_name.clone()).into(),
                    mode: d.current_mode.to_string().into(),
                })
                .collect();
            if g.get_displays().iter().collect::<Vec<_>>() != displays {
                g.set_displays(ModelRc::new(VecModel::from(displays)));
            }
        },
    );
}

/// BoundRows.Replace: a list that reads back the same is left alone.
fn set_if_changed(current: &ModelRc<PerfInfoRow>, rows: Vec<(String, String)>, set: impl FnOnce(Vec<(String, String)>)) {
    let same = current.row_count() == rows.len() && current.iter().zip(&rows).all(|(a, (l, v))| a.label == l.as_str() && a.value == v.as_str());
    if !same {
        set(rows);
    }
}

// ---- session tweaks -------------------------------------------------------------------------

/// Each switch saves its own value only.
fn persist_session_tweak(change: impl FnOnce(AppSettings) -> AppSettings + Send + 'static) {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        move |ctx| ctx.settings.update(change).err(),
        |ui, error| {
            if let Some(e) = error {
                state(ui).set_tweaks_status(format!("That switch could not be saved: {e}").into());
            }
        },
    );
}

// ---- Windows tweaks -------------------------------------------------------------------------

fn reload_tweaks() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| ctx.tweaks.states(),
        |ui, states| match states {
            Ok(states) => with(|p| p.show_tweaks(grouped(states))).unwrap_or_default(),
            Err(e) => {
                tracing::error!(error = %e, "Reading tweak states failed");
                state(ui).set_tweaks_status("Could not read the current tweak states. See the log on the Debug page.".into());
            }
        },
    );
}

impl Page {
    /// The same tweaks as listed get their states only: new rows would close every row the user
    /// had opened to read.
    fn show_tweaks(&mut self, states: Vec<TweakState>) {
        let same = self.tweaks.len() == states.len() && self.tweaks.iter().zip(&states).all(|(a, b)| a.definition.id == b.definition.id);
        if same {
            for (i, s) in states.iter().enumerate() {
                self.set_status(i, s.status);
            }
            return;
        }
        let rows: Vec<PerfTweakRow> =
            states.iter().enumerate().map(|(i, s)| tweak_row(s, i == 0 || states[i - 1].definition.category != s.definition.category)).collect();
        self.tweak_model.set_vec(rows);
        self.tweaks = states;
    }

    fn set_status(&mut self, i: usize, status: TweakStatus) {
        let Some(t) = self.tweaks.get_mut(i) else { return };
        t.status = status;
        if let Some(mut row) = self.tweak_model.row_data(i)
            && row.status != status_code(status)
        {
            row.status = status_code(status);
            self.tweak_model.set_row_data(i, row);
        }
    }

    fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        if let Some(ui) = self.shell.ui.upgrade() {
            state(&ui).set_tweaks_busy(busy);
        }
    }
}

fn toggle_tweak(i: usize) {
    let Some(Some((shell, id, name, restart, enable))) = with(|p| {
        if p.busy {
            return None;
        }
        let t = p.tweaks.get(i)?.clone();
        p.set_busy(true);
        Some((p.shell.clone(), t.definition.id.clone(), t.definition.name.clone(), t.definition.requires_restart, t.status == TweakStatus::Disabled))
    }) else {
        return;
    };
    shell.background(
        move |ctx| ctx.tweaks.set_enabled(&id, enable).map_err(|e| (friendly(&e), e.to_string(), id)),
        move |ui, result| {
            let message = match result {
                Ok(s) => {
                    with(|p| p.set_status(i, s.status));
                    toggled_message(&name, enable, restart)
                }
                Err((Some(friendly), _, _)) => friendly,
                Err((None, e, id)) => {
                    tracing::error!(error = %e, tweak = %id, "Toggling tweak {id} failed");
                    "The tweak change failed. See the log on the Debug page.".into()
                }
            };
            state(ui).set_tweaks_status(message.into());
            with(|p| p.set_busy(false));
        },
    );
}

fn disable_all_tweaks() {
    let Some(Some((shell, targets))) = with(|p| {
        if p.busy {
            return None;
        }
        p.set_busy(true);
        let targets: Vec<(usize, String)> = p
            .tweaks
            .iter()
            .enumerate()
            .filter(|(_, t)| matches!(t.status, TweakStatus::Enabled | TweakStatus::Mixed))
            .map(|(i, t)| (i, t.definition.id.clone()))
            .collect();
        Some((p.shell.clone(), targets))
    }) else {
        return;
    };
    shell.background(
        move |ctx| {
            let mut done = Vec::new();
            for (i, id) in targets {
                match ctx.tweaks.set_enabled(&id, false) {
                    Ok(s) => done.push((i, s.status)),
                    Err(e) => return (done, Some((friendly(&e), e.to_string()))),
                }
            }
            (done, None)
        },
        |ui, (done, error)| {
            with(|p| done.iter().for_each(|(i, s)| p.set_status(*i, *s)));
            let message = match error {
                None => reverted_message(done.len()),
                Some((Some(friendly), _)) => friendly,
                Some((None, e)) => {
                    tracing::error!(error = %e, "Disabling all tweaks failed");
                    "Reverting tweaks failed part-way. See the log on the Debug page.".into()
                }
            };
            state(ui).set_tweaks_status(message.into());
            with(|p| p.set_busy(false));
        },
    );
}

// ---- profiles -------------------------------------------------------------------------------

/// The profile list; an unchanged one is left alone, so opening the page keeps the selection and
/// whatever was being typed. `then` runs after, with the list.
fn reload_profiles(then: impl FnOnce(&[LaunchProfile]) + Send + 'static) {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| ctx.profiles.profiles(),
        move |ui, profiles| {
            let profiles = match profiles {
                Ok(p) => p,
                Err(e) => return tracing::warn!(error = %e, "Reading the profiles failed"),
            };
            let changed = with(|p| {
                let changed = p.profiles != profiles;
                if changed {
                    p.profiles = profiles.clone();
                    p.selected = None;
                    let rows: Vec<PerfProfileRow> =
                        profiles.iter().map(|x| PerfProfileRow { name: x.name.as_str().into(), description: x.description.as_str().into() }).collect();
                    state(ui).set_profiles(ModelRc::new(VecModel::from(rows)));
                    state(ui).set_selected_profile(-1);
                }
                changed || p.selected.is_none()
            });
            if changed == Some(true) {
                select_profile((!profiles.is_empty()).then_some(0));
            }
            then(&profiles);
        },
    );
}

/// OnSelectedProfileChanged: the editor shows the profile picked.
fn select_profile(index: Option<usize>) {
    let Some(Some((ui, profile))) = with(|p| {
        let profile = p.profiles.get(index?)?.clone();
        p.selected = index;
        Some((p.shell.ui.upgrade()?, profile))
    }) else {
        return;
    };
    let g = state(&ui);
    g.set_selected_profile(index.map_or(-1, |i| i as i32));
    g.set_edit_name(if profile.is_built_in { format!("{} (copy)", profile.name) } else { profile.name.clone() }.into());
    g.set_edit_power_plan(PowerPlanKind::ALL.iter().position(|k| *k == profile.performance.power_plan).unwrap_or(0) as i32);
    g.set_edit_priority(ProcessPriorityLevel::ALL.iter().position(|k| *k == profile.performance.priority).unwrap_or(0) as i32);
    g.set_edit_throttling(profile.performance.disable_power_throttling);
    g.set_edit_cleanup(profile.performance.cleanup_process_names.join(", ").into());
    g.set_editor_status(if profile.is_built_in { "Built-in profile. Saving creates a copy under the new name." } else { "" }.into());
}

fn select_named(name: &str) {
    let index = with(|p| p.profiles.iter().position(|x| x.name == name)).flatten();
    select_profile(index.or(Some(0)));
}

fn set_editor_status(text: &str) {
    if let Some(ui) = ui() {
        state(&ui).set_editor_status(text.into());
    }
}

/// The editor's fields as a profile (SaveProfileAsync).
pub fn edited_profile(name: &str, power_plan: i32, priority: i32, throttling: bool, cleanup: &str) -> LaunchProfile {
    LaunchProfile {
        name: name.trim().to_string(),
        performance: PerformanceProfile {
            power_plan: PowerPlanKind::ALL.get(power_plan.max(0) as usize).copied().unwrap_or(PowerPlanKind::Unchanged),
            priority: ProcessPriorityLevel::ALL.get(priority.max(0) as usize).copied().unwrap_or(ProcessPriorityLevel::Unchanged),
            disable_power_throttling: throttling,
            cleanup_process_names: cleanup.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
            ..Default::default()
        },
        ..LaunchProfile::named("")
    }
}

fn save_profile() {
    let Some(ui) = ui() else { return };
    let g = state(&ui);
    let profile = edited_profile(&g.get_edit_name(), g.get_edit_power_plan(), g.get_edit_priority(), g.get_edit_throttling(), &g.get_edit_cleanup());
    if profile.name.is_empty() {
        return set_editor_status("Give the profile a name first.");
    }
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let name = profile.name.clone();
    shell.background(
        move |ctx| ctx.profiles.save_profile(profile),
        move |_, result| match result {
            Ok(()) => reload_profiles(move |_| {
                select_named(&name);
                set_editor_status(&format!("Saved '{name}'."));
            }),
            Err(e) => set_editor_status(&e.to_string()),
        },
    );
}

fn delete_profile() {
    let Some((shell, selected)) = with(|p| (p.shell.clone(), p.selected.and_then(|i| p.profiles.get(i).cloned()))) else { return };
    let Some(profile) = selected.filter(|p| !p.is_built_in) else {
        return set_editor_status("Built-in profiles cannot be deleted.");
    };
    shell.background(
        move |ctx| ctx.profiles.delete_profile(&profile.name),
        |_, result| match result {
            Ok(()) => reload_profiles(|_| {
                select_profile(Some(0));
                set_editor_status("Profile deleted.");
            }),
            Err(e) => set_editor_status(&e.to_string()),
        },
    );
}

fn export_profile() {
    let Some((shell, Some(profile))) = with(|p| (p.shell.clone(), p.selected.and_then(|i| p.profiles.get(i).cloned()))) else { return };
    let owner = shell.ui.upgrade().and_then(|ui| crate::win::hwnd_of(ui.window()));
    // The dialog runs its own message loop: no page state may be borrowed across it.
    let Some(path) = crate::win::save_file_dialog(owner, &format!("{}.json", profile.name), &[("Optima profile (*.json)", "*.json")]) else { return };
    shell.background(
        move |ctx| ctx.profiles.export_profile(&profile.name, &path).map(|()| path),
        |_, result| match result {
            Ok(path) => set_editor_status(&format!("Exported to {}.", path.display())),
            Err(e) => set_editor_status(&format!("Could not write the export: {e}")),
        },
    );
}

fn import_profile() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let owner = shell.ui.upgrade().and_then(|ui| crate::win::hwnd_of(ui.window()));
    let Some(path) = crate::win::open_file_dialog(owner, &[("Optima profile (*.json)", "*.json"), ("All files", "*.*")]) else { return };
    shell.background(
        move |ctx| ctx.profiles.import_profile(&path),
        |_, result| match result {
            Ok(imported) => reload_profiles(move |_| {
                select_named(&imported.name);
                set_editor_status(&format!("Imported '{}'.", imported.name));
            }),
            Err(e) => {
                tracing::warn!(error = %e, "Profile import failed");
                set_editor_status("That file is not a valid profile.");
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use optima_core::models::{GpuInfo, GpuVendor, TweakDefinition};

    #[test]
    fn a_reading_reads_as_the_tiles_and_the_tag() {
        let m = HardwareMetrics {
            cpu_utilization_percent: 12.4,
            gpu_utilization_percent: 55.6,
            ram_used_bytes: 8 * 1024 * 1024 * 1024 + 512 * 1024 * 1024,
            ram_total_bytes: 16 * 1024 * 1024 * 1024,
            gpu_temperature_celsius: Some(61.2),
            game_cpu_percent: 7.0,
            game_ram_bytes: 3 * 1024 * 1024 * 1024 / 2,
            ..Default::default()
        };
        let r = load_readout(&m);
        assert_eq!((r.cpu_text.as_str(), r.gpu_text.as_str(), r.ram_text.as_str()), ("12%", "56%", "8.5 / 16 GB"));
        assert!((r.ram - 53.125).abs() < 1e-9);
        assert_eq!(r.gpu_temp_text, "61°C");
        assert_eq!(r.game_load_text, "game cpu 7% · game ram 1.5 GB");

        let idle = load_readout(&HardwareMetrics::default());
        assert_eq!((idle.ram, idle.gpu_temp_text.as_str(), idle.game_load_text.as_str()), (0.0, "not available", ""));
    }

    #[test]
    fn the_history_keeps_two_minutes() {
        let mut s = VecDeque::new();
        for i in 0..130 {
            append(&mut s, i as f64);
        }
        assert_eq!((s.len(), s.front().copied()), (HISTORY_LENGTH, Some(10.0)));
    }

    #[test]
    fn the_network_line_names_the_target_or_the_reference_host() {
        let game = NetworkQualitySample { ping_ms: 41.6, jitter_ms: 2.34, packet_loss_pct: 0.0, target: "34.1.2.3".into(), is_reference_host: false };
        assert_eq!(network_text(&game), "42 ms · 2.3 ms jitter · 0.0% loss · 34.1.2.3");
        let reference = NetworkQualitySample { is_reference_host: true, ..game };
        assert_eq!(network_text(&reference), "42 ms · 2.3 ms jitter · 0.0% loss [ REF HOST ] link quality");
    }

    #[test]
    fn the_inventory_reads_as_rows() {
        let inventory = SystemInventory {
            cpu_name: "Ryzen 7".into(),
            cpu_cores: 8,
            cpu_threads: 16,
            gpus: vec![
                GpuInfo { name: "RTX 4070".into(), driver_version: "566.36".into(), vram_bytes: 12 * 1024 * 1024 * 1024, vendor: GpuVendor::Nvidia },
                GpuInfo { name: "Basic".into(), driver_version: "1.0".into(), vram_bytes: 0, vendor: GpuVendor::Unknown },
            ],
            total_ram_bytes: 32 * 1024 * 1024 * 1024,
            windows_version: "Windows 10 19044".into(),
            ..Default::default()
        };
        let rows = hardware_rows(&inventory);
        assert_eq!(rows[0], ("CPU".into(), "Ryzen 7 (8C/16T)".into()));
        assert_eq!(rows[1], ("GPU (Nvidia)".into(), "RTX 4070, driver 566.36, 12 GB VRAM".into()));
        assert_eq!(rows[2], ("GPU (Unknown)".into(), "Basic, driver 1.0".into()));
        assert_eq!(rows[3], ("RAM".into(), "32 GB".into()));
        assert_eq!(rows[4], ("Windows".into(), "Windows 10 19044".into()));
        let v = virtualization_rows(&inventory);
        assert_eq!(v.len(), 5);
        assert_eq!(v[0], ("Firmware virtualization".into(), "Unknown".into()));
        assert_eq!((tri(Some(true)), tri(Some(false))), ("Enabled", "Disabled"));
    }

    #[test]
    fn tweaks_group_by_category_in_first_seen_order() {
        let t = |id: &str, category: &str| TweakState {
            definition: TweakDefinition { id: id.into(), category: category.into(), ..optima_core::models::tweak_catalog::all()[0].clone() },
            status: TweakStatus::Disabled,
        };
        let ids: Vec<String> = grouped(vec![t("a", "Input"), t("b", "Network"), t("c", "Input")]).into_iter().map(|s| s.definition.id).collect();
        assert_eq!(ids, ["a", "c", "b"]);
    }

    #[test]
    fn tweak_messages_say_what_happened() {
        assert_eq!(toggled_message("HPET", true, true), "'HPET' enabled. Takes full effect after a Windows restart.");
        assert_eq!(toggled_message("HPET", true, false), "'HPET' enabled.");
        assert_eq!(toggled_message("HPET", false, true), "'HPET' disabled; original values restored.");
        assert_eq!(reverted_message(0), "No tweaks are enabled.");
        assert_eq!(reverted_message(2), "Reverted 2 tweak(s) to original values.");
        let e = Error::optima(optima_core::error::UserFriendlyError::new("X", "Needs admin.", "", &["Accept the prompt"]));
        assert_eq!(friendly(&e).as_deref(), Some("Needs admin. Accept the prompt"));
        assert_eq!(friendly(&Error::other("io")), None);
    }

    #[test]
    fn the_editor_makes_a_profile() {
        let p = edited_profile("  Mine ", 2, 3, true, "Discord, , SteamWebHelper ,");
        assert_eq!(p.name, "Mine");
        assert_eq!(p.performance.power_plan, PowerPlanKind::HighPerformance);
        assert_eq!(p.performance.priority, ProcessPriorityLevel::High);
        assert!(p.performance.disable_power_throttling && !p.is_built_in);
        assert_eq!(p.performance.cleanup_process_names, ["Discord", "SteamWebHelper"]);
    }
}
