//! Optima.Watchdog.exe (port of Optima.Watchdog): the only elevated part of Optima. It connects back
//! to the named pipe the non-elevated app hosts and executes a small, closed set of validated
//! commands; or, started by the setup with `--install-driver`, installs the bundled virtual display
//! driver and exits. It never shows UI.
//!
//! Tests that would change this PC or need administrator rights (devices, drivers, registry, BCD,
//! Windows features, the standby list, ETW sessions, the Shield) are `#[ignore]`: run them only on
//! purpose, elevated.
#![cfg(windows)]

pub mod devices;
pub mod etw;
pub mod executor;
pub mod install_driver;
pub mod log;
pub mod pipe;
pub mod standby;
pub mod tools;

pub use executor::CommandExecutor;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use tracing::warn;

use optima_core::health::exception::ExceptionDetail;
use optima_core::ipc::{IpcCommand, IpcEnvelope, IpcResponse};
use pipe::AppPipe;

/// The folder this exe runs from: where the Shield, the `drivers` folder and every INF the helper
/// will install must be.
pub fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Into::into)).unwrap_or_default()
}

/// Serves the app until it hangs up, sends Shutdown, or sends a frame this build cannot read. The
/// executor is dropped on the way out, which stops a running capture and the memory cleaner.
pub fn serve(pipe: Arc<AppPipe>) {
    let publisher = pipe.clone();
    // A lost pipe only loses the event; the read loop notices the hang-up.
    let mut executor = CommandExecutor::new(Arc::new(move |event| {
        let _ = publisher.write(&IpcEnvelope { response: None, event: Some(event) });
    }));
    serve_with(&pipe, &mut executor);
}

pub fn serve_with(pipe: &AppPipe, executor: &mut CommandExecutor) {
    loop {
        let request = match pipe.read() {
            Ok(Some(request)) => request,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                warn!("unreadable request, helper exiting: {e}");
                break;
            }
            Err(_) => break,
        };

        let response = executor.execute(&request).unwrap_or_else(|e| {
            let detail = ExceptionDetail::capture(&e);
            warn!("{:?} failed: {}", request.command, detail.summary());
            IpcResponse { error_detail: detail.full_text, request_id: request.request_id, ..IpcResponse::fail(e.to_string()) }
        });
        if let Err(e) = pipe.write(&IpcEnvelope { response: Some(response), event: None }) {
            if e.kind() != io::ErrorKind::InvalidData {
                break;
            }
            // An answer over the frame limit. The caller still has to hear something, or it waits on
            // this request until the helper is gone.
            warn!("{:?} answer not sent: {e}", request.command);
            let refusal = IpcResponse { request_id: request.request_id, ..IpcResponse::fail("The helper's answer was too large to send.") };
            if pipe.write(&IpcEnvelope { response: Some(refusal), event: None }).is_err() {
                break;
            }
        }

        if request.command == IpcCommand::Shutdown {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::os::windows::io::FromRawHandle;
    use std::time::Duration;

    use optima_core::ipc::{self, IpcRequest};
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT};
    use windows::core::HSTRING;

    use crate::executor::tests::TempDir;

    /// The app's end: a plain synchronous server pipe, and the helper serving it on a thread.
    fn app_and_helper() -> (File, std::thread::JoinHandle<()>, TempDir) {
        let name = format!("optima-elev-test-{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], "");
        // SAFETY: a fresh pipe; the handle is owned by the File below.
        let server = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(format!(r"\\.\pipe\{name}")),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                65536,
                65536,
                0,
                None,
            )
        };
        assert_ne!(server, INVALID_HANDLE_VALUE);
        let base = TempDir::new("serve");
        let base_dir = base.0.clone();
        let helper = std::thread::spawn(move || {
            let pipe = AppPipe::connect(&name, Duration::from_secs(5)).unwrap();
            let mut executor = CommandExecutor::with_base_dir(Arc::new(|_| {}), base_dir);
            serve_with(&pipe, &mut executor);
        });
        // SAFETY: the pipe created above; blocks until the helper's end is open.
        let _ = unsafe { ConnectNamedPipe(server, None) };
        // SAFETY: owned from here on.
        (unsafe { File::from_raw_handle(server.0) }, helper, base)
    }

    fn ask(app: &mut File, command: IpcCommand, id: i32) -> IpcResponse {
        ipc::write_frame(app, &IpcRequest { request_id: id, ..IpcRequest::new(command) }).unwrap();
        ipc::read_frame::<IpcEnvelope>(app).unwrap().unwrap().response.unwrap()
    }

    #[test]
    fn requests_are_answered_in_turn_until_shutdown() {
        let (mut app, helper, _base) = app_and_helper();
        let pong = ask(&mut app, IpcCommand::Ping, 1);
        assert_eq!((pong.success, pong.request_id, pong.data["pong"].as_str()), (true, 1, "1"));
        let refused = ask(&mut app, IpcCommand::StopEtw, 2);
        assert_eq!((refused.success, refused.request_id, refused.error.as_str()), (false, 2, "No ETW session is running."));
        assert!(ask(&mut app, IpcCommand::Shutdown, 3).success);
        helper.join().unwrap();
        assert!(ipc::read_frame::<IpcEnvelope>(&mut app).unwrap_or(None).is_none(), "the helper hung up");
    }

    #[test]
    fn an_unreadable_frame_ends_the_helper() {
        let (mut app, helper, _base) = app_and_helper();
        let mut frame = 9i32.to_le_bytes().to_vec();
        frame.extend_from_slice(b"not json!");
        std::io::Write::write_all(&mut app, &frame).unwrap();
        helper.join().unwrap();
    }

    #[test]
    fn the_app_hanging_up_ends_the_helper() {
        let (app, helper, _base) = app_and_helper();
        drop(app);
        helper.join().unwrap();
    }
}
