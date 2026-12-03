//! Win32 glue that is not the tray: DWM dressing and caption hit-testing on Slint's windows (the
//! stage 1 spike's), single instance, and the small calls the shell makes of Windows.
use std::ffi::c_void;

use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, ScreenToClient};
use windows::Win32::Security::*;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::*;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING};

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The native handle behind a Slint window, once winit has made it.
pub fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut c_void)),
            _ => None,
        })
        .flatten()
}

const DWMWA_USE_IMMERSIVE_DARK_MODE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(20);
const DWMWA_WINDOW_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
const DWMWA_SYSTEMBACKDROP_TYPE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(38);
const DWMWCP_ROUND: i32 = 2;
const DWMSBT_TRANSIENTWINDOW: i32 = 3;

/// MainWindow.ApplyWindowDressing: dark mode as the theme, round corners, Acrylic. True when the
/// backdrop took (Windows 11 22H2 and later); Windows 10 says no, and the ground stays solid.
pub fn apply_dressing(hwnd: HWND, dark: bool) -> bool {
    let set = |attr, value: i32| unsafe { DwmSetWindowAttribute(hwnd, attr, &value as *const i32 as *const c_void, 4) };
    let _ = set(DWMWA_USE_IMMERSIVE_DARK_MODE, dark as i32);
    let _ = set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    set(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW).is_ok()
}

/// Logical width of the caption buttons on the right: three of 38 px and the 12 px window margin.
const CAPTION_BUTTONS: f64 = 12.0 + 3.0 * 38.0;

/// WindowChrome (CaptionHeight 40, ResizeBorderThickness 6) as non-client hit codes, so moving,
/// double-click to maximize, Aero Snap and the system menu are Windows' own.
unsafe extern "system" fn chrome_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    if msg == WM_NCHITTEST {
        let mut pt = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
        let mut rc = RECT::default();
        unsafe {
            let _ = ScreenToClient(hwnd, &mut pt);
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f64 / 96.0;
        let (w, h) = (rc.right as f64, rc.bottom as f64);
        let (x, y) = (pt.x as f64, pt.y as f64);
        let border = 6.0 * scale;
        if !unsafe { IsZoomed(hwnd) }.as_bool() {
            let (left, right, top, bottom) = (x < border, x >= w - border, y < border, y >= h - border);
            let code = match (left, right, top, bottom) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, ..) => HTLEFT,
                (_, true, ..) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (.., true) => HTBOTTOM,
                _ => 0,
            };
            if code != 0 {
                return LRESULT(code as isize);
            }
        }
        if y < 40.0 * scale && x < w - CAPTION_BUTTONS * scale {
            return LRESULT(HTCAPTION as isize);
        }
        return LRESULT(HTCLIENT as isize);
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

pub fn install_chrome(hwnd: HWND) -> bool {
    unsafe { SetWindowSubclass(hwnd, Some(chrome_proc), 1, 0) }.as_bool()
}

/// WS_EX_TOOLWINDOW: off the taskbar and out of Alt+Tab (the console, the splash).
pub fn make_tool_window(hwnd: HWND) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (style | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize));
    }
}

pub fn foreground_window() -> HWND {
    unsafe { GetForegroundWindow() }
}

