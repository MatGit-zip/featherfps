//! CPU, RAM and GPU readings. Only created while a game is on screen, so the
//! discrete GPU of a laptop can sleep the rest of the time.

use std::ffi::{CStr, c_void};
use std::mem::{size_of, transmute, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{FILETIME, FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Performance::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetSystemTimes;

#[derive(Default, Clone, Debug)]
pub struct Gpu {
    pub load: Option<u32>,
    pub temp: Option<u32>,
    pub clock: Option<u32>,
    pub watts: Option<u32>,
    pub vram_mb: Option<u64>,
}

pub struct Sensors {
    cpu_prev: (u64, u64),
    gpu: GpuBackend,
}

enum GpuBackend {
    Nvidia(Nvml),
    Counters(GpuCounters),
    None,
}

impl Sensors {
    pub fn new(want_gpu: bool) -> Self {
        let gpu = if !want_gpu {
            GpuBackend::None
        } else if let Some(n) = Nvml::open() {
            GpuBackend::Nvidia(n)
        } else {
            GpuCounters::open().map_or(GpuBackend::None, GpuBackend::Counters)
        };
        Self {
            cpu_prev: cpu_times(),
            gpu,
        }
    }

    /// CPU load in percent since the previous call.
    pub fn cpu(&mut self) -> u32 {
        let (idle, total) = cpu_times();
        let (pi, pt) = std::mem::replace(&mut self.cpu_prev, (idle, total));
        let (idle, total) = (idle.saturating_sub(pi), total.saturating_sub(pt));
        (100 * total.saturating_sub(idle))
            .checked_div(total)
            .unwrap_or(0) as u32
    }

    pub fn gpu(&self) -> Gpu {
        match &self.gpu {
            GpuBackend::Nvidia(n) => n.read(),
            GpuBackend::Counters(c) => Gpu {
                load: c.read(),
                ..Default::default()
            },
            GpuBackend::None => Gpu::default(),
        }
    }
}

/// Physical memory in use, in MB.
pub fn ram_mb() -> u64 {
    let mut m: MEMORYSTATUSEX = unsafe { zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullTotalPhys - m.ullAvailPhys) >> 20
}

/// (idle, total); kernel time already includes idle time.
fn cpu_times() -> (u64, u64) {
    let mut t: [FILETIME; 3] = unsafe { zeroed() };
    let [idle, kernel, user] = &mut t;
    unsafe { GetSystemTimes(idle, kernel, user) };
    let [idle, kernel, user] =
        t.map(|f| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64);
    (idle, kernel + user)
}

type Device = *mut c_void;
type ReadU32 = unsafe extern "C" fn(Device, *mut u32) -> i32;
type ReadKind = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;

/// NVIDIA's management library, installed with every GeForce driver.
struct Nvml {
    lib: HMODULE,
    device: Device,
    shutdown: unsafe extern "C" fn() -> i32,
    temperature: ReadKind,
    clock: ReadKind,
    /// { gpu, memory } in percent
    utilization: unsafe extern "C" fn(Device, *mut [u32; 2]) -> i32,
    /// { total, free, used } in bytes
    memory: unsafe extern "C" fn(Device, *mut [u64; 3]) -> i32,
    /// milliwatts
    power: ReadU32,
}

impl Nvml {
    fn open() -> Option<Self> {
        unsafe {
            let name = crate::wide("nvml.dll");
            let lib = LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if lib.is_null() {
                return None;
            }
            let opened = Self::init(lib);
            if opened.is_none() {
                FreeLibrary(lib);
            }
            opened
        }
    }

    #[allow(clippy::missing_transmute_annotations)] // the fields give the types
    unsafe fn init(lib: HMODULE) -> Option<Self> {
        unsafe {
            let sym = |name: &CStr| GetProcAddress(lib, name.as_ptr().cast());
            let init: unsafe extern "C" fn() -> i32 = transmute(sym(c"nvmlInit_v2")?);
            let by_index: unsafe extern "C" fn(u32, *mut Device) -> i32 =
                transmute(sym(c"nvmlDeviceGetHandleByIndex_v2")?);
            let shutdown: unsafe extern "C" fn() -> i32 = transmute(sym(c"nvmlShutdown")?);
            let temperature = sym(c"nvmlDeviceGetTemperature")?;
            let clock = sym(c"nvmlDeviceGetClockInfo")?;
            let utilization = sym(c"nvmlDeviceGetUtilizationRates")?;
            let memory = sym(c"nvmlDeviceGetMemoryInfo")?;
            let power = sym(c"nvmlDeviceGetPowerUsage")?;
            if init() != 0 {
                return None;
            }
            let mut device = null_mut();
            if by_index(0, &mut device) != 0 {
                shutdown();
                return None;
            }
            Some(Nvml {
                lib,
                device,
                shutdown,
                temperature: transmute(temperature),
                clock: transmute(clock),
                utilization: transmute(utilization),
                memory: transmute(memory),
                power: transmute(power),
            })
        }
    }

    fn read(&self) -> Gpu {
        let (d, mut g) = (self.device, Gpu::default());
        let (mut v, mut util, mut mem) = (0u32, [0u32; 2], [0u64; 3]);
        unsafe {
            if (self.utilization)(d, &mut util) == 0 {
                g.load = Some(util[0]);
            }
            if (self.temperature)(d, 0, &mut v) == 0 {
                g.temp = Some(v);
            }
            if (self.clock)(d, 0, &mut v) == 0 {
                g.clock = Some(v);
            }
            if (self.power)(d, &mut v) == 0 {
                g.watts = Some((v + 500) / 1000);
            }
            if (self.memory)(d, &mut mem) == 0 {
                g.vram_mb = Some(mem[2] >> 20);
            }
        }
        g
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
            FreeLibrary(self.lib);
        }
    }
}

/// Fallback for AMD and Intel: the 3D engine counters Task Manager shows.
struct GpuCounters {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl GpuCounters {
    fn open() -> Option<Self> {
        unsafe {
            let mut query = null_mut();
            if PdhOpenQueryW(null(), 0, &mut query) != 0 {
                return None;
            }
            let mut c = GpuCounters {
                query,
                counter: null_mut(),
            };
            let path = crate::wide(r"\GPU Engine(*engtype_3D)\Utilization Percentage");
            if PdhAddEnglishCounterW(c.query, path.as_ptr(), 0, &mut c.counter) != 0 {
                return None;
            }
            PdhCollectQueryData(c.query);
            Some(c)
        }
    }

    /// Each process has its own instance, so add them up.
    fn read(&self) -> Option<u32> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut size, mut count) = (0u32, 0u32);
            let mut fetch = |size: &mut u32, items| {
                PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, size, &mut count, items)
            };
            fetch(&mut size, null_mut());
            if size == 0 {
                return None;
            }
            // u64 keeps the buffer aligned for the item struct.
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if fetch(&mut size, items) != 0 {
                return None;
            }
            let sum: f64 = std::slice::from_raw_parts(items, count as usize)
                .iter()
                .filter(|i| i.FmtValue.CStatus == 0)
                .map(|i| i.FmtValue.Anonymous.doubleValue)
                .sum();
            Some(sum.round().clamp(0.0, 100.0) as u32)
        }
    }
}

impl Drop for GpuCounters {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cpu_and_ram_are_sane() {
        let mut s = Sensors::new(false);
        std::thread::sleep(Duration::from_millis(200));
        assert!(s.cpu() <= 100);
        assert!(ram_mb() > 100);
    }

    /// Needs real hardware: `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_gpu_readings() {
        println!("nvml: {:?}", Nvml::open().map(|n| n.read()));
        let c = GpuCounters::open().expect("GPU Engine counters");
        std::thread::sleep(Duration::from_secs(1));
        println!("counters: {:?}", c.read());
    }
}
