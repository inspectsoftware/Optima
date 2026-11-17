//! The app's side of the elevated helper (ElevationBrokerClient.cs): a named pipe only this user
//! (and the administrator who answers the prompt) can open, `Optima.Watchdog.exe --pipe <name>`
//! started through the UAC prompt, then ipc.rs frames both ways: responses matched to requests by
//! id, and events from the helper to the handlers.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use tracing::{debug, error, info, warn};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, PWSTR};

use optima_core::abstractions::{ElevationBroker, ElevationStartFailure, Handler};
use optima_core::error::{Cancel, Error, Result};
use optima_core::ipc::{self, IpcCommand, IpcEnvelope, IpcEvent, IpcRequest, IpcResponse};

pub const HELPER_EXE: &str = "Optima.Watchdog.exe";

/// The helper accepts only pipe names with this prefix (and at most 64 characters).
pub const PIPE_PREFIX: &str = "optima-elev-";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);

/// A `Cancel` that sets itself after a timeout (`new CancellationTokenSource(timeout)`); dropping
/// it ends the timer thread.
pub(crate) struct Deadline {
    pub cancel: Cancel,
    done: Cancel,
}

impl Deadline {
    pub fn after(timeout: Duration) -> Self {
        let (cancel, done) = (Cancel::new(), Cancel::new());
        let (c, d) = (cancel.clone(), done.clone());
        std::thread::spawn(move || {
            if d.sleep(timeout) {
                c.cancel();
            }
        });
        Self { cancel, done }
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        self.done.cancel();
    }
}

/// A handle shared across threads; closed when the last owner lets go.
struct OwnedHandle(HANDLE);

// SAFETY: a kernel handle is usable from any thread; overlapped I/O keeps calls on it independent.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: owned, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The server end of one connection. Opened for overlapped I/O, so the read loop's pending read
/// and a sender's write do not wait on each other.
struct Pipe {
    handle: OwnedHandle,
    connected: AtomicBool,
    write_lock: Mutex<()>,
}

impl Pipe {
    /// One overlapped read or write, waited for.
    fn io(&self, start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> windows::core::Result<()>) -> io::Result<u32> {
        // SAFETY: the event and OVERLAPPED live until GetOverlappedResult has waited the I/O out.
        unsafe {
            let event = OwnedHandle(CreateEventW(None, true, false, PCWSTR::null())?);
            let mut overlapped = OVERLAPPED { hEvent: event.0, ..Default::default() };
            match start(self.handle.0, &mut overlapped) {
                Ok(()) => {}
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
                Err(e) => return Err(e.into()),
            }
            let mut transferred = 0u32;
            GetOverlappedResult(self.handle.0, &overlapped, &mut transferred, true)?;
            Ok(transferred)
        }
    }

    fn close(&self) {
        self.connected.store(false, Ordering::SeqCst);
        // SAFETY: wakes the read loop's pending read; the handle stays open until its last owner drops.
        let _ = unsafe { CancelIoEx(self.handle.0, None) };
    }
}

struct PipeIo<'a>(&'a Pipe);

impl io::Read for PipeIo<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize);
        // SAFETY: `buf` outlives the waited-for read.
        match self.0.io(|h, o| unsafe { ReadFile(h, Some(&mut buf[..len]), None, Some(o)) }) {
            Ok(n) => Ok(n as usize),
            // The helper closed its end: a clean end of the stream.
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE.0 as i32) => Ok(0),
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

type Launcher = Box<dyn Fn(&Path, &str) -> io::Result<()> + Send + Sync>;

struct Inner {
    helper_path: PathBuf,
    launch: Launcher,
    start_gate: Mutex<()>,
    /// The prompts answered with No, so that a caller who waited behind one can tell.
    declines: AtomicU32,
    last_failure: Mutex<ElevationStartFailure>,
    pipe: Mutex<Option<Arc<Pipe>>>,
    pending: Mutex<HashMap<i32, mpsc::Sender<IpcResponse>>>,
    next_request_id: AtomicI32,
    handlers: Mutex<Vec<Handler<IpcEvent>>>,
}

pub struct ElevationBrokerClient {
    inner: Arc<Inner>,
}

impl Default for ElevationBrokerClient {
    fn default() -> Self {
        Self::new()
    }
}

impl ElevationBrokerClient {
    /// The helper next to the running exe, started elevated through ShellExecuteEx "runas".
    pub fn new() -> Self {
        let folder = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
        Self::with_launcher(folder.join(HELPER_EXE), Box::new(run_elevated))
    }

