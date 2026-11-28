//! PLAY (Views/PlayView.xaml, ViewModels/PlayViewModel.cs) and the 5-step Critical Ops on PC setup
//! guide (Views/PlayGuideWindow.xaml, ViewModels/PlayGuideViewModel.cs).
use std::cell::RefCell;
use std::fs;
use std::rc::Rc;
use std::time::{Duration, Instant};

use optima_core::error::Cancel;
use optima_core::health::clock::{at_offset, wall};
use optima_core::json::{Stamp, unix_ticks_now};
use optima_core::launch::{LaunchPhase, LaunchProgress, LaunchStepList, StepState};
use optima_core::models::{AppSettings, LaunchKind, LaunchProfile, VirtualizationState};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::context::AppContext;
use crate::dialogs;
use crate::services::{FirstRunFix, ReadinessReport};
use crate::shell::Shell;
use crate::{Dialogs, MainWindow, NoticeRow, PlayGuideDialog, PlayGuideStepRow, PlayState, ProfileChip, Shell as ShellGlobal, StepRow};

const DEFAULT_STEP_TITLES: [(&str, &str); 5] = [
    ("Launcher resolved", "checking the install"),
    ("Profile applied", "power plan, priority, throttling"),
    ("Virtual display", "on before the game starts"),
    ("Game running", "waiting for the game window"),
    ("Restore on exit", "pending"),
];

const BETA_OPT_IN_URL: &str = "https://play.google.com/apps/testing/com.criticalforceentertainment.criticalops";
const GPG_DOWNLOAD_PAGE: &str = "https://play.google.com/googleplaygames";

struct GuideStepDef {
    number: &'static str,
    title: &'static str,
    subtitle: &'static str,
    body: &'static str,
    action_label: &'static str,
}

const GUIDE_STEPS: [GuideStepDef; 5] = [
    GuideStepDef {
        number: "01",
        title: "Enable virtualization in BIOS",
        subtitle: "hardware switch — no software can flip this for you",
        body: "Critical Ops on PC runs inside Google Play Games' Android emulator, and the emulator needs CPU virtualization. Restart the PC and press the BIOS key during boot — usually Del or F2, sometimes F10 or Esc. Look under CPU Configuration, Advanced or Security for Intel Virtualization Technology (VT-x) or AMD-V / SVM Mode, set it to Enabled, then save and exit.",
        action_label: "none — this one is in your BIOS",
    },
    GuideStepDef {
        number: "02",
        title: "Turn on the Windows hypervisor",
        subtitle: "one administrator prompt · restart afterwards",
        body: "Windows needs its hypervisor features on top of the firmware switch: Virtual Machine Platform and Windows Hypervisor Platform. On Pro/Enterprise this is the Hyper-V feature set; Home gets the same underlying features. Press the button and Optima asks Windows to enable them through its elevated helper, then offers the restart.",
        action_label: "enable the Windows features",
    },
    GuideStepDef {
        number: "03",
        title: "Join the Critical Ops beta",
        subtitle: "google account · the same one everywhere",
        body: "The PC release is limited to beta testers. Open the official testing link in your browser, sign in with the Google account you also plan to use on the PC, and press Become a tester. If you sign up on your phone, remember the phone's game switches to beta servers too — that is expected.",
        action_label: "open the beta opt-in page",
    },
    GuideStepDef {
        number: "04",
        title: "Install Google Play Games + Critical Ops",
        subtitle: "the official installer · then the game from inside it",
        body: "Download Google Play Games for PC from Google's page, install it, and sign in with the same Google account from the beta step. Search for Critical Ops inside the app and install it. This is the part Optima can check automatically: it looks for the platform, its protocol handler, and the game itself.",
        action_label: "open the Google Play Games download page",
    },
    GuideStepDef {
        number: "05",
        title: "Play",
        subtitle: "launch from Optima or from the platform",
        body: "Everything is in place. Launch the game straight from the Play tab with your chosen profile — Optima applies the performance profile, switches the virtual display on before the game starts, and restores everything when you quit. Sign in with Google or Facebook to recover your progress; Apple ID / Game Center do not exist on PC.",
        action_label: "close the guide and play",
    },
];

struct GuideStepState {
    state: i32, // 0 pending, 1 running, 2 pass, 3 warn, 4 fail
    detail: String,
}

struct GuideData {
    steps: Vec<GuideStepState>,
    current: usize,
    scanning: bool,
    fixing: bool,
    beta_confirmed: bool,
}

