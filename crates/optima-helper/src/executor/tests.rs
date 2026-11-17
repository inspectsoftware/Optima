//! Every command's refusals, checked without running the privileged action behind it. The commands
//! that would act (a valid request) are covered by the `#[ignore]` tests at the end only.

use super::*;
use optima_core::models::TweakValue;

/// A folder under %TEMP%, removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("optima-helper-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    std::path::absolute(Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..")).unwrap()
}

fn executor(base_dir: &Path) -> CommandExecutor {
    CommandExecutor::with_base_dir(Arc::new(|_| panic!("no command here publishes")), base_dir.to_path_buf())
}

fn request(command: IpcCommand, args: &[(&str, &str)]) -> IpcRequest {
    args.iter().fold(IpcRequest { request_id: 41, ..IpcRequest::new(command) }, |r, (k, v)| r.arg(k, *v))
}

/// The refusal text, asserting it is one.
fn refused(executor: &mut CommandExecutor, command: IpcCommand, args: &[(&str, &str)]) -> String {
    let response = executor.execute(&request(command, args)).unwrap();
    assert!(!response.success, "{command:?} {args:?} was accepted: {response:?}");
    assert_eq!(response.request_id, 41);
    response.error
}

fn refuses(command: IpcCommand, cases: &[&[(&str, &str)]], expected: &str) {
    let base = TempDir::new("refuse");
    let mut executor = executor(&base.0);
    for args in cases {
        assert_eq!(refused(&mut executor, command, args), expected, "{command:?} {args:?}");
    }
}

#[test]
fn ping_answers_pong_and_shutdown_succeeds() {
    let base = TempDir::new("ping");
    let mut executor = executor(&base.0);
    let pong = executor.execute(&request(IpcCommand::Ping, &[])).unwrap();
    assert_eq!((pong.success, pong.request_id, pong.data["pong"].as_str()), (true, 41, "1"));
    assert!(executor.execute(&request(IpcCommand::Shutdown, &[])).unwrap().success);
}

#[test]
fn device_commands_refuse_malformed_instance_ids() {
    let long = "A".repeat(201);
    for command in [IpcCommand::EnableDevice, IpcCommand::DisableDevice, IpcCommand::RestartDevice] {
        refuses(
            command,
            &[
                &[],
                &[("instanceId", "")],
                &[("instanceId", &long)],
                &[("instanceId", "ROOT\\DISPLAY\\0000 & del")],
                &[("instanceId", "a;b")],
                &[("instanceId", "ROOT/x")],
                &[("id", "ROOT\\DISPLAY\\0000")],
            ],
            "Invalid device instance id.",
        );
    }
}

// Read-only: lists this PC's display nodes, finds no such device, and acts on nothing.
#[test]
fn device_commands_refuse_devices_that_are_not_the_virtual_display() {
    let base = TempDir::new("device");
    let mut executor = executor(&base.0);
    let graphics_card = r"PCI\VEN_10DE&DEV_2204&SUBSYS_00000000&REV_A1\4&0&0&0008";
    for command in [IpcCommand::EnableDevice, IpcCommand::DisableDevice, IpcCommand::RestartDevice] {
        for id in [r"ROOT\OPTIMA_NO_SUCH_DEVICE\0000", graphics_card] {
            assert_eq!(refused(&mut executor, command, &[("instanceId", id)]), "The device is not a recognized virtual display device.");
        }
    }
}

#[test]
fn write_vdd_pipe_allows_one_pipe_and_one_command() {
    refuses(
        IpcCommand::WriteVddPipe,
        &[
            &[],
            &[("command", "RELOAD_DRIVER")],
            &[("pipeName", "mttvirtualdisplaypipe"), ("command", "RELOAD_DRIVER")],
            &[("pipeName", r"\\.\pipe\MTTVirtualDisplayPipe"), ("command", "RELOAD_DRIVER")],
            &[("pipeName", "optima-elev-1"), ("command", "RELOAD_DRIVER")],
        ],
        "Pipe name not allowed.",
    );
    refuses(
        IpcCommand::WriteVddPipe,
        &[
            &[("pipeName", "MTTVirtualDisplayPipe")],
            &[("pipeName", "MTTVirtualDisplayPipe"), ("command", "reload_driver")],
            &[("pipeName", "MTTVirtualDisplayPipe"), ("command", "SETDISPLAYCOUNT 5")],
            &[("pipeName", "MTTVirtualDisplayPipe"), ("command", "")],
        ],
        "Pipe command not allowed.",
    );
}

