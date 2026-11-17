//! GpuPriorityNative: a process's GPU scheduling priority class, through the documented D3DKMT
//! calls in gdi32. Both need the process opened for PROCESS_SET_INFORMATION, reading included; for
//! a process of the same user that needs no administrator rights, and neither does raising it to high.

use optima_core::abstractions::GpuPriorityResult;
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
use windows::Win32::System::Threading::PROCESS_SET_INFORMATION;

use super::process::open;

const STATUS_SUCCESS: i32 = 0;
const STATUS_ACCESS_DENIED: i32 = 0xC000_0022_u32 as i32;
const STATUS_PRIVILEGE_NOT_HELD: i32 = 0xC000_0061_u32 as i32;

#[link(name = "gdi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn D3DKMTGetProcessSchedulingPriorityClass(process: HANDLE, priority: *mut i32) -> i32;
    fn D3DKMTSetProcessSchedulingPriorityClass(process: HANDLE, priority: i32) -> i32;
}

/// The result and, when Done, the priority class.
pub fn read(process_id: i32) -> (GpuPriorityResult, i32) {
    match open(process_id, PROCESS_SET_INFORMATION) {
        Err(e) => (open_failure(e.code()), 0),
        Ok(process) => {
            let mut class = 0;
            let result = result_of(unsafe { D3DKMTGetProcessSchedulingPriorityClass(*process, &mut class) });
            (result, if result == GpuPriorityResult::Done { class } else { 0 })
        }
    }
}

pub fn set(process_id: i32, priority_class: i32) -> GpuPriorityResult {
    match open(process_id, PROCESS_SET_INFORMATION) {
        Err(e) => open_failure(e.code()),
        Ok(process) => result_of(unsafe { D3DKMTSetProcessSchedulingPriorityClass(*process, priority_class) }),
    }
}

/// A process that cannot be opened is refused when access was denied, and gone otherwise.
pub fn open_failure(error: windows::core::HRESULT) -> GpuPriorityResult {
    if error == ERROR_ACCESS_DENIED.to_hresult() { GpuPriorityResult::Refused } else { GpuPriorityResult::Unavailable }
}

/// What an NTSTATUS from the D3DKMT calls means here. Any other failure is taken for a process
/// the graphics kernel does not know: one that has not used the graphics card answers
/// STATUS_INVALID_PARAMETER.
pub fn result_of(status: i32) -> GpuPriorityResult {
    match status {
        STATUS_SUCCESS => GpuPriorityResult::Done,
        STATUS_ACCESS_DENIED | STATUS_PRIVILEGE_NOT_HELD => GpuPriorityResult::Refused,
        _ => GpuPriorityResult::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::ERROR_INVALID_PARAMETER;

    use super::*;

    #[test]
    fn an_nt_status_from_the_gpu_priority_calls_means_what_it_says() {
        assert_eq!(result_of(0), GpuPriorityResult::Done);
        assert_eq!(result_of(0xC000_0022_u32 as i32), GpuPriorityResult::Refused);
        assert_eq!(result_of(0xC000_0061_u32 as i32), GpuPriorityResult::Refused);
        assert_eq!(result_of(0xC000_000D_u32 as i32), GpuPriorityResult::Unavailable);
    }

    #[test]
    fn a_process_that_cannot_be_opened_is_refused_only_when_access_was_denied() {
        assert_eq!(open_failure(ERROR_ACCESS_DENIED.to_hresult()), GpuPriorityResult::Refused);
        assert_eq!(open_failure(ERROR_INVALID_PARAMETER.to_hresult()), GpuPriorityResult::Unavailable);
    }

    #[test]
    fn this_processs_own_gpu_priority_can_be_read_without_administrator_rights() {
        // Done, not just "not refused": a wrong signature or access right would come back as
        // Unavailable and leave the feature waiting forever.
        let (result, class) = read(std::process::id() as i32);
        assert_eq!(result, GpuPriorityResult::Done);
        assert!((0..=5).contains(&class));
    }
}
