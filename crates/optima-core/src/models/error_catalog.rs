//! The error guide (ErrorCatalog.cs): every known Optima error code with a plain-language
//! explanation, so the DEBUG page can show one discrete guide instead of scattered messages. The
//! tests keep it in step with every error code the app raises.

use crate::text;

/// One entry of the guide: what a code means and how to get past it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorCatalogEntry {
    pub code: &'static str,
    pub title: &'static str,
    pub what_happened: &'static str,
    pub why_it_happens: &'static str,
    pub how_to_fix: &'static [&'static str],
}

const fn entry(
    code: &'static str,
    title: &'static str,
    what_happened: &'static str,
    why_it_happens: &'static str,
    how_to_fix: &'static [&'static str],
) -> ErrorCatalogEntry {
    ErrorCatalogEntry { code, title, what_happened, why_it_happens, how_to_fix }
}

pub static ALL: &[ErrorCatalogEntry] = &[
    entry(
        "VDD_NO_DISPLAY",
        "The virtual display did not appear",
        "The virtual display driver device is working, but it offered Windows no display at all.",
        "The driver reads how many displays to offer from vdd_settings.xml. A count of 0, a damaged file, or a file in a folder the driver does not read leaves it with none; a reload makes it read the file again.",
        &[
            "Open the Display page, run Check my setup, and press Reload driver on the step that failed",
            "Check vdd_settings.xml has a monitor count of at least 1. The driver reads it from the VDDPATH folder when that is set, else C:\\VirtualDisplayDriver; the log names the path Optima used",
            "Reinstall the virtual display driver from the Display page",
        ]),
    entry(
        "VDD_NOT_ATTACHED",
        "Windows did not add the virtual display to the desktop",
        "The virtual display driver is working and its display is there, but Windows kept it off the desktop, and attaching it beside your screens did not take.",
        "Windows remembers a display that was once set to Disconnect this display or Show only on another screen, and keeps it off the desktop until the layout changes.",
        &[
            "In Windows Settings > System > Display, select the virtual display and choose Extend desktop to this display",
            "Run Check my setup on the Display page again",
        ]),
    entry(
        "VDD_BECAME_MAIN_SCREEN",
        "The virtual display became the main screen",
        "Windows made the virtual display the main screen when Optima added it to the desktop, and moving the main screen back to your monitor did not take. Optima stopped rather than run the game on a screen nobody can see.",
        "Windows can pick a newly added display as the main screen, and while the layout is still settling it can refuse to change it again.",
        &[
            "In Windows Settings > System > Display, select your own monitor and choose Make this my main display",
            "Run Check my setup on the Display page again",
        ]),
    entry(
        "VDD_RESTART_NEEDED",
        "Windows needs a restart for the virtual display",
        "The virtual display device reports problem code 14: Windows will not start it until the PC restarts.",
        "The driver was installed, updated or removed, and Windows finishes that only at the next restart.",
        &[
            "Restart the PC, then press PLAY again",
        ]),
    entry(
        "VDD_DRIVER_BLOCKED",
        "Windows blocked the virtual display driver",
        "The virtual display device reports problem code 52: Windows could not verify the driver's digital signature and would not load it.",
        "The driver files were changed or damaged, or a policy or security tool only allows drivers it trusts.",
        &[
            "Reinstall the virtual display driver from the Display page",
            "Check whether security software is blocking the driver",
        ]),
    entry(
        "VDD_DEVICE_NO_DRIVER",
        "The virtual display device has no driver",
        "Windows lists the virtual display device but did not bind its driver to it (problem code 1, 18 or 28).",
        "An install that stopped half way, or a driver package removed while its device stayed, leaves a device with nothing to run it.",
        &[
            "Reinstall the virtual display driver from the Display page: it removes the broken device and creates a new one",
        ]),
    entry(
        "VDD_DEVICE_FAILED",
        "The virtual display device is not working",
        "Device Manager reports a problem code for the virtual display device; the message names it.",
        "The driver failed to start or stopped. Optima restarts the device once for start failures (codes 10, 31 and 43); this is what was left after that.",
        &[
            "Reinstall the virtual display driver from the Display page",
            "Restart the PC once, then run Check my setup on the Display page",
            "Look the code up in Device Manager under Display adapters",
        ]),
    entry(
        "VDD_NOT_INSTALLED",
        "No virtual display driver was found",
        "Optima looked for the virtual display driver device and it is not present in Windows.",
        "The driver was never installed on this machine, or it was removed by hand or by a cleanup tool.",
        &[
            "Install the driver from the Display page (one administrator prompt, no Device Manager needed)",
            "Check Device Manager under Display adapters if the install reports success but the device is missing",
        ]),
    entry(
        "VDD_PIPE_FAILED",
        "The virtual display driver did not accept the reload",
        "Optima wrote RELOAD_DRIVER to the driver's control pipe, but the driver never acknowledged it.",
        "The driver service is loaded but not answering: it can be stuck, partially installed, or its control pipe is held by another program.",
        &[
            "Restart the PC once, then run Check my setup on the Display page again",
            "Reinstall the virtual display driver from the Display page",
            "Check the log on the Debug page for the underlying pipe error",
        ]),
    entry(
        "VDD_PIPE_DENIED",
        "Administrator access is needed to signal the driver",
        "Writing RELOAD_DRIVER to the driver's control pipe requires administrator rights and the elevated helper was not available.",
        "The UAC prompt was declined, or the elevated helper could not start.",
        &[
            "Approve the administrator prompt when Optima asks for it",
            "Retry; the prompt only appears once per session",
        ]),
    entry(
        "VDD_SETTINGS_LOCKED",
        "The driver settings file could not be updated",
        "Optima needs to edit vdd_settings.xml to apply the requested mode, and writing it requires administrator access.",
        "The file sits in a protected folder and no equivalent mode was available without an edit.",
        &[
            "Pick one of the resolutions offered on the Display page",
            "Run the request once more and approve the administrator prompt",
        ]),
    entry(
        "VDD_MODE_NOT_APPLIED",
        "The display stayed at a different mode",
        "Windows accepted the mode change, but the display kept running at its own preferred mode instead of the requested one.",
        "The driver reverted to a mode it prefers; some driver builds do this for modes that were never loaded from its settings file.",
        &[
            "Pick the resolution on the Display page and run Check my setup: Optima adds the mode to the driver settings and reloads the driver",
            "Try a lower refresh rate at the same resolution",
        ]),
    entry(
        "DEVICE_TOGGLE_FAILED",
        "Windows refused to change the virtual display device",
        "Optima asked the elevated helper to enable or disable the driver device and Windows refused the request.",
        "The device can be in a bad state (code 43, install half-finished) or another program holds it.",
        &[
            "Check the device in Device Manager under Display adapters",
            "Reinstall the virtual display driver from the Display page",
        ]),
    entry(
        "DISPLAY_ACCESS_DENIED",
        "Unable to change the display configuration",
        "Windows refused a display mode change Optima tried to apply.",
        "Another display-control utility was holding the display settings at the same moment.",
        &[
            "Close other display-control utilities and try again",
            "Try the mode change once more; transient failures are common",
        ]),
    entry(
        "DISPLAY_MODE_UNSUPPORTED",
        "That mode is not supported",
        "The requested resolution or refresh rate is not in the display's advertised mode list.",
        "The display (or driver, as configured) does not offer that mode on this machine.",
        &[
            "Pick one of the resolutions offered on the Display page",
            "For the virtual display, run Check my setup on the Display page: it adds the mode to the driver settings and reloads the driver",
        ]),
    entry(
        "DISPLAY_NOT_ACTIVE",
        "That display is not active",
        "The display Optima was asked to use has no current mode, so it cannot be part of the layout.",
        "The display was disabled, disconnected, or is a phantom entry that Windows no longer drives.",
        &[
            "Run Check my setup on the Display page to see whether the virtual display turns on",
            "Hide inactive displays on the Display page to drop phantom entries",
        ]),
    entry(
        "DISPLAY_PRIMARY_FAILED",
        "Windows refused to change the primary display",
        "Optima tried to make a display the primary one and Windows rejected the change.",
        "Windows can refuse a primary switch while another display change is still settling.",
        &[
            "Retry the request",
            "Change the primary display in Windows Settings once, then let Optima manage modes again",
        ]),
    entry(
        "DISPLAY_RESTORE_FAILED",
        "Unable to restore the previous display layout",
        "After a session, Windows refused to re-apply the display layout that was saved before it started.",
        "The saved layout references a display that is no longer connected, or Windows is in a state where the topology cannot be applied exactly.",
        &[
            "Reconnect any display that was attached when the session started",
            "Use the emergency-restore button on the Display page",
            "Set the layout by hand once; a later session will snapshot the new layout",
        ]),
    entry(
        "ELEVATION_DECLINED",
        "Administrator access was declined",
        "Optima asked for the elevated helper for a system-level change and the prompt was declined or failed.",
        "Driver installs, driver device toggles, HKLM tweaks and ETW capture all need one approval; without it the affected feature skips that step.",
        &[
            "Approve the administrator prompt and try again",
            "If no prompt appeared, check whether administrator prompts are suppressed by policy on this PC",
        ]),
    entry(
        "TWEAK_WRITE_FAILED",
        "Windows refused the tweak change",
        "The elevated helper tried to write a performance tweak to the registry and Windows refused the write.",
        "Security software can block registry writes, or the value is owned by a policy.",
        &[
            "Check the log on the Debug page for which value was refused",
            "Apply the tweak by hand if group policy manages it",
        ]),
    entry(
        "GPG_NOT_FOUND",
        "Google Play Games was not found",
        "Optima looked for Google Play Games for PC before starting a session and did not find it.",
        "It is not installed, it was installed somewhere detection does not look, or an update moved it.",
        &[
            "Install Google Play Games for PC from Google's site",
            "Set the Google Play Games folder under Settings, Path overrides, if it is installed somewhere unusual",
            "Run detection again from the Checks tab on the Debug page",
        ]),
    entry(
        "POWER_PLAN_UNAVAILABLE",
        "This PC does not offer that power plan",
        "The profile asks for a power plan that Windows does not list on this PC. The session ran on the plan that was already active.",
        "A PC with Modern Standby (most recent laptops and many desktops) only offers Balanced and whatever plans its vendor added. Windows hides High performance and Ultimate Performance there and refuses to activate them.",
        &[
            "Nothing needs repairing: the game starts and everything else in the profile is applied",
            "To stop the notice, use a profile whose power plan is Unchanged; the Performance page can save a copy of a built-in one",
            "Run powercfg /list in a terminal to see the plans this PC offers",
        ]),
    entry(
        "POWER_PLAN_REFUSED",
        "Windows refused the power plan change",
        "Windows lists the plan the profile asks for, but would not make it active. The session ran on the plan that was already active.",
        "A company policy or a vendor power tool can own the active power plan and refuse a change from any other program.",
        &[
            "Switch to the plan once in Windows' own power settings to see whether Windows allows it at all",
            "Check whether a vendor power or battery tool is managing the plan, and let it or Optima do it, not both",
            "Use a profile whose power plan is Unchanged if the plan is managed for you",
        ]),
    entry(
        "LAUNCH_STEP_SKIPPED",
        "A step of the session was skipped",
        "One step that the game does not need in order to run failed, so the session carried on without it. The notice names the step and what Windows reported.",
        "The power plan, background cleanup and process tuning are improvements, not requirements. A failure in one of them used to stop the whole launch.",
        &[
            "Read the notice on the Play page: it carries the exact error for the step",
            "Run the checks on the Debug page to verify the environment if the same step is skipped every time",
        ]),
    entry(
        "SESSION_NOT_SAVED",
        "The session was not saved to the history",
        "The game ran and every setting was restored, but writing the session to sessions.db failed, so it is missing from the Sessions page.",
        "The history database was locked by another program, the disk is full, or the file is damaged.",
        &[
            "Check free space on the drive that holds %LOCALAPPDATA%\\Optima",
            "Close other programs that may have sessions.db open",
            "Restore sessions.db from sessions.db.bak in the same folder if the file is damaged",
        ]),
    entry(
        "UNEXPECTED",
        "Something went wrong during the session",
        "A step failed in a way Optima has no specific explanation for. Every temporary setting was restored.",
        "The error card names the step the session was in, and its developer details hold the full error, including the code Windows returned when a Windows call failed.",
        &[
            "Open developer details on the error card and read the first lines: the phase and the Windows error",
            "Copy the developer details when reporting the problem; they are what makes it diagnosable",
            "Run the checks on the Debug page to verify the environment",
        ]),
    entry(
        "GAME_NOT_FOUND",
        "Critical Ops is not installed in Google Play Games",
        "Detection could not find a playable Critical Ops install.",
        "The game is not installed, Google Play Games was updated and moved its data, or detection rules are stale.",
        &[
            "Open Google Play Games and install Critical Ops",
            "Run detection again from the Checks tab on the Debug page",
            "Set the Google Play Games folder under Settings, Path overrides, if it is installed somewhere unusual",
        ]),
    entry(
        "LAUNCH_FAILED",
        "Could not start Critical Ops",
        "Every launch strategy failed, and the session's temporary system changes were rolled back.",
        "Google Play Games may be signed out, outdated, or its bootstrapper refuses the launch URI.",
        &[
            "Start Google Play Games manually and check it opens and is signed in",
            "Re-run detection from the Checks tab on the Debug page",
            "Configure a custom launch command in Settings as the last-resort strategy",
        ]),
    entry(
        "GAME_START_TIMEOUT",
        "The game did not start within three minutes",
        "Google Play Games opened, but the game runtime never appeared, so the session was rolled back.",
        "The game can stall on a sign-in prompt, an update, or a first-time download.",
        &[
            "Check Google Play Games for sign-in prompts or updates",
            "Try launching once from Google Play Games directly to clear any pending prompts",
        ]),
    entry(
        "DRIVER_PACKAGE_MISSING",
        "No driver package is bundled with this build",
        "Optima installs a virtual display driver from its drivers folder, but that folder is empty or absent.",
        "This build was published without the bundled driver package, or the folder was deleted after publishing.",
        &[
            "Re-publish or re-download the full build (the drivers folder must ship next to Optima.exe)",
            "Use the mock provider meanwhile; every display feature stays usable in simulation",
        ]),
    entry(
        "DRIVER_INSTALL_FAILED",
        "The virtual display driver could not be installed",
        "Windows rejected the driver package during staging or device creation.",
        "The package signature may not be trusted on this machine, or the package targets a different Windows version.",
        &[
            "Confirm the bundled driver package is digitally signed, since Windows refuses unsigned driver packages",
            "Check that the package targets 64-bit Windows 11",
            "See the log on the Debug page for the exact installer error",
        ]),
    entry(
        "DRIVER_UNINSTALL_FAILED",
        "The virtual display driver could not be removed",
        "Windows refused to remove the driver device or package.",
        "The device was busy or the helper's remove request was refused mid-operation.",
        &[
            "Close any program using the virtual display and retry",
            "Remove the device from Device Manager under Display adapters",
        ]),
    entry(
        "OPTIMA_CRASHED",
        "Optima hit a fatal error",
        "An error reached the top of Optima without anything handling it, and Optima closed. Temporary system changes were rolled back first.",
        "This is a bug in Optima, not something wrong with the PC.",
        &[
            "Open the issue's occurrences: the exception names the exact place",
            "Copy the report and send it; it is redacted",
            "Start Optima again; if a session was running, it offers to restore what was changed",
        ]),
    entry(
        "PREVIOUS_RUN_CRASHED",
        "The previous run of Optima crashed",
        "The last time Optima ran it ended on a fatal error. It wrote the error down on the way out, and this run found it.",
        "A bug in Optima. The error is from the earlier run, so nothing in this run's log leads up to it.",
        &[
            "Copy the report and send it: it carries the full error from the run that crashed",
            "If system settings look changed (display, power plan), accept the restore prompt at startup or use the emergency restore on the Display page",
        ]),
    entry(
        "UNCLEAN_EXIT",
        "The previous run did not shut down normally",
        "Optima was running and then was not, without going through its exit: it was ended from Task Manager or by an installer, or the PC lost power or was reset.",
        "Nothing inside Optima failed, or there would be a recorded error. Whatever a session had changed at that moment could not be put back by that run.",
        &[
            "Nothing to do if Optima was ended on purpose, for instance by installing a new build over it",
            "If a session was running, accept the restore prompt Optima shows at startup",
        ]),
    entry(
        "BACKGROUND_TASK_FAILED",
        "A background task failed unnoticed",
        "Something Optima started in the background threw an error that nothing was waiting for. It was caught at the last moment and logged; the feature it belonged to may have stopped without saying so.",
        "A bug in Optima: a task was started and its result was never checked.",
        &[
            "The occurrence names the method; the feature it belongs to is the one to distrust until Optima is restarted",
            "Copy the report and send it",
        ]),
    entry(
        "RESTORE_STEP_FAILED",
        "A system setting could not be put back",
        "After a session Optima restores what it changed, one step at a time. One step failed. The others still ran.",
        "The thing to restore was gone or busy: a display that is no longer connected, a process that had already exited, a power plan Windows refused.",
        &[
            "The occurrence says which setting; check that one by hand in Windows",
            "For the display layout, use the emergency restore on the Display page",
            "Restart the PC if a display stays in the wrong mode",
        ]),
    entry(
        "SETTINGS_CORRUPT",
        "A settings file was damaged and set aside",
        "One of Optima's own files could not be read and there was no earlier saved generation to fall back on. It was renamed with a .corrupt suffix so nothing is lost, and Optima carried on with defaults in its place.",
        "The file was cut off while being written (a crash, a power loss, a full disk), or edited by hand into something that is not valid JSON.",
        &[
            "Set up again what the file held: Optima has started it afresh",
            "The damaged file sits next to the original, named .corrupt and a number; a text editor may still get values out of it",
        ]),
    entry(
        "SETTINGS_RECOVERED",
        "A damaged settings file was recovered from its backup",
        "One of Optima's own files could not be read. Its previous saved generation was put in its place, and the damaged file was set aside with a .corrupt suffix.",
        "The file was cut off while being written: a crash, a power loss, a full disk. Whatever was changed in that last save is lost; everything before it is back.",
        &[
            "Nothing needs doing; check that the last change you made to settings or profiles is still there, and make it again if not",
            "The damaged file sits next to the original, named .corrupt and a number, if it needs to be looked at",
        ]),
    entry(
        "HELPER_MISSING",
        "The elevated helper is missing",
        "Optima.Watchdog.exe is not next to Optima.exe. Everything that needs administrator rights goes through it: the virtual display, frametime capture, machine-wide tweaks and the memory cleaner are unavailable without it.",
        "The install is incomplete, or security software removed the file.",
        &[
            "Reinstall Optima from its setup",
            "Check whether security software quarantined Optima.Watchdog.exe, and restore it",
        ]),
    entry(
        "SHIELD_MISSING",
        "Optima Shield is missing",
        "Optima.Shield.exe is not next to Optima.exe. It is the program that runs protected play, so sessions on this PC are not protected until it is back.",
        "Security software removed the file, or the install is incomplete. Optima Shield asks for administrator rights and is new, and some security software distrusts a program like that until it has seen it often.",
        &[
            "Check whether security software quarantined Optima.Shield.exe, and restore it",
            "Reinstall Optima from its setup",
        ]),
    entry(
        "VIRTUALIZATION_OFF",
        "Hardware virtualization is off",
        "The processor's virtualization support (Intel VT-x, AMD-V or SVM) is disabled in the firmware. Google Play Games cannot run the game without it.",
        "Many PCs ship with it switched off, and a firmware update can switch it off again.",
        &[
            "Restart into the BIOS or UEFI setup and enable virtualization; the setup guide on the Play page walks through it",
            "This cannot be changed from inside Windows",
        ]),
    entry(
        "HYPERVISOR_OFF",
        "No Windows hypervisor feature is on",
        "Neither Virtual Machine Platform, Windows Hypervisor Platform nor Hyper-V is enabled. Google Play Games needs one of them to run the game.",
        "They are optional Windows features and are off on a fresh install.",
        &[
            "Run the setup wizard again from the Checks tab of the Debug page: it enables them with one administrator prompt",
            "Or turn on Virtual Machine Platform in Windows Features (OptionalFeatures.exe)",
            "Restart the PC afterwards; the features only take effect then",
        ]),
    entry(
        "DISK_SPACE_LOW",
        "The system drive is nearly full",
        "Less than 3 GB is free on the drive Windows is installed on.",
        "Game updates and the emulator's disk image need room, and Windows itself misbehaves on a full drive.",
        &[
            "Free up space on the system drive",
            "Storage in Windows Settings lists what is using it",
        ]),
    entry(
        "VDD_RESTORE_PENDING",
        "A virtual display settings restore never ran",
        "A session changed the virtual display driver's settings file and left a marker naming the backup to put back. That restore has not happened, and the next virtual display session will carry it out without asking.",
        "The session ended without its restore: Optima was closed or crashed in the middle of it, or the restore could not write the file.",
        &[
            "The Checks tab of the Debug page shows which backup would overwrite which file",
            "If the backup is what should be there, start a session with a virtual display profile and let the restore run",
            "To keep the settings file as it is now, delete backups\\vdd-settings.pending under %LOCALAPPDATA%\\Optima",
        ]),
    entry(
        "MEMORY_INTEGRITY_ON",
        "Memory Integrity is on",
        "Windows' Memory Integrity (Core isolation) is running. It uses the hypervisor to check the code the Windows kernel runs, so a driver that was tampered with cannot load.",
        "Many new PCs ship with it on. The checking often costs some frame rate, more on older processors. Turning it off gives that back and gives up the protection: that is a security choice, and it is yours. Optima never changes it.",
        &[
            "Nothing has to be done: this is a note, not a fault",
            "To turn it off: Windows Security > Device security > Core isolation details > Memory integrity, then restart",
            "Keep it on if you install drivers or tools you do not fully trust, or if your work or school asks for it",
        ]),
    entry(
        "HYPERVISOR_SCHEDULER_NOT_ROOT",
        "The hypervisor does not use the root scheduler",
        "Windows logged at startup that the hypervisor runs the classic or core scheduler instead of the root scheduler.",
        "Client Windows is built for the root scheduler, under which Windows places the emulator's virtual processors like any other thread, and that is what Optima's core placement works through. Under the others the hypervisor places them itself, so core placement may not reach the game. A Hyper-V or server setup usually chose it.",
        &[
            "Nothing has to be done for the game to run: this is a note, not a fault",
            "If you did not choose this scheduler on purpose, ask whoever set the PC up; it is the hypervisorschedulertype boot setting",
            "The scheduler is read once per Windows start, so a change shows here after a restart",
        ]),
    entry(
        "DRIVER_LATENCY_HIGH",
        "A driver holds the processor too long",
        "The driver latency scan on DEBUG saw a driver run a single DPC or ISR (the work a driver does the moment its device calls) for more than a millisecond.",
        "While that work runs, nothing else can use that core: not the game, not the sound. A millisecond is long enough to be felt as a stutter, a hitch in the mouse or a crackle in the audio. It is nearly always one driver, and the scan names it.",
        &[
            "Update the named driver from the maker of the device or of your PC, not only through Windows Update",
            "If the trouble started after a driver update, roll it back: Device Manager > the device > Properties > Driver > Roll Back Driver",
            "Wi-Fi, audio, RGB lighting and storage drivers are the usual causes. Unplugging or turning off the device and scanning again shows whether it is the one",
            "Run the scan again afterwards to see the difference",
        ]),
    entry(
        "DRIVER_LATENCY_ELEVATED",
        "A driver holds the processor longer than it should",
        "The driver latency scan on DEBUG saw a driver run a single DPC or ISR for more than half a millisecond.",
        "That is not long enough to cause a stutter on its own, but it is more than a healthy driver needs, and it is the one to look at first if the game ever hitches.",
        &[
            "Nothing has to be done: this is a note, not a fault",
            "If the game hitches, update the named driver from the maker of the device, or roll it back if it changed recently",
        ]),
    entry(
        "UNCLASSIFIED",
        "An error Optima has no explanation for yet",
        "Something logged an error that no rule recognises. It is listed so that it does not go by unnoticed, with everything it carried.",
        "It is new or rare. Whether it matters depends on what stopped working.",
        &[
            "Read the occurrence: the source names the part of Optima, the exception names the failure",
            "If something visibly stopped working, copy the report and send it",
            "Dismiss it if nothing is wrong; ignore it to never be shown it again",
        ]),
    entry(
        "ISSUES_OVERFLOW",
        "More errors than the list can show",
        "More than fifty different unrecognised errors were logged in this run. The rest are counted here instead of being listed one by one.",
        "Something is failing in a loop, or on a broad front.",
        &[
            "Start with the oldest issues on the list: the first failure is usually the cause of the rest",
            "Export the log from the Log tab of the Debug page for the full picture",
            "Restart Optima",
        ]),
    entry(
        "DETECTION_PATTERN_UNSUPPORTED",
        "A detection.json pattern is not supported",
        "A pattern in detection.json uses something this version of Optima cannot read, so Optima set it aside and uses its built-in rule in its place. Detection goes on working with the built-in rule.",
        "Since 0.9.0 the patterns run on a faster matcher that has no look-around (such as (?=...) or (?!...)) and no backreferences (such as \\1). The built-in rules never use them; a pattern written or edited by hand can.",
        &[
            "Nothing has to be done if Google Play Games and the game are still found: the built-in rule is in use",
            "To use your own pattern again, rewrite it without look-around or backreferences in detection.json under %LOCALAPPDATA%\\Optima",
            "To go back to the built-in rules for good, remove the field from detection.json",
        ]),
];