impl Default for GuideData {
    fn default() -> Self {
        Self {
            steps: (0..GUIDE_STEPS.len()).map(|_| GuideStepState { state: 0, detail: "Not checked yet.".into() }).collect(),
            current: 0,
            scanning: false,
            fixing: false,
            beta_confirmed: false,
        }
    }
}

struct Page {
    shell: Rc<Shell>,
    profiles: Vec<LaunchProfile>,
    selected: Option<LaunchProfile>,
    active: bool,
    step_list: LaunchStepList,
    session_cancel: Option<Cancel>,
    started_at: Option<Instant>,
    elapsed_timer: Timer,
    guide: GuideData,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGE.with(|p| p.borrow_mut().as_mut().map(f))
}

fn window() -> Option<MainWindow> {
    with(|p| p.shell.ui.upgrade()).flatten()
}

fn state(ui: &MainWindow) -> PlayState<'_> {
    ui.global::<PlayState>()
}

pub fn format_elapsed(elapsed: Duration) -> (String, String) {
    let secs = elapsed.as_secs();
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let total_m = secs / 60;
    (format!("{h:02}:{m:02}:{s:02}"), format!("RUNNING {total_m:02}:{s:02}"))
}

pub fn profile_summary(profile: &LaunchProfile, settings: Option<&AppSettings>) -> String {
    let display = match settings {
        Some(s) if s.virtual_display_enabled.is_some() => s.effective_display(),
        _ => profile.display.clone(),
    };
    if display.virtual_display {
        format!("{} virtual display · {} power plan · restored on exit", display.mode(), profile.performance.power_plan.name())
    } else {
        format!("Your own screen · {} power plan · restored on exit", profile.performance.power_plan.name())
    }
}

fn step_state_code(s: StepState) -> i32 {
    match s {
        StepState::Todo => 0,
        StepState::Live => 1,
        StepState::Done => 2,
        StepState::Skipped => 3,
        StepState::Failed => 4,
    }
}

fn progress_for_phase(phase: LaunchPhase, current: f32) -> f32 {
    match phase {
        LaunchPhase::Validating => 0.12,
        LaunchPhase::ApplyingPerformanceProfile => 0.30,
        LaunchPhase::StartingPlatform => 0.50,
        LaunchPhase::WaitingForGame => 0.66,
        LaunchPhase::ConfiguringDisplay => 0.80,
        LaunchPhase::Monitoring => 0.90,
        LaunchPhase::Restoring => 0.96,
        LaunchPhase::Completed => 1.0,
        _ => current,
    }
}

fn format_duration_short(seconds: f64) -> String {
    let secs = seconds.max(0.0).round() as u64;
    let m = secs / 60;
    let s = secs % 60;
    if m >= 60 { format!("{}h {:02}m", m / 60, m % 60) } else { format!("{m}m {s:02}s") }
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    PAGE.with(|p| {
        *p.borrow_mut() = Some(Page {
            shell: shell.clone(),
            profiles: Vec::new(),
            selected: None,
            active: false,
            step_list: LaunchStepList::new(),
            session_cancel: None,
            started_at: None,
            elapsed_timer: Timer::default(),
            guide: GuideData::default(),
        });
    });

    let g = state(ui);
    g.on_play(|| start_play(false));
    g.on_cancel(cancel_session);
    g.on_kill_game(kill_game);
    g.on_open_guide(open_guide);
    g.on_select_profile(|name| select_profile_by_name(&name));
    g.on_dismiss_crash(dismiss_crash);

    // Wire shell's global kill switch (Ctrl+Alt+K / tray TERMINATE PROCESS) to PLAY's kill handler.
    *shell.kill_game.borrow_mut() = Some(Rc::new(kill_game));

    // Wire crash auto-relaunch hook so an unattended relaunch runs through PLAY's step UI.
    {
        let weak = ui.as_weak();
        let orch = shell.ctx.orchestrator.clone();
        *shell.ctx.relaunch.lock().unwrap() = Some(Box::new(move |profile: &LaunchProfile| {
            let profile = profile.clone();
            for _ in 0..60 {
                if !orch.is_session_active() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            let _ = weak.upgrade_in_event_loop(move |_| relaunch_after_crash(profile));
        }));
    }

    // Progress updates from LaunchOrchestrator (both PLAY and watch-mode sessions).
    {
        let weak = ui.as_weak();
        shell.ctx.orchestrator.add_progress_handler(Box::new(move |progress: &LaunchProgress| {
            let progress = progress.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| apply_progress(&ui, &progress));
        }));
    }

    // Recompute profile summary when virtual display choice or profiles change.
    {
        let weak = ui.as_weak();
        shell.ctx.settings.on_changed(move |s| {
            let s = s.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| update_summary(&ui, Some(&s)));
        });
    }

    // Refresh crash banner whenever CrashSentinel writes a new bundle.
    {
        let weak = ui.as_weak();
        shell.ctx.crash_sentinel.add_bundle_handler(Box::new(move |_| {
            let _ = weak.upgrade_in_event_loop(|_| refresh_crash_banner());
        }));
    }

    install_guide(ui, shell);

    // Load profiles and crash banner immediately so HOME's LAUNCH card is populated on first paint.
    load_profiles();
    refresh_crash_banner();

    let weak = ui.as_weak();
    shell.on_page_shown("PLAY", move |shown| {
        if let Some(ui) = weak.upgrade() {
            state(&ui).set_on_screen(shown);
        }
        if shown {
            load_profiles();
            refresh_crash_banner();
        }
    });
}

