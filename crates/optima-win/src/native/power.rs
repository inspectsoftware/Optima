//! PowerNative: the documented power scheme APIs (powrprof.dll).

use std::sync::Mutex;

use optima_core::error::{Guid, Result};
use optima_core::models::PowerScheme;
use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree, WIN32_ERROR};
use windows::Win32::System::Power::{
    ACCESS_SCHEME, PowerDeleteScheme, PowerDuplicateScheme, PowerEnumerate, PowerGetActiveScheme, PowerReadACValueIndex,
    PowerReadDCValueIndex, PowerReadFriendlyName, PowerSetActiveScheme, PowerWriteACValueIndex, PowerWriteDCValueIndex,
};
use windows::core::GUID;

use super::{from_wide, win32};

pub const ULTIMATE_PERFORMANCE: Guid = Guid(0xe9a42b02_d5df_448d_aa00_03f14749eb61);
/// The one copy of Ultimate Performance Optima makes where Windows hides the built-in plan.
pub const OPTIMA_ULTIMATE_PERFORMANCE: Guid = Guid(0x0b71a3c5_6d2e_4f0a_9c1b_5e8f2a7d4c10);

/// A power setting: its subgroup and its own GUID.
pub type Setting = (Guid, Guid);

const PROCESSOR_SUBGROUP: Guid = Guid(0x54533251_82be_4824_96c1_47b60b740d00);
/// "Processor performance core parking min cores" (percent kept unparked).
pub const MIN_UNPARKED_CORES: Setting = (PROCESSOR_SUBGROUP, Guid(0x0cc5b647_c1df_4637_891a_dec35c318583));
/// "Minimum processor state" (PROCTHROTTLEMIN, percent).
pub const MIN_PROCESSOR_STATE: Setting = (PROCESSOR_SUBGROUP, Guid(0x893dee8e_2bef_41e0_89c6_b55d0929964c));
/// "USB selective suspend setting" (0 disabled, 1 enabled).
pub const USB_SELECTIVE_SUSPEND: Setting = (Guid(0x2a737441_1930_4402_8d77_b2bebba308a3), Guid(0x48e6b7a6_50f5_4782_a5d4_53bb8f07e226));

fn win(guid: Guid) -> GUID {
    GUID::from_u128(guid.0)
}

fn check(context: &str, error: WIN32_ERROR) -> Result<()> {
    if error == ERROR_SUCCESS { Ok(()) } else { Err(win32(context, error)) }
}

/// A setting's value on mains and on battery.
pub fn read_value(scheme: Guid, (sub, setting): Setting) -> Result<(u32, u32)> {
    let (s, sub, setting) = (win(scheme), win(sub), win(setting));
    let (mut ac, mut dc) = (0, 0);
    let context = format!("Reading power setting {setting:?} failed");
    check(&context, unsafe { PowerReadACValueIndex(None, Some(&s), Some(&sub), Some(&setting), &mut ac) })?;
    check(&context, WIN32_ERROR(unsafe { PowerReadDCValueIndex(None, Some(&s), Some(&sub), Some(&setting), &mut dc) }))?;
    Ok((ac, dc))
}

/// Writes the value on mains, on battery, or both; a none one is left as it is.
pub fn write_value(scheme: Guid, (sub, setting): Setting, ac: Option<u32>, dc: Option<u32>) -> Result<()> {
    let (s, sub, setting) = (win(scheme), win(sub), win(setting));
    let context = format!("Writing power setting {setting:?} failed");
    if let Some(a) = ac {
        check(&context, unsafe { PowerWriteACValueIndex(None, &s, Some(&sub), Some(&setting), a) })?;
    }
    if let Some(d) = dc {
        check(&context, WIN32_ERROR(unsafe { PowerWriteDCValueIndex(None, &s, Some(&sub), Some(&setting), d) }))?;
    }
    Ok(())
}

pub fn active_scheme() -> Result<Guid> {
    let mut pointer = std::ptr::null_mut();
    check("PowerGetActiveScheme failed", unsafe { PowerGetActiveScheme(None, &mut pointer) })?;
    let guid = unsafe { *pointer };
    unsafe { LocalFree(Some(HLOCAL(pointer.cast()))) };
    Ok(Guid(guid.to_u128()))
}

