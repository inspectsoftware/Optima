//! WindowNative: the visible top-level windows, to spot the game window by title. Plus
//! `Process.CloseMainWindow`, which the cleanup service needs.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopLevelWindow {
    pub process_id: i32,
    pub title: String,
}

/// How long one enumeration answers for. Enumerating is the expensive half of a presence poll
/// (a GetWindowText call for every visible window on the desktop), and the callers in the same
/// second all ask the same question.
const CACHE_LIFETIME: Duration = Duration::from_millis(400);

static CACHE: Mutex<Option<(Instant, Vec<TopLevelWindow>)>> = Mutex::new(None);

pub fn visible_windows() -> Vec<TopLevelWindow> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = cache.as_ref()
        && at.elapsed() < CACHE_LIFETIME
    {
        return list.clone();
    }
    let list = capture();
    *cache = Some((Instant::now(), list.clone()));
    list
}

fn for_each_window(mut visit: impl FnMut(HWND)) {
    unsafe extern "system" fn callback(window: HWND, state: LPARAM) -> BOOL {
        let visit = unsafe { &mut *(state.0 as *mut &mut dyn FnMut(HWND)) };
        visit(window);
        true.into()
    }
    let mut visit: &mut dyn FnMut(HWND) = &mut visit;
    let _ = unsafe { EnumWindows(Some(callback), LPARAM(&mut visit as *mut _ as isize)) };
}

fn process_of(window: HWND) -> i32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid as i32
}

fn capture() -> Vec<TopLevelWindow> {
    let own = std::process::id() as i32;
    let mut windows = Vec::new();
    let mut buffer = [0u16; 512];
    for_each_window(|window| {
        if !unsafe { IsWindowVisible(window) }.as_bool() {
            return;
        }
        let length = unsafe { GetWindowTextW(window, &mut buffer) };
        if length > 0 {
            let process_id = process_of(window);
            // Optima's own windows are never the game, and its setup guide carries the game's
            // name in its title: counted, it kept a finished session waiting for an exit.
            if process_id != own {
                windows.push(TopLevelWindow { process_id, title: String::from_utf16_lossy(&buffer[..length as usize]) });
            }
        }
    });
    windows
}

/// `Process.CloseMainWindow`: posts WM_CLOSE to the process's main window (the first visible
/// top-level window without an owner). False when it has none, or the window is disabled (a
/// modal dialog is up).
pub fn close_main_window(process_id: i32) -> bool {
    let mut main = None;
    for_each_window(|window| {
        if main.is_none()
            && process_of(window) == process_id
            && unsafe { IsWindowVisible(window) }.as_bool()
            && unsafe { GetWindow(window, GW_OWNER) }.is_err()
        {
            main = Some(window);
        }
    });
    let Some(window) = main else { return false };
    if !unsafe { IsWindowEnabled(window) }.as_bool() {
        return false;
    }
    unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_list_leaves_out_optimas_own_and_reads_titles() {
        let windows = visible_windows();
        assert!(windows.iter().all(|w| w.process_id != std::process::id() as i32 && !w.title.is_empty()));
        // A hidden console child has no window to close.
        let mut child = super::super::process::tests::idle_child();
        assert!(!close_main_window(child.id() as i32));
        let _ = child.kill();
        let _ = child.wait();
    }
}
