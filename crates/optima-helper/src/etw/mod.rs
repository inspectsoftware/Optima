//! Real-time ETW sessions through the raw API (what TraceEvent's TraceEventSession did for 0.8.8):
//! start a named session (replacing a stale one of the same name), enable a provider with event id
//! and process id filters or the kernel's flags, read the events on a thread of its own, stop.
//!
//! Raw API, not `ferrisetw` (stage 4 spike): ferrisetw 1.2 pins `windows` 0.57 (a second copy of
//! the bindings), takes its PID filter as u16, and neither it nor its fork lets the consumer keep raw
//! timestamps (PROCESS_TRACE_MODE_RAW_TIMESTAMP). The DPC and ISR events carry their start time in
//! the payload as a raw QPC value, so their duration needs the header's timestamp in the same clock.
//! The session plumbing is ~150 lines; the decoding is a few fixed offsets, tested below.

pub mod frametime;
pub mod latency;
pub mod probe;

use std::io;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use tracing::warn;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};

/// Microsoft-Windows-DXGI.
pub const DXGI_PROVIDER: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);

/// The DXGI present events capture counts (Present start, PresentMultiplaneOverlay start).
pub const PRESENT_EVENT_IDS: [u16; 2] = [42, 55];

/// What the session callback is handed.
pub type Callback = Box<dyn Fn(&EVENT_RECORD) + Send + Sync>;

/// A running session. Stopped on drop.
pub struct Session {
    name: String,
    control: CONTROLTRACE_HANDLE,
    consumer: Option<(PROCESSTRACE_HANDLE, mpsc::Receiver<()>)>,
    running: bool,
}

fn os_error(error: WIN32_ERROR) -> io::Error {
    io::Error::from_raw_os_error(error.0 as i32)
}