fn load_profiles() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| {
            let profiles = ctx.profiles.profiles().unwrap_or_default();
            let settings = ctx.settings.get();
            (profiles, settings)
        },
        |ui, (profiles, settings)| {
            let selected = profiles
                .iter()
                .find(|p| optima_core::text::eq_ignore_case(&p.name, &settings.selected_profile_name))
                .or_else(|| profiles.first())
                .cloned();
            with(|p| {
                p.profiles = profiles;
                p.selected = selected;
            });
            sync_profiles_ui(ui, Some(&settings));
        },
    );
}

fn sync_profiles_ui(ui: &MainWindow, settings: Option<&AppSettings>) {
    let Some((chips, selected_name, summary)) = with(|p| {
        let sel_name = p.selected.as_ref().map(|s| s.name.clone()).unwrap_or_default();
        let chips: Vec<ProfileChip> = p
            .profiles
            .iter()
            .map(|pr| ProfileChip { name: pr.name.clone().into(), selected: optima_core::text::eq_ignore_case(&pr.name, &sel_name) })
            .collect();
        let summary = p.selected.as_ref().map(|pr| profile_summary(pr, settings)).unwrap_or_default();
        (chips, sel_name, summary)
    }) else {
        return;
    };
    let g = state(ui);
    g.set_profiles(ModelRc::new(VecModel::from(chips)));
    g.set_selected_name(selected_name.into());
    g.set_summary(summary.into());
}

fn update_summary(ui: &MainWindow, settings: Option<&AppSettings>) {
    let Some(summary) = with(|p| p.selected.as_ref().map(|pr| profile_summary(pr, settings)).unwrap_or_default()) else { return };
    state(ui).set_summary(summary.into());
}

fn select_profile_by_name(name: &str) {
    let Some(ui) = window() else { return };
    let picked = with(|p| {
        if p.active {
            return None;
        }
        let found = p.profiles.iter().find(|pr| optima_core::text::eq_ignore_case(&pr.name, name)).cloned()?;
        p.selected = Some(found.clone());
        Some((p.shell.clone(), found.name))
    })
    .flatten();
    let Some((shell, chosen_name)) = picked else { return };
    let current = shell.ctx.settings.service.current();
    sync_profiles_ui(&ui, current.as_ref());
    let ctx = shell.ctx.clone();
    std::thread::spawn(move || {
        let _ = ctx.settings.update(|s| AppSettings { selected_profile_name: chosen_name, ..s });
    });
}

// ---------------------------------------------------------------- crash banner

struct CrashBannerData {
    visible: bool,
    name: String,
    time: String,
    text: String,
}

fn read_crash_banner(ctx: &AppContext) -> CrashBannerData {
    let seen = ctx.settings.get().last_crash_seen_at.and_then(|s| s.unix_ticks());
    let dir = &ctx.paths.crashes_directory;
    let mut folders: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    folders.sort();
    let Some(newest) = folders.last() else {
        return CrashBannerData { visible: false, name: String::new(), time: String::new(), text: String::new() };
    };
    let name = newest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let modified_ticks = fs::metadata(newest)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| (d.as_nanos() / 100) as i64)
        .unwrap_or(0);
    let visible = seen.is_none_or(|s| modified_ticks > s);
    let stamp = at_offset(modified_ticks, crate::win::local_offset(modified_ticks));
    let w = wall(&stamp);
    let time = format!("{} {}", w.date, &w.time[..5.min(w.time.len())]);
    CrashBannerData {
        visible,
        name,
        time,
        text: "Critical Ops ended with failure markers in Google Play Games' logs. A crash bundle was saved with a timeline and the relevant log excerpt — export a redacted zip from the Crashes tab on the Debug page to share it.".into(),
    }
}

