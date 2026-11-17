//! Short diagnostic trace (EtwPresentProbe.cs): DXGI present events with NO process filter, counted
//! per process id. It answers "which process presents at all".

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{DXGI_PROVIDER, PRESENT_EVENT_IDS, Session};

/// Its own name, so a crashed capture session is never clobbered by a probe.
pub const SESSION_NAME: &str = "Optima-PresentProbe";

pub fn run(duration: Duration) -> io::Result<BTreeMap<u32, i64>> {
    let counts = Arc::new(Mutex::new(BTreeMap::new()));
    let mut session = Session::start(SESSION_NAME, 8, 0)?;
    // No process filter on purpose (that is the question the probe answers), but only the present
    // events: everything else the provider emits would be dropped anyway.
    session.enable_provider(&DXGI_PROVIDER, &PRESENT_EVENT_IDS, &[])?;
    let c = counts.clone();
    session.process(
        "EtwPresentProbe",
        Box::new(move |record| {
            let header = &record.EventHeader;
            if header.ProviderId == DXGI_PROVIDER && PRESENT_EVENT_IDS.contains(&header.EventDescriptor.Id) {
                *c.lock().unwrap().entry(header.ProcessId).or_insert(0) += 1;
            }
        }),
    )?;
    std::thread::sleep(duration);
    session.stop();
    Ok(std::mem::take(&mut *counts.lock().unwrap()))
}

#[cfg(test)]
mod tests {
    // Starts a real DXGI session: needs administrator rights. By hand only.
    #[test]
    #[ignore]
    fn a_probe_counts_presents_per_process() {
        let counts = super::run(std::time::Duration::from_secs(3)).unwrap();
        assert!(counts.values().all(|n| *n > 0));
    }
}
