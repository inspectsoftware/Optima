//! ProcessNative, ProcessQuery and ProcessSnapshot: power throttling (EcoQoS), per-process queries
//! on a kept handle, and the cheap Toolhelp process list every poll loop uses. Plus what
//! System.Diagnostics.Process gave the C# for free: priority, affinity, image path, kill.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use optima_core::json::Stamp;
use optima_core::models::ProcessPriorityLevel;
use optima_core::text;
use windows::Win32::Foundation::{FILETIME, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD,
    THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetExitCodeProcess, GetPriorityClass, GetProcessAffinityMask,
    GetProcessInformation, GetProcessTimes, GetSystemTimes, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_CREATION_FLAGS, PROCESS_NAME_WIN32, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, ProcessPowerThrottling,
    QueryFullProcessImageNameW, REALTIME_PRIORITY_CLASS, SetProcessInformation, TerminateProcess, WaitForSingleObject,
};
use windows::core::{Owned, PWSTR};

use super::{from_wide, unix_ticks};

pub type ProcessHandle = Owned<HANDLE>;

pub fn open(process_id: i32, access: PROCESS_ACCESS_RIGHTS) -> windows::core::Result<ProcessHandle> {
    unsafe { OpenProcess(access, false, process_id as u32).map(|h| Owned::new(h)) }
}

/// ProcessQuery.Open: a handle to keep for the queries below, or none when the process cannot be opened.
pub fn open_query(process_id: i32) -> Option<ProcessHandle> {
    open(process_id, PROCESS_QUERY_LIMITED_INFORMATION).ok()
}

fn times(process: HANDLE) -> Option<[FILETIME; 4]> {
    let mut t = [FILETIME::default(); 4];
    let [c, e, k, u] = &mut t;
    unsafe { GetProcessTimes(process, c, e, k, u) }.ok().map(|_| t)
}

/// When the process started, in UTC. (0.8.8 wrote local time; the instant is the same, so compare
/// with `same_instant`, never as text.)
pub fn start_time(process: HANDLE) -> Option<Stamp> {
    times(process).filter(|t| super::filetime_ticks(t[0]) > 0).map(|t| Stamp::from_unix_ticks(unix_ticks(t[0])))
}

pub fn same_instant(a: &Stamp, b: &Stamp) -> bool {
    matches!((a.unix_ticks(), b.unix_ticks()), (Some(x), Some(y)) if x == y)
}

pub fn total_processor_time(process: HANDLE) -> Option<Duration> {
    times(process).map(|t| Duration::from_nanos(((super::filetime_ticks(t[2]) + super::filetime_ticks(t[3])) as u64) * 100))
}

/// Whether the process behind a kept handle has ended. The handle itself stays valid after it
/// does, so the other queries go on answering with the process's final figures.
pub fn has_exited(process: HANDLE) -> bool {
    const STILL_ACTIVE: u32 = 259;
    let mut code = 0;
    unsafe { GetExitCodeProcess(process, &mut code) }.is_ok() && code != STILL_ACTIVE
}

pub fn working_set_bytes(process: HANDLE) -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe { K32GetProcessMemoryInfo(process, &mut counters, size) }.as_bool().then_some(counters.WorkingSetSize as u64)
}

/// Total and available physical memory.
pub fn memory_status() -> windows::core::Result<(u64, u64)> {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut status) }.map(|_| (status.ullTotalPhys, status.ullAvailPhys))
}

/// Idle, kernel and user time of the whole machine, in 100 ns ticks.
pub fn system_times() -> Option<(i64, i64, i64)> {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }
        .ok()
        .map(|_| (super::filetime_ticks(idle), super::filetime_ticks(kernel), super::filetime_ticks(user)))
}

fn throttling(control: u32, state: u32) -> PROCESS_POWER_THROTTLING_STATE {
    PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: control, StateMask: state }
}