fn refresh_crash_banner() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| read_crash_banner(ctx),
        |ui, data| {
            let g = state(ui);
            g.set_crash_visible(data.visible);
            g.set_crash_name(data.name.into());
            g.set_crash_time(data.time.into());
            g.set_crash_text(data.text.into());
        },
    );
}

fn dismiss_crash() {
    if let Some(ui) = window() {
        state(&ui).set_crash_visible(false);
    }
    if let Some(shell) = with(|p| p.shell.clone()) {
        let ctx = shell.ctx.clone();
        std::thread::spawn(move || {
            let now = Stamp::from_unix_ticks(unix_ticks_now());
            let _ = ctx.settings.update(|s| AppSettings { last_crash_seen_at: Some(now), ..s });
        });
    }
}

// ---------------------------------------------------------------- launch pipeline

fn show_steps(ui: &MainWindow) {
    let Some(rows) = with(|p| {
        DEFAULT_STEP_TITLES
            .iter()
            .enumerate()
            .map(|(i, (title, default_detail))| StepRow {
                title: (*title).into(),
                detail: p.step_list.details()[i].as_deref().unwrap_or(default_detail).into(),
                state: step_state_code(p.step_list.states()[i]),
            })
            .collect::<Vec<_>>()
    }) else {
        return;
    };
    state(ui).set_steps(ModelRc::new(VecModel::from(rows)));
}

fn apply_progress(ui: &MainWindow, progress: &LaunchProgress) {
    let g = state(ui);
    g.set_phase_text(progress.message.clone().into());
    with(|p| p.step_list.apply(progress));
    show_steps(ui);
    let next = progress_for_phase(progress.phase, g.get_progress());
    g.set_progress(next);
}

fn relaunch_after_crash(profile: LaunchProfile) {
    let can = with(|p| {
        if p.active {
            return false;
        }
        let chosen = p.profiles.iter().find(|pr| optima_core::text::eq_ignore_case(&pr.name, &profile.name)).cloned().unwrap_or(profile);
        p.selected = Some(chosen);
        true
    })
    .unwrap_or(false);
    if !can {
        return;
    }
    if let Some(ui) = window() {
        let current = with(|p| p.shell.ctx.settings.service.current()).flatten();
        sync_profiles_ui(&ui, current.as_ref());
    }
    start_play(true);
}

fn start_play(unattended: bool) {
    let Some(ui) = window() else { return };
    if state(&ui).get_latency_scanning() {
        return;
    }
    let ready = with(|p| {
        if p.active {
            return None;
        }
        let profile = p.selected.clone()?;
        Some((p.shell.clone(), profile))
    })
    .flatten();
    let Some((shell, profile)) = ready else { return };

    let can_prompt_disclosure = !unattended
        && shell.status.detected_platform.lock().unwrap().is_some()
        && shell.status.detected_game.lock().unwrap().is_some()
        && !shell.ctx.orchestrator.is_session_active()
        && shell.ctx.shield.installed()
        && shell.ctx.shield.needs_disclosure();

    if can_prompt_disclosure {
        let shield = shell.ctx.shield.clone();
        dialogs::show("protected-play", move |ans| {
            if ans == 1
                && let Err(e) = shield.accept_disclosure()
            {
                tracing::warn!(error = %e, "Recording protected-play disclosure acceptance failed");
            }
            launch_session(profile, unattended);
        });
    } else {
        launch_session(profile, unattended);
    }
}