/// EVENT_TRACE_PROPERTIES with room for the session name after it, as StartTrace and ControlTrace
/// want them. `buffer_mb` caps the session's buffers (Windows sets them aside from non-paged memory
/// beside the game); `kernel_flags` makes it a kernel session of its own (Windows 8 and later allow
/// several, so neither the system's "NT Kernel Logger" nor another tool's trace is taken over).
fn properties(name: &str, buffer_mb: u32, kernel_flags: u32) -> Vec<u64> {
    let size = size_of::<EVENT_TRACE_PROPERTIES>() + (name.encode_utf16().count() + 1) * 2;
    let mut buffer = vec![0u64; size.div_ceil(8)];
    // SAFETY: the buffer is 8-aligned and larger than the struct.
    let p = unsafe { &mut *buffer.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
    p.Wnode.BufferSize = (buffer.len() * 8) as u32;
    p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    // QPC: the clock the DPC and ISR payloads' start times are in.
    p.Wnode.ClientContext = 1;
    p.BufferSize = 64;
    p.MaximumBuffers = buffer_mb * 1024 / 64;
    p.FlushTimer = 1;
    p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    p.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    if kernel_flags != 0 {
        p.LogFileMode |= EVENT_TRACE_SYSTEM_LOGGER_MODE;
        p.EnableFlags = EVENT_TRACE_FLAG(kernel_flags);
        p.Wnode.Guid = GUID::new().unwrap_or(GUID::from_u128(0x6f9c1c2e_5a0e_4d1f_9b7e_0d5c0e0a7a11));
    }
    buffer
}

/// Stops the session with this name, if one runs. True when one was stopped.
pub fn stop_by_name(name: &str) -> bool {
    let mut props = properties(name, 0, 0);
    // SAFETY: the properties buffer has room for the name.
    unsafe {
        ControlTraceW(CONTROLTRACE_HANDLE::default(), &HSTRING::from(name), props.as_mut_ptr().cast(), EVENT_TRACE_CONTROL_STOP) == ERROR_SUCCESS
    }
}

/// EVENT_FILTER_EVENT_ID for "only these ids": FilterIn, a reserved byte, the count, the ids.
fn event_id_filter(ids: &[u16]) -> Vec<u8> {
    let mut blob = vec![1u8, 0];
    blob.extend((ids.len() as u16).to_le_bytes());
    blob.extend(ids.iter().flat_map(|id| id.to_le_bytes()));
    blob
}

impl Session {
    pub fn start(name: &str, buffer_mb: u32, kernel_flags: u32) -> io::Result<Self> {
        let wide_name = HSTRING::from(name);
        let mut control = CONTROLTRACE_HANDLE::default();
        let mut props = properties(name, buffer_mb, kernel_flags);
        // SAFETY: the properties buffer has room for the name.
        let mut error = unsafe { StartTraceW(&mut control, &wide_name, props.as_mut_ptr().cast()) };
        if error == ERROR_ALREADY_EXISTS {
            // A stale session with this name (a crashed helper's) is replaced.
            stop_by_name(name);
            props = properties(name, buffer_mb, kernel_flags);
            // SAFETY: as above.
            error = unsafe { StartTraceW(&mut control, &wide_name, props.as_mut_ptr().cast()) };
        }
        if error != ERROR_SUCCESS {
            return Err(os_error(error));
        }
        Ok(Self { name: name.into(), control, consumer: None, running: true })
    }

    /// Enables a user-mode provider at Informational level, every keyword, only `event_ids`, and
    /// only `pids` when given (Windows takes at most 8).
    pub fn enable_provider(&self, provider: &GUID, event_ids: &[u16], pids: &[u32]) -> io::Result<()> {
        let ids = event_id_filter(event_ids);
        let mut filters = vec![EVENT_FILTER_DESCRIPTOR { Ptr: ids.as_ptr() as u64, Size: ids.len() as u32, Type: EVENT_FILTER_TYPE_EVENT_ID }];
        if !pids.is_empty() {
            filters.push(EVENT_FILTER_DESCRIPTOR { Ptr: pids.as_ptr() as u64, Size: (pids.len() * 4) as u32, Type: EVENT_FILTER_TYPE_PID });
        }
        let parameters = ENABLE_TRACE_PARAMETERS {
            Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
            EnableFilterDesc: filters.as_mut_ptr(),
            FilterDescCount: filters.len() as u32,
            ..Default::default()
        };
        // SAFETY: the filters and the blobs they point at outlive the call.
        let error = unsafe {
            EnableTraceEx2(
                self.control,
                provider,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION as u8,
                u64::MAX,
                0,
                0,
                Some(&parameters),
            )
        };
        if error != ERROR_SUCCESS { Err(os_error(error)) } else { Ok(()) }
    }

    /// Starts reading the session's events on a thread of its own; `callback` runs there for each.
    pub fn process(&mut self, thread_name: &str, callback: Callback) -> io::Result<()> {
        let callback = Arc::new(callback);
        let mut name: Vec<u16> = self.name.encode_utf16().chain([0]).collect();
        let mut logfile =
            EVENT_TRACE_LOGFILEW { LoggerName: PWSTR(name.as_mut_ptr()), Context: Arc::as_ptr(&callback) as *mut _, ..Default::default() };
        // Raw timestamps: the header keeps QPC, the clock the payloads use (see `properties`).
        logfile.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
        logfile.Anonymous2.EventRecordCallback = Some(on_record);
        // SAFETY: the logfile and the name live through the call; the context is kept alive by the
        // processing thread for as long as ProcessTrace can call back.
        let handle = unsafe { OpenTraceW(&mut logfile) };
        if handle.Value == u64::MAX {
            return Err(io::Error::last_os_error());
        }
        let (done, finished) = mpsc::channel();
        let consumer = handle.Value;
        let spawned = std::thread::Builder::new().name(thread_name.into()).spawn(move || {
            let _keep_alive = callback;
            // SAFETY: an open trace handle; returns once the session stops or the handle closes.
            let _ = unsafe { ProcessTrace(&[PROCESSTRACE_HANDLE { Value: consumer }], None, None) };
            let _ = done.send(());
        });
        if let Err(e) = spawned {
            // SAFETY: opened above, never processed.
            let _ = unsafe { CloseTrace(handle) };
            return Err(e);
        }
        self.consumer = Some((handle, finished));
        Ok(())
    }

    /// Stops the session, waits up to 5 s for the reader to deliver what was buffered, closes it.
    pub fn stop(&mut self) {
        if !std::mem::take(&mut self.running) {
            return;
        }
        let mut props = properties(&self.name, 0, 0);
        // SAFETY: the properties buffer has room for the name.
        let _ = unsafe { ControlTraceW(self.control, PCWSTR::null(), props.as_mut_ptr().cast(), EVENT_TRACE_CONTROL_STOP) };
        if let Some((handle, finished)) = self.consumer.take() {
            if finished.recv_timeout(Duration::from_secs(5)).is_err() {
                warn!("ETW session {} did not finish reading within 5 s", self.name);
            }
            // SAFETY: the handle OpenTrace gave; closing also ends a reader still waiting.
            let _ = unsafe { CloseTrace(handle) };
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

unsafe extern "system" fn on_record(record: *mut EVENT_RECORD) {
    // SAFETY: ETW hands a valid record; its UserContext is the boxed callback `process` keeps alive.
    unsafe {
        let record = &*record;
        let callback = &*(record.UserContext as *const Callback);
        callback(record);
    }
}

/// The QPC clock the sessions stamp events with.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    pub start: i64,
    pub frequency: f64,
}

impl Clock {
    pub fn now() -> Self {
        let (mut start, mut frequency) = (0i64, 0i64);
        // SAFETY: out pointers to locals.
        unsafe {
            let _ = QueryPerformanceFrequency(&mut frequency);
            let _ = QueryPerformanceCounter(&mut start);
        }
        Self { start, frequency: frequency.max(1) as f64 }
    }

    /// Milliseconds since this clock was read.
    pub fn ms(&self, timestamp: i64) -> f64 {
        (timestamp - self.start) as f64 * 1000.0 / self.frequency
    }

    /// Microseconds from `from` to `to`, both QPC.
    pub fn us_between(&self, from: i64, to: i64) -> f64 {
        (to - from) as f64 * 1_000_000.0 / self.frequency
    }
}

/// The event's payload.
pub fn user_data(record: &EVENT_RECORD) -> &[u8] {
    if record.UserData.is_null() {
        return &[];
    }
    // SAFETY: ETW's payload pointer and length, valid for the callback.
    unsafe { std::slice::from_raw_parts(record.UserData.cast::<u8>(), record.UserDataLength as usize) }
}

/// 4 or 8: the pointer size of the system that wrote the event.
pub fn pointer_size(record: &EVENT_RECORD) -> usize {
    if u32::from(record.EventHeader.Flags) & EVENT_HEADER_FLAG_32_BIT_HEADER != 0 { 4 } else { 8 }
}

/// A little-endian integer of `size` bytes (4 or 8) at `offset`.
pub fn read_uint(data: &[u8], offset: usize, size: usize) -> Option<u64> {
    let bytes = data.get(offset..offset + size)?;
    Some(match size {
        4 => u32::from_le_bytes(bytes.try_into().ok()?) as u64,
        _ => u64::from_le_bytes(bytes.try_into().ok()?),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A record as ETW would hand it to the callback, its payload in `data`.
    pub fn record(provider: GUID, id: u16, opcode: u8, pid: u32, timestamp: i64, data: &mut [u8]) -> EVENT_RECORD {
        let mut r = EVENT_RECORD::default();
        r.EventHeader.ProviderId = provider;
        r.EventHeader.EventDescriptor.Id = id;
        r.EventHeader.EventDescriptor.Opcode = opcode;
        r.EventHeader.ProcessId = pid;
        r.EventHeader.TimeStamp = timestamp;
        r.EventHeader.Flags = EVENT_HEADER_FLAG_64_BIT_HEADER as u16;
        r.UserData = data.as_mut_ptr().cast();
        r.UserDataLength = data.len() as u16;
        r
    }

    #[test]
    fn the_event_id_filter_is_laid_out_as_windows_reads_it() {
        assert_eq!(event_id_filter(&PRESENT_EVENT_IDS), [1, 0, 2, 0, 42, 0, 55, 0]);
    }

    #[test]
    fn session_properties_carry_the_name_room_and_the_kernel_flags() {
        let user = properties("Optima-PresentTrace", 8, 0);
        // SAFETY: built by `properties`.
        let p = unsafe { &*user.as_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
        assert!(p.Wnode.BufferSize as usize >= size_of::<EVENT_TRACE_PROPERTIES>() + 20 * 2);
        assert_eq!((p.Wnode.ClientContext, p.MaximumBuffers, p.LogFileMode), (1, 128, EVENT_TRACE_REAL_TIME_MODE));
        let kernel = properties("Optima-LatencyScan", 16, (EVENT_TRACE_FLAG_DPC | EVENT_TRACE_FLAG_INTERRUPT).0);
        // SAFETY: as above.
        let k = unsafe { &*kernel.as_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
        assert_eq!(k.LogFileMode, EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE);
        assert_eq!(k.EnableFlags, EVENT_TRACE_FLAG(0x60));
        assert_ne!(k.Wnode.Guid, GUID::zeroed());
    }

    #[test]
    fn payload_fields_read_at_their_offsets() {
        let mut data = [1u8, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0];
        let r = record(DXGI_PROVIDER, 42, 0, 7, 0, &mut data);
        assert_eq!(pointer_size(&r), 8);
        assert_eq!(read_uint(user_data(&r), 0, 8), Some(1));
        assert_eq!(read_uint(user_data(&r), 8, 4), Some(2));
        assert_eq!(read_uint(user_data(&r), 8, 8), None, "past the end");
    }

    #[test]
    fn the_clock_turns_qpc_into_milliseconds_and_microseconds() {
        let clock = Clock { start: 1_000, frequency: 10_000_000.0 };
        assert_eq!(clock.ms(1_000 + 166_667), 16.6667);
        assert_eq!(clock.us_between(500, 1_500), 100.0);
        assert!(Clock::now().frequency > 1.0);
    }

    // Needs administrator rights (or Performance Log Users) and starts a real session. By hand only.
    #[test]
    #[ignore]
    fn a_session_starts_replaces_a_stale_one_and_stops() {
        let first = Session::start("Optima-Test-Session", 1, 0).unwrap();
        std::mem::forget(first);
        let mut second = Session::start("Optima-Test-Session", 1, 0).unwrap();
        second.enable_provider(&DXGI_PROVIDER, &PRESENT_EVENT_IDS, &[]).unwrap();
        second.process("test", Box::new(|_| {})).unwrap();
        second.stop();
        assert!(!stop_by_name("Optima-Test-Session"));
    }
}