/// Lookup by code, ignoring case.
pub fn find(code: &str) -> Option<&'static ErrorCatalogEntry> {
    ALL.iter().find(|e| text::eq_ignore_case(e.code, code))
}

/// The entry as plain text, ready for the clipboard or a support ticket.
pub fn format_plaintext(entry: &ErrorCatalogEntry) -> String {
    let fixes: Vec<String> = entry.how_to_fix.iter().map(|f| format!("- {f}")).collect();
    format!(
        "[{}] {}\nWhat: {}\nWhy: {}\nHow to fix:\n{}",
        entry.code,
        entry.title,
        entry.what_happened,
        entry.why_it_happens,
        fixes.join("\n")
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn files(dir: &Path, ext: &str, skip: &[&str], out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for path in entries.flatten().map(|e| e.path()) {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if path.is_dir() {
                if !skip.contains(&name) {
                    files(&path, ext, skip, out);
                }
            } else if path.extension().is_some_and(|e| e == ext) {
                out.push(path);
            }
        }
    }

    fn is_code_char(c: char) -> bool {
        c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'
    }

    /// The `"CODE"` after each `needle`, white space allowed between (`needle\s*"([A-Z_0-9]+)"`).
    /// A needle of two parts allows white space between them too.
    fn quoted_codes_after<'a>(text: &'a str, needle: &str, then: Option<char>) -> Vec<&'a str> {
        text.match_indices(needle)
            .filter_map(|(i, _)| {
                let mut rest = text[i + needle.len()..].trim_start();
                if let Some(then) = then {
                    rest = rest.strip_prefix(then)?.trim_start();
                }
                let rest = rest.strip_prefix('"')?;
                let end = rest.find(|c| !is_code_char(c))?;
                (end > 0 && rest[end..].starts_with('"')).then(|| &rest[..end])
            })
            .collect()
    }

    /// Every code-shaped literal, `"([A-Z][A-Z_0-9]{3,})"`, scanned left to right.
    fn code_literals(text: &str) -> Vec<&str> {
        let (mut found, mut at) = (Vec::new(), 0);
        while let Some(i) = text[at..].find('"') {
            let start = at + i + 1;
            let rest = &text[start..];
            let len = rest.find(|c| !is_code_char(c)).unwrap_or(rest.len());
            if len >= 4 && rest.starts_with(|c: char| c.is_ascii_uppercase()) && rest[len..].starts_with('"') {
                found.push(&rest[..len]);
                at = start + len + 1;
            } else {
                at = start;
            }
        }
        found
    }

    /// Keeps the guide honest: every error code the app can raise must have an entry. The scan
    /// runs over the sources, so a new code fails this test until the guide gains an entry. It
    /// reads the C# reference while `src/` exists (stage 6 deletes it) and the Rust crates.
    #[test]
    fn every_raised_error_code_has_a_catalog_entry() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut raised = std::collections::BTreeSet::new();

        let mut cs = Vec::new();
        files(&root.join("src"), "cs", &["obj", "bin", "tests"], &mut cs);
        for file in cs {
            let text = std::fs::read_to_string(&file).unwrap();
            raised.extend(quoted_codes_after(&text, "OptimaException.From(", None).into_iter().map(String::from));
            if text.contains("DriverInstallResult.Fail") {
                raised.extend(quoted_codes_after(&text, "Code", Some('=')).into_iter().map(String::from));
            }
            // The launch pipeline names its codes inline, for results and warnings alike.
            if file.file_name().is_some_and(|n| n == "LaunchOrchestrator.cs") {
                raised.extend(code_literals(&text).into_iter().map(String::from));
            }
        }

        let mut rs = Vec::new();
        files(&root.join("crates"), "rs", &["target"], &mut rs);
        for file in rs {
            let text = std::fs::read_to_string(&file).unwrap();
            raised.extend(quoted_codes_after(&text, "UserFriendlyError::new(", None).into_iter().map(String::from));
        }

        // Outcomes the pipeline reports with a code that are not faults and have nothing to fix.
        for not_fault in ["SESSION_ACTIVE", "CANCELLED"] {
            raised.remove(not_fault);
        }
        assert!(!raised.is_empty());
        let missing: Vec<&String> = raised.iter().filter(|c| find(c).is_none()).collect();
        assert!(missing.is_empty(), "error codes without a guide entry: {missing:?}");
    }

    #[test]
    fn the_launch_pipelines_own_codes_are_in_the_guide() {
        for code in ["UNEXPECTED", "GPG_NOT_FOUND", "POWER_PLAN_UNAVAILABLE", "LAUNCH_STEP_SKIPPED", "SESSION_NOT_SAVED", "SHIELD_MISSING"] {
            assert!(find(code).is_some(), "{code}");
        }
    }

    #[test]
    fn every_catalog_entry_explains_itself() {
        for e in ALL {
            assert!(!e.code.trim().is_empty());
            assert!(!e.title.trim().is_empty());
            assert!(!e.what_happened.trim().is_empty());
            assert!(!e.why_it_happens.trim().is_empty());
            assert!(!e.how_to_fix.is_empty());
            assert!(e.how_to_fix.iter().all(|f| !f.trim().is_empty()), "{}", e.code);
        }
    }

    #[test]
    fn find_is_case_insensitive_and_none_for_unknown() {
        assert!(find("vdd_no_display").is_some());
        assert!(find("VDD_NO_DISPLAY").is_some());
        assert!(find("NOT_A_REAL_CODE").is_none());
    }

    #[test]
    fn the_reload_driver_guidance_mentions_the_reload_step() {
        // The user-facing symptom is a "RELOAD_DRIVER" failure; the guide must answer it.
        let entry = find("VDD_NO_DISPLAY").unwrap();
        assert!(entry.how_to_fix.iter().any(|f| text::contains_ignore_case(f, "RELOAD")));
    }

    #[test]
    fn plaintext_format_carries_the_whole_entry() {
        let entry = find("VDD_NO_DISPLAY").unwrap();
        let text = format_plaintext(entry);

        assert!(text.starts_with("[VDD_NO_DISPLAY] "));
        assert!(text.contains("What: "));
        assert!(text.contains("Why: "));
        assert!(text.contains("How to fix:"));
        assert!(text.contains(&format!("- {}", entry.how_to_fix[0])));
    }

    #[test]
    fn the_source_scans_read_codes_as_the_csharp_regexes_did() {
        let text = r#"OptimaException.From( "VDD_X", "t") OptimaException.From("lower") Code = "DRV_1" Code=="NO""#;
        assert_eq!(quoted_codes_after(text, "OptimaException.From(", None), ["VDD_X"]);
        assert_eq!(quoted_codes_after(text, "Code", Some('=')), ["DRV_1"]);
        assert_eq!(code_literals(r#"x("GAME_NOT_FOUND", "ABC", "Not", "A_B_", "UNEXPECTED")"#), ["GAME_NOT_FOUND", "A_B_", "UNEXPECTED"]);
    }
}