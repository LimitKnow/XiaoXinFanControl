use crate::hardware::{Library, NamedMutex, PawnModule};
use std::ffi::{c_char, c_void, CStr};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_secs(3);
const MAX_AGE: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, Default)]
pub struct Temperatures {
    pub cpu_c: Option<f32>,
    pub gpu_c: Option<f32>,
}

impl Temperatures {
    /// Both chips share the cooler. Losing either sensor invalidates a custom curve.
    pub fn control_c(&self) -> Option<f32> {
        Some(self.cpu_c?.max(self.gpu_c?))
    }
}

#[derive(Clone, Copy)]
struct Reading {
    celsius: f32,
    started: Instant,
    wall_time: SystemTime,
}

impl Reading {
    fn fresh(self) -> Option<f32> {
        // Also reject an old pre-suspend reading or a backwards wall-clock change.
        (self.started.elapsed() <= MAX_AGE && self.wall_time.elapsed().ok()? <= MAX_AGE)
            .then_some(self.celsius)
    }
}

type Samples = Arc<Mutex<[Option<Reading>; 2]>>;

pub struct SensorMonitor {
    samples: Samples,
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl SensorMonitor {
    pub fn start() -> Self {
        let samples = Arc::new(Mutex::new([None, None]));
        let stop = Arc::new(AtomicBool::new(false));
        let workers = [
            spawn_sensor("cpu-temperature", 0, &samples, &stop, || {
                let sensor = CpuSensor::open()?;
                Some(move || sensor.read())
            }),
            spawn_sensor("gpu-temperature", 1, &samples, &stop, || {
                let sensor = NvidiaSensor::open()?;
                Some(move || sensor.read())
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        Self {
            samples,
            stop,
            workers,
        }
    }

    pub fn latest(&self) -> Temperatures {
        let Ok(samples) = self.samples.lock() else {
            return Temperatures::default();
        };
        Temperatures {
            cpu_c: samples[0].and_then(Reading::fresh),
            gpu_c: samples[1].and_then(Reading::fresh),
        }
    }
}

impl Drop for SensorMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for worker in &self.workers {
            worker.thread().unpark();
        }
        // Driver calls can block. Workers only observe hardware and own their handles;
        // the window and the controller can close without waiting on either driver.
    }
}

fn spawn_sensor<R>(
    name: &str,
    index: usize,
    samples: &Samples,
    stop: &Arc<AtomicBool>,
    open: impl Fn() -> Option<R> + Send + 'static,
) -> Option<JoinHandle<()>>
where
    R: FnMut() -> Option<f32>,
{
    let samples = Arc::clone(samples);
    let stop = Arc::clone(stop);
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let mut sensor = None;
            while !stop.load(Ordering::Acquire) {
                if sensor.is_none() {
                    sensor = open();
                }
                let started = Instant::now();
                let wall_time = SystemTime::now();
                let reading = sensor
                    .as_mut()
                    .and_then(|read| read())
                    .map(|celsius| Reading {
                        celsius,
                        started,
                        wall_time,
                    });
                if let Ok(mut shared) = samples.lock() {
                    shared[index] = reading;
                }
                if reading.is_none() {
                    // Reopen if the graphics driver reset or PawnIO became available.
                    sensor = None;
                }
                thread::park_timeout(if reading.is_some() {
                    POLL_INTERVAL
                } else {
                    RETRY_INTERVAL
                });
            }
        })
        .ok()
}

struct CpuSensor {
    module: PawnModule,
    pci_bus: NamedMutex,
}

impl CpuSensor {
    fn open() -> Option<Self> {
        if !is_ryzen_5800h() {
            return None;
        }
        Some(Self {
            module: PawnModule::load(include_bytes!("../assets/AMDFamily17.bin")).ok()?,
            pci_bus: NamedMutex::open(r"Global\Access_PCI").ok()?,
        })
    }