    fn with_launcher(helper_path: PathBuf, launch: Launcher) -> Self {
        Self {
            inner: Arc::new(Inner {
                helper_path,
                launch,
                start_gate: Mutex::new(()),
                declines: AtomicU32::new(0),
                last_failure: Mutex::new(ElevationStartFailure::None),
                pipe: Mutex::new(None),
                pending: Mutex::new(HashMap::new()),
                next_request_id: AtomicI32::new(0),
                handlers: Mutex::new(Vec::new()),
            }),
        }
    }
}

/// A fresh pipe name the helper accepts: the prefix and 32 random hex digits (44 characters).
pub fn new_pipe_name() -> String {
    let mut bytes = [0u8; 16];
    // SAFETY: fills the local buffer.
    let _ = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("{PIPE_PREFIX}{hex}")
}

impl Inner {
    fn connected_pipe(&self) -> Option<Arc<Pipe>> {
        self.pipe.lock().unwrap().clone().filter(|p| p.connected.load(Ordering::SeqCst))
    }

    fn set_failure(&self, failure: ElevationStartFailure) {
        *self.last_failure.lock().unwrap() = failure;
    }

    fn cleanup_connection(&self) {
        if let Some(pipe) = self.pipe.lock().unwrap().take() {
            pipe.close();
        }
    }

    fn fail_all_pending(&self, reason: &str) {
        let waiting: Vec<_> = self.pending.lock().unwrap().drain().map(|(_, tx)| tx).collect();
        for tx in waiting {
            let _ = tx.send(IpcResponse::fail(reason));
        }
    }

    /// The whole attempt: runs on to "connected" or "cleaned up" whatever the caller does meanwhile.
    fn start_helper(self: &Arc<Self>, declines_before: u32, cancel: &Cancel) -> Result<bool> {
        let _gate = self.start_gate.lock().unwrap();
        if self.connected_pipe().is_some() {
            return Ok(true);
        }
        // Queued behind a prompt that was answered with No: that answer stands for this request as
        // well. Asking again straight away is a second prompt for the same click.
        if self.declines.load(Ordering::SeqCst) != declines_before || cancel.is_cancelled() {
            return Ok(false);
        }

        self.cleanup_connection();
        let pipe_name = new_pipe_name();
        let pipe = Arc::new(Pipe { handle: OwnedHandle(create_pipe(&pipe_name)?), connected: AtomicBool::new(false), write_lock: Mutex::new(()) });
        *self.pipe.lock().unwrap() = Some(pipe.clone());

        if !self.helper_path.is_file() {
            error!(code = "helper-missing", path = %self.helper_path.display(), "Elevated helper not found at {}", self.helper_path.display());
            self.set_failure(ElevationStartFailure::HelperMissing);
            self.cleanup_connection();
            return Ok(false);
        }

        if let Err(e) = (self.launch)(&self.helper_path, &format!("--pipe {pipe_name}")) {
            self.cleanup_connection();
            if e.raw_os_error() == Some(ERROR_CANCELLED.0 as i32) {
                info!("User declined the UAC prompt for the elevated helper");
                self.set_failure(ElevationStartFailure::Declined);
                self.declines.fetch_add(1, Ordering::SeqCst);
                return Ok(false);
            }
            return Err(e.into());
        }

        // Its own 30 seconds and not the caller's: a helper approved after the caller gave up has to
        // end up connected or cleaned up, never running against a pipe nobody reads.
        if !wait_for_client(&pipe, CONNECT_TIMEOUT) {
            error!("Elevated helper did not connect within 30 seconds");
            self.set_failure(ElevationStartFailure::Timeout);
            self.cleanup_connection();
            return Ok(false);
        }
        pipe.connected.store(true, Ordering::SeqCst);
        let inner = self.clone();
        std::thread::spawn(move || inner.read_loop(pipe));
        info!("Elevated helper connected");
        self.set_failure(ElevationStartFailure::None);
        Ok(true)
    }

