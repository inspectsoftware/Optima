//! CpuSetNative: the system's CPU set table, the size of each last-level cache, and the CPU sets
//! of a process and its threads. None of it needs administrator rights for a process of the same user.

use std::collections::HashMap;

use optima_core::abstractions::ThreadCpuSets;
use optima_core::error::{Error, Result};
use optima_core::models::LogicalCpu;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GetSystemCpuSetInformation, RelationCache, SYSTEM_CPU_SET_INFORMATION,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::Win32::System::Threading::{
    GetProcessDefaultCpuSets, GetProcessIdOfThread, GetThreadSelectedCpuSets, GetThreadTimes, OpenThread,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_LIMITED_INFORMATION, SetProcessDefaultCpuSets, SetThreadSelectedCpuSets,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
};
use windows::core::Owned;

use super::process::{open, thread_ids};

// Flag bits of SYSTEM_CPU_SET_INFORMATION.CpuSet.AllFlags.
const ALLOCATED: u8 = 0x2;
const REAL_TIME: u8 = 0x8;

#[repr(C)]
#[derive(Default)]
struct ThreadBasicInformation {
    exit_status: i32,
    teb_base_address: usize,
    unique_process: usize,
    unique_thread: usize,
    affinity_mask: usize,
    priority: i32,
    base_priority: i32,
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    // THREAD_BASIC_INFORMATION (class 0) carries the hard affinity. No documented call reads it
    // without changing it; this is the one every process tool uses.
    fn NtQueryInformationThread(thread: HANDLE, class: i32, info: *mut ThreadBasicInformation, length: u32, returned: *mut u32) -> i32;
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

/// Every logical processor in the CPU set table, with the size of the last-level cache it shares.
pub fn read_processors() -> Result<Vec<LogicalCpu>> {
    let l3 = read_l3_sizes();
    let mut length = 0;
    let _ = unsafe { GetSystemCpuSetInformation(None, 0, &mut length, None, None) };
    if length == 0 {
        return Err(Error::other(format!("GetSystemCpuSetInformation failed: {}", windows::core::Error::from_thread().message())));
    }
    let mut buffer = vec![0u8; length as usize];
    if !unsafe { GetSystemCpuSetInformation(Some(buffer.as_mut_ptr().cast::<SYSTEM_CPU_SET_INFORMATION>()), length, &mut length, None, None) }
        .as_bool()
    {
        return Err(Error::other(format!("GetSystemCpuSetInformation failed: {}", windows::core::Error::from_thread().message())));
    }
    let mut cpus = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= length as usize {
        let size = u32_at(&buffer, offset) as usize;
        if size == 0 || offset + size > buffer.len() {
            break;
        }
        // Size and Type, then the CpuSet member of the union.
        let set = &buffer[offset + 8..offset + size];
        let (group, logical, flags) = (u16_at(set, 4), set[6], set[11]);
        cpus.push(LogicalCpu {
            id: u32_at(set, 0),
            group,
            logical_index: logical,
            core: set[7],
            last_level_cache: set[8],
            efficiency_class: set[10],
            scheduling_class: set[12],
            reserved: flags & (ALLOCATED | REAL_TIME) != 0,
            l3_bytes: l3.get(&(group, logical)).copied().unwrap_or(0),
        });
        offset += size;
    }
    Ok(cpus)
}

/// The level 3 cache size each logical processor sees, by processor group and number.
fn read_l3_sizes() -> HashMap<(u16, u8), i64> {
    let mut sizes = HashMap::new();
    let mut length = 0;
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationCache, None, &mut length) };
    if length == 0 {
        return sizes;
    }
    let mut buffer = vec![0u8; length as usize];
    let pointer = buffer.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
    if unsafe { GetLogicalProcessorInformationEx(RelationCache, Some(pointer), &mut length) }.is_err() {
        return sizes;
    }
    let mut offset = 0usize;
    while offset + 8 <= length as usize {
        let size = u32_at(&buffer, offset + 4) as usize;
        if size == 0 || offset + size > buffer.len() {
            break;
        }
        // CACHE_RELATIONSHIP after Relationship and Size: Level at 0, CacheSize at 4,
        // GroupCount at 30 (0 before Windows 11, meaning one), GROUP_AFFINITY masks from 32.
        let cache = &buffer[offset + 8..offset + size];
        if cache[0] == 3 {
            let bytes = u32_at(cache, 4) as i64;
            let masks = u16_at(cache, 30).max(1) as usize;
            for m in 0..masks {
                let at = 32 + 16 * m;
                if at + 10 > cache.len() {
                    break;
                }
                let affinity = u64::from_le_bytes(cache[at..at + 8].try_into().unwrap());
                let group = u16_at(cache, at + 8);
                for bit in 0..64u8 {
                    if affinity >> bit & 1 != 0 {
                        sizes.insert((group, bit), bytes);
                    }
                }
            }
        }
        offset += size;
    }
    sizes
}

