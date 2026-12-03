//! Executes the whitelisted elevated commands (CommandExecutor.cs). Every argument is checked before
//! anything privileged runs; the checks and their refusal texts are the contract with the app.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use indexmap::IndexMap;
use regex::Regex;
use sha2::{Digest, Sha256};
use tracing::info;

use optima_core::configuration::driver_settings::DEFAULT_XML;
use optima_core::detection::{driver_package, vdd_root_nodes};
use optima_core::error::Result;
use optima_core::ipc::{IpcArgs, IpcCommand, IpcEvent, IpcRequest, IpcResponse};
use optima_core::models::{TweakHive, TweakValueKind, tweak_catalog};
use optima_core::{boost, json, text};
use optima_win::native::registry::{Key, LOCAL_MACHINE};
use optima_win::pnp::PnpDeviceLocator;

use crate::etw::{self, frametime::EtwFrametimeCollector};
use crate::standby::{self, StandbyListCleaner};
use crate::{devices, pipe, tools};

/// Where the helper's events go (the app's pipe).
pub type Publish = Arc<dyn Fn(IpcEvent) + Send + Sync>;

const ALLOWED_VDD_PIPE: &str = "MTTVirtualDisplayPipe";
const ALLOWED_VDD_COMMANDS: [&str; 1] = ["RELOAD_DRIVER"];
const ALLOWED_WINDOWS_FEATURES: [&str; 2] = ["HypervisorPlatform", "VirtualMachinePlatform"];

/// The Shield's SHA-256, baked in by build.rs from vendor/shield; absent in a build from source.
const SHIELD_SHA256: Option<&str> = option_env!("OPTIMA_SHIELD_SHA256");

static SAFE_INSTANCE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9\\&_.{}\-]+$").unwrap());
static SAFE_INF_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[A-Za-z0-9_.\-]+\.inf$").unwrap());
static PROGRESS_PERCENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)%").unwrap());

/// What a command answers: the data of a success, or the refusal to send back. `Err` is a failure
/// the command did not expect (C#'s exception), answered with its detail.
type Answer = Result<std::result::Result<IpcArgs, String>>;

fn refuse(error: impl Into<String>) -> Answer {
    Ok(Err(error.into()))
}

fn done(pairs: &[(&str, String)]) -> Answer {
    Ok(Ok(pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()))
}

