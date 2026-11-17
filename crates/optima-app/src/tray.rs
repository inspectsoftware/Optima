//! One hidden top-level window on the UI thread for the whole run (the plan's "How C# constructs
//! map"): the tray icon and its menu (TrayService.cs), the global hotkeys (GlobalHotkeys.cs), raw
//! mouse input for COMP (RawMouseMeter.cs) and TaskbarCreated after an Explorer restart. It lives
//! with no Slint window open, so a tray start needs nothing else.
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_F9, VK_K};
use windows::Win32::UI::Input::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR};

use crate::win::wide;

/// What the shell window heard, handed to the app on the event loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Show,
    TerminateGame,
    ToggleWatchMode,
    Navigate(&'static str),
    Exit,
    /// Alt+F9
    Console,
    /// Ctrl+Alt+K
    KillGame,
}

const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;
const HOTKEY_CONSOLE: i32 = 0xB001;
const HOTKEY_KILL_GAME: i32 = 0xB002;
const MENU_SHOW: usize = 1;
const MENU_TERMINATE: usize = 2;
const MENU_WATCHDOG: usize = 3;
const MENU_DEBUG: usize = 4;
const MENU_PERFORMANCE: usize = 5;
const MENU_EXIT: usize = 6;

struct Shell {
    hwnd: HWND,
    icon: HICON,
    tip: String,
    handler: Box<dyn Fn(TrayEvent)>,
}

thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static WATCH_MODE: Cell<bool> = const { Cell::new(false) };
}

fn dispatch(event: TrayEvent) {
    // Out of the window procedure: the handler shows windows and opens dialogs.
    let _ = slint::invoke_from_event_loop(move || {
        SHELL.with(|s| {
            if let Some(shell) = s.borrow().as_ref() {
                (shell.handler)(event);
            }
        })
    });
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: TRAY_ID, ..Default::default() }
}

/// Copies text into a fixed UTF-16 field, cut to leave room for the terminator.
fn fill(field: &mut [u16], text: &str) {
    let room = field.len() - 1;
    for (slot, unit) in field.iter_mut().zip(text.encode_utf16().take(room)) {
        *slot = unit;
    }
}

fn add_icon(shell: &Shell) -> bool {
    let mut nid = icon_data(shell.hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = shell.icon;
    fill(&mut nid.szTip, &shell.tip);
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool()
}

fn open_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |id: usize, text: &str| {
            let text = wide(text);
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(text.as_ptr()));
        };
        item(MENU_SHOW, "SHOW");
        item(MENU_TERMINATE, "TERMINATE PROCESS");
        item(MENU_WATCHDOG, if WATCH_MODE.with(Cell::get) { "WATCHDOG: ON" } else { "WATCHDOG: OFF" });
        item(MENU_DEBUG, "DEBUG");
        item(MENU_PERFORMANCE, "PERFORMANCE");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(MENU_EXIT, "EXIT");
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Foreground first, or the menu does not close when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let event = match cmd.0 as usize {
            MENU_SHOW => TrayEvent::Show,
            MENU_TERMINATE => TrayEvent::TerminateGame,
            MENU_WATCHDOG => TrayEvent::ToggleWatchMode,
            MENU_DEBUG => TrayEvent::Navigate("DEBUG"),
            MENU_PERFORMANCE => TrayEvent::Navigate("PERFORMANCE"),
            MENU_EXIT => TrayEvent::Exit,
            _ => return,
        };
        dispatch(event);
    }
}

