//! The driver latency scan on DEBUG (EtwLatencyScan.cs): a short kernel trace of every DPC and ISR,
//! the way LatencyMon measures them, added up per driver. Kernel events need administrator rights,
//! which is why it runs here. Only ever started by the player's click, never during a match.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{info, warn};
use windows::Win32::System::Diagnostics::Etw::{EVENT_RECORD, EVENT_TRACE_FLAG_DPC, EVENT_TRACE_FLAG_IMAGE_LOAD, EVENT_TRACE_FLAG_INTERRUPT};
use windows::core::GUID;

use optima_core::health::driver_latency::{DriverLatency, DriverLatencyTally};

use super::{Clock, Session, pointer_size, read_uint, user_data};

pub const SESSION_NAME: &str = "Optima-LatencyScan";

/// The kernel's PerfInfo class (DPC and ISR events) and Image class (driver loads).
const PERF_INFO: GUID = GUID::from_u128(0xce1dbfb4_137e_4da6_87b0_3f59aa102cbc);
const IMAGE: GUID = GUID::from_u128(0x2cb15d1d_5fc1_11d2_abe1_00a0c911f518);

/// PerfInfo opcodes: threaded DPC, ISR, DPC, timer DPC. Threaded DPCs come under the same flag and
/// some network and storage stacks do all their deferred work in them.
const THREADED_DPC: u8 = 66;
const ISR: u8 = 67;
const DPC: u8 = 68;
const TIMER_DPC: u8 = 69;

/// Image opcodes: the rundown of drivers already loaded when the session starts (DCStart), loads
/// during it, and the rundown at its end (DCEnd).
const IMAGE_DC_START: u8 = 3;
const IMAGE_DC_END: u8 = 4;
const IMAGE_LOAD: u8 = 10;

#[derive(Debug, Clone, PartialEq)]
pub enum KernelEvent {
    /// A DPC or an ISR: its routine's address and its start time (QPC); it ended at the header's time.
    Dpc {
        routine: u64,
        start: i64,
    },
    Isr {
        routine: u64,
        start: i64,
    },
    Image {
        base: u64,
        size: i64,
        file_name: String,
    },
}

/// The event's meaning when it is one the scan uses. Payloads (the kernel's MOF classes, Windows 8
/// and later): DPC and ISR start with InitialTime (u64) then Routine (pointer); Image is ImageBase,
/// ImageSize, then four u32s, DefaultBase, four u32s and the NUL-terminated UTF-16 FileName.
pub fn decode(record: &EVENT_RECORD) -> Option<KernelEvent> {
    let header = &record.EventHeader;
    let (data, ptr) = (user_data(record), pointer_size(record));
    let opcode = header.EventDescriptor.Opcode;
    if header.ProviderId == PERF_INFO && matches!(opcode, THREADED_DPC | ISR | DPC | TIMER_DPC) {
        let start = read_uint(data, 0, 8)? as i64;
        let routine = read_uint(data, 8, ptr)?;
        return Some(if opcode == ISR { KernelEvent::Isr { routine, start } } else { KernelEvent::Dpc { routine, start } });
    }
    if header.ProviderId == IMAGE && matches!(opcode, IMAGE_DC_START | IMAGE_DC_END | IMAGE_LOAD) {
        let base = read_uint(data, 0, ptr)?;
        let size = read_uint(data, ptr, ptr)? as i64;
        let name: Vec<u16> = data.get(3 * ptr + 32..)?.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|u| *u != 0).collect();
        return Some(KernelEvent::Image { base, size, file_name: String::from_utf16_lossy(&name) });
    }
    None
}

/// Adds one event to the tally.
pub fn add(tally: &mut DriverLatencyTally, clock: &Clock, record: &EVENT_RECORD) {
    match decode(record) {
        Some(KernelEvent::Dpc { routine, start }) => tally.add_dpc(routine, clock.us_between(start, record.EventHeader.TimeStamp)),
        Some(KernelEvent::Isr { routine, start }) => tally.add_isr(routine, clock.us_between(start, record.EventHeader.TimeStamp)),
        Some(KernelEvent::Image { base, size, file_name }) => tally.add_module(base, size, &file_name),
        None => {}
    }
}

/// Stops a scan's trace left behind by a helper that was killed or crashed mid-scan. A kernel session
/// outlives the process that made it, and this one logs every DPC and ISR on the machine into
/// buffers nobody reads until the next scan or a restart. Run when the helper starts, the first time
/// it has the rights to stop it.
pub fn stop_stale() {
    if super::stop_by_name(SESSION_NAME) {
        info!("stopped a latency scan trace left running by an earlier helper");
    }
}