#[test]
fn start_etw_refuses_bad_process_ids_and_intervals_before_any_session() {
    refuses(
        IpcCommand::StartEtw,
        &[
            &[],
            &[("pids", "abc")],
            &[("pids", "0")],
            &[("pids", "-5")],
            &[("pids", "4242,x")],
            &[("pids", "1.5")],
            &[("pids", "99999999999")],
            &[("pid", "0")],
            &[("pids", "٤٢")],
        ],
        "Invalid process id.",
    );
    let seventeen: Vec<String> = (1..=17).map(|n| (n * 4).to_string()).collect();
    refuses(
        IpcCommand::StartEtw,
        &[&[("pids", "")], &[("pids", " , ,")], &[("pids", &seventeen.join(","))]],
        "Between 1 and 16 process ids are required.",
    );
    refuses(
        IpcCommand::StartEtw,
        &[
            &[("pids", "4242"), ("intervalMs", "249")],
            &[("pids", "4242"), ("intervalMs", "2001")],
            &[("pid", "4242"), ("intervalMs", "fast")],
            &[("pids", "4242"), ("intervalMs", "")],
        ],
        "intervalMs must be between 250 and 2000.",
    );
}

#[test]
fn stop_etw_without_a_capture_is_refused() {
    refuses(IpcCommand::StopEtw, &[&[]], "No ETW session is running.");
}

#[test]
fn the_probe_and_the_latency_scan_refuse_bad_durations() {
    refuses(
        IpcCommand::RunEtwProbe,
        &[&[("durationSeconds", "2")], &[("durationSeconds", "31")], &[("durationSeconds", "ten")]],
        "durationSeconds must be between 3 and 30.",
    );
    // The scan has no default, and takes digits only.
    refuses(
        IpcCommand::RunLatencyScan,
        &[
            &[],
            &[("durationSeconds", "2")],
            &[("durationSeconds", "31")],
            &[("durationSeconds", "+5")],
            &[("durationSeconds", " 5")],
            &[("durationSeconds", "5.0")],
        ],
        "durationSeconds must be between 3 and 30.",
    );
}

#[test]
fn install_driver_takes_only_an_inf_inside_the_application_folder() {
    let base = TempDir::new("install");
    std::fs::write(base.0.join("present.inf"), "x").unwrap();
    let outside = TempDir::new("install-outside");
    std::fs::write(outside.0.join("evil.inf"), "x").unwrap();
    let sibling = PathBuf::from(format!("{}2", base.0.display()));
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::write(sibling.join("x.inf"), "x").unwrap();

    let p = |path: PathBuf| path.to_string_lossy().into_owned();
    let (missing, evil, escaping, wrong_type) = (
        p(base.0.join("absent.inf")),
        p(outside.0.join("evil.inf")),
        p(base.0.join(r"sub\..\..").join(outside.0.file_name().unwrap()).join("evil.inf")),
        p(base.0.join("present.txt")),
    );
    let (prefix_sibling, windows_inf, too_long) =
        (p(sibling.join("x.inf")), r"C:\Windows\INF\machine.inf".to_string(), format!("{}\\{}.inf", base.0.display(), "a".repeat(400)));
    let cases: Vec<Vec<(&str, &str)>> = [missing.as_str(), &evil, &escaping, &wrong_type, &prefix_sibling, &windows_inf, &too_long, "", "   "]
        .iter()
        .map(|path| vec![("infPath", *path), ("hardwareId", r"Root\MttVDD")])
        .collect();
    let mut executor = executor(&base.0);
    assert_eq!(refused(&mut executor, IpcCommand::InstallDriver, &[("hardwareId", r"Root\MttVDD")]), "Driver package path is not acceptable.");
    for args in &cases {
        assert_eq!(refused(&mut executor, IpcCommand::InstallDriver, args), "Driver package path is not acceptable.", "{args:?}");
    }
    let _ = std::fs::remove_dir_all(&sibling);

    // Inside and present, in any case: the path passes, and the hardware id is checked next.
    let present = p(base.0.join("PRESENT.INF"));
    for (id, expected) in [
        (None, "Invalid hardware id."),
        (Some(""), "Invalid hardware id."),
        (Some("Root\\MttVDD\" /x"), "Invalid hardware id."),
        (Some(r"Root\MttVDD"), "That is not the driver Optima ships."),
    ] {
        let mut args = vec![("infPath", present.as_str())];
        args.extend(id.map(|id| ("hardwareId", id)));
        assert_eq!(refused(&mut executor, IpcCommand::InstallDriver, &args), expected, "{id:?}");
    }
}

