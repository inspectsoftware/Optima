//! DEVELOPER (Views/DeveloperView.xaml without Glass Lab, ViewModels/DeveloperViewModel.cs):
//! tracked processes, resolved paths, virtual display provider info + helper ping, 10-second ETW
//! DXGI present probe, and active detection.json rules.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use optima_core::abstractions::VirtualDisplayProvider;
use optima_core::ipc::{IpcCommand, IpcRequest};
use optima_win::native::process;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::shell::Shell;
use crate::{DevInfoRow, DevProcessRow, DeveloperState, MainWindow};

struct DevPageState {
    ui: slint::Weak<MainWindow>,
    shell: Rc<Shell>,
    probing: bool,
}

thread_local! {
    static STATE: RefCell<Option<DevPageState>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut DevPageState) -> R) -> Option<R> {
    STATE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

fn window() -> Option<MainWindow> {
    STATE.with(|cell| cell.borrow().as_ref().and_then(|p| p.ui.upgrade()))
}

fn state(ui: &MainWindow) -> DeveloperState<'_> {
    ui.global::<DeveloperState>()
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(DevPageState { ui: ui.as_weak(), shell: shell.clone(), probing: false });
    });

    let g = state(ui);
    g.on_refresh(refresh);
    g.on_ping_helper(ping_helper);
    g.on_run_etw_probe(run_etw_probe);

    shell.on_page_shown("DEVELOPER", |on_screen| {
        if let Some(ui) = window() {
            state(&ui).set_on_screen(on_screen);
        }
        if on_screen {
            refresh();
        }
    });
}

struct DevRefresh {
    processes: Vec<DevProcessRow>,
    paths: Vec<(String, String)>,
    provider: Vec<(String, String)>,
    helper_status: String,
    rules_json: String,
}

fn refresh() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| {
            let processes: Vec<DevProcessRow> = ctx
                .process_monitor
                .tracked_processes()
                .unwrap_or_default()
                .into_iter()
                .map(|p| DevProcessRow {
                    pid: p.process_id.to_string().into(),
                    name: p.name.into(),
                    kind: format!("{:?}", p.kind).into(),
                    title: p.main_window_title.into(),
                })
                .collect();

            let mut paths: Vec<(String, String)> = Vec::new();
            if let Ok(Some(pl)) = ctx.detector.detect_platform() {
                paths.push(("Install directory".into(), pl.install_directory));
                paths.push(("Bootstrapper".into(), pl.bootstrapper_path));
                paths.push(("Client".into(), pl.client_path));
                paths.push(("Emulator".into(), pl.emulator_path));
                paths.push(("Version".into(), pl.version));
                paths.push((
                    "Protocol handler".into(),
                    if pl.protocol_handler_registered { "registered" } else { "missing" }.into(),
                ));
            }
            if let Ok(Some(game)) = ctx.detector.detect_target_game() {
                paths.push(("Game package".into(), game.package_id));
                paths.push(("Launch URI".into(), game.launch_uri));
                paths.push(("Shortcut".into(), game.shortcut_path));
            }

            let mut provider: Vec<(String, String)> = Vec::new();
            provider.push(("Provider".into(), ctx.virtual_display.name().to_string()));
            if let Ok(cap) = ctx.virtual_display.capabilities() {
                provider.push((
                    "Capabilities".into(),
                    format!(
                        "customModes={} gpuPin={} toggle={} admin={}",
                        cap.supports_custom_modes, cap.supports_gpu_pinning, cap.supports_enable_disable, cap.requires_elevation
                    ),
                ));
            }
            if let Ok(modes) = ctx.virtual_display.supported_modes() {
                let mut text = modes.iter().take(12).map(ToString::to_string).collect::<Vec<_>>().join(", ");
                if modes.len() > 12 {
                    text.push_str(" …");
                }
                provider.push(("Advertised modes".into(), text));
            }
            provider.push(("Driver credit".into(), "Virtual Display Driver by MikeTheTech (MIT) · THIRD-PARTY-NOTICES.md".into()));

            let helper_status = if ctx.elevation.is_connected() { "Connected" } else { "Not running" }.to_string();
            let rules_json = (ctx.rules)()
                .ok()
                .and_then(|r| serde_json::to_string_pretty(&r).ok())
                .unwrap_or_default();

            DevRefresh { processes, paths, provider, helper_status, rules_json }
        },
        |ui, data| {
            let g = state(ui);
            g.set_tracked_processes(ModelRc::new(VecModel::from(data.processes)));
            g.set_resolved_paths(ModelRc::new(VecModel::from(
                data.paths
                    .into_iter()
                    .map(|(l, v)| DevInfoRow { label: l.into(), value: v.into() })
                    .collect::<Vec<_>>(),
            )));
            g.set_provider_info(ModelRc::new(VecModel::from(
                data.provider
                    .into_iter()
                    .map(|(l, v)| DevInfoRow { label: l.into(), value: v.into() })
                    .collect::<Vec<_>>(),
            )));
            g.set_helper_status(data.helper_status.into());
            g.set_detection_rules_json(data.rules_json.into());
        },
    );
}