// Boost re-activates a plan to apply values it wrote while a session switches plans on another
// thread. Without one lock around both, a re-activation that read the plan as active just before
// the session put the player's plan back would switch the session's plan on again after it.
static SCHEME_LOCK: Mutex<()> = Mutex::new(());

fn set_active_locked(scheme: Guid) -> Result<()> {
    check(&format!("PowerSetActiveScheme({scheme}) failed"), unsafe { PowerSetActiveScheme(None, Some(&win(scheme))) })
}

pub fn set_active_scheme(scheme: Guid) -> Result<()> {
    let _lock = SCHEME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_active_locked(scheme)
}

/// A plan's values are only read when it becomes active, so a plan written to while active is
/// activated again to apply them. One no longer active is left as it is: something else chose
/// another plan since, and that choice stands.
pub fn reactivate_if_active(scheme: Guid) -> Result<()> {
    let _lock = SCHEME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if active_scheme()? == scheme { set_active_locked(scheme) } else { Ok(()) }
}

pub fn friendly_name(scheme: Guid) -> String {
    let s = win(scheme);
    let mut size = 0;
    let _ = unsafe { PowerReadFriendlyName(None, Some(&s), None, None, None, &mut size) };
    if size == 0 {
        return scheme.to_string();
    }
    let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
    match unsafe { PowerReadFriendlyName(None, Some(&s), None, None, Some(buffer.as_mut_ptr().cast()), &mut size) } {
        ERROR_SUCCESS => from_wide(&buffer),
        _ => scheme.to_string(),
    }
}

pub fn enumerate_schemes() -> Vec<Guid> {
    let mut schemes = Vec::new();
    for index in 0.. {
        let mut guid = GUID::zeroed();
        let mut size = size_of::<GUID>() as u32;
        let buffer = Some((&mut guid as *mut GUID).cast());
        if unsafe { PowerEnumerate(None, None, None, ACCESS_SCHEME, index, buffer, &mut size) } != ERROR_SUCCESS {
            break;
        }
        schemes.push(Guid(guid.to_u128()));
    }
    schemes
}

/// The plans Windows lists on this PC, each with the name Windows shows for it.
pub fn list_schemes() -> Vec<PowerScheme> {
    enumerate_schemes().into_iter().map(|id| PowerScheme { id, name: friendly_name(id) }).collect()
}

/// Makes Optima's copy of Ultimate Performance where Windows hides the built-in plan, and says
/// whether Windows then lists it. A PC with Modern Standby accepts the copy and hides it like
/// the original; a hidden copy can never be made active, so it is removed again instead of
/// being left behind in the power settings.
pub fn try_create_ultimate_performance() -> bool {
    let source = win(ULTIMATE_PERFORMANCE);
    // Duplicated under a GUID of Optima's own: left to pick one, Windows makes a new plan with a
    // random GUID on every call, and nothing here could find it again the next time.
    let mut copy = win(OPTIMA_ULTIMATE_PERFORMANCE);
    let mut destination: *mut GUID = &mut copy;
    let _ = unsafe { PowerDuplicateScheme(None, &source, &mut destination) };

    // The return code is not the answer: the duplicate can succeed and still not be listed.
    if enumerate_schemes().contains(&OPTIMA_ULTIMATE_PERFORMANCE) {
        return true;
    }
    let _ = unsafe { PowerDeleteScheme(None, &win(OPTIMA_ULTIMATE_PERFORMANCE)) };
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_active_plan_is_one_windows_lists_with_a_name() {
        // Read-only: the active plan, the list, and three of its settings.
        let active = active_scheme().unwrap();
        let listed = list_schemes();
        let plan = listed.iter().find(|s| s.id == active).expect("the active plan is listed");
        assert!(!plan.name.is_empty() && plan.name != active.to_string());
        for setting in [MIN_UNPARKED_CORES, MIN_PROCESSOR_STATE, USB_SELECTIVE_SUSPEND] {
            let (ac, dc) = read_value(active, setting).unwrap();
            assert!(ac <= 100 && dc <= 100);
        }
    }

    #[test]
    fn guids_cross_to_windows_unchanged() {
        assert_eq!(format!("{:?}", win(OPTIMA_ULTIMATE_PERFORMANCE)).to_lowercase(), OPTIMA_ULTIMATE_PERFORMANCE.to_string());
    }
}