pub fn run(duration: Duration) -> io::Result<Vec<DriverLatency>> {
    let tally = Arc::new(Mutex::new(DriverLatencyTally::new()));
    // A busy machine runs tens of thousands of DPCs a second; a few lost ones change nothing.
    let flags = EVENT_TRACE_FLAG_DPC | EVENT_TRACE_FLAG_INTERRUPT | EVENT_TRACE_FLAG_IMAGE_LOAD;
    let mut session = Session::start(SESSION_NAME, 16, flags.0)?;
    let (t, clock) = (tally.clone(), Clock::now());
    session
        .process("EtwLatencyScan", Box::new(move |record| add(&mut t.lock().unwrap(), &clock, record)))
        .inspect_err(|e| warn!("Latency scan trace stopped: {e}"))?;
    std::thread::sleep(duration);
    session.stop();
    Ok(tally.lock().unwrap().rank(10))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::etw::tests::record;

    fn dpc_payload(start: u64, routine: u64) -> Vec<u8> {
        start.to_le_bytes().into_iter().chain(routine.to_le_bytes()).collect()
    }

    fn image_payload(base: u64, size: u64, file: &str) -> Vec<u8> {
        let mut data: Vec<u8> = base.to_le_bytes().into_iter().chain(size.to_le_bytes()).collect();
        data.extend([0u8; 16]); // ProcessId, ImageCheckSum, TimeDateStamp, signature bytes + reserved
        data.extend(0u64.to_le_bytes()); // DefaultBase
        data.extend([0u8; 16]); // Reserved1..4
        data.extend(file.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        data
    }

    #[test]
    fn dpc_isr_and_image_events_decode() {
        let mut dpc = dpc_payload(1_000, 0xFFFF_F800_0000_1234);
        assert_eq!(decode(&record(PERF_INFO, 0, DPC, 4, 2_000, &mut dpc)), Some(KernelEvent::Dpc { routine: 0xFFFF_F800_0000_1234, start: 1_000 }));
        assert_eq!(
            decode(&record(PERF_INFO, 0, THREADED_DPC, 4, 2_000, &mut dpc)),
            Some(KernelEvent::Dpc { routine: 0xFFFF_F800_0000_1234, start: 1_000 })
        );
        let mut isr = dpc_payload(5, 0xFFFF_F800_0000_9999);
        isr.extend([0u8; 4]); // ReturnValue, Vector, Reserved
        assert_eq!(decode(&record(PERF_INFO, 0, ISR, 4, 9, &mut isr)), Some(KernelEvent::Isr { routine: 0xFFFF_F800_0000_9999, start: 5 }));
        let mut image = image_payload(0xFFFF_F800_1000_0000, 0x10_0000, r"\SystemRoot\System32\drivers\nvlddmkm.sys");
        assert_eq!(
            decode(&record(IMAGE, 0, IMAGE_DC_START, 4, 0, &mut image)),
            Some(KernelEvent::Image { base: 0xFFFF_F800_1000_0000, size: 0x10_0000, file_name: r"\SystemRoot\System32\drivers\nvlddmkm.sys".into() })
        );
        // Other PerfInfo events (a sampled profile, 46) and a payload cut short are not used.
        assert_eq!(decode(&record(PERF_INFO, 0, 46, 4, 0, &mut dpc)), None);
        let mut short = vec![0u8; 10];
        assert_eq!(decode(&record(PERF_INFO, 0, DPC, 4, 0, &mut short)), None);
    }

    /// A synthetic scan: one driver's DPCs and ISR, an address outside every driver.
    #[test]
    fn a_scan_ranks_the_drivers_by_their_longest_call() {
        let clock = Clock { start: 0, frequency: 10_000_000.0 }; // 0.1 µs per tick
        let mut tally = DriverLatencyTally::new();
        let mut image = image_payload(0xFFFF_F800_1000_0000, 0x10_0000, r"\SystemRoot\System32\drivers\nvlddmkm.sys");
        add(&mut tally, &clock, &record(IMAGE, 0, IMAGE_LOAD, 4, 0, &mut image));
        let mut long = dpc_payload(1_000, 0xFFFF_F800_1000_0100);
        add(&mut tally, &clock, &record(PERF_INFO, 0, DPC, 4, 1_000 + 12_000, &mut long)); // 1.2 ms
        let mut short = dpc_payload(0, 0xFFFF_F800_1000_0200);
        add(&mut tally, &clock, &record(PERF_INFO, 0, TIMER_DPC, 4, 500, &mut short)); // 50 µs
        let mut isr = dpc_payload(0, 0xFFFF_F800_1000_0300);
        add(&mut tally, &clock, &record(PERF_INFO, 0, ISR, 4, 200, &mut isr)); // 20 µs
        let mut stray = dpc_payload(0, 0xFFFF_F800_9000_0000);
        add(&mut tally, &clock, &record(PERF_INFO, 0, DPC, 4, 100, &mut stray)); // 10 µs

        let ranked = tally.rank(10);
        assert_eq!(ranked[0].driver, "nvlddmkm.sys");
        assert_eq!((ranked[0].longest_dpc_us, ranked[0].longest_isr_us, ranked[0].count), (1200.0, 20.0, 3));
        assert_eq!(ranked[1].driver, DriverLatencyTally::UNKNOWN_DRIVER);
    }

    // Starts a real kernel session: needs administrator rights. By hand only.
    #[test]
    #[ignore]
    fn a_live_scan_names_drivers() {
        let drivers = run(Duration::from_secs(3)).unwrap();
        assert!(!drivers.is_empty());
        stop_stale();
    }
}