fn ping_helper() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| match ctx.elevation.ensure_started(&ctx.stopping) {
            Ok(true) => match ctx.elevation.send(IpcRequest::new(IpcCommand::Ping), &ctx.stopping) {
                Ok(resp) if resp.success => "Connected (ping ok)".into(),
                Ok(resp) => format!("Error: {}", resp.error),
                Err(e) => format!("Error: {e}"),
            },
            Ok(false) => "Declined / unavailable".into(),
            Err(e) => format!("Error: {e}"),
        },
        |ui, status| state(ui).set_helper_status(status.into()),
    );
}

fn run_etw_probe() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| {
        if p.probing {
            return None;
        }
        p.probing = true;
        Some(p.shell.clone())
    })
    .flatten() else {
        return;
    };

    let g = state(&ui);
    g.set_etw_probing(true);
    g.set_etw_probe_results(ModelRc::new(VecModel::default()));
    g.set_etw_probe_status("probing for 10 seconds, keep the game running".into());

    shell.background(
        |ctx| -> Result<Vec<(String, String)>, String> {
            if !ctx.elevation.ensure_started(&ctx.stopping).map_err(|e| e.to_string())? {
                return Err("helper declined / unavailable".into());
            }
            let req = IpcRequest::new(IpcCommand::RunEtwProbe).arg("durationSeconds", "10");
            let resp = ctx.elevation.send(req, &ctx.stopping).map_err(|e| format!("probe failed: {e}"))?;
            if !resp.success {
                return Err(format!("probe failed: {}", resp.error));
            }
            let tracked = ctx.process_monitor.tracked_processes().unwrap_or_default();
            let running: HashMap<i32, String> = process::entries().into_iter().map(|e| (e.id, e.name)).collect();

            let mut rows: Vec<(i64, String, String)> = Vec::new();
            for (k, v) in &resp.data {
                let Some(pid_str) = k.strip_prefix("pid:") else { continue };
                let (Ok(pid), Ok(count)) = (pid_str.parse::<i32>(), v.parse::<i64>()) else { continue };
                let matched = tracked.iter().find(|p| p.process_id == pid);
                let name = matched
                    .map(|m| m.name.as_str())
                    .or_else(|| running.get(&pid).map(String::as_str))
                    .unwrap_or("unknown");
                let kind = matched.map_or_else(String::new, |m| format!(" [{}]", format!("{:?}", m.kind).to_ascii_uppercase()));
                rows.push((count, format!("pid {pid} {name}{kind}"), format!("{count} presents")));
            }
            rows.sort_by_key(|row| std::cmp::Reverse(row.0));
            Ok(rows.into_iter().map(|(_, l, d)| (l, d)).collect())
        },
        |ui, res| {
            with(|p| p.probing = false);
            let g = state(ui);
            g.set_etw_probing(false);
            match res {
                Ok(rows) => {
                    let count = rows.len();
                    g.set_etw_probe_results(ModelRc::new(VecModel::from(
                        rows.into_iter()
                            .map(|(l, v)| DevInfoRow { label: l.into(), value: v.into() })
                            .collect::<Vec<_>>(),
                    )));
                    let status = if count == 0 {
                        "no DXGI presents observed · is the game running and unpaused?".into()
                    } else {
                        format!("{count} presenting processes · highest count is the real presenter")
                    };
                    g.set_etw_probe_status(status.into());
                }
                Err(msg) => g.set_etw_probe_status(msg.into()),
            }
        },
    );
}