/// .NET's `string.Length`.
fn len16(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `int.TryParse(text, NumberStyles.Integer, Invariant)`: ASCII digits with an optional sign and
/// .NET's whitespace around them.
fn parse_integer(text: &str) -> Option<i64> {
    let t = text.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r'));
    let (negative, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let value = parse_digits(digits)?;
    Some(if negative { -value } else { value })
}

/// `NumberStyles.None`: ASCII digits only.
fn parse_digits(text: &str) -> Option<i64> {
    if text.is_empty() || text.len() > 18 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn parse_i32(text: &str) -> Option<i32> {
    parse_integer(text).and_then(|v| i32::try_from(v).ok())
}

/// `TryReadInt`: the argument, digits only, as an int.
fn read_int(args: &IpcArgs, name: &str) -> Option<i32> {
    args.get(name).and_then(|t| parse_digits(t)).and_then(|v| i32::try_from(v).ok())
}

fn is_safe_id(id: &str) -> bool {
    (1..=200).contains(&len16(id)) && SAFE_INSTANCE_ID.is_match(id)
}

/// `full.StartsWith(root, OrdinalIgnoreCase)` on the strings.
fn starts_with_ignore_case(full: &str, root: &str) -> bool {
    full.len() >= root.len() && full.is_char_boundary(root.len()) && text::eq_ignore_case(&full[..root.len()], root)
}

/// The full path of `path` when it lies inside `root` (Path.GetFullPath on both, then a prefix
/// check against the root with a trailing separator, so "C:\Optima2" is not inside "C:\Optima").
pub fn inside(path: &str, root: &Path) -> Option<PathBuf> {
    let full = std::path::absolute(path).ok()?;
    let mut root = std::path::absolute(root).ok()?.to_string_lossy().into_owned();
    if !root.ends_with('\\') {
        root.push('\\');
    }
    starts_with_ignore_case(&full.to_string_lossy(), &root).then_some(full)
}

fn is_acceptable_settings_path(path: &str) -> bool {
    if path.trim().is_empty() || len16(path) > 400 {
        return false;
    }
    // Path.GetFileName: the text after the last separator, so "...\vdd_settings.xml\" has none.
    std::path::absolute(path)
        .is_ok_and(|full| full.to_string_lossy().rsplit(['\\', '/']).next().is_some_and(|name| text::eq_ignore_case(name, "vdd_settings.xml")))
}

fn is_safe_inf_name(name: &str) -> bool {
    (5..=100).contains(&len16(name)) && SAFE_INF_NAME.is_match(name)
}

/// bcdedit's "hypervisorlaunchtype" value, "unknown" without one.
pub fn hypervisor_launch_type(bcdedit_output: &str) -> String {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)hypervisorlaunchtype\s+(\S+)").unwrap());
    PATTERN.captures(bcdedit_output).map_or_else(|| "unknown".into(), |c| c[1].to_string())
}

/// The published names (oemNN.inf) of the staged packages whose original name is `original_inf_name`,
/// read from `pnputil /enum-drivers`.
pub fn find_published_driver_names(pnputil_output: &str, original_inf_name: &str) -> Vec<String> {
    static OEM_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^oem\d+\.inf$").unwrap());
    static BLOCKS: LazyLock<Regex> = LazyLock::new(|| Regex::new("\r\n\r\n|\n\n").unwrap());
    static PUBLISHED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\boem\d+\.inf\b").unwrap());
    let mut results: Vec<String> = Vec::new();
    // A published name is never an original name: asked for "oem12.inf", the search would match that
    // package's own entry and delete whatever driver it is.
    if OEM_NAME.is_match(original_inf_name) {
        return results;
    }
    // The whole value of a line, not a part of one ("vdd.inf" is not "myvdd.inf").
    let whole_value = Regex::new(&format!(r"(?im):\s*{}\s*$", regex::escape(original_inf_name))).expect("escaped");
    for block in BLOCKS.split(pnputil_output).filter(|b| !b.is_empty()) {
        if !whole_value.is_match(block) {
            continue;
        }
        if let Some(m) = PUBLISHED.find(block) {
            let name = m.as_str().to_lowercase();
            if !results.contains(&name) {
                results.push(name);
            }
        }
    }
    results
}

/// dism's progress as "0.#" formats it: one decimal, none when it is zero.
fn percent_text(percent: f64) -> String {
    let text = format!("{percent:.1}");
    text.strip_suffix(".0").map(str::to_string).unwrap_or(text)
}

/// What a driver install did.
#[derive(Debug, Default, PartialEq)]
pub struct Installed {
    pub success: bool,
    pub reboot_required: bool,
    pub already_present: bool,
    pub error: String,
}

fn failed(reboot_required: bool, error: String) -> Installed {
    Installed { reboot_required, error, ..Installed::default() }
}

fn log_nodes(label: &str, nodes: &[vdd_root_nodes::Node]) {
    info!("{label} virtual display nodes: {}", nodes.len());
    for node in nodes {
        info!("  {}: problem code {}, driver bound {}", node.instance_id, node.problem_code, node.has_driver);
    }
}

/// Stages a driver package and gives it a device node. Both callers go through here: InstallDriver
/// from the running app, and the setup's `--install-driver`. Re-running it is safe: one working (or
/// only disabled) node is kept, and anything else (a node without a driver, a node with a fault, or
/// several nodes) is removed and created again, because updating the package never repairs such a
/// node. `rebuild` rebuilds even a node that looks keepable (see `vdd_root_nodes::can_keep`).
pub fn install_driver_package(inf_path: &str, hardware_id: &str, rebuild: bool) -> Result<Installed> {
    let (stage_code, stage_output) = tools::run("pnputil.exe", &format!("/add-driver \"{inf_path}\" /install"), tools::DEFAULT_TIMEOUT, None)?;
    info!("pnputil /add-driver exit={stage_code}: {}", tools::truncate(&stage_output));
    // 259: already staged and up to date, what every install over an existing one finds; the same
    // footing as 0. 3010: success with a restart owed, what replacing a driver in use gets.
    if !matches!(stage_code, 0 | 259 | 3010) {
        return Ok(failed(false, format!("pnputil could not stage the driver package (exit {stage_code}). {}", tools::truncate(&stage_output))));
    }
    let stage_needs_restart = stage_code == 3010;

    let existing = devices::root_devices(hardware_id);
    log_nodes("Existing", &existing);
    if vdd_root_nodes::can_keep(&existing, rebuild) {
        info!("Keeping {}; the package was updated in place", existing[0].instance_id);
        let reboot_required = stage_needs_restart || vdd_root_nodes::needs_restart(&existing);
        return Ok(Installed { success: true, reboot_required, already_present: true, error: String::new() });
    }

    if !existing.is_empty() {
        let removed = devices::remove_root_devices(hardware_id);
        info!("Rebuilding: removed {removed:?} of {} node(s)", existing.len());
        if let Err(e) = removed {
            return Ok(failed(false, format!("The broken virtual display device could not be removed. {e}")));
        }
        // A removal reports success when the device list opened, not when every node went: a vetoed
        // or reboot-deferred DIF_REMOVE leaves its node. Creating another one then would add a node
        // on every install, and each becomes a virtual display after a restart.
        let left = devices::root_devices(hardware_id);
        if !left.is_empty() {
            log_nodes("Left after removal", &left);
            let ids: Vec<&str> = left.iter().map(|n| n.instance_id.as_str()).collect();
            return Ok(failed(
                true,
                format!(
                    "Windows could not remove the old virtual display device ({}). Restart the PC to finish removing it, then install the driver again.",
                    ids.join(", ")
                ),
            ));
        }
    }

    let created = devices::create_root_device(hardware_id, inf_path);
    info!("CreateRootDevice {created:?}");
    let reboot = match created {
        Ok(reboot) => reboot,
        Err(e) => return Ok(failed(false, e)),
    };

    // Checked before the disable below, which would turn every problem code into 22.
    let fresh = devices::root_devices(hardware_id);
    log_nodes("Created", &fresh);
    let restart_pending = reboot || stage_needs_restart || vdd_root_nodes::needs_restart(&fresh);
    let problem = vdd_root_nodes::check_fresh(&fresh, restart_pending);

    // A new node comes up enabled, which puts a virtual monitor on the desktop the moment the driver
    // is installed, with no session asking for one. Installed means available, not on: a session (or
    // the Display page) enables the device when it wants the display.
    for node in fresh.iter().filter(|n| SAFE_INSTANCE_ID.is_match(&n.instance_id)) {
        let instance_id = &node.instance_id;
        let (code, output) = tools::run("pnputil.exe", &format!("/disable-device \"{instance_id}\""), tools::DEFAULT_TIMEOUT, None)?;
        info!("pnputil /disable-device {instance_id} after create exit={code}: {}", tools::truncate(&output));
    }
    Ok(match problem {
        None => Installed { success: true, reboot_required: restart_pending, ..Installed::default() },
        Some(error) => failed(restart_pending, error),
    })
}

fn delete_staged_driver_packages(inf_name: &str) -> Result<i32> {
    let (code, output) = tools::run("pnputil.exe", "/enum-drivers", tools::DEFAULT_TIMEOUT, None)?;
    if code != 0 {
        info!("pnputil /enum-drivers exit={code}: {}", tools::truncate(&output));
        return Ok(0);
    }
    let mut deleted = 0;
    for published in find_published_driver_names(&output, inf_name) {
        let (code, output) = tools::run("pnputil.exe", &format!("/delete-driver {published} /uninstall /force"), tools::DEFAULT_TIMEOUT, None)?;
        info!("pnputil /delete-driver {published} exit={code}: {}", tools::truncate(&output));
        if code == 0 {
            deleted += 1;
        }
    }
    Ok(deleted)
}

pub struct CommandExecutor {
    publish: Publish,
    /// The helper's own folder: the Shield, the `drivers` folder, and the only place an INF may be.
    base_dir: PathBuf,
    etw: Option<EtwFrametimeCollector>,
    standby_cleaner: Option<StandbyListCleaner>,
}

impl CommandExecutor {
    pub fn new(publish: Publish) -> Self {
        Self::with_base_dir(publish, crate::exe_dir())
    }

    pub fn with_base_dir(publish: Publish, base_dir: PathBuf) -> Self {
        Self { publish, base_dir, etw: None, standby_cleaner: None }
    }

    /// One request, answered. `Err` is an unexpected failure; the caller answers it with its detail.
    pub fn execute(&mut self, request: &IpcRequest) -> Result<IpcResponse> {
        let args: Vec<String> = request.args.iter().map(|(k, v)| format!("{k}={v}")).collect();
        info!("{:?} received{}", request.command, if args.is_empty() { String::new() } else { format!(" {{{}}}", args.join(", ")) });
        Ok(match self.run(request.command, &request.args)? {
            Ok(data) => IpcResponse { success: true, data, request_id: request.request_id, ..IpcResponse::default() },
            Err(error) => {
                info!("{:?} FAILED: {error}", request.command);
                IpcResponse { request_id: request.request_id, ..IpcResponse::fail(error) }
            }
        })
    }

    fn run(&mut self, command: IpcCommand, args: &IpcArgs) -> Answer {
        let arg = |name: &str| args.get(name).map(String::as_str);
        match command {
            IpcCommand::Ping => done(&[("pong", "1".into())]),

            IpcCommand::EnableDevice | IpcCommand::DisableDevice | IpcCommand::RestartDevice => {
                let Some(instance_id) = arg("instanceId").filter(|id| is_safe_id(id)) else {
                    return refuse("Invalid device instance id.");
                };
                if !is_virtual_display_device(instance_id) {
                    return refuse("The device is not a recognized virtual display device.");
                }
                match command {
                    // Not pnputil: it answers 1167 "The device is not connected" for a root device that
                    // was already disabled when Windows started, which is every first launch after a
                    // restart, because the install leaves the device disabled.
                    IpcCommand::EnableDevice => match devices::enable_device(instance_id) {
                        0 => done(&[]),
                        cr => refuse(format!("Configuration Manager could not enable the device (CR 0x{cr:X}).")),
                    },
                    IpcCommand::RestartDevice => {
                        let (disable_cr, enable_cr) = devices::restart_device(instance_id);
                        info!("RestartDevice {instance_id}: disable CR 0x{disable_cr:X}, enable CR 0x{enable_cr:X}");
                        // The enable is what matters: a refused disable (CR_NOT_DISABLEABLE) followed by a
                        // good enable leaves the device on, and the caller probes its state either way.
                        if enable_cr == 0 {
                            done(&[])
                        } else {
                            refuse(format!(
                                "Configuration Manager could not restart the device (disable CR 0x{disable_cr:X}, enable CR 0x{enable_cr:X})."
                            ))
                        }
                    }
                    _ => {
                        let (code, output) = tools::run("pnputil.exe", &format!("/disable-device \"{instance_id}\""), tools::DEFAULT_TIMEOUT, None)?;
                        if code == 0 { done(&[]) } else { refuse(format!("pnputil exited with {code}: {}", tools::truncate(&output))) }
                    }
                }
            }

            IpcCommand::WriteVddPipe => {
                if arg("pipeName") != Some(ALLOWED_VDD_PIPE) {
                    return refuse("Pipe name not allowed.");
                }
                let Some(command) = arg("command").filter(|c| ALLOWED_VDD_COMMANDS.contains(c)) else {
                    return refuse("Pipe command not allowed.");
                };
                let mut pipe = pipe::connect(ALLOWED_VDD_PIPE, true, false, Duration::from_secs(3))?;
                let bytes: Vec<u8> = command.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
                pipe.write_all(&bytes)?;
                pipe.flush()?;
                done(&[])
            }

            IpcCommand::StartEtw => {
                let Some(pids_text) = arg("pids").or_else(|| arg("pid")) else {
                    return refuse("Invalid process id.");
                };
                let mut pids = Vec::new();
                for part in pids_text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                    match parse_i32(part) {
                        Some(pid) if pid > 0 => pids.push(pid as u32),
                        _ => return refuse("Invalid process id."),
                    }
                }
                if pids.is_empty() || pids.len() > 16 {
                    return refuse("Between 1 and 16 process ids are required.");
                }
                let interval_ms = match arg("intervalMs") {
                    None => 1000,
                    Some(text) => match parse_i32(text) {
                        Some(ms @ 250..=2000) => ms,
                        _ => return refuse("intervalMs must be between 250 and 2000."),
                    },
                };
                if self.etw.is_some() {
                    return refuse("An ETW session is already running.");
                }
                // Kept only once it runs: a session that failed to start would otherwise answer
                // "already running" to every later start for the life of the helper.
                self.etw = Some(EtwFrametimeCollector::start(&pids, interval_ms as u32, self.publish.clone())?);
                done(&[])
            }

            IpcCommand::StopEtw => match self.etw.take() {
                None => refuse("No ETW session is running."),
                Some(etw) => Ok(Ok(etw.stop())),
            },

            IpcCommand::RunEtwProbe => {
                let seconds = match arg("durationSeconds") {
                    None => 10,
                    Some(text) => match parse_i32(text) {
                        Some(s @ 3..=30) => s,
                        _ => return refuse("durationSeconds must be between 3 and 30."),
                    },
                };
                if self.etw.is_some() {
                    return refuse("An ETW session is already running; stop it before probing.");
                }
                let counts: BTreeMap<u32, i64> = etw::probe::run(Duration::from_secs(seconds as u64))?;
                let mut data: IpcArgs = counts.iter().map(|(pid, n)| (format!("pid:{pid}"), n.to_string())).collect();
                data.insert("durationSeconds".into(), seconds.to_string());
                Ok(Ok(data))
            }

            IpcCommand::RunLatencyScan => {
                let Some(seconds) = read_int(args, "durationSeconds").filter(|s| (3..=30).contains(s)) else {
                    return refuse("durationSeconds must be between 3 and 30.");
                };
                let drivers = etw::latency::run(Duration::from_secs(seconds as u64))?;
                done(&[("drivers", String::from_utf8_lossy(&json::to_compact(&drivers)).into_owned()), ("durationSeconds", seconds.to_string())])
            }

            IpcCommand::InstallDriver => {
                let Some(inf_path) = arg("infPath").filter(|p| self.is_acceptable_inf_path(p)) else {
                    return refuse("Driver package path is not acceptable.");
                };
                let Some(hardware_id) = arg("hardwareId").filter(|id| is_safe_id(id)) else {
                    return refuse("Invalid hardware id.");
                };
                if !self.is_bundled_hardware_id(hardware_id) {
                    return refuse("That is not the driver Optima ships.");
                }
                // Set by the Display page's Install driver: always rebuild, see vdd_root_nodes::can_keep.
                let installed = install_driver_package(inf_path, hardware_id, arg("rebuild") == Some("1"))?;
                if installed.success {
                    done(&[("restartRequired", if installed.reboot_required { "1" } else { "0" }.into())])
                } else {
                    refuse(installed.error)
                }
            }

            IpcCommand::UninstallDriver => {
                let Some(hardware_id) = arg("hardwareId").filter(|id| is_safe_id(id)) else {
                    return refuse("Invalid hardware id.");
                };
                if !self.is_bundled_hardware_id(hardware_id) {
                    return refuse("That is not the driver Optima ships.");
                }
                let removed = match devices::remove_root_devices(hardware_id) {
                    Ok(removed) => removed,
                    Err(e) => return refuse(e),
                };
                let packages_deleted = match arg("infName").filter(|n| is_safe_inf_name(n)) {
                    Some(inf_name) => delete_staged_driver_packages(inf_name)?,
                    None => 0,
                };
                done(&[("removed", removed.to_string()), ("packagesDeleted", packages_deleted.to_string())])
            }

            IpcCommand::EnsureVddSettings => {
                let Some(path) = arg("path").filter(|p| is_acceptable_settings_path(p)) else {
                    return refuse("Settings path is not acceptable.");
                };
                if !arg("content").is_some_and(|c| (1..=64 * 1024).contains(&len16(c))) {
                    return refuse("Settings content is missing or too large.");
                }
                let path = Path::new(path);
                if let Some(directory) = path.parent() {
                    std::fs::create_dir_all(directory)?;
                }
                // Never clobber a configuration the user already has.
                if path.exists() {
                    return done(&[("created", "0".into())]);
                }
                // Only ever the default file. What the caller sent is not written: this process is the
                // administrator, and the text would otherwise be the caller's to choose.
                std::fs::write(path, DEFAULT_XML)?;
                done(&[("created", "1".into())])
            }

            IpcCommand::ApplyTweakValues => self.apply_tweak_values(arg("tweakId"), arg("values")),

            IpcCommand::ReadBcdVirtualization => {
                let (code, output) = tools::run("bcdedit.exe", "/enum {current}", tools::DEFAULT_TIMEOUT, None)?;
                if code != 0 {
                    return refuse(format!("bcdedit exited with {code}."));
                }
                done(&[("hypervisorLaunchType", hypervisor_launch_type(&output))])
            }

            IpcCommand::StartStandbyCleaner => {
                let (Some(free_below), Some(standby_above), Some(interval)) =
                    (read_int(args, "freeBelowMb"), read_int(args, "standbyAboveMb"), read_int(args, "intervalMs"))
                else {
                    return refuse("The memory cleaner thresholds are missing or out of range.");
                };
                if !boost::standby_cleaner::is_valid(free_below, standby_above, interval) {
                    return refuse("The memory cleaner thresholds are missing or out of range.");
                }
                match &self.standby_cleaner {
                    Some(cleaner) => cleaner.configure(free_below, standby_above, interval),
                    None => match StandbyListCleaner::start(self.publish.clone(), free_below, standby_above, interval) {
                        Ok(cleaner) => self.standby_cleaner = Some(cleaner),
                        Err(e) => {
                            return refuse(format!("The memory cleaner could not start: {e}"));
                        }
                    },
                }
                done(&[])
            }

            IpcCommand::StopStandbyCleaner => {
                self.standby_cleaner = None;
                done(&[])
            }

            IpcCommand::PurgeStandbyList => match standby::purge_once() {
                Ok(data) => Ok(Ok(data)),
                Err(e) => refuse(format!("The standby list could not be purged: {e}")),
            },

            IpcCommand::LaunchShield => self.launch_shield(arg("mode"), SHIELD_SHA256),

            IpcCommand::EnableWindowsFeature => {
                let Some(feature) = arg("feature").filter(|f| ALLOWED_WINDOWS_FEATURES.iter().any(|a| text::eq_ignore_case(a, f))) else {
                    return refuse("The feature name is not on the allowed list.");
                };
                let publish = self.publish.clone();
                let mut on_line = |line: &str| {
                    let Some(percent) = PROGRESS_PERCENT.captures(line).and_then(|c| c[1].parse::<f64>().ok()) else {
                        return;
                    };
                    let data =
                        [("feature", feature.to_string()), ("percent", percent_text(percent))].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                    publish(IpcEvent { kind: "feature-progress".into(), data });
                };
                let (code, output) = tools::run(
                    "dism.exe",
                    &format!("/online /enable-feature /featurename:{feature} /norestart"),
                    Duration::from_secs(8 * 60),
                    Some(&mut on_line),
                )?;
                if !matches!(code, 0 | 3010) {
                    return refuse(format!("dism exited with {code}: {}", tools::truncate(&output)));
                }
                let restart = code == 3010 || text::contains_ignore_case(&output, "restart");
                done(&[("restartRequired", if restart { "1" } else { "0" }.into())])
            }

            IpcCommand::Shutdown => done(&[]),
        }
    }

    /// The payload never carries key paths or value names: only a catalog tweak id plus data for that
    /// tweak's own HKLM values. An arbitrary elevated registry write through this pipe is therefore
    /// impossible; the worst a malicious caller can do is toggle a documented tweak.
    fn apply_tweak_values(&self, tweak_id: Option<&str>, values: Option<&str>) -> Answer {
        let Some((tweak_id, definition)) = tweak_id.and_then(|id| Some((id, tweak_catalog::find(id)?))) else {
            return refuse("Unknown tweak id.");
        };
        let Some(values) = values.filter(|v| (1..=8 * 1024).contains(&len16(v))) else {
            return refuse("Missing or oversized values payload.");
        };
        let targets: Option<IndexMap<String, Option<String>>> = match serde_json::from_str(values) {
            Ok(targets) => targets,
            Err(_) => return refuse("Values payload is not valid JSON."),
        };
        let Some(targets) = targets.filter(|t| !t.is_empty()) else {
            return refuse("Values payload is empty.");
        };

        let mut writes = Vec::new();
        for (key, data) in &targets {
            let Some(value) = definition.values.iter().find(|v| v.hive == TweakHive::LocalMachine && tweak_catalog::value_key(v) == *key) else {
                return refuse(format!("Value '{key}' is not an HKLM value of tweak '{tweak_id}'."));
            };
            if data.as_deref().is_some_and(|d| len16(d) > 256) {
                return refuse("Value data is too long.");
            }
            let dword = match (data, value.kind) {
                (Some(d), TweakValueKind::Dword) => match parse_integer(d).and_then(|v| u32::try_from(v).ok()) {
                    Some(v) => Some(v),
                    None => return refuse(format!("'{d}' is not a valid DWORD for '{key}'.")),
                },
                _ => None,
            };
            writes.push((value, data, dword));
        }

        for (value, data, dword) in writes {
            let key = Key::create(LOCAL_MACHINE, &value.key_path)?;
            match (data, dword) {
                (None, _) => key.delete_value(&value.value_name)?,
                (Some(_), Some(v)) => key.set_dword(&value.value_name, v)?,
                (Some(text), None) => key.set_string(&value.value_name, text)?,
            }
            info!("Tweak '{tweak_id}': {} = {}", tweak_catalog::value_key(value), data.as_deref().unwrap_or("<deleted>"));
        }
        done(&[])
    }

    /// Starts the protection module with this helper's rights. The only thing a caller chooses is the
    /// mode. The file is the one beside this helper, and only when it is the file this build was made
    /// with. It is held open, without write sharing, from the hash to the start, so the file that runs
    /// is the file that was checked.
    fn launch_shield(&self, mode: Option<&str>, expected: Option<&str>) -> Answer {
        let Some(mode) = mode.filter(|m| matches!(*m, "play" | "watch")) else {
            return refuse("Invalid mode.");
        };
        let Some(expected) = expected.filter(|e| !e.is_empty()) else {
            return refuse("This build of Optima has no protection module.");
        };
        let path = self.base_dir.join("Optima.Shield.exe");
        let started = (|| -> std::io::Result<bool> {
            const FILE_SHARE_READ: u32 = 1;
            let mut exe = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path)?;
            let mut hasher = Sha256::new();
            std::io::copy(&mut exe, &mut hasher)?;
            let actual: String = hasher.finalize().iter().map(|b| format!("{b:02X}")).collect();
            if !actual.eq_ignore_ascii_case(expected) {
                return Ok(false);
            }
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::process::Command::new(&path).arg(format!("mode={mode}")).current_dir(&self.base_dir).creation_flags(CREATE_NO_WINDOW).spawn()?;
            drop(exe);
            Ok(true)
        })();
        match started {
            Ok(true) => done(&[]),
            Ok(false) => refuse("Optima Shield is not the file this version of Optima was built with."),
            Err(e) => refuse(format!("Optima Shield could not be started: {e}")),
        }
    }

    fn is_acceptable_inf_path(&self, path: &str) -> bool {
        let suffix_ok = path.len() >= 4 && path.is_char_boundary(path.len() - 4) && text::eq_ignore_case(&path[path.len() - 4..], ".inf");
        !path.trim().is_empty() && len16(path) <= 400 && suffix_ok && inside(path, &self.base_dir).is_some_and(|full| full.is_file())
    }

    /// The install and remove commands act on one device only, the bundled virtual display. A
    /// hardware id taken on trust would let a caller remove any display adapter, the real one included.
    fn is_bundled_hardware_id(&self, hardware_id: &str) -> bool {
        driver_package::find(&self.base_dir.join("drivers"), optima_win::driver::os_architecture(), &mut |_| {})
            .is_some_and(|package| text::eq_ignore_case(&package.hardware_id, hardware_id))
    }
}

/// A Display-class device named as a virtual display, or a root node carrying the driver's own
/// hardware id. The second covers a node without a bound driver: it has no friendly name and may have
/// no class, yet it is exactly the node a restart has to reach.
fn is_virtual_display_device(instance_id: &str) -> bool {
    PnpDeviceLocator::new().find_display_devices("Virtual Display").iter().any(|d| text::eq_ignore_case(&d.instance_id, instance_id))
}

#[cfg(test)]
pub(crate) mod tests;