fn launch_session(profile: LaunchProfile, unattended: bool) {
    let Some(ui) = window() else { return };
    let cancel = Cancel::new();
    let Some(shell) = with(|p| {
        if p.active {
            return None;
        }
        p.active = true;
        p.step_list.reset();
        p.session_cancel = Some(cancel.clone());
        p.started_at = Some(Instant::now());
        Some(p.shell.clone())
    })
    .flatten() else {
        return;
    };

    let g = state(&ui);
    g.set_active(true);
    g.set_play_text("Running".into());
    g.set_progress(0.0);
    g.set_elapsed_text("00:00:00".into());
    g.set_has_last(false);
    g.set_has_error(false);
    g.set_warnings(ModelRc::new(VecModel::default()));
    show_steps(&ui);
    ui.global::<ShellGlobal>().set_session_tag("RUNNING 00:00".into());

    with(|p| {
        p.elapsed_timer.start(TimerMode::Repeated, Duration::from_secs(1), || {
            let Some(started) = with(|p| p.started_at).flatten() else { return };
            let (elapsed_text, tag) = format_elapsed(started.elapsed());
            if let Some(ui) = window() {
                state(&ui).set_elapsed_text(elapsed_text.into());
                ui.global::<ShellGlobal>().set_session_tag(tag.into());
            }
        });
    });

    let has_install = shell.status.detected_platform.lock().unwrap().is_some() && shell.status.detected_game.lock().unwrap().is_some();
    let cancel_bg = cancel.clone();

    shell.background(
        move |ctx| {
            if has_install && !ctx.orchestrator.is_session_active() {
                if !unattended
                    && let Some(cap) = &ctx.capture
                {
                    let cap = cap.clone();
                    std::thread::spawn(move || cap.ensure_helper());
                }
                let shield = ctx.shield.clone();
                let stop = ctx.stopping.clone();
                std::thread::spawn(move || {
                    let _ = shield.start("play", true, &stop);
                });
            }
            {
                let cleaner = ctx.standby_cleaner.clone();
                let stop = ctx.stopping.clone();
                std::thread::spawn(move || cleaner.sync(!unattended, &stop));
            }
            ctx.crash_relaunch.note_session_start(&profile);
            ctx.orchestrator.run_session(&profile, LaunchKind::Play, !unattended, &cancel_bg)
        },
        move |ui, result| {
            with(|p| {
                p.elapsed_timer.stop();
                p.active = false;
                p.session_cancel = None;
                p.started_at = None;
            });

            let g = state(ui);
            g.set_active(false);
            g.set_play_text("Play Critical Ops".into());
            ui.global::<ShellGlobal>().set_session_tag("IDLE".into());

            let notices: Vec<NoticeRow> = result
                .warnings
                .iter()
                .map(|w| NoticeRow { title: w.title.clone().into(), detail: w.detail.clone().into(), code: w.code.clone().into() })
                .collect();
            g.set_warnings(ModelRc::new(VecModel::from(notices)));

            if result.success {
                with(|p| p.step_list.complete(false));
                show_steps(ui);
                g.set_progress(1.0);
                if let Some(session) = result.session {
                    let has_data = session.stats.has_data();
                    g.set_has_last(true);
                    g.set_last_has_data(has_data);
                    g.set_last_duration(format_duration_short(session.duration.as_secs_f64()).into());
                    g.set_last_avg(if has_data { format!("{:.1}", session.stats.average_fps) } else { "---".into() }.into());
                    g.set_last_low(if has_data { format!("{:.1}", session.stats.one_percent_low_fps) } else { "---".into() }.into());
                    g.set_last_low01(if has_data { format!("{:.1}", session.stats.point_one_percent_low_fps) } else { "---".into() }.into());
                    g.set_last_p99(if has_data { format!("{:.1} ms", session.stats.p99_frametime_ms) } else { "---".into() }.into());
                }
            } else if let Some(err) = result.error
                && err.code != "CANCELLED"
            {
                with(|p| p.step_list.fail());
                show_steps(ui);
                g.set_has_error(true);
                g.set_error_title(err.title.into());
                g.set_error_explanation(err.explanation.into());
                g.set_error_fixes(ModelRc::new(VecModel::from(err.suggested_fixes.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                g.set_error_code(err.code.into());
                g.set_error_details(err.developer_details.into());
            }

            if let Some(shell) = crate::shell::get() {
                shell.status.refresh();
            }
        },
    );
}

fn cancel_session() {
    if let Some((shell, cancel)) = with(|p| (p.shell.clone(), p.session_cancel.clone())) {
        shell.ctx.crash_relaunch.note_intentional_exit();
        if let Some(c) = cancel {
            c.cancel();
        }
    }
}

fn kill_game() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    state(&ui).set_kill_status("killing...".into());
    shell.background(
        |ctx| {
            ctx.crash_relaunch.note_intentional_exit();
            ctx.game_terminator.kill_game()
        },
        |ui, res| {
            let msg = match res {
                Ok(r) => r.message,
                Err(e) => {
                    tracing::error!(error = %e, "Kill game failed");
                    "kill failed. See the log on the Debug page.".into()
                }
            };
            state(ui).set_kill_status(msg.into());
            if let Some(shell) = crate::shell::get() {
                shell.status.refresh();
            }
        },
    );
}

// ---------------------------------------------------------------- Play Guide dialog

fn open_guide() {
    with(|p| p.guide.current = 0);
    dialogs::show("play-guide", |_| {});
}

fn install_guide(ui: &MainWindow, shell: &Rc<Shell>) {
    let d = ui.global::<PlayGuideDialog>();
    d.on_opened(|| {
        with(|p| p.guide.current = 0);
        if let Some(ui) = window() {
            sync_guide_ui(&ui);
        }
        scan_guide();
    });
    d.on_scan(scan_guide);
    d.on_select_step(|idx| {
        if let Ok(i) = usize::try_from(idx)
            && i < GUIDE_STEPS.len()
        {
            with(|p| p.guide.current = i);
            if let Some(ui) = window() {
                ui.global::<PlayGuideDialog>().set_current_index(idx);
            }
        }
    });
    d.on_run_step_action(run_guide_action);
    d.on_restart_now(|| {
        let msg = match FirstRunFix::schedule_restart() {
            None => "restarting in 10 seconds — reopen the guide afterwards to re-check".into(),
            Some(e) => format!("restart could not be scheduled: {e}"),
        };
        if let Some(ui) = window() {
            ui.global::<PlayGuideDialog>().set_action_status(msg.into());
        }
    });
    d.on_go_back(|| {
        let next = with(|p| {
            p.guide.current = p.guide.current.saturating_sub(1);
            p.guide.current as i32
        });
        if let (Some(i), Some(ui)) = (next, window()) {
            ui.global::<PlayGuideDialog>().set_current_index(i);
        }
    });
    d.on_go_forward(|| {
        let next = with(|p| {
            p.guide.current = (p.guide.current + 1).min(GUIDE_STEPS.len() - 1);
            p.guide.current as i32
        });
        if let (Some(i), Some(ui)) = (next, window()) {
            ui.global::<PlayGuideDialog>().set_current_index(i);
        }
    });
    d.on_finish(|| {
        if let Some(ui) = window() {
            ui.global::<Dialogs>().invoke_answer(0);
        }
    });

    // Forward live DISM progress from FirstRunFix onto PlayGuideDialog's bar.
    let weak = ui.as_weak();
    shell.ctx.first_run_fix.add_progress_handler(move |pct, _feature| {
        if let Some(p) = pct {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let d = ui.global::<PlayGuideDialog>();
                if d.get_fixing() {
                    d.set_fix_progress(p as f32);
                }
            });
        }
    });
}

