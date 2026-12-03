//! Optima.Driver: the virtual display (the MikeTheTech-style IddCx driver, or the developer's mock),
//! the provider choice between them, and the bundled driver's installer.

pub mod installer;
pub mod mock;
pub mod mtt_vdd;
pub mod selecting;

use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW};
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};
use windows::core::HSTRING;

use optima_core::abstractions::VirtualDisplayProvider;
use optima_core::configuration::driver_settings::{self, REGISTRY_KEY, REGISTRY_VALUE};
use optima_core::detection::Architecture;
use optima_core::error::{Cancel, Error, Result};
use optima_core::models::DisplayMode;

pub use installer::VddDriverInstaller;
pub use mock::MockVirtualDisplayProvider;
pub use mtt_vdd::MttVddProvider;
pub use selecting::SelectingVirtualDisplayProvider;

/// The VDDPATH folder the driver reads its settings from, read-only. The driver is 64-bit and reads
/// the 64-bit view, so that view is asked for whatever this build is.
pub fn read_vdd_path() -> Option<String> {
    let (key, value) = (HSTRING::from(REGISTRY_KEY), HSTRING::from(REGISTRY_VALUE));
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let mut bytes = 0u32;
    // SAFETY: a size query, then a buffer of the size it gave.
    unsafe {
        if RegGetValueW(HKEY_LOCAL_MACHINE, &key, &value, flags, None, None, Some(&mut bytes)).is_err() || bytes == 0 {
            return None;
        }
        let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
        RegGetValueW(HKEY_LOCAL_MACHINE, &key, &value, flags, None, Some(buffer.as_mut_ptr().cast()), Some(&mut bytes)).ok().ok()?;
        let text = &buffer[..buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len())];
        Some(String::from_utf16_lossy(text))
    }
}

/// DriverSettingsLocation.Locate with the registry read: the settings file and where the answer
/// came from, for the log.
pub fn settings_location(user_override: Option<&str>) -> (String, String) {
    driver_settings::locate(user_override, read_vdd_path().as_deref())
}

/// The OS's architecture (an x64 build can run on Arm64 Windows), as RuntimeInformation.OSArchitecture.
pub fn os_architecture() -> Architecture {
    let (mut process, mut native) = (IMAGE_FILE_MACHINE::default(), IMAGE_FILE_MACHINE::default());
    // SAFETY: out pointers to locals.
    if unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native)) }.is_err() {
        return Architecture::X64;
    }
    match native {
        IMAGE_FILE_MACHINE_ARM64 => Architecture::Arm64,
        IMAGE_FILE_MACHINE_I386 => Architecture::X86,
        IMAGE_FILE_MACHINE_ARMNT => Architecture::Arm,
        _ => Architecture::X64,
    }
}

/// VirtualDisplayProviderBase.SetResolutionAsync: the new size at the current rate (60 Hz without one).
pub(crate) fn set_resolution_keeping_rate(provider: &dyn VirtualDisplayProvider, width: i32, height: i32) -> Result<()> {
    let refresh = provider.current_mode()?.map(|m| m.refresh_rate).filter(|r| *r > 0).unwrap_or(60);
    provider.set_mode(DisplayMode::new(width, height, refresh), &Cancel::new())
}

/// VirtualDisplayProviderBase.SetRefreshRateAsync: the new rate at the current size.
pub(crate) fn set_refresh_rate_keeping_size(provider: &dyn VirtualDisplayProvider, refresh_rate: i32) -> Result<()> {
    let current = provider.current_mode()?.ok_or_else(|| Error::other("No current mode. Enable the virtual display first."))?;
    provider.set_mode(DisplayMode { refresh_rate, ..current }, &Cancel::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Read-only: the registry value, if any, and the architecture.
    #[test]
    fn the_settings_location_reads_vddpath_when_there_is_one() {
        let (path, source) = settings_location(None);
        match read_vdd_path().filter(|p| !p.trim().is_empty()) {
            Some(_) => assert_eq!(source, "VDDPATH"),
            None => assert_eq!((path.as_str(), source.as_str()), (driver_settings::DEFAULT_PATH, "default")),
        }
        assert_eq!(settings_location(Some(r"E:\mine.xml")).0, r"E:\mine.xml");
        assert!(matches!(os_architecture(), Architecture::X64 | Architecture::Arm64));
    }
}
