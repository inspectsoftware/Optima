//! Installs the virtual display driver that ships alongside the application (VddDriverInstaller.cs),
//! so an end user never opens Device Manager or runs devcon. The install itself is the elevated
//! helper's.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing::{debug, info, warn};

use optima_core::abstractions::{DriverInstallResult, DriverInstaller, DriverPackageInfo, DriverState, ElevationBroker};
use optima_core::configuration::SettingsService;
use optima_core::configuration::driver_settings::DEFAULT_XML;
use optima_core::detection::driver_package;
use optima_core::error::{Cancel, Result, UserFriendlyError};
use optima_core::ipc::{IpcCommand, IpcRequest};

use super::mtt_vdd::{DEVICE_NAME_MARKER, has_no_driver};
use crate::pnp::PnpDeviceLocator;

pub const BUNDLED_DRIVER_FOLDER: &str = "drivers";

pub struct VddDriverInstaller {
    elevation: Arc<dyn ElevationBroker>,
    devices: Arc<PnpDeviceLocator>,
    settings: Arc<SettingsService>,
    driver_folder: PathBuf,
    last_logged_inf: Mutex<Option<String>>,
}

fn user_error(code: &str, title: &str, explanation: &str, fixes: &[&str]) -> UserFriendlyError {
    UserFriendlyError::new(code, title, explanation, fixes)
}

impl VddDriverInstaller {
    /// The package in the `drivers` folder next to the running exe.
    pub fn new(elevation: Arc<dyn ElevationBroker>, devices: Arc<PnpDeviceLocator>, settings: Arc<SettingsService>) -> Self {
        let folder = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
        Self::with_folder(elevation, devices, settings, folder.join(BUNDLED_DRIVER_FOLDER))
    }

    pub fn with_folder(elevation: Arc<dyn ElevationBroker>, devices: Arc<PnpDeviceLocator>, settings: Arc<SettingsService>, driver_folder: PathBuf) -> Self {
        Self { elevation, devices, settings, driver_folder, last_logged_inf: Mutex::new(None) }
    }

    fn ensure_settings_file(&self, cancel: &Cancel) -> Result<()> {
        let path = super::settings_location(self.settings.get()?.vdd_settings_path.as_deref()).0;
        if Path::new(&path).is_file() {
            return Ok(());
        }
        let request = IpcRequest::new(IpcCommand::EnsureVddSettings).arg("path", path.as_str()).arg("content", DEFAULT_XML);
        let response = self.elevation.send(request, cancel)?;
        if response.success {
            info!("Driver settings file ensured at {path}");
        } else {
            warn!("Could not create the driver settings file at {path}: {}", response.error);
        }
        Ok(())
    }
}

impl DriverInstaller for VddDriverInstaller {
    fn find_bundled_package(&self) -> Option<DriverPackageInfo> {
        // The same selection runs inside the elevated helper's one-shot install mode, so the package
        // the setup installs is always the package this app would have installed.
        let architecture = super::os_architecture();
        let package = driver_package::find(&self.driver_folder, architecture, &mut |note| debug!("{note}"))?;
        let mut last = self.last_logged_inf.lock().unwrap();
        if last.as_deref() != Some(package.inf_path.as_str()) {
            info!("Bundled driver selected: {} {} for {architecture:?} ({})", package.display_name, package.hardware_id, package.inf_path);
            *last = Some(package.inf_path.clone());
        }
        Some(package)
    }

    fn state(&self) -> Result<DriverState> {
        // A node Windows bound no driver to (codes 1, 18, 28) is a failed install, not an installed
        // driver: reading it as installed hid the Install driver button that rebuilds it.
        if self.devices.find_display_devices(DEVICE_NAME_MARKER).iter().any(|d| !has_no_driver(d.problem_code)) {
            return Ok(DriverState::Installed);
        }
        Ok(if self.find_bundled_package().is_some() { DriverState::NotInstalledPackageAvailable } else { DriverState::NotInstalledNoPackage })
    }