/// Whether EcoQoS is on. None where Windows cannot say: Windows 10 refuses this read for every
/// process, so whoever keeps EcoQoS off there has to apply it again without knowing.
pub fn is_power_throttling_enabled(process: HANDLE) -> Option<bool> {
    let mut state = throttling(0, 0);
    let size = size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;
    unsafe { GetProcessInformation(process, ProcessPowerThrottling, &mut state as *mut _ as *mut _, size) }.ok()?;
    let speed = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    Some(state.ControlMask & speed != 0 && state.StateMask & speed != 0)
}

/// EcoQoS on, off, or (none) back to Windows' own choice.
pub fn set_power_throttling(process: HANDLE, enabled: Option<bool>) -> windows::core::Result<()> {
    let speed = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    let state = throttling(if enabled.is_some() { speed } else { 0 }, if enabled == Some(true) { speed } else { 0 });
    set_throttling_state(process, &state)
}

/// Windows 11: tells Windows to always honour the timer resolution requests of a process, also
/// while its window is hidden. Touches only that one rule; EcoQoS is left as it is.
pub fn honor_timer_resolution_requests(process: HANDLE) -> windows::core::Result<()> {
    set_throttling_state(process, &throttling(PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, 0))
}

fn set_throttling_state(process: HANDLE, state: &PROCESS_POWER_THROTTLING_STATE) -> windows::core::Result<()> {
    let size = size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;
    unsafe { SetProcessInformation(process, ProcessPowerThrottling, state as *const _ as *const _, size) }
}

pub fn priority_class(process: HANDLE) -> windows::core::Result<u32> {
    match unsafe { GetPriorityClass(process) } {
        0 => Err(windows::core::Error::from_thread()),
        class => Ok(class),
    }
}

pub fn affinity_mask(process: HANDLE) -> windows::core::Result<u64> {
    let (mut mask, mut system) = (0usize, 0usize);
    unsafe { GetProcessAffinityMask(process, &mut mask, &mut system) }.map(|_| mask as u64)
}

pub fn to_priority_class(level: ProcessPriorityLevel) -> PROCESS_CREATION_FLAGS {
    match level {
        ProcessPriorityLevel::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
        ProcessPriorityLevel::High => HIGH_PRIORITY_CLASS,
        ProcessPriorityLevel::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
        ProcessPriorityLevel::Idle => IDLE_PRIORITY_CLASS,
        _ => NORMAL_PRIORITY_CLASS,
    }
}

pub fn from_priority_class(class: u32) -> ProcessPriorityLevel {
    match PROCESS_CREATION_FLAGS(class) {
        ABOVE_NORMAL_PRIORITY_CLASS => ProcessPriorityLevel::AboveNormal,
        // Realtime is never handed back: restoring a process to it needs a privilege Optima does not hold.
        HIGH_PRIORITY_CLASS | REALTIME_PRIORITY_CLASS => ProcessPriorityLevel::High,
        BELOW_NORMAL_PRIORITY_CLASS => ProcessPriorityLevel::BelowNormal,
        IDLE_PRIORITY_CLASS => ProcessPriorityLevel::Idle,
        _ => ProcessPriorityLevel::Normal,
    }
}

/// The executable's full path (`Process.MainModule.FileName`).
pub fn image_path(process: HANDLE) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut size) }.ok()?;
    Some(String::from_utf16_lossy(&buffer[..size as usize]))
}

/// `Process.ProcessName`: the image name without ".exe".
pub fn image_name(process: HANDLE) -> Option<String> {
    let path = image_path(process)?;
    let file = path.rsplit('\\').next().unwrap_or(&path);
    Some(strip_extension(file).to_string())
}

pub fn session_of(process_id: i32) -> Option<u32> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(process_id as u32, &mut session) }.ok().map(|_| session)
}

pub fn own_session() -> Option<u32> {
    session_of(std::process::id() as i32)
}

