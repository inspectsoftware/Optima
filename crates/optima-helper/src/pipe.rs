//! The helper's end of the app's pipe (NamedPipeClientStream in Program.cs): opened for overlapped
//! I/O, so the main thread's pending read and an event written from a capture thread do not wait on
//! each other.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_NOT_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, ReadFile, WriteFile};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::CreateEventW;
use windows::core::PCWSTR;

use optima_core::ipc::{self, IpcEnvelope, IpcRequest};

/// The app's pipes (ElevationBrokerClient's rule): anything else is refused.
pub const PIPE_PREFIX: &str = "optima-elev-";

/// SECURITY_IDENTIFICATION: the app may learn who connected, never act as this administrator.
/// (.NET's default let the server impersonate; the app never does, so nothing it needs is lost.)
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PIPE_BUSY: i32 = 231;

pub fn is_acceptable_name(name: &str) -> bool {
    name.starts_with(PIPE_PREFIX) && name.encode_utf16().count() <= 64
}

/// Opens `\\.\pipe\<name>`, retrying while it is missing or busy, for up to `timeout`.
pub fn connect(name: &str, write_only: bool, overlapped: bool, timeout: Duration) -> io::Result<File> {
    let deadline = Instant::now() + timeout;
    let mut options = OpenOptions::new();
    options.write(true).read(!write_only).security_qos_flags(SECURITY_IDENTIFICATION);
    if overlapped {
        options.custom_flags(FILE_FLAG_OVERLAPPED.0);
    }
    loop {
        match options.open(format!(r"\\.\pipe\{name}")) {
            Ok(file) => return Ok(file),
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("The pipe {name} did not open within {} s.", timeout.as_secs())));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The connection to the app: frames read on one thread, written from any.
pub struct AppPipe {
    file: File,
    write_lock: Mutex<()>,
}

impl AppPipe {
    pub fn connect(name: &str, timeout: Duration) -> io::Result<Self> {
        Ok(Self { file: connect(name, false, true, timeout)?, write_lock: Mutex::new(()) })
    }

    /// The next frame, none at a clean end.
    pub fn read(&self) -> io::Result<Option<IpcRequest>> {
        ipc::read_frame(&mut PipeIo(self))
    }

    /// One whole frame; frames from different threads never interleave.
    pub fn write(&self, message: &IpcEnvelope) -> io::Result<()> {
        let _one_writer = self.write_lock.lock().unwrap();
        ipc::write_frame(&mut PipeIo(self), message)
    }

    /// One overlapped read or write, waited for.
    fn io(&self, start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> windows::core::Result<()>) -> io::Result<u32> {
        let handle = HANDLE(self.file.as_raw_handle());
        // SAFETY: the event and OVERLAPPED live until GetOverlappedResult has waited the I/O out.
        unsafe {
            let event = CreateEventW(None, true, false, PCWSTR::null())?;
            let mut overlapped = OVERLAPPED { hEvent: event, ..Default::default() };
            let result = match start(handle, &mut overlapped) {
                Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => Err(e.into()),
                _ => {
                    let mut transferred = 0u32;
                    GetOverlappedResult(handle, &overlapped, &mut transferred, true).map(|()| transferred).map_err(io::Error::from)
                }
            };
            let _ = CloseHandle(event);
            result
        }
    }
}

struct PipeIo<'a>(&'a AppPipe);

impl io::Read for PipeIo<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize);
        // SAFETY: `buf` outlives the waited-for read.
        match self.0.io(|h, o| unsafe { ReadFile(h, Some(&mut buf[..len]), None, Some(o)) }) {
            Ok(n) => Ok(n as usize),
            // The app closed its end: a clean end of the stream.
            Err(e) if matches!(e.raw_os_error(), Some(c) if c == ERROR_BROKEN_PIPE.0 as i32 || c == ERROR_PIPE_NOT_CONNECTED.0 as i32) => Ok(0),
            Err(e) => Err(e),
        }
    }
}

impl io::Write for PipeIo<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // SAFETY: `buf` outlives the waited-for write.
        self.0.io(|h, o| unsafe { WriteFile(h, Some(buf), None, Some(o)) }).map(|n| n as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_apps_pipe_names_are_accepted() {
        assert!(is_acceptable_name("optima-elev-0123456789ABCDEF0123456789ABCDEF"));
        assert!(is_acceptable_name(&format!("optima-elev-{}", "x".repeat(52))));
        assert!(!is_acceptable_name(&format!("optima-elev-{}", "x".repeat(53))));
        assert!(!is_acceptable_name("MTTVirtualDisplayPipe"));
        assert!(!is_acceptable_name("Optima-elev-1"));
        assert!(!is_acceptable_name(""));
    }

    #[test]
    fn a_missing_pipe_times_out() {
        let e = connect("optima-elev-no-such-pipe-for-tests", false, true, Duration::from_millis(200)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    }
}