    fn install(&self, cancel: &Cancel) -> Result<DriverInstallResult> {
        let Some(package) = self.find_bundled_package() else {
            return Ok(DriverInstallResult::fail(user_error(
                "DRIVER_PACKAGE_MISSING",
                "No virtual display driver is bundled with this build.",
                &format!("Optima installs a driver from its '{BUNDLED_DRIVER_FOLDER}' folder, but that folder is empty or absent."),
                &[
                    &format!("Place a virtual display driver package (.inf, .cat and its files) in the '{BUNDLED_DRIVER_FOLDER}' folder next to Optima.exe"),
                    "Or install a virtual display driver yourself and Optima will detect and use it",
                ],
            )));
        };
        if !package.has_catalog {
            warn!("Driver package {} has no .cat catalog; Windows will very likely reject it", package.inf_path);
        }
        if !self.elevation.ensure_started(cancel)? {
            return Ok(DriverInstallResult::fail(user_error(
                "ELEVATION_DECLINED",
                "Administrator access is required to install a display driver.",
                "Installing a driver is a system-level change, so Windows requires approval.",
                &["Choose Yes on the administrator prompt and try again"],
            )));
        }

        info!("Installing bundled driver {} ({}) from {}", package.display_name, package.hardware_id, package.inf_path);
        let request = IpcRequest::new(IpcCommand::InstallDriver)
            .arg("infPath", package.inf_path.as_str())
            .arg("hardwareId", package.hardware_id.as_str())
            // The Display page's button is the only caller, and it is pressed to fix a fault.
            // Optima's own restore leaves a faulty node at code 22, which would otherwise read as
            // fine and be kept, so the press would change nothing.
            .arg("rebuild", "1");
        let response = self.elevation.send(request, cancel)?;
        if !response.success {
            let mut error = user_error(
                "DRIVER_INSTALL_FAILED",
                "The virtual display driver could not be installed.",
                &response.error,
                &[
                    "Confirm the bundled driver package is digitally signed, since Windows refuses unsigned driver packages",
                    "Check that the package targets 64-bit Windows 11",
                    "See the log on the Debug page for the exact installer error",
                ],
            );
            error.developer_details = format!("inf: {}\nhardwareId: {}\ncatalog present: {}", package.inf_path, package.hardware_id, package.has_catalog);
            return Ok(DriverInstallResult::fail(error));
        }

        self.ensure_settings_file(cancel)?;
        let restart_required = response.data.get("restartRequired").is_some_and(|v| v == "1");
        info!("Virtual display driver installed (restart required: {restart_required})");
        Ok(DriverInstallResult::ok(restart_required))
    }

    fn uninstall(&self, cancel: &Cancel) -> Result<DriverInstallResult> {
        let Some(package) = self.find_bundled_package() else {
            return Ok(DriverInstallResult::fail(user_error(
                "DRIVER_PACKAGE_MISSING",
                "Optima cannot remove a driver it did not install.",
                "The bundled driver package is not present, so the hardware id to remove is unknown.",
                &["Remove the device from Device Manager under Display adapters"],
            )));
        };
        if !self.elevation.ensure_started(cancel)? {
            return Ok(DriverInstallResult::fail(user_error(
                "ELEVATION_DECLINED",
                "Administrator access is required to remove a display driver.",
                "Removing a device is a system-level change.",
                &["Choose Yes on the administrator prompt and try again"],
            )));
        }
        let inf_name = Path::new(&package.inf_path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let request = IpcRequest::new(IpcCommand::UninstallDriver).arg("hardwareId", package.hardware_id.as_str()).arg("infName", inf_name);
        let response = self.elevation.send(request, cancel)?;
        if !response.success {
            return Ok(DriverInstallResult::fail(user_error(
                "DRIVER_UNINSTALL_FAILED",
                "The virtual display driver could not be removed.",
                &response.error,
                &["Remove the device from Device Manager under Display adapters"],
            )));
        }
        let removed = response.data.get("removed").cloned().unwrap_or_default();
        let packages = response.data.get("packagesDeleted").cloned().unwrap_or_else(|| "0".into());
        info!("Virtual display driver removed ({removed} device(s), {packages} driver package(s))");
        Ok(DriverInstallResult::ok(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fakes::{FakeBroker, temp_settings};

    fn installer(folder: PathBuf) -> (VddDriverInstaller, Arc<FakeBroker>) {
        let broker = Arc::new(FakeBroker::default());
        let (settings, _) = temp_settings();
        (VddDriverInstaller::with_folder(broker.clone(), Arc::new(PnpDeviceLocator::new()), settings, folder), broker)
    }

    #[test]
    fn without_a_bundled_package_nothing_is_asked_of_the_helper() {
        let (installer, broker) = installer(PathBuf::from(r"C:\no\such\drivers"));
        assert_eq!(installer.find_bundled_package(), None);
        for result in [installer.install(&Cancel::new()).unwrap(), installer.uninstall(&Cancel::new()).unwrap()] {
            assert!(!result.success);
            assert_eq!(result.error.unwrap().code, "DRIVER_PACKAGE_MISSING");
        }
        assert_eq!(broker.prompts(), 0);
        assert!(broker.sent().is_empty());
        // Read-only: this PC's display nodes decide between installed and not.
        assert!(matches!(installer.state().unwrap(), DriverState::Installed | DriverState::NotInstalledNoPackage));
    }

    #[test]
    fn the_repos_driver_package_is_found_and_a_declined_prompt_installs_nothing() {
        let (installer, broker) = installer(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../drivers"));
        let package = installer.find_bundled_package().expect("drivers/ holds the x64 and arm64 packages");
        assert!(text_eq(&package.hardware_id, r"Root\MttVDD") && package.has_catalog, "{package:?}");

        let result = installer.install(&Cancel::new()).unwrap();
        assert_eq!(result.error.unwrap().code, "ELEVATION_DECLINED");
        assert_eq!(broker.prompts(), 1);
        assert!(broker.sent().is_empty());
    }

    fn text_eq(a: &str, b: &str) -> bool {
        optima_core::text::eq_ignore_case(a, b)
    }
}