pub fn strip_extension(image_name: &str) -> &str {
    match image_name.len().checked_sub(4) {
        Some(cut) if image_name.is_char_boundary(cut) && text::eq_ignore_case(&image_name[cut..], ".exe") => &image_name[..cut],
        _ => image_name,
    }
}

/// "Chrome.exe " and "chrome" are the same entry.
pub fn normalize_name(name: &str) -> &str {
    strip_extension(name.trim())
}

/// One row of a Toolhelp process snapshot.
#[derive(Debug, Clone)]
pub struct ProcessEntry {
    pub id: i32,
    pub parent_id: i32,
    pub threads: u32,
    pub name: String,
}

/// A fresh Toolhelp sweep. Empty when Windows refuses the snapshot.
pub fn entries() -> Vec<ProcessEntry> {
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }).map(|h| unsafe { Owned::new(h) }) else {
        return Vec::new();
    };
    let mut found = Vec::with_capacity(256);
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut more = unsafe { Process32FirstW(*snapshot, &mut entry) }.is_ok();
    while more {
        found.push(ProcessEntry {
            id: entry.th32ProcessID as i32,
            parent_id: entry.th32ParentProcessID as i32,
            threads: entry.cntThreads,
            name: strip_extension(&from_wide(&entry.szExeFile)).to_string(),
        });
        more = unsafe { Process32NextW(*snapshot, &mut entry) }.is_ok();
    }
    found
}

/// How long one sweep answers for. Several loops ask for the process list in the same second
/// (presence, game exit, tracking) and none of them needs to see a process the instant it
/// starts, so one Toolhelp sweep covers all of them.
const CACHE_LIFETIME: Duration = Duration::from_millis(400);

/// When the last sweep was taken, and what it found.
type Sweep = (Instant, Vec<(i32, String)>);

static CACHE: Mutex<Option<Sweep>> = Mutex::new(None);

/// ProcessSnapshot.GetRunning: pids and ".exe"-less image names.
pub fn running() -> Vec<(i32, String)> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = cache.as_ref()
        && at.elapsed() < CACHE_LIFETIME
    {
        return list.clone();
    }
    let list: Vec<(i32, String)> = entries().into_iter().map(|e| (e.id, e.name)).collect();
    *cache = Some((Instant::now(), list.clone()));
    list
}

/// The ids of a process's threads.
pub fn thread_ids(process_id: i32) -> Vec<u32> {
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }).map(|h| unsafe { Owned::new(h) }) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
    let mut more = unsafe { Thread32First(*snapshot, &mut entry) }.is_ok();
    while more {
        if entry.th32OwnerProcessID == process_id as u32 {
            ids.push(entry.th32ThreadID);
        }
        more = unsafe { Thread32Next(*snapshot, &mut entry) }.is_ok();
    }
    ids
}

/// Waits up to `ms` for the process to end; true when it did.
pub fn wait_for_exit(process: HANDLE, ms: u32) -> bool {
    (unsafe { WaitForSingleObject(process, ms) }) == WAIT_OBJECT_0
}

const KILL_ACCESS: PROCESS_ACCESS_RIGHTS =
    PROCESS_ACCESS_RIGHTS(PROCESS_TERMINATE.0 | PROCESS_QUERY_LIMITED_INFORMATION.0 | PROCESS_SYNCHRONIZE.0);

/// `Process.Kill()`: TerminateProcess with exit code -1.
pub fn kill(process_id: i32) -> windows::core::Result<ProcessHandle> {
    let handle = open(process_id, KILL_ACCESS)?;
    unsafe { TerminateProcess(*handle, u32::MAX) }?;
    Ok(handle)
}

/// `Process.Kill(entireProcessTree: true)`: the process, then every process it started, found by
/// parent id and told apart from a later holder of a reused id by starting after it. The handle of
/// the root is returned to wait on; any failure along the way is the error, after trying the rest.
pub fn kill_tree(process_id: i32) -> windows::core::Result<ProcessHandle> {
    let snapshot = entries();
    let root = kill(process_id)?;
    let mut failure = None;
    kill_children(&snapshot, process_id, start_ticks(*root), &mut failure);
    failure.map_or(Ok(root), Err)
}

