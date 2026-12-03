//! "Check my setup" on the Display page (DisplaySetupCheck.cs): the virtual display, tried for real
//! and put back, the same steps a launch takes, one at a time, each with its own verdict. It
//! changes the display for as long as it runs. Whatever happens, the layout that was there before
//! is put back at the end, and that is a step of its own with its own verdict.

use std::sync::Arc;
use std::time::Duration;

use crate::abstractions::{DisplayService, DriverInstaller, DriverState, VirtualDisplayProvider};
use crate::error::{Cancel, Error, Result};
use crate::models::DisplayMode;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DisplayCheckState {
    /// Not got to: the check has not run, or an earlier step failed.
    #[default]
    NotReached,
    Running,
    Passed,
    Failed,
    /// Not part of this run.
    Skipped,
}

/// The one thing the page offers to do about a failed step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DisplayCheckFix {
    #[default]
    None,
    InstallDriver,
    RestartWindows,
    ReloadDriver,
    OpenGuide,
}

/// One line of "Check my setup".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayCheckStep {
    pub id: &'static str,
    pub title: &'static str,
    pub state: DisplayCheckState,
    pub detail: String,
    pub fix: DisplayCheckFix,
    pub error_code: Option<String>,
}

pub struct DisplaySetupCheck {
    installer: Arc<dyn DriverInstaller>,
    provider: Arc<dyn VirtualDisplayProvider>,
    displays: Arc<dyn DisplayService>,
    helper_present: Box<dyn Fn() -> bool + Send + Sync>,
    restart_pending: Box<dyn Fn() -> bool + Send + Sync>,
}

impl DisplaySetupCheck {
    pub const DRIVER: &'static str = "driver";
    pub const HELPER: &'static str = "helper";
    pub const APPEARS: &'static str = "appears";
    pub const MODE: &'static str = "mode";
    pub const PUT_BACK: &'static str = "restore";

    pub fn new(
        installer: Arc<dyn DriverInstaller>,
        provider: Arc<dyn VirtualDisplayProvider>,
        displays: Arc<dyn DisplayService>,
        helper_present: Box<dyn Fn() -> bool + Send + Sync>,
        restart_pending: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self { installer, provider, displays, helper_present, restart_pending }
    }

    /// The steps as they stand before a run.
    pub fn blank() -> Vec<DisplayCheckStep> {
        [
            (Self::DRIVER, "The driver is installed"),
            (Self::HELPER, "Optima's helper is in place"),
            (Self::APPEARS, "The virtual display turns on"),
            (Self::MODE, "The resolution applies"),
            (Self::PUT_BACK, "Everything is put back"),
        ]
        .into_iter()
        .map(|(id, title)| DisplayCheckStep { id, title, state: DisplayCheckState::NotReached, detail: String::new(), fix: DisplayCheckFix::None, error_code: None })
        .collect()
    }