#[test]
fn install_and_uninstall_act_on_the_bundled_driver_only() {
    // The repository root has the shipped drivers folder: Root\MttVDD is the bundled id there.
    let mut executor = executor(&repo_root());
    let inf = repo_root().join(r"drivers\VirtualDisplayDriver\x64\MttVDD.inf").to_string_lossy().into_owned();
    for id in [r"PCI\VEN_10DE&DEV_2204", r"Root\MttVDD2", r"Root\BasicDisplay"] {
        assert_eq!(
            refused(&mut executor, IpcCommand::InstallDriver, &[("infPath", &inf), ("hardwareId", id)]),
            "That is not the driver Optima ships."
        );
        assert_eq!(
            refused(&mut executor, IpcCommand::UninstallDriver, &[("hardwareId", id), ("infName", "MttVDD.inf")]),
            "That is not the driver Optima ships."
        );
    }
    assert!(executor.is_bundled_hardware_id(r"ROOT\MTTVDD"), "matched in any case");

    // A folder without the package ships no driver at all.
    let base = TempDir::new("uninstall");
    let mut bare = super::tests::executor(&base.0);
    assert_eq!(refused(&mut bare, IpcCommand::UninstallDriver, &[("hardwareId", r"Root\MttVDD")]), "That is not the driver Optima ships.");
    refuses(
        IpcCommand::UninstallDriver,
        &[&[], &[("hardwareId", "")], &[("hardwareId", "Root\\MttVDD;")], &[("hardwareId", &"R".repeat(201))]],
        "Invalid hardware id.",
    );
}