/// Window.Activate: out of the taskbar if minimized, then to the front.
pub fn bring_to_front(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn set_foreground(hwnd: HWND) {
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Whether the "Auto" animation setting lets the UI move: Windows' own "Animation effects" switch
/// is on and the processor has more than four threads, since Skia's software renderer draws every
/// animated frame on the CPU.
pub fn system_motion() -> bool {
    client_area_animation() && std::thread::available_parallelism().map_or(usize::MAX, |n| n.get()) > 4
}

/// SystemParameters.ClientAreaAnimation: Windows' own "Animation effects" switch.
fn client_area_animation() -> bool {
    let mut on = BOOL(1);
    let read = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut BOOL as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    read.is_err() || on.as_bool()
}

/// App.SetOwnPriority: BelowNormal while the game is on screen, Normal otherwise. True when it changed.
pub fn set_own_priority(below_normal: bool) -> bool {
    let target = if below_normal { BELOW_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS };
    unsafe {
        let me = GetCurrentProcess();
        if GetPriorityClass(me) == target.0 {
            return false;
        }
        SetPriorityClass(me, target).is_ok()
    }
}

/// Minutes east of UTC at an instant (unix ticks), by the PC's time zone and its rules for that
/// date (crashes::LocalOffset).
pub fn local_offset(unix_ticks: i64) -> i32 {
    let ticks = unix_ticks + 116_444_736_000_000_000;
    let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc_time, mut local_time, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default(), FILETIME::default());
    let ok = unsafe {
        FileTimeToSystemTime(&utc, &mut utc_time).is_ok()
            && SystemTimeToTzSpecificLocalTime(None, &utc_time, &mut local_time).is_ok()
            && SystemTimeToFileTime(&local_time, &mut local).is_ok()
    };
    if !ok {
        return 0;
    }
    let local = ((local.dwHighDateTime as i64) << 32) | local.dwLowDateTime as i64;
    // SYSTEMTIME keeps milliseconds only: rounded, or UTC+2 reads as 119 minutes.
    ((local - ticks) as f64 / 600_000_000.0).round() as i32
}

/// ShieldProcess.AccountIsAdministrator: this account can approve an administrator prompt itself.
/// Its everyday token carries the Administrators group, enabled or marked "deny only".
pub fn account_is_administrator() -> bool {
    let mut admins = [0u8; 68]; // SECURITY_MAX_SID_SIZE
    let mut size = admins.len() as u32;
    let admins = PSID(admins.as_mut_ptr().cast());
    unsafe {
        if CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(admins), &mut size).is_err() {
            return false;
        }
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenGroups, None, 0, &mut len);
        let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
        let read = GetTokenInformation(token, TokenGroups, Some(buffer.as_mut_ptr().cast()), len, &mut len).is_ok();
        let found = read && {
            let groups = &*(buffer.as_ptr() as *const TOKEN_GROUPS);
            std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize).iter().any(|g| {
                EqualSid(g.Sid, admins).is_ok() && g.Attributes & (SE_GROUP_ENABLED | SE_GROUP_USE_FOR_DENY_ONLY) != 0
            })
        };
        let _ = CloseHandle(token);
        found
    }
}

/// A stock message box, for the moments there is no window of our own to say it in.
pub fn message_box(text: &str, error: bool) {
    let flags = if error { MB_OK | MB_ICONERROR } else { MB_OK | MB_ICONWARNING };
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("Optima"), flags | MB_TOPMOST);
    }
}

/// Clipboard.SetText. False when another program holds the clipboard.
pub fn copy_text(text: &str) -> bool {
    let units = wide(text);
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let copied = (|| {
            EmptyClipboard().ok()?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2).ok()?;
            let target = GlobalLock(memory) as *mut u16;
            if target.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
            let _ = GlobalUnlock(memory);
            SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0))).ok()
        })()
        .is_some();
        let _ = CloseClipboard();
        copied
    }
}

/// Where a window of this logical size is centred in the work area of the monitor under the
/// pointer (WindowStartupLocation.CenterScreen): its place in physical pixels, and its size in
/// logical pixels, never larger than the work area (a centred window taller than the screen put
/// its title bar above the top edge).
pub fn centred_on_pointer_monitor(width: f64, height: f64) -> (i32, i32, f64, f64) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return (100, 100, width, height);
        }
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(monitor, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = dpi_x.max(96) as f64 / 96.0;
        let work = info.rcWork;
        let width = width.min((work.right - work.left) as f64 / scale);
        let height = height.min((work.bottom - work.top) as f64 / scale);
        let x = work.left + ((work.right - work.left) as f64 - width * scale) as i32 / 2;
        let y = work.top + ((work.bottom - work.top) as f64 - height * scale) as i32 / 2;
        (x, y, width, height)
    }
}

/// SaveFileDialog: where to write a file, or none when the user cancelled. `filter` is pairs of
/// description and pattern ("Log file (*.log)", "*.log", ...).
pub fn save_file_dialog(owner: Option<HWND>, file_name: &str, filter: &[(&str, &str)]) -> Option<std::path::PathBuf> {
    use windows::Win32::UI::Controls::Dialogs::{GetSaveFileNameW, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW};
    let mut buffer = [0u16; 1024];
    for (slot, unit) in buffer.iter_mut().zip(file_name.encode_utf16().take(1023)) {
        *slot = unit;
    }
    let mut filters: Vec<u16> = Vec::new();
    for (name, pattern) in filter {
        filters.extend(name.encode_utf16().chain([0]).chain(pattern.encode_utf16()).chain([0]));
    }
    filters.push(0);
    let extension = std::path::Path::new(file_name).extension().map(|e| wide(&e.to_string_lossy())).unwrap_or_else(|| wide(""));
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: windows::core::PCWSTR(filters.as_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: windows::core::PCWSTR(extension.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        return None;
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Some(std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..end])))
}

