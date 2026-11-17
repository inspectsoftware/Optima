//! The setup's one-shot mode (InstallDriverCommand.cs): `Optima.Watchdog.exe --install-driver
//! [<folder>]` stages the bundled virtual display driver, gives it a device node and writes the
//! default settings file, then exits instead of serving the pipe. The setup runs as administrator and
//! starts this helper directly, so the driver is in place when Optima first opens.
//!
//! Exit codes: 0 installed (or already installed), 1 the install failed, 2 nothing installable was
//! found in the folder, 3 the arguments were rejected.

use std::path::{Path, PathBuf};

use tracing::{info, warn};

use optima_core::configuration::driver_settings::DEFAULT_XML;
use optima_core::detection::driver_package;

use crate::executor::{inside, install_driver_package};

pub const SWITCH: &str = "--install-driver";

/// `args` without the exe name: the switch, then the folder when one is given.
pub fn run(args: &[String]) -> i32 {
    run_in(args, &crate::exe_dir())
}

fn run_in(args: &[String], base_dir: &Path) -> i32 {
    let folder = args.get(1).filter(|a| !a.is_empty()).map(PathBuf::from).unwrap_or_else(|| base_dir.join("drivers"));
    // Inside the application folder only, so a stray argument can never point the admin-only
    // install at an arbitrary INF.
    if inside(&folder.to_string_lossy(), base_dir).is_none() {
        info!("{SWITCH} rejected folder {}", folder.display());
        eprintln!("Refusing a driver folder outside the application directory.");
        return 3;
    }

    let Some(package) = driver_package::find(&folder, optima_win::driver::os_architecture(), &mut |note| info!("{note}")) else {
        info!("{SWITCH}: no installable driver package in {}", folder.display());
        eprintln!("No Display-class driver package for this architecture was found in {}.", folder.display());
        return 2;
    };

    info!("Installing the bundled driver {} ({}) from {}", package.display_name, package.hardware_id, package.inf_path);
    if !package.has_catalog {
        warn!("Driver package {} has no .cat catalog; Windows will very likely reject it", package.inf_path);
    }

    // Written before the device node exists, so the driver already has modes to advertise the first
    // time it loads; an existing file is never touched.
    ensure_default_settings_file();

    let error = match install_driver_package(&package.inf_path, &package.hardware_id, false) {
        Ok(installed) if installed.success => {
            info!(
                "Virtual display driver installed (already present: {}, restart required: {})",
                installed.already_present, installed.reboot_required
            );
            return 0;
        }
        Ok(installed) => installed.error,
        Err(e) => e.to_string(),
    };
    warn!("{SWITCH} failed: {error}");
    eprintln!("{error}");
    1
}

fn ensure_default_settings_file() {
    // Where the driver will read it: an earlier install of the driver may have set VDDPATH.
    let path = PathBuf::from(optima_win::driver::settings_location(None).0);
    if path.exists() {
        return;
    }
    let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, DEFAULT_XML));
    match written {
        Ok(()) => info!("Default driver settings written to {}", path.display()),
        Err(e) => warn!("Could not write {}: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::tests::TempDir;

    fn args(folder: Option<&str>) -> Vec<String> {
        [SWITCH].into_iter().chain(folder).map(String::from).collect()
    }

    #[test]
    fn a_folder_outside_the_application_is_refused() {
        let base = TempDir::new("install-driver");
        assert_eq!(run_in(&args(Some(r"C:\Windows\INF")), &base.0), 3);
        let sibling = format!("{}-other", base.0.display());
        assert_eq!(run_in(&args(Some(&sibling)), &base.0), 3);
        let escaping = base.0.join(r"drivers\..\..");
        assert_eq!(run_in(&args(Some(&escaping.to_string_lossy())), &base.0), 3);
    }

    #[test]
    fn without_a_package_the_exit_code_is_2() {
        let base = TempDir::new("install-driver");
        assert_eq!(run_in(&args(None), &base.0), 2, "no drivers folder");
        std::fs::create_dir_all(base.0.join(r"drivers\x64")).unwrap();
        std::fs::write(base.0.join(r"drivers\x64\readme.txt"), "no inf here").unwrap();
        assert_eq!(run_in(&args(Some("")), &base.0), 2, "an empty argument means the default folder");
        assert_eq!(run_in(&args(Some(&base.0.join("drivers").to_string_lossy())), &base.0), 2);
    }

    // Changes this PC: installs the repository's virtual display driver. Elevated, by hand only.
    #[test]
    #[ignore]
    fn the_bundled_driver_installs() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..");
        assert_eq!(run_in(&args(None), &std::path::absolute(repo).unwrap()), 0);
    }
}