/// A process's default CPU sets: empty when it has none, none when they cannot be read.
pub fn default_cpu_sets(process_id: i32) -> Option<Vec<u32>> {
    let process = open(process_id, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut ids = [0u32; 256];
    let mut count = 0;
    unsafe { GetProcessDefaultCpuSets(*process, Some(&mut ids), &mut count) }.as_bool().then(|| ids[..count as usize].to_vec())
}

fn created(thread: HANDLE) -> Option<i64> {
    let mut t = [FILETIME::default(); 4];
    let [c, e, k, u] = &mut t;
    unsafe { GetThreadTimes(thread, c, e, k, u) }.ok().map(|_| super::filetime_ticks(t[0]))
}

/// The threads of a process that have CPU sets of their own, with when each was created.
pub fn thread_cpu_sets(process_id: i32) -> Vec<ThreadCpuSets> {
    let mut found = Vec::new();
    let mut ids = [0u32; 256];
    for thread_id in thread_ids(process_id) {
        let Ok(thread) = (unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, thread_id) }).map(|h| unsafe { Owned::new(h) })
        else {
            continue;
        };
        let mut count = 0;
        if let Some(created_at) = created(*thread)
            && unsafe { GetThreadSelectedCpuSets(*thread, Some(&mut ids), &mut count) }.as_bool()
            && count > 0
        {
            found.push(ThreadCpuSets { thread_id: thread_id as i32, created_at, cpu_set_ids: ids[..count as usize].to_vec() });
        }
    }
    found
}

/// Gives one thread its own CPU sets, only while it is still the thread that was read: a thread
/// of the same process created at the same moment. A thread id is reused once its thread ends.
pub fn set_thread_cpu_sets(process_id: i32, thread: &ThreadCpuSets, cpu_set_ids: &[u32]) -> bool {
    let access = THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION;
    let Ok(handle) = (unsafe { OpenThread(access, false, thread.thread_id as u32) }).map(|h| unsafe { Owned::new(h) }) else {
        return false;
    };
    if unsafe { GetProcessIdOfThread(*handle) } != process_id as u32 || created(*handle) != Some(thread.created_at) {
        return false;
    }
    unsafe { SetThreadSelectedCpuSets(*handle, cpu_set_ids) }.as_bool()
}

/// How many threads of a process have a hard affinity that leaves out every one of
/// `logical_processors`. A pin that includes some of them still runs the thread there, since
/// Windows runs a thread on the CPU sets inside its affinity; only a pin with none of them in it
/// wins over the CPU sets and takes the thread off the chosen cores. Counted, not changed: the
/// program pinned it for a reason of its own (crosvm does, for its clock).
pub fn count_pinned_threads(process_id: i32, logical_processors: &[i32]) -> i32 {
    let plan_mask = logical_processors.iter().filter(|l| (0..64).contains(*l)).fold(0u64, |mask, l| mask | 1 << l);
    let mut pinned = 0;
    for thread_id in thread_ids(process_id) {
        let Ok(thread) = (unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, thread_id) }).map(|h| unsafe { Owned::new(h) })
        else {
            continue;
        };
        let mut info = ThreadBasicInformation::default();
        let size = size_of::<ThreadBasicInformation>() as u32;
        if unsafe { NtQueryInformationThread(*thread, 0, &mut info, size, std::ptr::null_mut()) } == 0
            && is_pinned_off(info.affinity_mask as u64, plan_mask)
        {
            pinned += 1;
        }
    }
    pinned
}

/// Whether a hard affinity has none of the chosen logical processors in it.
pub fn is_pinned_off(affinity: u64, plan_mask: u64) -> bool {
    plan_mask != 0 && affinity & plan_mask == 0
}

/// Sets a process's default CPU sets, or clears them when `cpu_set_ids` is none. They belong to
/// the process and end with it. False when the process is gone or cannot be opened.
pub fn set_default_cpu_sets(process_id: i32, cpu_set_ids: Option<&[u32]>) -> bool {
    let Ok(process) = open(process_id, PROCESS_SET_LIMITED_INFORMATION) else { return false };
    unsafe { SetProcessDefaultCpuSets(*process, cpu_set_ids) }.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_counts_as_pinned_off_only_when_its_affinity_has_none_of_the_chosen_cores() {
        assert!(is_pinned_off(0b0001, 0b0110));
        assert!(!is_pinned_off(0b0010, 0b0110));
        assert!(!is_pinned_off(0b1111, 0b0110));
        assert!(!is_pinned_off(0b0001, 0));
    }

    #[test]
    fn this_processs_threads_read_as_unpinned_with_no_cpu_sets_of_their_own() {
        let pid = std::process::id() as i32;
        let logical: Vec<i32> = (0..std::thread::available_parallelism().unwrap().get().min(64) as i32).collect();
        assert!(thread_cpu_sets(pid).is_empty());
        assert_eq!(count_pinned_threads(pid, &logical), 0);
        assert_eq!(default_cpu_sets(pid), Some(Vec::new()));
    }

    #[test]
    fn the_real_processor_layout_can_be_read() {
        let cpus = read_processors().unwrap();
        assert_eq!(cpus.len(), std::thread::available_parallelism().unwrap().get());
        let mut ids: Vec<u32> = cpus.iter().map(|c| c.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), cpus.len());
        assert!(cpus.iter().all(|c| c.l3_bytes > 0));
    }
}