unsafe extern "system" fn shell_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            if matches!((lparam.0 & 0xFFFF) as u32, WM_LBUTTONUP | WM_RBUTTONUP) {
                open_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HOTKEY_CONSOLE => dispatch(TrayEvent::Console),
                HOTKEY_KILL_GAME => dispatch(TrayEvent::KillGame),
                _ => {}
            }
            LRESULT(0)
        }
        WM_INPUT => {
            RAW_MOUSE.read(lparam);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.with(Cell::get) => {
            // Explorer restarted: the icon must be added again.
            SHELL.with(|s| {
                if let Some(shell) = s.borrow().as_ref() {
                    add_icon(shell);
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The best entry of an .ico file at the small-icon size.
fn icon_from_ico(ico: &[u8]) -> Option<HICON> {
    let want = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
    let count = u16::from_le_bytes([*ico.get(4)?, *ico.get(5)?]) as usize;
    let mut best: Option<(u32, usize, usize)> = None;
    for i in 0..count {
        let e = ico.get(6 + 16 * i..6 + 16 * (i + 1))?;
        let w = if e[0] == 0 { 256 } else { e[0] as u32 };
        let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let offset = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let better = match best {
            None => true,
            Some((bw, ..)) => (w >= want && (bw < want || w < bw)) || (bw < want && w > bw),
        };
        if better {
            best = Some((w, size, offset));
        }
    }
    let (_, size, offset) = best?;
    let bytes = ico.get(offset..offset + size)?;
    unsafe { CreateIconFromResourceEx(bytes, true, 0x0003_0000, want as i32, want as i32, LR_DEFAULTCOLOR) }.ok()
}

/// The exe's own icon (once stage 6 gives it one), else the .ico built in, else the stock one.
fn tray_icon() -> HICON {
    let mut small = HICON::default();
    if let Ok(exe) = std::env::current_exe() {
        let path = HSTRING::from(exe.as_os_str());
        if unsafe { ExtractIconExW(&path, 0, None, Some(&mut small), 1) } > 0 && !small.is_invalid() {
            return small;
        }
    }
    icon_from_ico(include_bytes!("../assets/optima.ico"))
        .unwrap_or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default())
}

/// Creates the hidden window, its tray icon and the two global hotkeys. Call once on the UI
/// thread before the event loop runs. A hotkey another program holds is a warning, not a failure:
/// the in-app buttons still work.
pub fn create(handler: impl Fn(TrayEvent) + 'static) -> HWND {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = wide("OptimaShell");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(shell_proc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // Top-level (not HWND_MESSAGE), so it also hears the TaskbarCreated broadcast.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(class.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or_default();
        TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(&HSTRING::from("TaskbarCreated"))));
        let shell = Shell { hwnd, icon: tray_icon(), tip: "Optima".into(), handler: Box::new(handler) };
        if !add_icon(&shell) {
            tracing::warn!("Could not add the tray icon");
        }
        for (id, modifiers, key, label) in [
            (HOTKEY_CONSOLE, MOD_ALT | MOD_NOREPEAT, VK_F9.0 as u32, "Alt+F9"),
            (HOTKEY_KILL_GAME, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_K.0 as u32, "Ctrl+Alt+K"),
        ] {
            if RegisterHotKey(Some(hwnd), id, modifiers, key).is_err() {
                tracing::warn!(hotkey = label, "Global hotkey {label} is already in use by another application");
            }
        }
        SHELL.with(|s| *s.borrow_mut() = Some(shell));
        hwnd
    }
}

fn with_shell(f: impl FnOnce(&mut Shell)) {
    SHELL.with(|s| {
        if let Some(shell) = s.borrow_mut().as_mut() {
            f(shell);
        }
    });
}

/// The line shown when the pointer rests on the icon.
pub fn set_tip(tip: &str) {
    with_shell(|shell| {
        shell.tip = tip.to_string();
        let mut nid = icon_data(shell.hwnd);
        nid.uFlags = NIF_TIP;
        fill(&mut nid.szTip, tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    });
}

/// A balloon from the icon, for when the window is hidden and there is nowhere else to say it.
/// The caller keeps it for moments worth interrupting for, never while a game is on screen.
pub fn show_balloon(title: &str, text: &str) {
    with_shell(|shell| {
        let mut nid = icon_data(shell.hwnd);
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO;
        fill(&mut nid.szInfoTitle, title);
        fill(&mut nid.szInfo, text);
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
            tracing::debug!("The tray balloon could not be shown");
        }
    });
}

/// What the WATCHDOG entry says next time the menu opens.
pub fn set_watch_mode(enabled: bool) {
    WATCH_MODE.with(|w| w.set(enabled));
}

/// Takes the icon and the hotkeys away (the end of the run).
pub fn remove() {
    with_shell(|shell| unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(shell.hwnd));
        let _ = UnregisterHotKey(Some(shell.hwnd), HOTKEY_CONSOLE);
        let _ = UnregisterHotKey(Some(shell.hwnd), HOTKEY_KILL_GAME);
    });
}