    fn read_loop(&self, pipe: Arc<Pipe>) {
        loop {
            match ipc::read_frame::<IpcEnvelope>(&mut PipeIo(&pipe)) {
                Ok(None) => break,
                Ok(Some(envelope)) => {
                    if let Some(response) = envelope.response {
                        if let Some(tx) = self.pending.lock().unwrap().get(&response.request_id) {
                            let _ = tx.send(response);
                        }
                    } else if let Some(event) = envelope.event {
                        for handler in self.handlers.lock().unwrap().iter() {
                            handler(&event);
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    warn!(error = %e, "IPC read loop failed");
                    break;
                }
                Err(e) => {
                    debug!(error = %e, "IPC read loop ended");
                    break;
                }
            }
        }
        // Closed here as well: a loop that ended on a bad frame leaves the pipe connected, and every
        // later request would be written to a helper nobody is listening to.
        pipe.close();
        self.fail_all_pending("The elevated helper disconnected.");
    }
}

impl ElevationBroker for ElevationBrokerClient {
    fn is_connected(&self) -> bool {
        self.inner.connected_pipe().is_some()
    }

    fn last_start_failure(&self) -> ElevationStartFailure {
        *self.inner.last_failure.lock().unwrap()
    }

    fn current_process_is_elevated(&self) -> bool {
        is_administrator()
    }

    /// A cancel frees the caller at once; the attempt itself runs on (on its own thread, since it
    /// waits for the prompt), so a helper approved after the caller left is kept for whoever asks next.
    fn ensure_started(&self, cancel: &Cancel) -> Result<bool> {
        if self.is_connected() {
            return Ok(true);
        }
        let declines = self.inner.declines.load(Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        let (inner, attempt_cancel) = (self.inner.clone(), cancel.clone());
        std::thread::spawn(move || {
            // SAFETY: a thread of its own, so the apartment the shell wants is this thread's alone.
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            let _ = tx.send(inner.start_helper(declines, &attempt_cancel));
        });
        loop {
            match rx.recv_timeout(POLL) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => cancel.check()?,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(false),
            }
        }
    }

    fn send(&self, request: IpcRequest, cancel: &Cancel) -> Result<IpcResponse> {
        let Some(pipe) = self.inner.connected_pipe() else {
            return Ok(IpcResponse { request_id: request.request_id, ..IpcResponse::fail("Elevated helper is not running.") });
        };
        let id = self.inner.next_request_id.fetch_add(1, Ordering::SeqCst) + 1;
        let command = request.command;
        let stamped = IpcRequest { request_id: id, ..request };
        let (tx, rx) = mpsc::channel();
        self.inner.pending.lock().unwrap().insert(id, tx);

        let result = (|| {
            cancel.check()?;
            let written = {
                let _one_writer = pipe.write_lock.lock().unwrap();
                ipc::write_frame(&mut PipeIo(&pipe), &stamped)
            };
            if let Err(e) = written {
                error!(error = %e, "IPC send failed, helper connection lost");
                pipe.close();
                return Ok(IpcResponse { request_id: id, ..IpcResponse::fail("Connection to the elevated helper was lost.") });
            }
            loop {
                match rx.recv_timeout(POLL) {
                    Ok(response) => return Ok(response),
                    Err(mpsc::RecvTimeoutError::Timeout) => cancel.check()?,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(IpcResponse::fail("The elevated helper disconnected.")),
                }
            }
        })();
        self.inner.pending.lock().unwrap().remove(&id);

        if let Ok(response) = &result
            && !response.success
            && !response.error_detail.is_empty()
        {
            // Callers get the one-line error to show; the helper's own stack goes to the log here,
            // once, instead of being lost at the process boundary.
            warn!("Elevated helper command {command:?} threw: {}\n{}", response.error, response.error_detail);
        }
        result
    }

    fn add_event_handler(&self, handler: Handler<IpcEvent>) {
        self.inner.handlers.lock().unwrap().push(handler);
    }
}

impl Drop for ElevationBrokerClient {
    fn drop(&mut self) {
        if self.is_connected() {
            let deadline = Deadline::after(Duration::from_secs(2));
            let _ = self.send(IpcRequest::new(IpcCommand::Shutdown), &deadline.cancel);
        }
        self.inner.fail_all_pending("The application is shutting down.");
        self.inner.cleanup_connection();
    }
}

/// The current user (full control) and the Administrators group (read and write): on a standard
/// account the prompt is answered with another person's administrator login, and the helper then
/// runs as them, so this user's SID alone would lock it out.
fn create_pipe(name: &str) -> Result<HANDLE> {
    let sddl = format!("D:(A;;GA;;;{})(A;;GRGW;;;BA)", current_user_sid()?);
    // SAFETY: the descriptor is freed after the pipe is created; the name and SDDL are NUL-terminated.
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), SDDL_REVISION_1, &mut descriptor, None)
            .map_err(|e| Error::other(format!("Could not build the helper pipe's security: {e}")))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateNamedPipeW(
            &HSTRING::from(format!(r"\\.\pipe\{name}")),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            Some(&attributes),
        );
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        if handle == INVALID_HANDLE_VALUE {
            return Err(Error::other(format!("Could not create the helper pipe: {}", io::Error::last_os_error())));
        }
        Ok(handle)
    }
}

