//! Watches the Windows free and standby memory lists and purges the standby list when free memory is
//! short and the standby list is what holds it, what ISLC does (StandbyListCleaner.cs). Lives in the
//! elevated helper because both the readout and the purge need SeProfileSingleProcessPrivilege. It
//! works on the system's own cache lists only: no process, the game least of all, has its working
//! set touched.

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tracing::{info, warn};

use optima_core::boost::standby_cleaner::should_purge;
use optima_core::error::{Cancel, Error, Result};
use optima_core::ipc::{IpcArgs, IpcEvent};
use optima_core::json::Stamp;

use crate::executor::Publish;

#[derive(Default)]
struct State {
    free_below_mb: i32,
    standby_above_mb: i32,
    interval_ms: i32,
    purges: i32,
    last_freed_mb: i64,
    last_purge_at: Option<Stamp>,
}

pub struct StandbyListCleaner {
    state: Arc<Mutex<State>>,
    stop: Cancel,
    thread: Option<JoinHandle<()>>,
}

impl StandbyListCleaner {
    /// Fails here, before the timer runs, when the privilege or the lists are out of reach. The first
    /// pass runs at once.
    pub fn start(publish: Publish, free_below_mb: i32, standby_above_mb: i32, interval_ms: i32) -> Result<Self> {
        memory_lists::enable_privilege()?;
        memory_lists::query()?;
        let state = Arc::new(Mutex::new(State { free_below_mb, standby_above_mb, interval_ms, ..State::default() }));
        let stop = Cancel::new();
        let (s, c) = (state.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            loop {
                let interval = {
                    let mut state = s.lock().unwrap();
                    tick(&mut state, &publish);
                    state.interval_ms
                };
                if !c.sleep(Duration::from_millis(interval as u64)) {
                    break;
                }
            }
        });
        info!("standby cleaner started (free < {free_below_mb} MB and standby > {standby_above_mb} MB, every {interval_ms} ms)");
        Ok(Self { state, stop, thread: Some(thread) })
    }

    /// New thresholds for a cleaner that is already running.
    pub fn configure(&self, free_below_mb: i32, standby_above_mb: i32, interval_ms: i32) {
        let mut state = self.state.lock().unwrap();
        (state.free_below_mb, state.standby_above_mb, state.interval_ms) = (free_below_mb, standby_above_mb, interval_ms);
    }
}

impl Drop for StandbyListCleaner {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        info!("standby cleaner stopped");
    }
}

fn tick(state: &mut State, publish: &Publish) {
    let pass = (|| -> Result<(i64, i64)> {
        let (free_mb, standby_mb) = memory_lists::query()?;
        if !should_purge(free_mb, standby_mb, state.free_below_mb, state.standby_above_mb) {
            return Ok((free_mb, standby_mb));
        }
        memory_lists::purge_standby()?;
        let after = memory_lists::query()?;
        state.purges += 1;
        state.last_freed_mb = (standby_mb - after.1).max(0);
        state.last_purge_at = Some(Stamp::now());
        info!("standby list purged: free {free_mb} -> {} MB, standby {standby_mb} -> {} MB", after.0, after.1);
        Ok(after)
    })();
    match pass {
        Ok((free_mb, standby_mb)) => publish(IpcEvent { kind: "memoryStatus".into(), data: describe(free_mb, standby_mb, state) }),
        Err(e) => warn!("standby cleaner pass failed: {e}"),
    }
}