#[allow(dead_code, reason = "the COMP page's raw mouse meter: its agent calls it")]
fn shell_hwnd() -> Option<HWND> {
    SHELL.with(|s| s.borrow().as_ref().map(|shell| shell.hwnd))
}

/// RawMouseMeter.cs: raw mouse counts and the polling rate for the COMP page. Reports arrive only
/// while Optima is the foreground app (no input sink), which is the only time the readout is
/// looked at: as a sink the window was sent every mouse report of a game played beside it.
#[allow(dead_code, reason = "the COMP page's raw mouse meter: its agent calls it")]
pub struct RawMouseMeter {
    active: AtomicBool,
    counts: AtomicI64,
    events: AtomicU64,
    window_started_ms: AtomicU64,
    rate_millihz: AtomicU64,
}

pub static RAW_MOUSE: RawMouseMeter = RawMouseMeter {
    active: AtomicBool::new(false),
    counts: AtomicI64::new(0),
    events: AtomicU64::new(0),
    window_started_ms: AtomicU64::new(0),
    rate_millihz: AtomicU64::new(0),
};

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[allow(dead_code, reason = "the COMP page's raw mouse meter: its agent calls it")]
fn register_mouse(flags: RAWINPUTDEVICE_FLAGS, target: HWND) -> bool {
    let device = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: flags, hwndTarget: target };
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok()
}

#[allow(dead_code, reason = "the COMP page's raw mouse meter: its agent calls it")]
impl RawMouseMeter {
    /// On the UI thread (a page's callback).
    pub fn start(&self) {
        if self.active.load(Ordering::SeqCst) {
            return;
        }
        let Some(hwnd) = shell_hwnd() else { return };
        if register_mouse(RAWINPUTDEVICE_FLAGS(0), hwnd) {
            self.reset();
            self.active.store(true, Ordering::SeqCst);
        }
    }

    pub fn stop(&self) {
        if self.active.swap(false, Ordering::SeqCst) {
            register_mouse(RIDEV_REMOVE, HWND::default());
        }
    }

    pub fn reset(&self) {
        self.counts.store(0, Ordering::SeqCst);
        self.events.store(0, Ordering::SeqCst);
        self.window_started_ms.store(now_ms(), Ordering::SeqCst);
        self.rate_millihz.store(0, Ordering::SeqCst);
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    pub fn counts(&self) -> i64 {
        self.counts.load(Ordering::SeqCst)
    }

    pub fn polling_rate_hz(&self) -> f64 {
        self.rate_millihz.load(Ordering::SeqCst) as f64 / 1000.0
    }

    fn read(&self, lparam: LPARAM) {
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let mut input = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let read = unsafe { GetRawInputData(HRAWINPUT(lparam.0 as *mut _), RID_INPUT, Some(&mut input as *mut RAWINPUT as *mut _), &mut size, header) };
        if read == u32::MAX || read == 0 || input.header.dwType != RIM_TYPEMOUSE.0 {
            return;
        }
        let mouse = unsafe { input.data.mouse };
        if mouse.lLastX != 0 || mouse.lLastY != 0 {
            self.counts.fetch_add(mouse.lLastX.unsigned_abs() as i64, Ordering::SeqCst);
            let events = self.events.fetch_add(1, Ordering::SeqCst) + 1;
            let elapsed = now_ms().saturating_sub(self.window_started_ms.load(Ordering::SeqCst));
            if elapsed >= 1000 {
                self.rate_millihz.store(events * 1_000_000 / elapsed, Ordering::SeqCst);
                self.events.store(0, Ordering::SeqCst);
                self.window_started_ms.store(now_ms(), Ordering::SeqCst);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_fields_keep_their_terminator() {
        let mut field = [0u16; 8];
        fill(&mut field, "Optima · Shield running");
        assert_eq!(String::from_utf16_lossy(&field[..7]), "Optima ");
        assert_eq!(field[7], 0);
    }

    #[test]
    fn the_built_in_icon_has_a_small_entry() {
        let ico = include_bytes!("../assets/optima.ico");
        assert!(u16::from_le_bytes([ico[4], ico[5]]) > 0);
    }
}