fn state_tag(s: i32) -> &'static str {
    match s {
        2 => "OK",
        3 => "CHECK",
        4 => "FIX",
        1 => "…",
        _ => "—",
    }
}

fn sync_guide_ui(ui: &MainWindow) {
    let Some((rows, current, verified, overall)) = with(|p| {
        let rows: Vec<PlayGuideStepRow> = GUIDE_STEPS
            .iter()
            .enumerate()
            .map(|(i, def)| {
                let st = &p.guide.steps[i];
                PlayGuideStepRow {
                    number: def.number.into(),
                    title: def.title.into(),
                    subtitle: def.subtitle.into(),
                    body: def.body.into(),
                    action_label: def.action_label.into(),
                    has_action: i > 0,
                    state: st.state,
                    state_text: state_tag(st.state).into(),
                    detail: st.detail.clone().into(),
                    progress_text: format!("STEP {} / 5", i + 1).into(),
                }
            })
            .collect();
        let verified = p.guide.steps.iter().filter(|s| s.state == 2).count();
        let overall = if p.guide.steps.iter().any(|s| s.state == 4) {
            "NEEDS ATTENTION"
        } else if p.guide.steps.iter().any(|s| s.state == 3) {
            "MOSTLY READY"
        } else if verified == GUIDE_STEPS.len() {
            "READY TO PLAY"
        } else {
            "NOT SCANNED"
        };
        (rows, p.guide.current as i32, verified, overall)
    }) else {
        return;
    };
    let d = ui.global::<PlayGuideDialog>();
    d.set_steps(ModelRc::new(VecModel::from(rows)));
    d.set_current_index(current);
    d.set_guide_progress(verified as f32 * 100.0 / GUIDE_STEPS.len() as f32);
    let progress_text = if verified == GUIDE_STEPS.len() {
        "all 5 steps verified".to_string()
    } else {
        format!("{verified} of {} steps verified", GUIDE_STEPS.len())
    };
    d.set_guide_progress_text(progress_text.into());
    d.set_overall_state_text(overall.into());
}

