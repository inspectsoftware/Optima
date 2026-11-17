//! NVIDIA's NVML (nvml.dll ships with the GeForce driver), the eight functions of NvmlInterop.cs
//! loaded at run time: the first GPU's load, memory in use, temperature and graphics clock, or
//! nothing at all when the library or a GPU is not there.

use std::ffi::c_void;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}

type Device = *mut c_void;
const SENSOR_GPU: i32 = 0;
const CLOCK_GRAPHICS: i32 = 0;

struct Functions {
    shutdown: unsafe extern "C" fn() -> i32,
    temperature: unsafe extern "C" fn(Device, i32, *mut u32) -> i32,
    utilization: unsafe extern "C" fn(Device, *mut Utilization) -> i32,
    clock: unsafe extern "C" fn(Device, i32, *mut u32) -> i32,
    memory: unsafe extern "C" fn(Device, *mut Memory) -> i32,
}

/// One reading; each part is none when NVML did not give it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NvmlReading {
    pub utilization_percent: Option<f64>,
    pub memory_used_bytes: Option<u64>,
    pub temperature_c: Option<f64>,
    pub clock_mhz: Option<f64>,
}

/// Answers nothing (all none) whenever NVML is unavailable.
pub struct NvmlGpuReader {
    library: HMODULE,
    loaded: Option<(Functions, Device)>,
}

// SAFETY: NVML is thread-safe; the handles are only read.
unsafe impl Send for NvmlGpuReader {}

/// The export `name` (NUL-terminated) as a function pointer of type `F`.
///
/// SAFETY: `F` must be the export's real signature.
unsafe fn export<F>(library: HMODULE, name: &[u8]) -> Option<F> {
    let address = unsafe { GetProcAddress(library, PCSTR(name.as_ptr())) }?;
    Some(unsafe { std::mem::transmute_copy(&address) })
}

impl Default for NvmlGpuReader {
    fn default() -> Self {
        Self::new()
    }
}

impl NvmlGpuReader {
    pub fn new() -> Self {
        // SAFETY: the library stays loaded while the reader lives; each export gets its NVML signature.
        unsafe {
            let Ok(library) = LoadLibraryW(w!("nvml.dll")) else {
                return Self { library: HMODULE::default(), loaded: None };
            };
            let reader = |loaded| Self { library, loaded };
            let (Some(init), Some(count), Some(handle)) = (
                export::<unsafe extern "C" fn() -> i32>(library, b"nvmlInit_v2\0"),
                export::<unsafe extern "C" fn(*mut u32) -> i32>(library, b"nvmlDeviceGetCount_v2\0"),
                export::<unsafe extern "C" fn(u32, *mut Device) -> i32>(library, b"nvmlDeviceGetHandleByIndex_v2\0"),
            ) else {
                return reader(None);
            };
            let functions = (|| {
                Some(Functions {
                    shutdown: export(library, b"nvmlShutdown\0")?,
                    temperature: export(library, b"nvmlDeviceGetTemperature\0")?,
                    utilization: export(library, b"nvmlDeviceGetUtilizationRates\0")?,
                    clock: export(library, b"nvmlDeviceGetClockInfo\0")?,
                    memory: export(library, b"nvmlDeviceGetMemoryInfo\0")?,
                })
            })();
            let Some(functions) = functions else { return reader(None) };
            let shutdown = functions.shutdown;
            if init() != 0 {
                return reader(None);
            }
            let (mut devices, mut device) = (0u32, std::ptr::null_mut());
            if count(&mut devices) != 0 || devices == 0 || handle(0, &mut device) != 0 {
                shutdown();
                return reader(None);
            }
            reader(Some((functions, device)))
        }
    }

    pub fn is_available(&self) -> bool {
        self.loaded.is_some()
    }

    pub fn read(&self) -> NvmlReading {
        let Some((f, device)) = &self.loaded else { return NvmlReading::default() };
        let device = *device;
        let (mut rates, mut memory, mut temperature, mut clock) = (Utilization::default(), Memory::default(), 0u32, 0u32);
        // SAFETY: out pointers to locals; the device handle came from NVML and NVML is initialized.
        unsafe {
            NvmlReading {
                utilization_percent: ((f.utilization)(device, &mut rates) == 0).then_some(rates.gpu as f64),
                memory_used_bytes: ((f.memory)(device, &mut memory) == 0).then_some(memory.used),
                temperature_c: ((f.temperature)(device, SENSOR_GPU, &mut temperature) == 0).then_some(temperature as f64),
                clock_mhz: ((f.clock)(device, CLOCK_GRAPHICS, &mut clock) == 0).then_some(clock as f64),
            }
        }
    }
}

impl Drop for NvmlGpuReader {
    fn drop(&mut self) {
        // SAFETY: shut down once, while the library is still loaded, then let the library go.
        unsafe {
            if let Some((f, _)) = &self.loaded {
                (f.shutdown)();
            }
            if !self.library.is_invalid() {
                let _ = FreeLibrary(self.library);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Read-only: NVML when this PC has an NVIDIA GPU, nothing otherwise.
    #[test]
    fn nvml_reads_the_first_gpu_or_answers_nothing() {
        let reader = NvmlGpuReader::new();
        let reading = reader.read();
        if reader.is_available() {
            assert!(reading.utilization_percent.is_some_and(|u| (0.0..=100.0).contains(&u)), "{reading:?}");
            assert!(reading.temperature_c.is_some_and(|t| t > 0.0 && t < 130.0), "{reading:?}");
        } else {
            assert_eq!(reading, NvmlReading::default());
        }
    }
}