fn start_ticks(process: HANDLE) -> i64 {
    times(process).map_or(0, |t| super::filetime_ticks(t[0]))
}

fn kill_children(snapshot: &[ProcessEntry], parent: i32, parent_started: i64, failure: &mut Option<windows::core::Error>) {
    for child in snapshot.iter().filter(|e| e.parent_id == parent && e.id != parent) {
        let Ok(handle) = open(child.id, KILL_ACCESS) else { continue };
        let started = start_ticks(*handle);
        if started < parent_started {
            continue;
        }
        if let Err(e) = unsafe { TerminateProcess(*handle, u32::MAX) } {
            failure.get_or_insert(e);
        }
        kill_children(snapshot, child.id, started, failure);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};

    use super::*;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Tests that start waitfor and act on it by name take turns.
    pub(crate) static WAITFOR: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A hidden console child that just sits there: ping, since timeout refuses to run without a
    /// console to read from.
    pub(crate) fn idle_child() -> Child {
        Command::new("cmd.exe").args(["/c", "ping -n 30 127.0.0.1 >nul"]).creation_flags(CREATE_NO_WINDOW).spawn().unwrap()
    }

    pub(crate) fn hidden(program: &str, args: &[&str]) -> Child {
        Command::new(program).args(args).creation_flags(CREATE_NO_WINDOW).spawn().unwrap()
    }

    #[test]
    fn lists_the_current_process_under_its_managed_name() {
        let running = running();
        let me: Vec<_> = running.iter().filter(|(id, _)| *id == std::process::id() as i32).collect();
        assert_eq!(me.len(), 1);
        let exe = std::env::current_exe().unwrap();
        assert_eq!(me[0].1, exe.file_stem().unwrap().to_str().unwrap());
        assert!(running.len() > 10, "a Windows desktop has far more than ten processes");
    }

    #[test]
    fn a_process_that_has_ended_is_told_apart_from_one_that_runs() {
        let mut child = hidden("cmd.exe", &["/c", "exit 0"]);
        // The Child keeps its own handle, so the id stays this child's after it ends.
        child.wait().unwrap();
        let ended = open_query(child.id() as i32).unwrap();
        let me = open_query(std::process::id() as i32).unwrap();
        assert!(has_exited(*ended));
        assert!(!has_exited(*me));
        assert!(working_set_bytes(*me).unwrap() > 0);
        assert!(total_processor_time(*me).is_some());
        let started = start_time(*me).unwrap();
        assert!(same_instant(&started, &Stamp(started.0.replace("+00:00", "Z"))));
    }

    #[test]
    fn names_lose_only_an_exe_extension_in_any_case() {
        assert_eq!(strip_extension("Chrome.EXE"), "Chrome");
        assert_eq!(strip_extension("Optima.Watchdog.exe"), "Optima.Watchdog");
        assert_eq!(strip_extension("System"), "System");
        assert_eq!(normalize_name(" WaitFor.exe "), "WaitFor");
    }

    #[test]
    fn a_killed_tree_takes_its_children_with_it() {
        let mut child = idle_child();
        // cmd starts ping a moment later.
        let pid = child.id() as i32;
        let mut ping = None;
        for _ in 0..50 {
            ping = entries().into_iter().find(|e| e.parent_id == pid && text::eq_ignore_case(&e.name, "PING"));
            if ping.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let ping = ping.expect("cmd started ping");
        let root = kill_tree(pid).unwrap();
        assert!(wait_for_exit(*root, 3000));
        child.wait().unwrap();
        let ping = open(ping.id, PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION);
        assert!(ping.is_err() || wait_for_exit(*ping.unwrap(), 3000));
    }
}