#[test]
fn ensure_vdd_settings_refuses_other_files_and_bad_content() {
    let ok_path = r"C:\VirtualDisplayDriver\vdd_settings.xml";
    let long = format!(r"C:\{}\vdd_settings.xml", "d".repeat(400));
    refuses(
        IpcCommand::EnsureVddSettings,
        &[
            &[],
            &[("path", ""), ("content", "x")],
            &[("path", r"C:\Windows\System32\drivers\etc\hosts"), ("content", "x")],
            &[("path", r"C:\x\vdd_settings.xml.bak"), ("content", "x")],
            &[("path", r"C:\x\vdd_settings.xml\"), ("content", "x")],
            &[("path", &long), ("content", "x")],
        ],
        "Settings path is not acceptable.",
    );
    let huge = "x".repeat(64 * 1024 + 1);
    refuses(
        IpcCommand::EnsureVddSettings,
        &[&[("path", ok_path)], &[("path", ok_path), ("content", "")], &[("path", ok_path), ("content", &huge)]],
        "Settings content is missing or too large.",
    );
}

#[test]
fn ensure_vdd_settings_writes_only_the_default_and_never_over_a_file() {
    let base = TempDir::new("vdd");
    let mut executor = executor(&base.0);
    let path = base.0.join(r"VirtualDisplayDriver\VDD_Settings.xml");
    let args = [("path", path.to_str().unwrap()), ("content", "<caller chose this/>")];
    let first = executor.execute(&request(IpcCommand::EnsureVddSettings, &args)).unwrap();
    assert_eq!((first.success, first.data["created"].as_str()), (true, "1"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_XML, "the default, not what the caller sent");

    std::fs::write(&path, "mine").unwrap();
    let second = executor.execute(&request(IpcCommand::EnsureVddSettings, &args)).unwrap();
    assert_eq!((second.success, second.data["created"].as_str()), (true, "0"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
}

fn hklm_dword_tweak() -> (&'static str, &'static TweakValue) {
    let tweak = tweak_catalog::all()
        .iter()
        .find(|t| t.values.iter().any(|v| v.hive == TweakHive::LocalMachine && v.kind == TweakValueKind::Dword))
        .expect("an HKLM DWORD tweak");
    (tweak.id.as_str(), tweak.values.iter().find(|v| v.hive == TweakHive::LocalMachine && v.kind == TweakValueKind::Dword).unwrap())
}

#[test]
fn apply_tweak_values_refuses_anything_but_a_catalog_tweaks_own_hklm_values() {
    let (id, value) = hklm_dword_tweak();
    let key = tweak_catalog::value_key(value);
    let json = |data: &str| format!(r#"{{"{}":{data}}}"#, key.replace('\\', r"\\"));

    refuses(
        IpcCommand::ApplyTweakValues,
        &[&[], &[("tweakId", "no-such-tweak"), ("values", "{}")], &[("tweakId", &id.to_uppercase()), ("values", &json("\"1\""))]],
        "Unknown tweak id.",
    );
    let oversized = "x".repeat(8 * 1024 + 1);
    refuses(
        IpcCommand::ApplyTweakValues,
        &[&[("tweakId", id)], &[("tweakId", id), ("values", "")], &[("tweakId", id), ("values", &oversized)]],
        "Missing or oversized values payload.",
    );
    refuses(
        IpcCommand::ApplyTweakValues,
        &[
            &[("tweakId", id), ("values", "not json")],
            &[("tweakId", id), ("values", &json("1"))],
            &[("tweakId", id), ("values", r#"{"a":"1",}"#)],
            &[("tweakId", id), ("values", "[]")],
        ],
        "Values payload is not valid JSON.",
    );
    refuses(
        IpcCommand::ApplyTweakValues,
        &[&[("tweakId", id), ("values", "null")], &[("tweakId", id), ("values", "{}")]],
        "Values payload is empty.",
    );

    let base = TempDir::new("tweak");
    let mut executor = executor(&base.0);
    let foreign = r#"{"SYSTEM\\CurrentControlSet\\Services\\Tcpip::Start":"4"}"#;
    assert_eq!(
        refused(&mut executor, IpcCommand::ApplyTweakValues, &[("tweakId", id), ("values", foreign)]),
        format!(r"Value 'SYSTEM\CurrentControlSet\Services\Tcpip::Start' is not an HKLM value of tweak '{id}'.")
    );
    // A tweak's HKCU value is not the helper's to write.
    if let Some((user_tweak, user_value)) =
        tweak_catalog::all().iter().find_map(|t| t.values.iter().find(|v| v.hive == TweakHive::CurrentUser).map(|v| (t.id.as_str(), v)))
    {
        let user_key = tweak_catalog::value_key(user_value);
        let payload = format!(r#"{{"{}":"1"}}"#, user_key.replace('\\', r"\\"));
        assert_eq!(
            refused(&mut executor, IpcCommand::ApplyTweakValues, &[("tweakId", user_tweak), ("values", &payload)]),
            format!("Value '{user_key}' is not an HKLM value of tweak '{user_tweak}'.")
        );
    }
    let too_long = json(&format!("\"{}\"", "9".repeat(257)));
    assert_eq!(refused(&mut executor, IpcCommand::ApplyTweakValues, &[("tweakId", id), ("values", &too_long)]), "Value data is too long.");
    for bad in ["abc", "-1", "4294967296", "1.0", "0x10"] {
        let payload = json(&format!("\"{bad}\""));
        assert_eq!(
            refused(&mut executor, IpcCommand::ApplyTweakValues, &[("tweakId", id), ("values", &payload)]),
            format!("'{bad}' is not a valid DWORD for '{key}'.")
        );
    }
}

#[test]
fn the_standby_cleaner_refuses_missing_or_out_of_range_thresholds() {
    let message = "The memory cleaner thresholds are missing or out of range.";
    let good = [("freeBelowMb", "1024"), ("standbyAboveMb", "1024"), ("intervalMs", "5000")];
    let with = |k: &'static str, v: &'static str| good.iter().map(|&(a, b)| if a == k { (a, v) } else { (a, b) }).collect::<Vec<_>>();
    let cases = [
        good[1..].to_vec(),
        with("freeBelowMb", "1"),
        with("standbyAboveMb", "99999999"),
        with("intervalMs", "999"),
        with("intervalMs", "+5000"),
        with("freeBelowMb", "-1024"),
        with("freeBelowMb", " 1024"),
    ];
    let base = TempDir::new("standby");
    let mut executor = executor(&base.0);
    for args in &cases {
        assert_eq!(refused(&mut executor, IpcCommand::StartStandbyCleaner, args), message, "{args:?}");
    }
    // Stopping a cleaner that never ran is fine.
    assert!(executor.execute(&request(IpcCommand::StopStandbyCleaner, &[])).unwrap().success);
}

#[test]
fn the_shield_starts_only_in_a_known_mode_and_only_when_it_is_the_built_file() {
    refuses(IpcCommand::LaunchShield, &[&[], &[("mode", "PLAY")], &[("mode", "play ")], &[("mode", "debug")]], "Invalid mode.");

    let base = TempDir::new("shield");
    let executor = executor(&base.0);
    let message = |answer: Answer| answer.unwrap().unwrap_err();
    assert_eq!(message(executor.launch_shield(Some("play"), None)), "This build of Optima has no protection module.");
    assert_eq!(message(executor.launch_shield(Some("watch"), Some(""))), "This build of Optima has no protection module.");
    assert!(
        message(executor.launch_shield(Some("play"), Some("AB"))).starts_with("Optima Shield could not be started: "),
        "no file beside the helper"
    );
    std::fs::write(base.0.join("Optima.Shield.exe"), "not the shield").unwrap();
    assert_eq!(
        message(executor.launch_shield(Some("watch"), Some("0".repeat(64).as_str()))),
        "Optima Shield is not the file this version of Optima was built with."
    );

    // This build: from source (no vendor/shield file) it refuses outright, as 0.8.8 did.
    let mut executor = super::tests::executor(&base.0);
    let error = refused(&mut executor, IpcCommand::LaunchShield, &[("mode", "play")]);
    if SHIELD_SHA256.is_none() {
        assert_eq!(error, "This build of Optima has no protection module.");
    } else {
        assert_eq!(error, "Optima Shield is not the file this version of Optima was built with.");
    }
}

#[test]
fn only_the_two_virtualization_features_can_be_enabled() {
    refuses(
        IpcCommand::EnableWindowsFeature,
        &[
            &[],
            &[("feature", "Microsoft-Hyper-V-All")],
            &[("feature", "HypervisorPlatform ")],
            &[("feature", "TelnetClient")],
            &[("feature", "VirtualMachinePlatform /all")],
        ],
        "The feature name is not on the allowed list.",
    );
}

#[test]
fn bcdedit_output_gives_the_hypervisor_launch_type() {
    let output = "Windows Boot Loader\r\n-------------------\r\nidentifier              {current}\r\nhypervisorlaunchtype    Auto\r\n";
    assert_eq!(hypervisor_launch_type(output), "Auto");
    assert_eq!(hypervisor_launch_type("HYPERVISORLAUNCHTYPE Off\n"), "Off");
    assert_eq!(hypervisor_launch_type("identifier {current}\r\n"), "unknown");
}

const ENUM_DRIVERS: &str = "Microsoft PnP Utility\r\n\r\nPublished Name:     oem12.inf\r\nOriginal Name:      mttvdd.inf\r\nProvider Name:      MikeTheTech\r\nClass Name:         Display adapters\r\n\r\nPublished Name:     oem3.inf\r\nOriginal Name:      myvdd.inf\r\nProvider Name:      Someone\r\n\r\nPublished Name:     OEM40.INF\r\nOriginal Name:      MttVDD.inf\r\nProvider Name:      MikeTheTech\r\n\r\nPublished Name:     oem12.inf\r\nOriginal Name:      mttvdd.inf\r\n";

#[test]
fn staged_packages_are_found_by_their_whole_original_name() {
    assert_eq!(find_published_driver_names(ENUM_DRIVERS, "MttVDD.inf"), ["oem12.inf", "oem40.inf"]);
    assert_eq!(find_published_driver_names(ENUM_DRIVERS, "vdd.inf"), Vec::<String>::new(), "vdd.inf is not myvdd.inf");
    assert_eq!(find_published_driver_names(ENUM_DRIVERS, "myvdd.inf"), ["oem3.inf"]);
    assert_eq!(find_published_driver_names(&ENUM_DRIVERS.replace("\r\n", "\n"), "mttvdd.inf"), ["oem12.inf", "oem40.inf"]);
    // A published name is never looked up: it would match that package's own entry.
    assert!(find_published_driver_names(ENUM_DRIVERS, "oem12.inf").is_empty());
    assert!(find_published_driver_names(ENUM_DRIVERS, "OEM3.INF").is_empty());
    // Regex characters in the name are literal.
    assert!(find_published_driver_names(ENUM_DRIVERS, "mttvdd.in.").is_empty());
}

#[test]
fn only_plain_inf_names_are_used_for_package_deletion() {
    assert!(is_safe_inf_name("MttVDD.inf") && is_safe_inf_name("a.INF"));
    for bad in ["x.inf /force", "..\\x.inf", "a.inf.bak", ".inf", &format!("{}.inf", "a".repeat(97))] {
        assert!(!is_safe_inf_name(bad), "{bad}");
    }
}

#[test]
fn numbers_parse_as_dotnet_did() {
    assert_eq!(parse_integer(" 42 "), Some(42));
    assert_eq!(parse_integer("+7"), Some(7));
    assert_eq!(parse_integer("-0"), Some(0));
    for bad in ["", " ", "1.0", "4 2", "0x10", "٣", "--1"] {
        assert_eq!(parse_integer(bad), None, "{bad}");
    }
    assert_eq!(parse_i32("2147483648"), None);
    let args: IpcArgs = [("a".to_string(), "30".to_string()), ("b".to_string(), "+3".to_string())].into_iter().collect();
    assert_eq!((read_int(&args, "a"), read_int(&args, "b"), read_int(&args, "c")), (Some(30), None, None));
}

#[test]
fn dism_progress_is_written_as_0_dot_hash() {
    assert_eq!(percent_text(45.3), "45.3");
    assert_eq!(percent_text(100.0), "100");
    assert_eq!(percent_text(0.0), "0");
    let caps = PROGRESS_PERCENT.captures("[==========                 18.3%                          ]").unwrap();
    assert_eq!(&caps[1], "18.3");
}

#[test]
fn a_path_is_inside_the_folder_only_below_it() {
    let root = Path::new(r"C:\Program Files\Optima");
    assert!(inside(r"C:\Program Files\Optima\drivers\x.inf", root).is_some());
    assert!(inside(r"c:\program files\OPTIMA\drivers", root).is_some());
    assert!(inside(r"C:\Program Files\Optima2\x.inf", root).is_none());
    assert!(inside(r"C:\Program Files\Optima", root).is_none(), "the folder itself is not below it");
    assert!(inside(r"C:\Program Files\Optima\..\x.inf", root).is_none());
    assert!(is_acceptable_settings_path(r"D:\VDD\VDD_SETTINGS.XML") && !is_acceptable_settings_path("   "));
}

// Changes this PC: writes HKLM values of a catalog tweak (its enabled data, then its default).
// Elevated, by hand only.
#[test]
#[ignore]
fn a_tweak_value_is_written_and_restored() {
    let (id, value) = hklm_dword_tweak();
    let base = TempDir::new("tweak-live");
    let mut executor = executor(&base.0);
    let key = tweak_catalog::value_key(value).replace('\\', r"\\");
    for data in [format!("\"{}\"", value.enabled_data), value.default_data.as_ref().map_or("null".into(), |d| format!("\"{d}\""))] {
        let payload = format!(r#"{{"{key}":{data}}}"#);
        assert!(executor.execute(&request(IpcCommand::ApplyTweakValues, &[("tweakId", id), ("values", &payload)])).unwrap().success);
    }
}

// Needs administrator rights (bcdedit). Read-only.
#[test]
#[ignore]
fn bcd_reads_elevated() {
    let base = TempDir::new("bcd");
    let response = executor(&base.0).execute(&request(IpcCommand::ReadBcdVirtualization, &[])).unwrap();
    assert!(response.success, "{response:?}");
}