/// The "memoryStatus" event the app's StandbyCleanerService reads.
fn describe(free_mb: i64, standby_mb: i64, state: &State) -> IpcArgs {
    [
        ("freeMb", free_mb.to_string()),
        ("standbyMb", standby_mb.to_string()),
        ("purges", state.purges.to_string()),
        ("lastFreedMb", state.last_freed_mb.to_string()),
        ("lastPurgeAt", state.last_purge_at.as_ref().map(|s| s.0.clone()).unwrap_or_default()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

/// One purge on request, whatever the thresholds say: the lists after it and what it freed.
pub fn purge_once() -> Result<IpcArgs> {
    memory_lists::enable_privilege()?;
    let before = memory_lists::query()?;
    memory_lists::purge_standby()?;
    let after = memory_lists::query()?;
    info!("standby list purged on request: standby {} -> {} MB", before.1, after.1);
    Ok([("freeMb", after.0), ("standbyMb", after.1), ("freedMb", (before.1 - after.1).max(0))]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect())
}

/// Pages to whole MB.
fn megabytes(pages: u64, page_size: u64) -> i64 {
    (pages * page_size / (1024 * 1024)) as i64
}

/// The memory-list system calls. Windows offers no documented API for either; these are the ones
/// RAMMap and ISLC use.
mod memory_lists {
    use windows::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        TOKEN_QUERY,
    };
    use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::w;

    use super::*;

    const SYSTEM_MEMORY_LIST_INFORMATION: i32 = 80;
    const MEMORY_PURGE_STANDBY_LIST: i32 = 4;

    #[repr(C)]
    #[derive(Default)]
    struct SystemMemoryListInfo {
        zero_page_count: usize,
        free_page_count: usize,
        modified_page_count: usize,
        modified_no_write_page_count: usize,
        bad_page_count: usize,
        page_count_by_priority: [usize; 8],
        repurposed_pages_by_priority: [usize; 8],
        modified_page_count_page_file: usize,
    }

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: i32, info: *mut core::ffi::c_void, length: u32, return_length: *mut u32) -> i32;
        fn NtSetSystemInformation(class: i32, info: *const core::ffi::c_void, length: u32) -> i32;
    }

    pub fn enable_privilege() -> Result<()> {
        // SAFETY: the token is closed below; every pointer is to a local.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).map_err(|e| Error::other(e.to_string()))?;
            let result = (|| {
                let mut luid = LUID::default();
                LookupPrivilegeValueW(None, w!("SeProfileSingleProcessPrivilege"), &mut luid).map_err(|e| Error::other(e.to_string()))?;
                let state =
                    TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }] };
                // Succeeds even when the token does not hold the privilege; the last error tells.
                if AdjustTokenPrivileges(token, false, Some(&state), 0, None, None).is_err() || GetLastError() == ERROR_NOT_ALL_ASSIGNED {
                    return Err(Error::other("This account cannot hold the privilege the memory lists need."));
                }
                Ok(())
            })();
            let _ = CloseHandle(token);
            result
        }
    }

    /// (free MB, standby MB): free counts the zeroed pages too, standby is every priority's list.
    pub fn query() -> Result<(i64, i64)> {
        let mut info = SystemMemoryListInfo::default();
        let mut system = SYSTEM_INFO::default();
        // SAFETY: the struct is the size passed; GetSystemInfo fills a local.
        let status = unsafe {
            GetSystemInfo(&mut system);
            NtQuerySystemInformation(SYSTEM_MEMORY_LIST_INFORMATION, (&raw mut info).cast(), size_of::<SystemMemoryListInfo>() as u32, &mut 0)
        };
        if status != 0 {
            return Err(Error::other(format!("Reading the memory lists failed (0x{status:08X}).")));
        }
        let page = system.dwPageSize as u64;
        let standby: u64 = info.page_count_by_priority.iter().map(|c| *c as u64).sum();
        Ok((megabytes((info.zero_page_count + info.free_page_count) as u64, page), megabytes(standby, page)))
    }

    pub fn purge_standby() -> Result<()> {
        let command = MEMORY_PURGE_STANDBY_LIST;
        // SAFETY: an i32 command, its size passed.
        let status = unsafe { NtSetSystemInformation(SYSTEM_MEMORY_LIST_INFORMATION, (&raw const command).cast(), 4) };
        if status != 0 {
            return Err(Error::other(format!("Purging the standby list failed (0x{status:08X}).")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_count_as_whole_megabytes() {
        assert_eq!(megabytes(256, 4096), 1);
        assert_eq!(megabytes(511, 4096), 1);
        assert_eq!(megabytes(4_194_304, 4096), 16_384);
    }

    #[test]
    fn the_readout_names_the_last_purge() {
        let state = State { purges: 2, last_freed_mb: 4096, last_purge_at: Some(Stamp("2026-11-17T10:00:00+00:00".into())), ..State::default() };
        let data = describe(731, 5120, &state);
        let pairs: Vec<(&str, &str)> = data.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            pairs,
            [("freeMb", "731"), ("standbyMb", "5120"), ("purges", "2"), ("lastFreedMb", "4096"), ("lastPurgeAt", "2026-11-17T10:00:00+00:00")]
        );
        assert_eq!(describe(1, 2, &State::default())["lastPurgeAt"], "");
    }

    // Reading the lists needs the privilege an administrator holds. Read-only, but elevated only.
    #[test]
    #[ignore]
    fn the_lists_read_elevated() {
        memory_lists::enable_privilege().unwrap();
        let (free, standby) = memory_lists::query().unwrap();
        assert!(free > 0 && standby >= 0);
    }

    // Changes this PC: purges the standby list. Elevated, by hand only.
    #[test]
    #[ignore]
    fn a_purge_on_request_reports_the_lists() {
        let data = purge_once().unwrap();
        assert!(data["freedMb"].parse::<i64>().unwrap() >= 0);
    }
}
