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

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Temperatures {
    pub cpu_c: Option<f32>,
    pub gpu_c: Option<f32>,
    #[serde(default)]
    pub gpu_standby: bool,
}

impl Temperatures {
    pub fn paired_c(&self) -> Option<f32> {
        Some(self.cpu_c?.max(self.gpu_c?))
    }

    pub fn control_c(&self) -> Option<f32> {
        let cpu = self.cpu_c?;
        match self.gpu_c {
            Some(gpu) => Some(cpu.max(gpu)),
            None if self.gpu_standby => Some(cpu),
            None => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Sample {
    Temp(f32),
    Standby,
}

#[derive(Clone, Copy)]
struct Reading {
    value: Sample,
    started: Instant,
    wall_time: SystemTime,
}

impl Reading {
    fn fresh(self) -> Option<Sample> {
        // Stale D3 must never substitute for missing GPU data on wake.
        let age = match self.value {
            Sample::Standby => Duration::from_millis(1800),
            Sample::Temp(_) => MAX_AGE,
        };
        (self.started.elapsed() <= age && self.wall_time.elapsed().ok()? <= age)
            .then_some(self.value)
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
        let mut cpu = None;
        let mut gpu_id = None;
        let workers = [
            spawn_sensor("cpu-temperature", 0, &samples, &stop, move |_| {
                if cpu.is_none() {
                    cpu = CpuSensor::open();
                }
                let value = cpu.as_ref().and_then(CpuSensor::read);
                if value.is_none() {
                    cpu = None;
                }
                value.map(Sample::Temp)
            }),
            spawn_sensor("gpu-temperature", 1, &samples, &stop, move |shared| {
                if gpu_id.is_none() {
                    gpu_id = display_instance();
                }
                match power_state(gpu_id.as_deref()?) {
                    Some(state) if state == PowerDeviceD3 => Some(Sample::Standby),
                    Some(state) if state == PowerDeviceD0 => {
                        // A slow NVML initialization after a wake must not leave a
                        // previous D3 sample authorizing CPU-only initial takeover.
                        let mut current = shared.lock().ok()?;
                        if matches!(current[1].map(|s| s.value), Some(Sample::Standby)) {
                            current[1] = None;
                        }
                        drop(current);
                        // Close the NVML client after sampling so the reference
                        // itself cannot pin the GPU awake between samples.
                        NvidiaSensor::open()
                            .and_then(|sensor| sensor.read())
                            .map(Sample::Temp)
                    }
                    _ => {
                        gpu_id = None;
                        None
                    }
                }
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
        let gpu = samples[1].and_then(Reading::fresh);
        Temperatures {
            cpu_c: match samples[0].and_then(Reading::fresh) {
                Some(Sample::Temp(t)) => Some(t),
                _ => None,
            },
            gpu_c: match gpu {
                Some(Sample::Temp(t)) => Some(t),
                _ => None,
            },
            gpu_standby: matches!(gpu, Some(Sample::Standby)),
        }
    }
}

impl Drop for SensorMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for worker in &self.workers {
            worker.thread().unpark();
        }
        // Sensor workers own their read-only handles. Do not block fan recovery
        // or the UI if an underlying device driver is slow.
    }
}

fn spawn_sensor(
    name: &str,
    index: usize,
    samples: &Samples,
    stop: &Arc<AtomicBool>,
    mut sample: impl FnMut(&Samples) -> Option<Sample> + Send + 'static,
) -> Option<JoinHandle<()>> {
    let samples = Arc::clone(samples);
    let stop = Arc::clone(stop);
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let started = Instant::now();
                let wall_time = SystemTime::now();
                let value = sample(&samples).map(|value| Reading {
                    value,
                    started,
                    wall_time,
                });
                if let Ok(mut shared) = samples.lock() {
                    shared[index] = value;
                }
                thread::park_timeout(if value.is_some() {
                    POLL_INTERVAL
                } else {
                    RETRY_INTERVAL
                });
            }
        })
        .ok()
}

use windows_sys::Win32::{
    Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_DevNode_PropertyW, CM_Get_DevNode_Status, CM_Get_Device_ID_ListW,
            CM_Get_Device_ID_List_SizeW, CM_Locate_DevNodeW, CM_GETIDLIST_FILTER_CLASS,
            CM_GETIDLIST_FILTER_PRESENT, CR_SUCCESS, DN_HAS_PROBLEM, DN_STARTED,
        },
        Properties::{DEVPKEY_Device_PowerData, DEVPROP_TYPE_BINARY},
    },
    System::Power::{PowerDeviceD0, PowerDeviceD3, CM_POWER_DATA},
};