    /// Runs the steps in order and stops at the first that fails; what comes after it stays "not
    /// reached". The display is held on for `hold` once it is up, so that it can be looked at, and
    /// then everything is put back. `on_step` gets the whole list each time a step changes;
    /// `on_hold` gets the seconds left once a second while the display is held. Only a cancel is
    /// an error, and it comes back after the screens were put back.
    pub fn run(
        &self,
        mode: DisplayMode,
        hold: Duration,
        on_step: &dyn Fn(&[DisplayCheckStep]),
        on_hold: &dyn Fn(u64),
        cancel: &Cancel,
    ) -> Result<Vec<DisplayCheckStep>> {
        let mut steps = Self::blank();
        let set = |steps: &mut Vec<DisplayCheckStep>, id: &str, state: DisplayCheckState, detail: &str, fix: DisplayCheckFix, code: Option<&str>| {
            if let Some(step) = steps.iter_mut().find(|s| s.id == id) {
                *step = DisplayCheckStep { state, detail: detail.into(), fix, error_code: code.map(String::from), ..step.clone() };
            }
            on_step(steps);
        };
        use DisplayCheckFix as Fix;
        use DisplayCheckState as State;

        // 1. The driver.
        set(&mut steps, Self::DRIVER, State::Running, "", Fix::None, None);
        let driver = self.installer.state()?;
        if driver != DriverState::Installed {
            let available = driver == DriverState::NotInstalledPackageAvailable;
            let detail = if available {
                "The virtual display driver is not on this PC yet."
            } else {
                "The driver is not installed, and this build of Optima has no driver package to install it from."
            };
            set(&mut steps, Self::DRIVER, State::Failed, detail, if available { Fix::InstallDriver } else { Fix::OpenGuide }, Some("VDD_NOT_INSTALLED"));
            return Ok(steps);
        }
        if (self.restart_pending)() {
            set(
                &mut steps,
                Self::DRIVER,
                State::Failed,
                "The driver is installed, but Windows asked for a restart to finish and has not been restarted since.",
                Fix::RestartWindows,
                None,
            );
            return Ok(steps);
        }
        set(&mut steps, Self::DRIVER, State::Passed, "", Fix::None, None);

        // 2. The helper, which is what switches the device on and off.
        if !(self.helper_present)() {
            set(
                &mut steps,
                Self::HELPER,
                State::Failed,
                "Optima.Watchdog.exe is missing from Optima's folder. Security software may have removed it; installing Optima again puts it back.",
                Fix::OpenGuide,
                Some("HELPER_MISSING"),
            );
            return Ok(steps);
        }
        set(&mut steps, Self::HELPER, State::Passed, "", Fix::None, None);

        // The next two change the display. From here on, whatever happens, the last step runs. The
        // virtual display is switched on beside the player's screens and never made the main one:
        // the game opens on the main screen, and that has to stay one they can see.
        let mut topology = None;
        let mut enabled_here = false;
        let tried = (|| -> Result<()> {
            set(&mut steps, Self::APPEARS, State::Running, "Windows may ask for administrator approval.", Fix::None, None);
            topology = Some(self.displays.capture_topology()?);
            self.provider.initialize()?;
            if !self.provider.is_display_active()? {
                self.provider.enable_display(cancel)?;
                // A device that was on from the start (its display only off the desktop, or a
                // fault the restart fixed) ends the check on, as it started, not switched off.
                enabled_here = !self.provider.device_was_enabled_initially();
            }
            set(&mut steps, Self::APPEARS, State::Passed, "", Fix::None, None);

            set(&mut steps, Self::MODE, State::Running, "", Fix::None, None);
            self.provider.set_mode(mode, cancel)?;
            let applied = self.provider.current_mode()?.unwrap_or(mode);
            set(&mut steps, Self::MODE, State::Passed, &applied.to_string(), Fix::None, None);

            for left in (1..=hold.as_secs_f64().ceil() as u64).rev() {
                on_hold(left);
                if !cancel.sleep(Duration::from_secs(1)) {
                    return Err(Error::Cancelled);
                }
            }
            on_hold(0);
            Ok(())
        })();

        let running = |steps: &[DisplayCheckStep]| steps.iter().find(|s| s.state == State::Running).map_or(Self::APPEARS, |s| s.id);
        let mut cancelled = false;
        match tried {
            Ok(()) => {}
            Err(Error::Cancelled) => cancelled = true,
            Err(Error::Optima(e)) => {
                let detail = if e.explanation.is_empty() { e.title.clone() } else { format!("{} {}", e.title, e.explanation) };
                let failed = running(&steps);
                set(&mut steps, failed, State::Failed, &detail, fix_for(&e.code), Some(&e.code));
            }
            Err(e) => {
                let failed = running(&steps);
                set(&mut steps, failed, State::Failed, &e.to_string(), Fix::OpenGuide, None);
            }
        }

        // Not on the caller's cancel: a check that was cancelled still has to put the screens back.
        if let Some(topology) = topology {
            set(&mut steps, Self::PUT_BACK, State::Running, "", Fix::None, None);
            let put_back = (|| -> Result<()> {
                self.displays.restore_topology(&topology)?;
                self.provider.restore_original_state()?;
                if enabled_here {
                    self.provider.disable_display()?;
                }
                Ok(())
            })();
            match put_back {
                Ok(()) => set(&mut steps, Self::PUT_BACK, State::Passed, "", Fix::None, None),
                Err(e) => {
                    let (said, code) = match &e {
                        Error::Optima(u) => (u.title.clone(), u.code.clone()),
                        other => (other.to_string(), "DISPLAY_RESTORE_FAILED".to_string()),
                    };
                    set(
                        &mut steps,
                        Self::PUT_BACK,
                        State::Failed,
                        &format!("The screens could not be put back the way they were: {said}"),
                        Fix::OpenGuide,
                        Some(&code),
                    );
                }
            }
        }
        if cancelled { Err(Error::Cancelled) } else { Ok(steps) }
    }
}