/// OpenFileDialog: the file picked, or none when the user cancelled. `filter` as for `save_file_dialog`.
pub fn open_file_dialog(owner: Option<HWND>, filter: &[(&str, &str)]) -> Option<std::path::PathBuf> {
    use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW};
    let mut buffer = [0u16; 1024];
    let mut filters: Vec<u16> = Vec::new();
    for (name, pattern) in filter {
        filters.extend(name.encode_utf16().chain([0]).chain(pattern.encode_utf16()).chain([0]));
    }
    filters.push(0);
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: windows::core::PCWSTR(filters.as_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return None;
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Some(std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..end])))
}

pub enum SetupStart {
    /// The administrator prompt was answered No (ERROR_CANCELLED).
    Declined,
    Failed(String),
}

/// Process.Start with UseShellExecute for the update's setup: its manifest asks for administrator
/// rights, so Windows prompts. Returns once the prompt has been answered.
pub fn run_elevated_setup(setup: &std::path::Path, arguments: &str) -> Result<(), SetupStart> {
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    let (verb, file, parameters) = (HSTRING::from("open"), HSTRING::from(setup.as_os_str()), HSTRING::from(arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: windows::core::PCWSTR(verb.as_ptr()),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(parameters.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Err(SetupStart::Declined),
        Err(e) => Err(SetupStart::Failed(e.message())),
    }
}

const SE_GROUP_ENABLED: u32 = 0x4;
const SE_GROUP_USE_FOR_DENY_ONLY: u32 = 0x10;

const MUTEX_NAME: &str = "Local\\Optima.SingleInstance";
const ACTIVATE_EVENT_NAME: &str = "Local\\Optima.SingleInstance.Activate";

/// One Optima at a time: the mutex 0.8.8 and the setup look for, and the event a second start
/// sets to bring the running one back.
pub struct SingleInstance {
    mutex: HANDLE,
    activate: HANDLE,
}

// SAFETY: kernel handles, usable from any thread.
unsafe impl Send for SingleInstance {}
unsafe impl Sync for SingleInstance {}

impl SingleInstance {
    /// None when another Optima holds the mutex, or holds it as administrator (then this start
    /// may not even open it): either way, already running.
    pub fn acquire() -> Option<Self> {
        unsafe {
            let mutex = CreateMutexW(None, true, &HSTRING::from(MUTEX_NAME)).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(mutex);
                return None;
            }
            let activate = CreateEventW(None, false, false, &HSTRING::from(ACTIVATE_EVENT_NAME)).unwrap_or_default();
            Some(Self { mutex, activate })
        }
    }

    /// The second start's half: tell the running one to come forward. The owner may be exiting
    /// right now; the user can just start Optima again.
    pub fn signal_existing() {
        unsafe {
            if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(ACTIVATE_EVENT_NAME)) {
                let _ = SetEvent(event);
                let _ = CloseHandle(event);
            }
        }
    }

    /// Calls `activated` (on a thread of its own) each time a second start asks.
    pub fn listen(&self, activated: impl Fn() + Send + 'static) {
        let event = self.activate.0 as usize;
        if event == 0 {
            return;
        }
        std::thread::Builder::new()
            .name("single-instance".into())
            .spawn(move || {
                while unsafe { WaitForSingleObject(HANDLE(event as *mut c_void), INFINITE) } == WAIT_OBJECT_0 {
                    activated();
                }
            })
            .ok();
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.mutex);
            let _ = CloseHandle(self.mutex);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offset_is_whole_minutes_and_within_a_day() {
        let offset = local_offset(optima_core::json::unix_ticks_now());
        assert!((-14 * 60..=14 * 60).contains(&offset), "{offset}");
    }

    #[test]
    fn the_account_check_answers_without_failing() {
        // Either answer is right on some PC; the call itself must not fail or hang.
        let _ = account_is_administrator();
    }
}