/// True once a client connected within `timeout`.
fn wait_for_client(pipe: &Pipe, timeout: Duration) -> bool {
    // SAFETY: the event and OVERLAPPED outlive the connect, which is waited for or cancelled and drained.
    unsafe {
        let Ok(event) = CreateEventW(None, true, false, PCWSTR::null()) else { return false };
        let event = OwnedHandle(event);
        let mut overlapped = OVERLAPPED { hEvent: event.0, ..Default::default() };
        let handle = pipe.handle.0;
        match ConnectNamedPipe(handle, Some(&mut overlapped)) {
            Ok(()) => return true,
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => return true,
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
            Err(_) => return false,
        }
        let mut ignored = 0u32;
        if WaitForSingleObject(event.0, timeout.as_millis() as u32) == WAIT_OBJECT_0 {
            return GetOverlappedResult(handle, &overlapped, &mut ignored, false).is_ok();
        }
        let _ = CancelIoEx(handle, Some(&overlapped));
        let _ = GetOverlappedResult(handle, &overlapped, &mut ignored, true);
        false
    }
}

/// ShellExecuteEx with "runas": the UAC prompt, answered before this returns. ERROR_CANCELLED
/// (1223) is a No.
fn run_elevated(exe: &Path, arguments: &str) -> io::Result<()> {
    let (verb, file, parameters) = (HSTRING::from("runas"), HSTRING::from(exe.as_os_str()), HSTRING::from(arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(io::Error::from)
}

/// WindowsPrincipal.IsInRole(Administrator): membership that counts, so a filtered UAC token is not.
fn is_administrator() -> bool {
    let mut sid = [0u8; 68]; // SECURITY_MAX_SID_SIZE
    let mut size = sid.len() as u32;
    let psid = PSID(sid.as_mut_ptr().cast());
    let mut member = windows::core::BOOL(0);
    // SAFETY: the SID buffer is as large as any SID.
    unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(psid), &mut size).is_ok() && CheckTokenMembership(None, psid, &mut member).is_ok() && member.as_bool() }
}