/// What can be done on the spot for an error; everything else is a page of the guide.
fn fix_for(code: &str) -> DisplayCheckFix {
    match code {
        // A reinstall replaces a broken device node with a new one, so it is the fix for every device fault.
        "VDD_NOT_INSTALLED" | "VDD_DEVICE_NO_DRIVER" | "VDD_DRIVER_BLOCKED" | "VDD_DEVICE_FAILED" => DisplayCheckFix::InstallDriver,
        "VDD_RESTART_NEEDED" => DisplayCheckFix::RestartWindows,
        "VDD_NO_DISPLAY" | "VDD_PIPE_FAILED" => DisplayCheckFix::ReloadDriver,
        // Declined is the player's answer; there is nothing to repair, only to ask again.
        "ELEVATION_DECLINED" => DisplayCheckFix::None,
        _ => DisplayCheckFix::OpenGuide,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::launch::fakes::*;

    const MODE: DisplayMode = DisplayMode::new(1920, 1080, 240);

    struct Fixture {
        installer: Arc<FakeDriverInstaller>,
        display: Arc<FakeVirtualDisplay>,
        screens: Arc<FakeDisplayService>,
        helper_present: bool,
        restart_pending: bool,
    }

    impl Fixture {
        fn new() -> Self {
            Self { installer: Arc::default(), display: Arc::default(), screens: Arc::default(), helper_present: true, restart_pending: false }
        }

        fn check(&self) -> DisplaySetupCheck {
            let (helper, restart) = (self.helper_present, self.restart_pending);
            DisplaySetupCheck::new(self.installer.clone(), self.display.clone(), self.screens.clone(), Box::new(move || helper), Box::new(move || restart))
        }

        fn run(&self) -> Vec<DisplayCheckStep> {
            self.check().run(MODE, Duration::ZERO, &|_| {}, &|_| {}, &Cancel::new()).unwrap()
        }

        fn log(&self) -> Vec<String> {
            get(&self.display.log)
        }
    }

    fn step<'a>(steps: &'a [DisplayCheckStep], id: &str) -> &'a DisplayCheckStep {
        steps.iter().find(|s| s.id == id).unwrap()
    }

    #[test]
    fn a_working_setup_passes_every_step_and_is_put_back() {
        let f = Fixture::new();

        let steps = f.run();

        assert!(steps.iter().all(|s| s.state == DisplayCheckState::Passed));
        assert!(f.log().contains(&"mode:1920x1080 @ 240 Hz".to_string()));
        assert_eq!(get(&f.screens.restored_topology).as_deref(), Some("v1:topology"));
        // Switched on by the check, so switched off by it.
        assert!(f.log().contains(&"disable".to_string()));
        assert!(!f.display.is_active());
    }

    #[test]
    fn a_display_that_was_already_on_is_left_on() {
        let f = Fixture::new();
        f.display.active.store(true, Ordering::SeqCst);

        f.run();

        assert!(!f.log().contains(&"enable".to_string()));
        assert!(!f.log().contains(&"disable".to_string()));
    }

    #[test]
    fn a_device_that_was_already_on_is_not_switched_off_at_the_end() {
        let f = Fixture::new();
        // On from the start, its display only off the desktop: the check attaches it and leaves the device on.
        f.display.device_was_enabled_initially.store(true, Ordering::SeqCst);

        f.run();

        assert!(f.log().contains(&"enable".to_string()));
        assert!(!f.log().contains(&"disable".to_string()));
        assert_eq!(get(&f.screens.restored_topology).as_deref(), Some("v1:topology"));
    }

    #[test]
    fn without_the_driver_nothing_is_touched_and_install_is_offered() {
        let f = Fixture::new();
        set(&f.installer.state, DriverState::NotInstalledPackageAvailable);

        let steps = f.run();

        let driver = step(&steps, DisplaySetupCheck::DRIVER);
        assert_eq!(driver.state, DisplayCheckState::Failed);
        assert_eq!(driver.fix, DisplayCheckFix::InstallDriver);
        assert!(steps.iter().filter(|s| s.id != DisplaySetupCheck::DRIVER).all(|s| s.state == DisplayCheckState::NotReached));
        assert!(f.log().is_empty());
        assert!(get(&f.screens.log).is_empty());
    }

    #[test]
    fn a_restart_that_is_still_owed_is_what_the_driver_step_says() {
        let f = Fixture { restart_pending: true, ..Fixture::new() };

        let steps = f.run();

        let driver = step(&steps, DisplaySetupCheck::DRIVER);
        assert_eq!(driver.state, DisplayCheckState::Failed);
        assert_eq!(driver.fix, DisplayCheckFix::RestartWindows);
        assert!(f.log().is_empty());
    }

    #[test]
    fn a_missing_helper_stops_the_run_before_the_display_is_touched() {
        let f = Fixture { helper_present: false, ..Fixture::new() };

        let steps = f.run();

        assert_eq!(step(&steps, DisplaySetupCheck::HELPER).state, DisplayCheckState::Failed);
        assert_eq!(step(&steps, DisplaySetupCheck::APPEARS).state, DisplayCheckState::NotReached);
        assert!(f.log().is_empty());
    }

    #[test]
    fn a_display_that_does_not_appear_offers_the_reload_and_the_screens_are_still_put_back() {
        let f = Fixture::new();
        set(&f.display.enable_error, Some(optima("VDD_NO_DISPLAY", "The virtual display did not appear.", "Windows never attached its display to the desktop.")));

        let steps = f.run();

        let appears = step(&steps, DisplaySetupCheck::APPEARS);
        assert_eq!(appears.state, DisplayCheckState::Failed);
        assert_eq!(appears.fix, DisplayCheckFix::ReloadDriver);
        assert_eq!(appears.error_code.as_deref(), Some("VDD_NO_DISPLAY"));
        assert!(appears.detail.contains("did not appear"));
        assert_eq!(step(&steps, DisplaySetupCheck::MODE).state, DisplayCheckState::NotReached);
        assert_eq!(step(&steps, DisplaySetupCheck::PUT_BACK).state, DisplayCheckState::Passed);
        assert!(f.log().contains(&"restoreOriginal".to_string()));
    }

    #[test]
    fn a_device_problem_is_reported_with_its_code_and_not_a_reload() {
        for (code, fix) in [
            ("VDD_DEVICE_NO_DRIVER", DisplayCheckFix::InstallDriver),
            ("VDD_DRIVER_BLOCKED", DisplayCheckFix::InstallDriver),
            ("VDD_DEVICE_FAILED", DisplayCheckFix::InstallDriver),
            ("VDD_RESTART_NEEDED", DisplayCheckFix::RestartWindows),
            ("VDD_NOT_ATTACHED", DisplayCheckFix::OpenGuide),
        ] {
            let f = Fixture::new();
            set(&f.display.enable_error, Some(optima(code, "The virtual display device is not working (problem code 43).", "")));

            let steps = f.run();

            let appears = step(&steps, DisplaySetupCheck::APPEARS);
            assert_eq!(appears.state, DisplayCheckState::Failed);
            assert_eq!(appears.fix, fix, "{code}");
            assert_eq!(appears.error_code.as_deref(), Some(code));
            assert!(appears.detail.contains("problem code 43"));
        }
    }

    #[test]
    fn a_declined_prompt_is_reported_with_nothing_to_repair() {
        let f = Fixture::new();
        set(&f.display.enable_error, Some(optima("ELEVATION_DECLINED", "Administrator access was declined.", "The prompt was answered with No.")));

        let steps = f.run();

        let appears = step(&steps, DisplaySetupCheck::APPEARS);
        assert_eq!(appears.state, DisplayCheckState::Failed);
        assert_eq!(appears.fix, DisplayCheckFix::None);
    }

    #[test]
    fn a_restore_that_fails_is_a_step_that_failed_not_an_error() {
        let f = Fixture::new();
        f.screens.restore_topology_errors.lock().unwrap().push_back(Fault::Other("no such display".into()));

        let steps = f.run();

        let restore = step(&steps, DisplaySetupCheck::PUT_BACK);
        assert_eq!(restore.state, DisplayCheckState::Failed);
        assert!(restore.detail.contains("no such display"));
    }

    #[test]
    fn every_change_of_a_step_is_reported_as_it_happens() {
        let f = Fixture::new();
        let seen = Mutex::new(Vec::new());

        f.check()
            .run(
                MODE,
                Duration::ZERO,
                &|steps| seen.lock().unwrap().push(steps.iter().map(|s| format!("{:?}", s.state)[..1].to_string()).collect::<Vec<_>>().join(",")),
                &|_| {},
                &Cancel::new(),
            )
            .unwrap();

        let seen = seen.into_inner().unwrap();
        // First report: the driver step is running and nothing else has been reached.
        assert_eq!(seen[0], "R,N,N,N,N");
        // Last report: all passed.
        assert_eq!(seen.last().unwrap(), "P,P,P,P,P");
    }

    #[test]
    fn a_cancelled_check_still_puts_the_screens_back() {
        let f = Fixture::new();
        let cancel = Cancel::new();
        cancel.cancel();

        let result = f.check().run(MODE, Duration::from_secs(5), &|_| {}, &|_| {}, &cancel);

        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(get(&f.screens.restored_topology).as_deref(), Some("v1:topology"));
        assert!(!f.display.is_active());
    }
}
