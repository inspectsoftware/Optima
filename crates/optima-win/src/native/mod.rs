//! Optima.Platform.Windows.NativeMethods: the Win32 calls that carry logic of their own. Plain
//! declarations come from the `windows` crate; the few calls it lacks are declared where used.

pub mod cpu_set;
pub mod gpu_priority;
pub mod ip_helper;
pub mod power;
pub mod process;
pub mod registry;
pub mod window;
pub mod wlan;

use optima_core::error::{Error, UserFriendlyError};
use windows::Win32::Foundation::{FILETIME, WIN32_ERROR};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::core::{HRESULT, PCWSTR};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
}

/// A NUL-terminated UTF-16 copy, for a PCWSTR.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub(crate) fn pcwstr(buffer: &[u16]) -> PCWSTR {
    PCWSTR(buffer.as_ptr())
}

/// A fixed UTF-16 buffer up to its first NUL.
pub(crate) fn from_wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// A FILETIME (100 ns since 1601) as 100 ns ticks since 1970.
pub(crate) fn unix_ticks(time: FILETIME) -> i64 {
    ((time.dwHighDateTime as i64) << 32 | time.dwLowDateTime as i64) - 116_444_736_000_000_000
}

pub(crate) fn filetime_ticks(time: FILETIME) -> i64 {
    (time.dwHighDateTime as i64) << 32 | time.dwLowDateTime as i64
}

/// A Win32Exception: the call, and the system's words for the code.
pub(crate) fn os_error(context: &str, code: u32) -> Error {
    Error::other(format!("{context}: {} ({code})", windows::core::Error::from_hresult(HRESULT::from_win32(code)).message()))
}

pub(crate) fn win32(context: &str, error: WIN32_ERROR) -> Error {
    os_error(context, error.0)
}

/// OptimaException.From: words for the user, the inner failure in the developer details.
pub(crate) fn friendly(code: &str, title: &str, explanation: &str, details: impl Into<String>, fixes: &[&str]) -> Error {
    Error::optima(UserFriendlyError { developer_details: details.into(), ..UserFriendlyError::new(code, title, explanation, fixes) })
}

/// `Environment.OSVersion.Version.Build`: the real build, which GetVersionEx hides from an
/// unmanifested program.
pub fn windows_build() -> i32 {
    let mut info = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    if unsafe { RtlGetVersion(&mut info) } == 0 { info.dwBuildNumber as i32 } else { 0 }
}

/// `Environment.OSVersion.VersionString` ("Microsoft Windows NT 10.0.19044.0").
pub(crate) fn version_string() -> String {
    let mut info = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    unsafe { RtlGetVersion(&mut info) };
    format!("Microsoft Windows NT {}.{}.{}.0", info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber)
}

/// `Environment.ExpandEnvironmentVariables`: `%NAME%` replaced, unknown names left as written.
pub fn expand_environment(text: &str) -> String {
    let source = wide(text);
    let needed = unsafe { ExpandEnvironmentStringsW(pcwstr(&source), None) };
    if needed == 0 {
        return text.to_string();
    }
    let mut buffer = vec![0u16; needed as usize];
    let written = unsafe { ExpandEnvironmentStringsW(pcwstr(&source), Some(&mut buffer)) };
    if written == 0 || written > needed { text.to_string() } else { from_wide(&buffer) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_windows_reports_its_real_build() {
        assert!(windows_build() > 10000);
        assert!(version_string().starts_with("Microsoft Windows NT 10.0."));
    }

    #[test]
    fn environment_names_expand_and_unknown_ones_stay() {
        let windir = std::env::var("windir").unwrap();
        assert_eq!(expand_environment(r"%windir%\x"), format!(r"{windir}\x"));
        assert_eq!(expand_environment("%OPTIMA_NO_SUCH_NAME%"), "%OPTIMA_NO_SUCH_NAME%");
    }
}