fn display_instance() -> Option<Vec<u16>> {
    let class: Vec<_> = "{4d36e968-e325-11ce-bfc1-08002be10318}"
        .encode_utf16()
        .chain([0])
        .collect();
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    let mut size = 0;
    unsafe {
        if CM_Get_Device_ID_List_SizeW(&mut size, class.as_ptr(), flags) != CR_SUCCESS
            || size == 0
            || size > 65_536
        {
            return None;
        }
        let mut ids = vec![0u16; size as usize];
        if CM_Get_Device_ID_ListW(class.as_ptr(), ids.as_mut_ptr(), size, flags) != CR_SUCCESS {
            return None;
        }
        let prefix = r"PCI\VEN_10DE&DEV_25A2&SUBSYS_380E17AA&";
        let mut matches = ids.split(|unit| *unit == 0).filter(|id| {
            id.len() >= prefix.len()
                && id
                    .iter()
                    .zip(prefix.bytes())
                    .all(|(&unit, ch)| unit <= 127 && (unit as u8).eq_ignore_ascii_case(&ch))
        });
        let id = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(id.iter().copied().chain([0]).collect())
    }
}

fn power_state(id: &[u16]) -> Option<i32> {
    let mut node = 0;
    let (mut status, mut problem, mut property_type) = (0, 0, 0);
    let mut data = CM_POWER_DATA::default();
    let mut bytes = size_of::<CM_POWER_DATA>() as u32;
    unsafe {
        if CM_Locate_DevNodeW(&mut node, id.as_ptr(), 0) != CR_SUCCESS
            || CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) != CR_SUCCESS
            || status & DN_STARTED == 0
            || status & DN_HAS_PROBLEM != 0
            || problem != 0
        {
            return None;
        }
        if CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_PowerData,
            &mut property_type,
            (&raw mut data).cast(),
            &mut bytes,
            0,
        ) != CR_SUCCESS
            || property_type != DEVPROP_TYPE_BINARY
            || bytes as usize != size_of::<CM_POWER_DATA>()
            || data.PD_Size != bytes
        {
            return None;
        }
    }
    Some(data.PD_MostRecentPowerState)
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
    init: NvInit,
    shutdown: NvInit,
    count: NvGetCount,
    by_index: NvGetDevice,
    name: NvGetName,
    temperature: NvGetTemperature,
}

struct NvmlSession(NvInit);

impl Drop for NvmlSession {
    fn drop(&mut self) {
        unsafe { (self.0)() };
    }
}

impl NvidiaSensor {
    fn open() -> Option<Self> {
        // Keep only the DLL loaded between samples. The NVML driver session
        // and GPU handle are acquired after the precheck and released each time.
        let library = Library::load(Path::new("nvml.dll")).ok()?;
        macro_rules! nvml {
            ($name:expr, $ty:ty) => {{
                let proc = library.symbol($name).ok()?;
                unsafe { std::mem::transmute::<*const c_void, $ty>(proc) }
            }};
        }
        Some(Self {
            init: nvml!(c"nvmlInit_v2", NvInit),
            shutdown: nvml!(c"nvmlShutdown", NvInit),
            count: nvml!(c"nvmlDeviceGetCount_v2", NvGetCount),
            by_index: nvml!(c"nvmlDeviceGetHandleByIndex_v2", NvGetDevice),
            name: nvml!(c"nvmlDeviceGetName", NvGetName),
            temperature: nvml!(c"nvmlDeviceGetTemperature", NvGetTemperature),
            _library: library,
        })
    }

    fn read(&self) -> Option<f32> {
        unsafe {
            if (self.init)() != 0 {
                return None;
            }
            let _session = NvmlSession(self.shutdown);
            let mut count = 0;
            if (self.count)(&mut count) != 0 {
                return None;
            }
            for index in 0..count {
                let mut device = ptr::null_mut();
                let mut label = [0u8; 96];
                if (self.by_index)(index, &mut device) != 0
                    || device.is_null()
                    || (self.name)(device, label.as_mut_ptr().cast(), label.len() as u32) != 0
                {
                    continue;
                }
                if CStr::from_bytes_until_nul(&label).ok()?.to_bytes()
                    == b"NVIDIA GeForce RTX 3050 Laptop GPU"
                {
                    let mut celsius = 0;
                    if (self.temperature)(device, 0, &mut celsius) != 0 {
                        return None;
                    }
                    return plausible(celsius as f32);
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standby_requires_fresh_confirmation_and_a_cpu_reading() {
        let mut temperatures = Temperatures {
            cpu_c: Some(68.),
            ..Default::default()
        };
        assert_eq!(temperatures.control_c(), None);
        temperatures.gpu_standby = true;
        assert_eq!(temperatures.control_c(), Some(68.));
        assert_eq!(temperatures.gpu_c, None);
        temperatures.cpu_c = None;
        assert_eq!(temperatures.control_c(), None);

        let old = Reading {
            value: Sample::Standby,
            started: Instant::now() - Duration::from_secs(2),
            wall_time: SystemTime::now(),
        };
        assert!(old.fresh().is_none());
        let slept = Reading {
            value: Sample::Standby,
            started: Instant::now(),
            wall_time: SystemTime::now() - Duration::from_secs(10),
        };
        assert!(slept.fresh().is_none());
    }
}