fn current_user_sid() -> Result<String> {
    // SAFETY: the token is closed, the buffer is the size the first call asked for (8-byte aligned),
    // and the string Windows allocates is freed.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|e| Error::other(e.to_string()))?;
        let token = OwnedHandle(token);
        let mut len = 0u32;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut len);
        let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
        GetTokenInformation(token.0, TokenUser, Some(buffer.as_mut_ptr().cast()), len, &mut len).map_err(|e| Error::other(e.to_string()))?;
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).map_err(|e| Error::other(e.to_string()))?;
        let sid = text.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(sid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use optima_core::ipc::IpcArgs;
    use std::fs::OpenOptions;

    #[test]
    fn pipe_names_follow_the_helpers_rule() {
        let (a, b) = (new_pipe_name(), new_pipe_name());
        assert!(a.starts_with(PIPE_PREFIX) && a.len() <= 64, "{a}");
        assert!(a[PIPE_PREFIX.len()..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
        assert_ne!(a, b);
    }

    #[test]
    fn a_missing_helper_is_reported_and_nothing_starts() {
        let broker = ElevationBrokerClient::with_launcher(PathBuf::from(r"C:\no\such\Optima.Watchdog.exe"), Box::new(|_, _| panic!("must not launch")));
        assert!(!broker.ensure_started(&Cancel::new()).unwrap());
        assert_eq!(broker.last_start_failure(), ElevationStartFailure::HelperMissing);
        assert!(!broker.is_connected());
        let response = broker.send(IpcRequest::new(IpcCommand::Ping), &Cancel::new()).unwrap();
        assert_eq!((response.success, response.error.as_str()), (false, "Elevated helper is not running."));
        // The app's own exe folder has no helper next to it under test.
        assert!(!ElevationBrokerClient::new().inner.helper_path.is_file());
    }

    #[test]
    fn a_declined_prompt_answers_the_callers_queued_behind_it() {
        let broker = ElevationBrokerClient::with_launcher(std::env::current_exe().unwrap(), Box::new(|_, _| Err(io::Error::from_raw_os_error(1223))));
        assert!(!broker.ensure_started(&Cancel::new()).unwrap());
        assert_eq!(broker.last_start_failure(), ElevationStartFailure::Declined);
        // A caller that read the count before the No is answered by it, without a second prompt.
        assert!(!broker.inner.start_helper(0, &Cancel::new()).unwrap());
        assert_eq!(broker.inner.declines.load(Ordering::SeqCst), 1);
    }

    /// A stand-in helper on the client end: answers each request with its command name, raises one
    /// event first, and hangs up on Shutdown.
    fn fake_helper(arguments: &str) {
        let name = arguments.strip_prefix("--pipe ").unwrap().to_string();
        std::thread::spawn(move || {
            let mut pipe = OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\{name}")).unwrap();
            let hello = IpcEnvelope { response: None, event: Some(IpcEvent { kind: "hello".into(), data: IpcArgs::new() }) };
            ipc::write_frame(&mut pipe, &hello).unwrap();
            while let Some(request) = ipc::read_frame::<IpcRequest>(&mut pipe).unwrap() {
                if request.command == IpcCommand::Shutdown {
                    return;
                }
                let mut response = IpcResponse { request_id: request.request_id, ..IpcResponse::ok() };
                response.data.insert("command".into(), format!("{:?}", request.command));
                ipc::write_frame(&mut pipe, &IpcEnvelope { response: Some(response), event: None }).unwrap();
            }
        });
    }

    #[test]
    fn requests_get_their_own_responses_and_events_reach_the_handlers() {
        let broker = ElevationBrokerClient::with_launcher(std::env::current_exe().unwrap(), Box::new(|_, arguments| {
            fake_helper(arguments);
            Ok(())
        }));
        let (tx, events) = mpsc::channel();
        let tx = Mutex::new(tx);
        broker.add_event_handler(Box::new(move |e| {
            let _ = tx.lock().unwrap().send(e.kind.clone());
        }));

        assert!(broker.ensure_started(&Cancel::new()).unwrap());
        assert!(broker.is_connected());
        assert_eq!(broker.last_start_failure(), ElevationStartFailure::None);
        assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap(), "hello");

        // Sent at once from three threads: each caller gets the answer to its own request.
        let commands = [IpcCommand::Ping, IpcCommand::StopEtw, IpcCommand::PurgeStandbyList];
        let mut ids: Vec<i32> = std::thread::scope(|s| {
            let broker = &broker;
            let calls: Vec<_> = commands.map(|c| s.spawn(move || (c, broker.send(IpcRequest::new(c), &Cancel::new()).unwrap()))).into();
            calls
                .into_iter()
                .map(|call| {
                    let (command, response) = call.join().unwrap();
                    assert!(response.success);
                    assert_eq!(response.data["command"], format!("{command:?}"));
                    response.request_id
                })
                .collect()
        });
        ids.sort();
        assert_eq!(ids, [1, 2, 3]);

        // The stand-in hangs up on Shutdown without answering: the waiting caller hears so, and the
        // broker knows the helper is gone.
        let deadline = Deadline::after(Duration::from_secs(5));
        let response = broker.send(IpcRequest::new(IpcCommand::Shutdown), &deadline.cancel).unwrap();
        assert_eq!((response.success, response.error.as_str()), (false, "The elevated helper disconnected."));
        assert!(!broker.is_connected());
    }

    #[test]
    fn a_cancelled_wait_frees_the_caller() {
        let cancel = Cancel::new();
        cancel.cancel();
        let broker = ElevationBrokerClient::with_launcher(std::env::current_exe().unwrap(), Box::new(|_, _| {
            std::thread::sleep(Duration::from_millis(300));
            Err(io::Error::from_raw_os_error(1223))
        }));
        assert!(matches!(broker.ensure_started(&cancel), Err(Error::Cancelled) | Ok(false)));
    }

    // Starts Optima.Watchdog.exe through the UAC prompt: changes nothing by itself, but raises a
    // visible prompt and an elevated process. Run by hand only, next to a built helper.
    #[test]
    #[ignore]
    fn the_real_helper_starts_elevated_and_answers_ping() {
        let broker = ElevationBrokerClient::new();
        assert!(broker.ensure_started(&Cancel::new()).unwrap());
        assert!(broker.send(IpcRequest::new(IpcCommand::Ping), &Cancel::new()).unwrap().success);
    }
}