fn describe_hypervisor(v: &VirtualizationState) -> String {
    let mut parts = Vec::new();
    if v.hyper_v_feature_enabled == Some(true) {
        parts.push("Hyper-V");
    }
    if v.virtual_machine_platform_enabled == Some(true) {
        parts.push("Virtual Machine Platform");
    }
    if v.windows_hypervisor_platform_enabled == Some(true) {
        parts.push("Windows Hypervisor Platform");
    }
    if v.hypervisor_present == Some(true) {
        parts.push("hypervisor running");
    }
    if parts.is_empty() { "feature flags present".into() } else { format!("enabled: {}", parts.join(", ")) }
}

fn scan_guide() {
    let Some(shell) = with(|p| {
        if p.guide.scanning || p.guide.fixing {
            return None;
        }
        p.guide.scanning = true;
        Some(p.shell.clone())
    })
    .flatten() else {
        return;
    };
    if let Some(ui) = window() {
        let d = ui.global::<PlayGuideDialog>();
        d.set_scanning(true);
        d.set_action_status(SharedString::new());
        d.set_scan_status("scanning…".into());
    }

    shell.background(
        |ctx| -> optima_core::Result<_> {
            let v = ctx.system_info.virtualization_state()?;
            let platform = ctx.detector.detect_platform()?;
            let game = ctx.detector.detect_target_game()?;
            Ok((v, platform, game))
        },
        |ui, res| {
            let scan_failed = match res {
                Ok((v, platform, game)) => {
                    with(|p| {
                        let s0 = if v.firmware_virtualization_enabled == Some(false) {
                            (4, "off in firmware — enable VT-x / AMD-V in your BIOS".to_string())
                        } else if v.hypervisor_present == Some(true) {
                            (2, "on, and a hypervisor is running".to_string())
                        } else {
                            (2, "on in firmware".to_string())
                        };
                        p.guide.steps[0] = GuideStepState { state: s0.0, detail: s0.1 };

                        let usable = [v.hypervisor_present, v.hyper_v_feature_enabled, v.virtual_machine_platform_enabled, v.windows_hypervisor_platform_enabled]
                            .contains(&Some(true));
                        p.guide.steps[1] = if usable {
                            GuideStepState { state: 2, detail: describe_hypervisor(&v) }
                        } else {
                            GuideStepState { state: 4, detail: "no hypervisor feature enabled yet".into() }
                        };

                        p.guide.steps[3] = match &platform {
                            None => GuideStepState { state: 4, detail: "Google Play Games for PC is not installed".into() },
                            Some(pl) => GuideStepState { state: 2, detail: format!("installed · version {}", pl.version) },
                        };

                        p.guide.steps[4] = match &game {
                            None => GuideStepState { state: 4, detail: "Critical Ops is not installed in Google Play Games".into() },
                            Some(_) => GuideStepState { state: 2, detail: "installed and launchable from the Play tab".into() },
                        };

                        p.guide.steps[2] = if p.guide.beta_confirmed {
                            GuideStepState { state: 2, detail: "confirmed earlier in this guide — you opened the opt-in page".into() }
                        } else if platform.is_none() {
                            GuideStepState { state: 3, detail: "unknown until Google Play Games is installed".into() }
                        } else {
                            GuideStepState { state: 3, detail: "cannot be verified automatically — opt in via the link, then continue".into() }
                        };
                    });
                    false
                }
                Err(e) => {
                    tracing::error!(error = %e, "Play guide scan failed");
                    true
                }
            };

            let status_line = with(|p| {
                p.guide.scanning = false;
                if scan_failed {
                    return "scan failed, see the log on the Debug page".to_string();
                }
                let failed = p.guide.steps.iter().filter(|s| s.state == 4).count();
                let warned = p.guide.steps.iter().filter(|s| s.state == 3).count();
                match (failed, warned) {
                    (0, 0) => "all five steps check out — you are ready to play".into(),
                    (0, _) => "nothing blocking; the flagged step just needs a one-time confirmation".into(),
                    _ => format!("{failed} step(s) need attention — work through them in order"),
                }
            })
            .unwrap_or_default();

            let d = ui.global::<PlayGuideDialog>();
            d.set_scanning(false);
            d.set_scan_status(status_line.into());
            sync_guide_ui(ui);
        },
    );
}

