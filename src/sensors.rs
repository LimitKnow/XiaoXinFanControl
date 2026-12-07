use crate::hardware::{Library, NamedMutex, PawnModule};
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const ADAPTIVE_POLL_INTERVAL: Duration = Duration::from_secs(2);
const RETRY_INTERVAL: Duration = Duration::from_secs(3);
const MAX_AGE: Duration = Duration::from_secs(4);
const ADAPTIVE_GPU_TEMP_MAX: f32 = 65.0;
const ADAPTIVE_GPU_DELTA_MAX: f32 = 1.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Temperatures {
    pub cpu_c: Option<f32>,
    pub gpu_c: Option<f32>,
    #[serde(default)]
    pub gpu_standby: bool,
    #[serde(default)]
    pub gpu_absent: bool,
}

impl Temperatures {
    pub fn paired_c(&self) -> Option<f32> {
        if self.gpu_absent {
            return self.cpu_c;
        }
        Some(self.cpu_c?.max(self.gpu_c?))
    }

    pub fn control_c(&self) -> Option<f32> {
        let cpu = self.cpu_c?;
        if self.gpu_absent {
            return Some(cpu);
        }
        match self.gpu_c {
            Some(gpu) => Some(cpu.max(gpu)),
            None if self.gpu_standby => Some(cpu),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sample {
    Temp(f32),
    Standby,
    Absent,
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
            Sample::Temp(_) | Sample::Absent => MAX_AGE,
        };
        (self.started.elapsed() <= age && self.wall_time.elapsed().ok()? <= age)
            .then_some(self.value)
    }
}

struct Samples {
    active: bool,
    epoch: u64,
    readings: [Option<Reading>; 2],
}

impl Samples {
    fn temperatures(&self) -> Temperatures {
        let temperature = |index: usize| match self.readings[index].and_then(Reading::fresh) {
            Some(Sample::Temp(value)) => Some(value),
            _ => None,
        };
        let gpu_sample = self.readings[1].and_then(Reading::fresh);
        Temperatures {
            cpu_c: temperature(0),
            gpu_c: match gpu_sample {
                Some(Sample::Temp(value)) => Some(value),
                _ => None,
            },
            gpu_standby: matches!(gpu_sample, Some(Sample::Standby)),
            gpu_absent: matches!(gpu_sample, Some(Sample::Absent)),
        }
    }
}

fn read_with_reset<S>(
    cached: &mut Option<S>,
    mut open: impl FnMut() -> Option<S>,
    mut read: impl FnMut(&S) -> Option<f32>,
) -> Option<f32> {
    if cached.is_none() {
        *cached = open();
    }
    let value = cached.as_ref().and_then(&mut read);
    if value.is_none() {
        *cached = None;
    }
    value
}

fn next_gpu_interval(sample: Option<Sample>, last_temp: &mut Option<f32>) -> Duration {
    match sample {
        Some(Sample::Temp(temp)) => {
            let stable_cool = temp < ADAPTIVE_GPU_TEMP_MAX
                && last_temp.is_some_and(|prev| (temp - prev).abs() <= ADAPTIVE_GPU_DELTA_MAX);
            *last_temp = Some(temp);
            if stable_cool {
                ADAPTIVE_POLL_INTERVAL
            } else {
                POLL_INTERVAL
            }
        }
        Some(Sample::Standby) => {
            *last_temp = None;
            POLL_INTERVAL
        }
        Some(Sample::Absent) => {
            *last_temp = None;
            ADAPTIVE_POLL_INTERVAL
        }
        None => {
            *last_temp = None;
            RETRY_INTERVAL
        }
    }
}

type Shared = (Mutex<Samples>, Condvar);

pub struct SensorMonitor {
    samples: Arc<Shared>,
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl SensorMonitor {
    pub fn start(active: bool) -> Self {
        let samples = Arc::new((
            Mutex::new(Samples {
                active,
                epoch: 0,
                readings: [None, None],
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let mut cpu = None;
        let mut gpu = None;
        let mut nvml = None;
        let mut last_gpu_temp = None;
        let workers = [
            spawn_sensor("cpu-temperature", 0, &samples, &stop, move |_, epoch| {
                if epoch.is_none() {
                    cpu = None;
                    return (None, POLL_INTERVAL);
                }
                let value = read_with_reset(&mut cpu, CpuSensor::open, CpuSensor::read);
                let sample = value.map(Sample::Temp);
                let delay = if sample.is_some() {
                    POLL_INTERVAL
                } else {
                    RETRY_INTERVAL
                };
                (sample, delay)
            }),
            spawn_sensor(
                "gpu-temperature",
                1,
                &samples,
                &stop,
                move |shared, epoch| {
                    let Some(epoch) = epoch else {
                        gpu = None;
                        nvml = None;
                        last_gpu_temp = None;
                        return (None, POLL_INTERVAL);
                    };
                    let sample = (|| {
                        if gpu.is_none() {
                            match display_instance() {
                                Some(GpuTopology::Nvidia(device)) => gpu = Some(device),
                                Some(GpuTopology::IntegratedOnly) => {
                                    nvml = None;
                                    return Some(Sample::Absent);
                                }
                                None => {
                                    nvml = None;
                                    return None;
                                }
                            }
                        }
                        let device = gpu.as_ref()?;
                        match power_state(device.node) {
                            Some(state) if state == PowerDeviceD3 => Some(Sample::Standby),
                            Some(state) if state == PowerDeviceD0 => {
                                // A slow NVML initialization after a wake must not leave a
                                // previous D3 sample authorizing CPU-only initial takeover.
                                let mut current = shared.0.lock().ok()?;
                                if current.epoch != epoch {
                                    return None;
                                }
                                if matches!(
                                    current.readings[1].map(|s| s.value),
                                    Some(Sample::Standby)
                                ) {
                                    current.readings[1] = None;
                                }
                                drop(current);
                                let value = read_with_reset(&mut nvml, NvidiaSensor::open, |sensor| {
                                    sensor.read(device.pci_bus_id.as_deref())
                                });
                                if value.is_none() {
                                    gpu = None;
                                    nvml = None;
                                }
                                value.map(Sample::Temp)
                            }
                            _ => {
                                gpu = None;
                                nvml = None;
                                None
                            }
                        }
                    })();
                    let delay = next_gpu_interval(sample, &mut last_gpu_temp);
                    (sample, delay)
                },
            ),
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

    pub fn set_active(&self, active: bool) -> bool {
        let Ok(mut samples) = self.samples.0.lock() else {
            return false;
        };
        if samples.active == active {
            return false;
        }
        samples.active = active;
        samples.epoch += 1;
        samples.readings = [None, None];
        drop(samples);
        for worker in &self.workers {
            worker.thread().unpark();
        }
        self.samples.1.notify_all();
        true
    }

    pub fn wait_ready(&self, timeout: Duration) {
        if let Ok(samples) = self.samples.0.lock() {
            drop(
                self.samples
                    .1
                    .wait_timeout_while(samples, timeout, |samples| {
                        samples.active && samples.temperatures().control_c().is_none()
                    }),
            );
        }
    }

    pub fn latest(&self) -> Temperatures {
        self.samples
            .0
            .lock()
            .map(|samples| samples.temperatures())
            .unwrap_or_default()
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
    samples: &Arc<Shared>,
    stop: &Arc<AtomicBool>,
    mut sample: impl FnMut(&Shared, Option<u64>) -> (Option<Sample>, Duration) + Send + 'static,
) -> Option<JoinHandle<()>> {
    let samples = Arc::clone(samples);
    let stop = Arc::clone(stop);
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let Ok(shared) = samples.0.lock() else { break };
                let epoch = shared.active.then_some(shared.epoch);
                drop(shared);
                let Some(epoch) = epoch else {
                    let _ = sample(&samples, None);
                    thread::park();
                    continue;
                };
                let started = Instant::now();
                let wall_time = SystemTime::now();
                let (measured, delay) = sample(&samples, Some(epoch));
                let value = measured.map(|value| Reading {
                    value,
                    started,
                    wall_time,
                });
                if let Ok(mut shared) = samples.0.lock() {
                    if shared.epoch == epoch {
                        shared.readings[index] = value;
                        samples.1.notify_all();
                    }
                }
                thread::park_timeout(delay);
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
        Properties::{
            DEVPKEY_Device_Address, DEVPKEY_Device_BusNumber, DEVPKEY_Device_PowerData,
            DEVPROP_TYPE_BINARY, DEVPROP_TYPE_UINT32,
        },
    },
    Foundation::DEVPROPKEY,
    System::Power::{PowerDeviceD0, PowerDeviceD3, CM_POWER_DATA},
};

struct DisplayDevice {
    node: u32,
    pci_bus_id: Option<CString>,
}

enum GpuTopology {
    Nvidia(DisplayDevice),
    IntegratedOnly,
}

#[derive(Debug, PartialEq, Eq)]
enum DisplayMatch<'a> {
    UniqueNvidia(&'a [u16]),
    IntegratedOnly,
    Unknown,
}

fn classify_display_ids(ids: &[u16]) -> DisplayMatch<'_> {
    let has_prefix = |id: &[u16], prefix: &str| {
        id.len() >= prefix.len()
            && id
                .iter()
                .zip(prefix.bytes())
                .all(|(&unit, ch)| unit <= 127 && (unit as u8).eq_ignore_ascii_case(&ch))
    };
    let mut nvidia_match = None;
    let mut nvidia_count = 0usize;
    let mut has_amd_igpu = false;
    for id in ids.split(|unit| *unit == 0).filter(|id| !id.is_empty()) {
        if has_prefix(id, r"PCI\VEN_10DE&") {
            nvidia_count += 1;
            if nvidia_count == 1 {
                nvidia_match = Some(id);
            }
        } else if has_prefix(id, r"PCI\VEN_1002&") {
            has_amd_igpu = true;
        }
    }
    match nvidia_count {
        1 => DisplayMatch::UniqueNvidia(nvidia_match.expect("single NVIDIA display adapter")),
        0 if has_amd_igpu => DisplayMatch::IntegratedOnly,
        _ => DisplayMatch::Unknown,
    }
}

fn display_instance() -> Option<GpuTopology> {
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
        match classify_display_ids(&ids) {
            DisplayMatch::UniqueNvidia(id) => {
                // The ID is already NUL-terminated in the Config Manager multi-string.
                let mut node = 0;
                if CM_Locate_DevNodeW(&mut node, id.as_ptr(), 0) != CR_SUCCESS {
                    return None;
                }
                Some(GpuTopology::Nvidia(DisplayDevice {
                    node,
                    pci_bus_id: pci_bus_id(node),
                }))
            }
            DisplayMatch::IntegratedOnly => Some(GpuTopology::IntegratedOnly),
            DisplayMatch::Unknown => None,
        }
    }
}

fn pci_bus_id(node: u32) -> Option<CString> {
    let property = |key: &DEVPROPKEY| {
        let (mut kind, mut value) = (0, 0u32);
        let mut bytes = size_of::<u32>() as u32;
        let result = unsafe {
            CM_Get_DevNode_PropertyW(node, key, &mut kind, (&raw mut value).cast(), &mut bytes, 0)
        };
        (result == CR_SUCCESS && kind == DEVPROP_TYPE_UINT32 && bytes == size_of::<u32>() as u32)
            .then_some(value)
    };
    let bus = property(&DEVPKEY_Device_BusNumber)?;
    let address = property(&DEVPKEY_Device_Address)?;
    let (device, function) = (address >> 16, address & 0xffff);
    if bus > 255 || device > 31 || function > 7 {
        return None;
    }
    CString::new(format!("0000:{bus:02x}:{device:02x}.{function:x}")).ok()
}

fn power_state(node: u32) -> Option<i32> {
    let (mut status, mut problem, mut property_type) = (0, 0, 0);
    let mut data = CM_POWER_DATA::default();
    let mut bytes = size_of::<CM_POWER_DATA>() as u32;
    unsafe {
        if CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) != CR_SUCCESS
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
        if !is_amd_zen3() {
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

fn is_amd_zen3_cpuid(vendor: [u32; 3], cpuid1_eax: u32) -> bool {
    let mut name = [0u8; 12];
    name[0..4].copy_from_slice(&vendor[0].to_le_bytes());
    name[4..8].copy_from_slice(&vendor[1].to_le_bytes());
    name[8..12].copy_from_slice(&vendor[2].to_le_bytes());
    if &name != b"AuthenticAMD" {
        return false;
    }
    let base_family = (cpuid1_eax >> 8) & 0xF;
    let ext_family = (cpuid1_eax >> 20) & 0xFF;
    let family = if base_family == 0xF {
        base_family + ext_family
    } else {
        base_family
    };
    family == 0x19
}

#[cfg(target_arch = "x86_64")]
fn is_amd_zen3() -> bool {
    use std::arch::x86_64::__cpuid;
    let leaf0 = __cpuid(0);
    if leaf0.eax < 1 {
        return false;
    }
    let leaf1 = __cpuid(1);
    is_amd_zen3_cpuid([leaf0.ebx, leaf0.edx, leaf0.ecx], leaf1.eax)
}

#[cfg(not(target_arch = "x86_64"))]
fn is_amd_zen3() -> bool {
    false
}

fn plausible(celsius: f32) -> Option<f32> {
    (0.0 < celsius && celsius <= 125.0).then_some(celsius)
}

type Handle = *mut c_void;
type NvInit = unsafe extern "C" fn() -> i32;
type NvGetCount = unsafe extern "C" fn(*mut u32) -> i32;
type NvGetDevice = unsafe extern "C" fn(u32, *mut Handle) -> i32;
type NvGetDeviceByPci = unsafe extern "C" fn(*const c_char, *mut Handle) -> i32;
type NvGetTemperature = unsafe extern "C" fn(Handle, u32, *mut u32) -> i32;

struct NvidiaSensor {
    _library: Library,
    init: NvInit,
    shutdown: NvInit,
    count: NvGetCount,
    by_index: NvGetDevice,
    by_pci: NvGetDeviceByPci,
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
            by_pci: nvml!(c"nvmlDeviceGetHandleByPciBusId_v2", NvGetDeviceByPci),
            temperature: nvml!(c"nvmlDeviceGetTemperature", NvGetTemperature),
            _library: library,
        })
    }

    fn read(&self, pci_bus_id: Option<&CStr>) -> Option<f32> {
        unsafe {
            if (self.init)() != 0 {
                return None;
            }
            let _session = NvmlSession(self.shutdown);
            let mut device = ptr::null_mut();
            if let Some(id) = pci_bus_id {
                if (self.by_pci)(id.as_ptr(), &mut device) == 0 && !device.is_null() {
                    return self.temperature(device);
                }
            }
            let mut count = 0;
            if (self.count)(&mut count) == 0
                && count == 1
                && (self.by_index)(0, &mut device) == 0
                && !device.is_null()
            {
                return self.temperature(device);
            }
            None
        }
    }

    unsafe fn temperature(&self, device: Handle) -> Option<f32> {
        let mut celsius = 0;
        if (self.temperature)(device, 0, &mut celsius) != 0 {
            return None;
        }
        plausible(celsius as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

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

    #[test]
    fn resuming_monitoring_discards_a_read_from_before_the_pause() {
        let samples = Arc::new((
            Mutex::new(Samples {
                active: true,
                epoch: 0,
                readings: [None, None],
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let (started, reads) = mpsc::channel();
        let (finish, results) = mpsc::channel();
        let worker = spawn_sensor("test-temperature", 0, &samples, &stop, move |_, epoch| {
            let Some(epoch) = epoch else {
                return (None, POLL_INTERVAL);
            };
            if started.send(epoch).is_err() {
                return (None, POLL_INTERVAL);
            }
            (results.recv().ok().map(Sample::Temp), POLL_INTERVAL)
        })
        .unwrap();
        let monitor = SensorMonitor {
            samples,
            stop,
            workers: vec![worker],
        };
        let timeout = Duration::from_secs(3);
        assert_eq!(reads.recv_timeout(timeout).unwrap(), 0);
        monitor.set_active(false);
        monitor.set_active(true);
        finish.send(44.).unwrap();
        assert_eq!(reads.recv_timeout(timeout).unwrap(), 2);
        assert_eq!(monitor.latest().cpu_c, None);
        finish.send(53.).unwrap();
        let state = monitor.samples.0.lock().unwrap();
        let (state, _) = monitor
            .samples
            .1
            .wait_timeout_while(state, timeout, |state| state.temperatures().cpu_c.is_none())
            .unwrap();
        assert_eq!(state.temperatures().cpu_c, Some(53.));
    }

    #[test]
    fn nvml_read_failure_resets_cached_handle_and_recovers_on_next_open() {
        use std::cell::Cell;
        let mut cached = None::<u32>;
        let opens = Cell::new(0u32);
        let open = || {
            let next = opens.get() + 1;
            opens.set(next);
            Some(next)
        };
        assert_eq!(read_with_reset(&mut cached, open, |_| Some(52.0)), Some(52.0));
        assert_eq!(cached, Some(1));
        assert_eq!(opens.get(), 1);

        // Simulated driver hot-update failure must clear cached handle.
        assert_eq!(read_with_reset(&mut cached, open, |_| None), None);
        assert_eq!(cached, None);
        assert_eq!(opens.get(), 1);

        // Next cycle re-opens a fresh handle and recovers temperature.
        assert_eq!(
            read_with_reset(&mut cached, open, |gen| (*gen >= 2).then_some(54.0)),
            Some(54.0)
        );
        assert_eq!(cached, Some(2));
        assert_eq!(opens.get(), 2);
    }

    #[test]
    fn d0_adaptive_interval_relaxes_when_cool_and_stable_and_tightens_when_warm() {
        let mut last = None;
        // First cool reading stays at 1s because stability is not yet established.
        assert_eq!(
            next_gpu_interval(Some(Sample::Temp(50.0)), &mut last),
            POLL_INTERVAL
        );
        // Consecutive stable cool reading (< 65°C, delta <= 1°C) relaxes to 2s.
        assert_eq!(
            next_gpu_interval(Some(Sample::Temp(51.0)), &mut last),
            ADAPTIVE_POLL_INTERVAL
        );
        // Jump > 1°C tightens back to 1s.
        assert_eq!(
            next_gpu_interval(Some(Sample::Temp(53.0)), &mut last),
            POLL_INTERVAL
        );
        // Crossing >= 65°C stays at 1s even when stable.
        assert_eq!(
            next_gpu_interval(Some(Sample::Temp(65.0)), &mut last),
            POLL_INTERVAL
        );
        assert_eq!(
            next_gpu_interval(Some(Sample::Temp(65.0)), &mut last),
            POLL_INTERVAL
        );
        // Standby polls at 1s (1.8s freshness budget); Absent polls at 2s; failure retries at 3s.
        assert_eq!(
            next_gpu_interval(Some(Sample::Standby), &mut last),
            POLL_INTERVAL
        );
        assert_eq!(
            next_gpu_interval(Some(Sample::Absent), &mut last),
            ADAPTIVE_POLL_INTERVAL
        );
        assert_eq!(next_gpu_interval(None, &mut last), RETRY_INTERVAL);
    }

    #[test]
    fn zen3_cpuid_and_display_topology_support_82l5_variants() {
        let amd_vendor = [
            u32::from_le_bytes(*b"Auth"),
            u32::from_le_bytes(*b"enti"),
            u32::from_le_bytes(*b"cAMD"),
        ];
        let intel_vendor = [
            u32::from_le_bytes(*b"Genu"),
            u32::from_le_bytes(*b"ineI"),
            u32::from_le_bytes(*b"ntel"),
        ];
        // Family 0x19 = base 0xF + ext 0x0A (Zen 3 Cezanne 5600H/5800H).
        let zen3_eax = (0x0Au32 << 20) | (0xFu32 << 8);
        let zen2_eax = (0x08u32 << 20) | (0xFu32 << 8);
        assert!(is_amd_zen3_cpuid(amd_vendor, zen3_eax));
        assert!(!is_amd_zen3_cpuid(amd_vendor, zen2_eax));
        assert!(!is_amd_zen3_cpuid(intel_vendor, zen3_eax));

        let encode = |items: &[&str]| -> Vec<u16> {
            let mut buf = Vec::new();
            for item in items {
                buf.extend(item.encode_utf16());
                buf.push(0);
            }
            buf.push(0);
            buf
        };
        let optimus = encode(&[
            r"PCI\VEN_1002&DEV_1638&SUBSYS_380E17AA&REV_C5\4&1",
            r"PCI\VEN_10DE&DEV_1F99&SUBSYS_380E17AA&REV_A1\4&2",
        ]);
        assert!(matches!(
            classify_display_ids(&optimus),
            DisplayMatch::UniqueNvidia(_)
        ));
        let uma = encode(&[r"PCI\VEN_1002&DEV_1638&SUBSYS_380E17AA&REV_C5\4&1"]);
        assert_eq!(classify_display_ids(&uma), DisplayMatch::IntegratedOnly);
        let dual_nv = encode(&[
            r"PCI\VEN_10DE&DEV_25A2&SUBSYS_380E17AA&REV_A1\4&1",
            r"PCI\VEN_10DE&DEV_1F99&SUBSYS_380E17AA&REV_A1\4&2",
        ]);
        assert_eq!(classify_display_ids(&dual_nv), DisplayMatch::Unknown);

        let temps = Temperatures {
            cpu_c: Some(62.0),
            gpu_c: None,
            gpu_standby: false,
            gpu_absent: true,
        };
        assert_eq!(temps.control_c(), Some(62.0));
        assert_eq!(temps.paired_c(), Some(62.0));
    }
}
