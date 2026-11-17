//! Optima.Watchdog.exe: `--pipe <name>` serves the app that started it through the UAC prompt;
//! `--install-driver [<folder>]` is the setup's one-shot driver install. See the lib for the rest.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use optima_helper::{etw, install_driver, log, pipe};

fn main() -> ExitCode {
    log::init();
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();

    // The setup launches the helper elevated to install the bundled driver; it exits after.
    if args.first().map(String::as_str) == Some(install_driver::SWITCH) {
        return ExitCode::from(install_driver::run(&args) as u8);
    }

    let Some(pipe_name) = args.windows(2).find(|w| w[0] == "--pipe").map(|w| w[1].clone()) else {
        eprintln!("Usage: Optima.Watchdog --pipe <name>");
        return ExitCode::from(2);
    };
    if !pipe::is_acceptable_name(&pipe_name) {
        eprintln!("Refusing unexpected pipe name.");
        return ExitCode::from(3);
    }

    info!("helper starting, pipe={pipe_name}, elevated={}", is_elevated());
    etw::latency::stop_stale();

    let pipe = match pipe::AppPipe::connect(&pipe_name, Duration::from_secs(10)) {
        Ok(pipe) => Arc::new(pipe),
        Err(e) => {
            warn!("could not connect to the pipe: {e}");
            eprintln!("Could not connect to the bootstrapper pipe.");
            return ExitCode::from(4);
        }
    };
    optima_helper::serve(pipe);
    ExitCode::SUCCESS
}

/// For the first log line: whether this process runs with its administrator rights.
fn is_elevated() -> bool {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0u32;
    // SAFETY: the token is closed below; the struct is the size passed.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let read = GetTokenInformation(token, TokenElevation, Some((&raw mut elevation).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut size);
        let _ = CloseHandle(token);
        read.is_ok() && elevation.TokenIsElevated != 0
    }
}