fn open_guide_url(ui: &MainWindow, url: &str, what: &str) -> bool {
    match optima_win::launchers::shell_execute(url, None) {
        Ok(()) => {
            ui.global::<PlayGuideDialog>().set_action_status(format!("opened {what} in your browser").into());
            true
        }
        Err(e) => {
            tracing::warn!(url, error = %e, "Opening play guide URL failed");
            ui.global::<PlayGuideDialog>().set_action_status(format!("could not open {what}: {e}").into());
            false
        }
    }
}

fn run_guide_action() {
    let Some(ui) = window() else { return };
    let Some((shell, step)) = with(|p| {
        if p.guide.scanning || p.guide.fixing {
            return None;
        }
        Some((p.shell.clone(), p.guide.current))
    })
    .flatten() else {
        return;
    };
    ui.global::<PlayGuideDialog>().set_action_status(SharedString::new());

    match step {
        1 => {
            with(|p| p.guide.fixing = true);
            let d = ui.global::<PlayGuideDialog>();
            d.set_fixing(true);
            d.set_restart_needed(false);
            d.set_fix_progress(0.0);
            d.set_action_status("asking Windows to enable the features (one administrator prompt, can take a few minutes)…".into());

            shell.background(
                |ctx| {
                    let report = ReadinessReport { firmware_virtualization_off: false, hypervisor_features_missing: true, gpg_missing: false };
                    let res = ctx.first_run_fix.run_fixes(report, &ctx.stopping);
                    ctx.system_info.invalidate_cache();
                    res
                },
                |ui, res| {
                    with(|p| p.guide.fixing = false);
                    let d = ui.global::<PlayGuideDialog>();
                    d.set_fixing(false);
                    d.set_fix_progress(100.0);
                    match res {
                        Ok(run) => {
                            let status = if run.restart_required {
                                "features enabled — Windows needs a restart to finish. Rescanning now; the scan still flags this step until you restart."
                                    .to_string()
                            } else {
                                run.log.last().cloned().unwrap_or_default()
                            };
                            d.set_restart_needed(run.restart_required);
                            d.set_action_status(status.into());
                        }
                        Err(e) => {
                            d.set_action_status(format!("enabling Windows features failed: {e}").into());
                        }
                    }
                    scan_guide();
                },
            );
        }
        2 => {
            if open_guide_url(&ui, BETA_OPT_IN_URL, "the beta opt-in page") {
                with(|p| {
                    p.guide.beta_confirmed = true;
                    p.guide.steps[2] = GuideStepState {
                        state: 2,
                        detail: "marked done — you opened the opt-in page; finish 'Become a tester' there".into(),
                    };
                });
                sync_guide_ui(&ui);
            }
        }
        3 => {
            open_guide_url(&ui, GPG_DOWNLOAD_PAGE, "the Google Play Games download page");
        }
        4 => {
            ui.global::<Dialogs>().invoke_answer(0);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use optima_core::models::{DisplayProfile, PerformanceProfile, PowerPlanKind};

    #[test]
    fn elapsed_formats_both_full_clock_and_rail_tag() {
        assert_eq!(format_elapsed(Duration::from_secs(0)), ("00:00:00".into(), "RUNNING 00:00".into()));
        assert_eq!(format_elapsed(Duration::from_secs(3665)), ("01:01:05".into(), "RUNNING 61:05".into()));
    }

    #[test]
    fn profile_summary_follows_settings_display_choice_over_profile_default() {
        let profile = LaunchProfile {
            display: DisplayProfile { virtual_display: false, width: 1920, height: 1080, refresh_rate: 240, make_primary: false },
            performance: PerformanceProfile { power_plan: PowerPlanKind::HighPerformance, ..Default::default() },
            ..LaunchProfile::named("Competitive")
        };
        assert_eq!(profile_summary(&profile, None), "Your own screen · HighPerformance power plan · restored on exit");
        let with_vdd = AppSettings { virtual_display_enabled: Some(true), virtual_display_width: 1920, virtual_display_height: 1080, virtual_display_refresh_rate: 240, ..Default::default() };
        assert_eq!(profile_summary(&profile, Some(&with_vdd)), "1920x1080 @ 240 Hz virtual display · HighPerformance power plan · restored on exit");
    }
}