    fn read(&self) -> Option<f32> {
        // AMD THM_TCON_CUR_TMP, also used by k10temp and LibreHardwareMonitor.
        const TCTL_SMN: u64 = 0x59800;
        let _bus = self.pci_bus.lock().ok()?;
        let mut value = [0u64];
        if self
            .module
            .execute(c"ioctl_read_smn", &[TCTL_SMN], &mut value)
            .ok()?
            != 1
        {
            return None;
        }
        let raw = u32::try_from(value[0]).ok()?;
        if raw == 0 || raw == u32::MAX {
            return None;
        }
        let mut celsius = (raw >> 21) as f32 * 0.125;
        if raw & (1 << 19) != 0 || raw & 0x30000 == 0x30000 {
            celsius -= 49.0;
        }
        plausible(celsius)
    }
}

#[cfg(target_arch = "x86_64")]
fn is_ryzen_5800h() -> bool {
    use std::arch::x86_64::__cpuid;
    if __cpuid(0x8000_0000).eax < 0x8000_0004 {
        return false;
    }
    let mut brand = [0u8; 48];
    for (block, dest) in brand.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let id = __cpuid(0x8000_0002 + block as u32);
        for (slot, value) in dest
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip([id.eax, id.ebx, id.ecx, id.edx])
        {
            *slot = value.to_le_bytes();
        }
    }
    String::from_utf8_lossy(&brand).contains("AMD Ryzen 7 5800H ")
}

#[cfg(not(target_arch = "x86_64"))]
fn is_ryzen_5800h() -> bool {
    false
}

fn plausible(celsius: f32) -> Option<f32> {
    (0.0 < celsius && celsius <= 125.0).then_some(celsius)
}

type Handle = *mut c_void;
type NvInit = unsafe extern "C" fn() -> i32;
type NvGetCount = unsafe extern "C" fn(*mut u32) -> i32;
type NvGetDevice = unsafe extern "C" fn(u32, *mut Handle) -> i32;
type NvGetName = unsafe extern "C" fn(Handle, *mut c_char, u32) -> i32;
type NvGetTemperature = unsafe extern "C" fn(Handle, u32, *mut u32) -> i32;

struct NvidiaSensor {
    _library: Library,
    shutdown: Option<NvInit>,
    device: Handle,
    temperature: Option<NvGetTemperature>,
}

impl NvidiaSensor {
    fn open() -> Option<Self> {
        // Load only the NVIDIA driver's system copy, even when the app runs elevated.
        let library = Library::load(Path::new("nvml.dll")).ok()?;
        unsafe {
            let mut sensor = Self {
                _library: library,
                shutdown: None,
                device: ptr::null_mut(),
                temperature: None,
            };
            macro_rules! nvml {
                ($name:expr, $ty:ty) => {{
                    let proc = sensor._library.symbol($name).ok()?;
                    std::mem::transmute::<*const c_void, $ty>(proc)
                }};
            }
            let init = nvml!(c"nvmlInit_v2", NvInit);
            let shutdown = nvml!(c"nvmlShutdown", NvInit);
            let count = nvml!(c"nvmlDeviceGetCount_v2", NvGetCount);
            let by_index = nvml!(c"nvmlDeviceGetHandleByIndex_v2", NvGetDevice);
            let name = nvml!(c"nvmlDeviceGetName", NvGetName);
            sensor.temperature = Some(nvml!(c"nvmlDeviceGetTemperature", NvGetTemperature));
            if init() != 0 {
                return None;
            }
            sensor.shutdown = Some(shutdown);
            let mut n = 0;
            if count(&mut n) != 0 {
                return None;
            }
            for index in 0..n {
                let mut device = ptr::null_mut();
                let mut label = [0u8; 96];
                if by_index(index, &mut device) != 0
                    || device.is_null()
                    || name(device, label.as_mut_ptr().cast(), label.len() as u32) != 0
                {
                    continue;
                }
                if CStr::from_bytes_until_nul(&label).ok()?.to_bytes()
                    == b"NVIDIA GeForce RTX 3050 Laptop GPU"
                {
                    sensor.device = device;
                    return Some(sensor);
                }
            }
            None
        }
    }

    fn read(&self) -> Option<f32> {
        let mut celsius = 0;
        if unsafe { self.temperature?(self.device, 0, &mut celsius) } != 0 {
            return None;
        }
        plausible(celsius as f32)
    }
}

impl Drop for NvidiaSensor {
    fn drop(&mut self) {
        unsafe {
            if let Some(shutdown) = self.shutdown {
                shutdown();
            }
        }
    }
}
