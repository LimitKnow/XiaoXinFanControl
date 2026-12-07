use crate::{
    guard::Guard,
    hardware::{Hardware, NamedMutex, Reading, MAX_RPM, MIN_RPM},
    sensors::{SensorMonitor, Temperatures},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Automatic,
    Manual,
    Curve,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Point {
    pub temp: i32,
    pub rpm: [u32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Profile {
    pub name: String,
    pub manual: [u32; 2],
    pub curve: Vec<Point>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Settings {
    pub manual: [u32; 2],
    pub curve: Vec<Point>,
    #[serde(default)]
    pub resume_on_launch: bool,
    #[serde(default)]
    pub last_mode: Mode,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub active_profile: usize,
}

impl Settings {
    pub fn builtin_profiles() -> Vec<Profile> {
        vec![
            Profile {
                name: "静音".into(),
                manual: [2600, 2600],
                curve: vec![
                    Point {
                        temp: 45,
                        rpm: [2200, 2200],
                    },
                    Point {
                        temp: 60,
                        rpm: [2700, 2700],
                    },
                    Point {
                        temp: 72,
                        rpm: [3600, 3600],
                    },
                    Point {
                        temp: 82,
                        rpm: [4900, 5000],
                    },
                    Point {
                        temp: 88,
                        rpm: [6200, 6300],
                    },
                ],
            },
            Profile {
                name: "均衡".into(),
                manual: [3500, 3700],
                curve: vec![
                    Point {
                        temp: 40,
                        rpm: [2700, 2600],
                    },
                    Point {
                        temp: 55,
                        rpm: [3300, 3300],
                    },
                    Point {
                        temp: 68,
                        rpm: [4400, 4500],
                    },
                    Point {
                        temp: 80,
                        rpm: [5800, 5900],
                    },
                    Point {
                        temp: 88,
                        rpm: [6800, 6900],
                    },
                ],
            },
            Profile {
                name: "强冷".into(),
                manual: [5200, 5400],
                curve: vec![
                    Point {
                        temp: 35,
                        rpm: [3200, 3200],
                    },
                    Point {
                        temp: 50,
                        rpm: [4200, 4300],
                    },
                    Point {
                        temp: 65,
                        rpm: [5400, 5500],
                    },
                    Point {
                        temp: 76,
                        rpm: [6500, 6600],
                    },
                    Point {
                        temp: 85,
                        rpm: [7300, 7300],
                    },
                ],
            },
        ]
    }

    pub fn ensure_profiles(&mut self) {
        if self.profiles.is_empty() {
            let mut profiles = Self::builtin_profiles();
            if let Some(index) = profiles
                .iter()
                .position(|profile| profile.manual == self.manual && profile.curve == self.curve)
            {
                self.profiles = profiles;
                self.active_profile = index;
            } else {
                profiles.insert(
                    0,
                    Profile {
                        name: "默认配置".into(),
                        manual: self.manual,
                        curve: self.curve.clone(),
                    },
                );
                self.profiles = profiles;
                self.active_profile = 0;
            }
        }
        if self.active_profile >= self.profiles.len() {
            self.active_profile = 0;
        }
        for (index, profile) in self.profiles.iter_mut().enumerate() {
            if profile.name.trim().is_empty() {
                profile.name = format!("预设 {}", index + 1);
            }
        }
        let active = &self.profiles[self.active_profile];
        self.manual = active.manual;
        self.curve = active.curve.clone();
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn sync_active_profile(&mut self) {
        if self.profiles.is_empty() {
            self.ensure_profiles();
        }
        if self.active_profile >= self.profiles.len() {
            self.active_profile = 0;
        }
        if let Some(profile) = self.profiles.get_mut(self.active_profile) {
            profile.manual = self.manual;
            profile.curve = self.curve.clone();
        }
    }

    pub fn select_profile(&mut self, index: usize) -> bool {
        let Some(profile) = self.profiles.get(index) else {
            return false;
        };
        self.active_profile = index;
        self.manual = profile.manual;
        self.curve = profile.curve.clone();
        true
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn has_unsaved_tuning(&self, saved: &Self) -> bool {
        self.manual != saved.manual
            || self.curve != saved.curve
            || self.profiles != saved.profiles
            || self.active_profile != saved.active_profile
    }
}

impl Default for Settings {
    fn default() -> Self {
        let profiles = Self::builtin_profiles();
        let active_profile = 1;
        let active = &profiles[active_profile];
        Self {
            manual: active.manual,
            curve: active.curve.clone(),
            resume_on_launch: false,
            last_mode: Mode::Automatic,
            profiles,
            active_profile,
        }
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let serial = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_extension(format!("{}.{serial}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn valid_targets(rpm: [u32; 2]) -> Result<(), String> {
    if rpm
        .iter()
        .any(|n| !(MIN_RPM..=MAX_RPM).contains(n) || n % 100 != 0)
    {
        return Err(format!(
            "两路转速均须为 {MIN_RPM}–{MAX_RPM} RPM，步进 100 RPM"
        ));
    }
    Ok(())
}

pub const MAX_CURVE_TEMP: i32 = 89;
const CPU_BOOST_TEMP: f32 = 90.;
const GPU_BOOST_TEMP: f32 = 85.;
const HOLDING_STATUS: &str = "温度读数暂缺，保持当前转速目标";

fn valid_curve(points: &[Point]) -> Result<(), String> {
    validate_curve_range(points, MAX_CURVE_TEMP)
}

fn validate_curve_range(points: &[Point], maximum: i32) -> Result<(), String> {
    if !(2..=12).contains(&points.len()) {
        return Err("温控曲线需要 2–12 个点".into());
    }
    for point in points {
        valid_targets(point.rpm)?;
        if !(20..=maximum).contains(&point.temp) {
            return Err(format!("曲线温度须在 20–{maximum} °C 之间"));
        }
    }
    for pair in points.windows(2) {
        let [first, second] = [pair[0], pair[1]];
        if first.temp >= second.temp || (0..2).any(|i| first.rpm[i] > second.rpm[i]) {
            return Err("温度须严格递增，两路转速均须保持不变或上升".into());
        }
    }
    Ok(())
}

fn target_at(points: &[Point], temperature: f32) -> [u32; 2] {
    if temperature <= points[0].temp as f32 {
        return points[0].rpm;
    }
    for segment in points.windows(2) {
        let [a, b] = [segment[0], segment[1]];
        if temperature <= b.temp as f32 {
            let fraction = (temperature - a.temp as f32) / (b.temp - a.temp) as f32;
            return std::array::from_fn(|i| {
                let rpm = a.rpm[i] as f32 + fraction * (b.rpm[i] - a.rpm[i]) as f32;
                (rpm / 100.).round() as u32 * 100
            });
        }
    }
    points[points.len() - 1].rpm
}

// Versions through 1.1.x accepted points through 100 °C. Crop only the
// unreachable part, sampling the old line at the new endpoint.
fn migrate_curve(points: &mut Vec<Point>) -> Result<(), String> {
    validate_curve_range(points, 100)?;
    if points.last().is_some_and(|p| p.temp > MAX_CURVE_TEMP) {
        let end_rpm = target_at(points, MAX_CURVE_TEMP as f32);
        points.retain(|p| p.temp < MAX_CURVE_TEMP);
        if points.is_empty() {
            points.push(Point {
                temp: 20,
                rpm: end_rpm,
            });
        }
        points.push(Point {
            temp: MAX_CURVE_TEMP,
            rpm: end_rpm,
        });
    }
    valid_curve(points)
}

#[derive(Default)]
struct CurveResponse {
    held: Option<f32>,
    falling_since: Option<Instant>,
}

impl CurveResponse {
    fn temperature(&mut self, sample: Option<f32>, now: Instant) -> Option<f32> {
        let Some(sample) = sample else {
            self.falling_since = None;
            return None;
        };
        let held = self.held.unwrap_or(sample);
        let next = if sample >= held {
            self.falling_since = None;
            sample
        } else if sample <= held - 2.0 {
            let since = *self.falling_since.get_or_insert(now);
            if now.duration_since(since) >= Duration::from_secs(5) {
                self.falling_since = None;
                sample
            } else {
                held
            }
        } else {
            self.falling_since = None;
            held
        };
        self.held = Some(next);
        Some(next)
    }
}

fn hot(temps: Temperatures) -> bool {
    temps.cpu_c.is_some_and(|t| t >= CPU_BOOST_TEMP)
        || (!temps.gpu_absent && temps.gpu_c.is_some_and(|t| t >= GPU_BOOST_TEMP))
}

#[derive(Default)]
struct ThermalBoost {
    active: bool,
    cool_since: Option<Instant>,
    last_sample: Option<Instant>,
}

impl ThermalBoost {
    fn update(&mut self, temps: Temperatures, now: Instant) -> bool {
        if hot(temps) {
            self.active = true;
            self.cool_since = None;
            self.last_sample = Some(now);
        } else if self.active && self.has_cooled(temps, now) {
            *self = Self::default();
        }
        self.active
    }

    fn has_cooled(&mut self, temps: Temperatures, now: Instant) -> bool {
        if self
            .last_sample
            .replace(now)
            .is_some_and(|previous| now.duration_since(previous) > Duration::from_secs(3))
        {
            self.cool_since = None;
        }
        let cool = temps.cpu_c.is_some_and(|t| t <= CPU_BOOST_TEMP - 5.)
            && (temps.gpu_absent || temps.gpu_c.is_some_and(|t| t <= GPU_BOOST_TEMP - 5.));
        if !cool {
            self.cool_since = None;
            return false;
        }
        now.duration_since(*self.cool_since.get_or_insert(now)) >= Duration::from_secs(20)
    }
}

enum Control {
    Automatic,
    Manual([u32; 2]),
    Curve(Vec<Point>),
}

impl Control {
    fn target(&self, temperature: Option<f32>, boosting: bool, applied: [u32; 2]) -> [u32; 2] {
        if boosting {
            return [MAX_RPM; 2];
        }
        let Some(temperature) = temperature else {
            return applied;
        };
        match self {
            Self::Manual(rpm) => *rpm,
            Self::Curve(points) => target_at(points, temperature),
            Self::Automatic => unreachable!(),
        }
    }
}

fn active_status(mode: Mode, boosting: bool) -> &'static str {
    if boosting {
        return "高温时使用两路最高目标转速，稳定降温后恢复原调速";
    }
    match mode {
        Mode::Manual => "正在按两路手动目标调速",
        Mode::Curve => "正在按温控曲线调速",
        Mode::Automatic => unreachable!(),
    }
}

pub struct Controller {
    hw: Option<Hardware>,
    guard: Option<Guard>,
    monitor: SensorMonitor,
    control: Control,
    slow_since: [Option<Instant>; 2],
    response: CurveResponse,
    thermal_boost: ThermalBoost,
    pub mode: Mode,
    pub status: String,
    pub reading: Option<Reading>,
    pub temps: Temperatures,
    pub applied: [u32; 2],
}

impl Controller {
    pub fn new(monitoring: bool) -> Self {
        Self {
            hw: None,
            guard: None,
            monitor: SensorMonitor::start(monitoring),
            control: Control::Automatic,
            slow_since: [None; 2],
            response: CurveResponse::default(),
            thermal_boost: ThermalBoost::default(),
            mode: Mode::Automatic,
            status: "正在连接本机风扇".into(),
            reading: None,
            temps: Temperatures::default(),
            applied: [0; 2],
        }
    }

    pub fn set_monitoring(&self, monitoring: bool) -> bool {
        self.monitor.set_active(monitoring)
    }

    pub fn wait_for_temperatures(&self) {
        self.wait_for_temperatures_bounded(Duration::from_secs(3));
    }

    pub fn wait_for_temperatures_bounded(&self, timeout: Duration) {
        self.monitor.wait_ready(timeout);
    }

    fn hardware(&mut self) -> Result<&Hardware, String> {
        if self.hw.is_none() {
            self.hw = Some(Hardware::open()?);
        }
        Ok(self.hw.as_ref().expect("open hardware"))
    }

    pub fn sample_tachometers(&mut self) -> Option<[u32; 2]> {
        self.reading = None;
        self.temps = Temperatures::default();
        match self.hardware().and_then(Hardware::read_tachometers) {
            Ok(rpm) => Some(rpm),
            Err(_) => {
                self.hw = None;
                None
            }
        }
    }

    fn refresh(&mut self) -> Result<Reading, String> {
        self.temps = self.monitor.latest();
        let result = match self.guard.as_mut() {
            Some(guard) => guard.read(),
            None => self.hardware().and_then(Hardware::read),
        };
        self.reading = result.as_ref().ok().copied();
        if result.is_err() {
            self.hw = None;
        }
        result
    }

    fn write(&mut self, desired: [u32; 2], reading: Reading) -> Result<(), String> {
        let was_active = self.mode != Mode::Automatic;
        if was_active != reading.manual {
            return Err(if was_active {
                "固件已接回风扇控制".into()
            } else {
                "检测到其他程序或上次会话的手动控制，请先点击恢复自动".into()
            });
        }
        let target = std::array::from_fn(|i| desired[i].max(reading.firmware[i]));
        valid_targets(target)?;
        let guard = match self.guard.as_mut() {
            Some(guard) => guard,
            None => self.guard.insert(Guard::start()?),
        };
        if !was_active || self.applied != target {
            guard.set(target)?;
        } else {
            guard.confirm_cycle();
        }
        self.hw = None; // The guard now owns the single active EC handle.
        self.applied = target;
        Ok(())
    }

    pub fn tick(&mut self) {
        let checked = self.refresh().and_then(|reading| {
            if matches!(self.control, Control::Automatic) {
                if self.status == "正在连接本机风扇" || self.status.starts_with("连接失败")
                {
                    self.status = if reading.read_only {
                        "只读监控（当前 BIOS 未验证）".into()
                    } else if reading.manual {
                        "检测到外部手动控制".into()
                    } else {
                        "固件自动调速".into()
                    };
                }
                return Ok(());
            }
            let now = Instant::now();
            let was_boosting = self.thermal_boost.active;
            let boosting = self.thermal_boost.update(self.temps, now);
            for (i, speed) in reading.rpm.into_iter().enumerate() {
                if speed < self.applied[i] * 65 / 100 {
                    if self.slow_since[i]
                        .get_or_insert_with(Instant::now)
                        .elapsed()
                        >= Duration::from_secs(4)
                    {
                        return Err(format!("风扇 {} 实测转速持续低于目标", i + 1));
                    }
                } else {
                    self.slow_since[i] = None;
                }
            }
            let filtered = self.response.temperature(self.temps.paired_c(), now);
            self.write(
                self.control.target(filtered, boosting, self.applied),
                reading,
            )?;
            if filtered.is_none() && !boosting {
                if self.status != HOLDING_STATUS {
                    self.status = HOLDING_STATUS.into();
                }
            } else if was_boosting != boosting || self.status == HOLDING_STATUS {
                self.status = active_status(self.mode, boosting).into();
            }
            Ok(())
        });
        if let Err(error) = checked {
            if self.mode == Mode::Automatic {
                self.status = format!("连接失败：{error}");
            } else {
                self.stop_after_error(&error);
            }
        }
    }

    fn apply(&mut self, control: Control) -> Result<(), String> {
        let reading = self.refresh()?;
        if reading.read_only {
            return Err("当前 BIOS 版本尚未经过调速验证，仅支持只读监控".into());
        }
        let temperature = self.temps.control_c().ok_or("CPU 或 GPU 温度暂时不可用")?;
        let boosting = self.thermal_boost.update(self.temps, Instant::now());
        let mode = match &control {
            Control::Manual(_) => Mode::Manual,
            Control::Curve(_) => Mode::Curve,
            Control::Automatic => unreachable!(),
        };
        if let Err(error) = self.write(
            control.target(Some(temperature), boosting, self.applied),
            reading,
        ) {
            if self.mode != Mode::Automatic {
                self.stop_after_error(&error);
            } else {
                // The worker alone knows whether a failed first SET reached the EC.
                drop(self.guard.take());
                self.thermal_boost = ThermalBoost::default();
            }
            return Err(error);
        }
        self.response = CurveResponse {
            held: Some(temperature),
            falling_since: None,
        };
        self.slow_since = [None; 2];
        self.control = control;
        self.mode = mode;
        self.status = active_status(mode, boosting).into();
        Ok(())
    }

    pub fn apply_manual(&mut self, rpm: [u32; 2]) -> Result<(), String> {
        valid_targets(rpm)?;
        self.apply(Control::Manual(rpm))
    }
    pub fn apply_curve(&mut self, curve: &[Point]) -> Result<(), String> {
        valid_curve(curve)?;
        self.apply(Control::Curve(curve.to_vec()))
    }

    fn release(&mut self) -> Result<(), String> {
        self.thermal_boost = ThermalBoost::default();
        self.response = CurveResponse::default();
        self.control = Control::Automatic;
        self.mode = Mode::Automatic;
        self.applied = [0; 2];
        self.slow_since = [None; 2];
        if let Some(mut guard) = self.guard.take() {
            let _ = guard.automatic();
            // If the explicit request failed, EOF still triggers worker recovery.
            drop(guard);
            if self.refresh().is_ok_and(|reading| !reading.manual) {
                return Ok(());
            }
        }
        if self.refresh().is_ok_and(|reading| !reading.manual) {
            return Ok(());
        }
        let mut guard = Guard::start()?;
        guard.automatic()?;
        if self.refresh()?.manual {
            return Err("回读仍显示手动模式".into());
        }
        Ok(())
    }

    fn stop_after_error(&mut self, error: &str) {
        self.status = match self.release() {
            Ok(()) => format!("{error}，已恢复固件自动调速"),
            Err(restore) => format!("{error}，无法确认自动调速：{restore}"),
        };
    }

    pub fn automatic(&mut self) -> Result<(), String> {
        if self.guard.is_none() && self.refresh().is_ok_and(|reading| reading.read_only) {
            return Err("当前 BIOS 版本尚未经过调速验证，仅支持只读监控".into());
        }
        let result = self.release();
        self.status = match &result {
            Ok(()) => "已恢复固件自动调速".into(),
            Err(error) => format!("无法确认自动调速：{error}"),
        };
        result
    }

    pub(crate) fn suspend(&mut self) -> Option<crate::engine::Request> {
        let active = match &self.control {
            Control::Automatic => return None,
            Control::Manual(rpm) => crate::engine::Request::Manual(*rpm),
            Control::Curve(points) => crate::engine::Request::Curve(points.clone()),
        };
        self.status = match self.release() {
            Ok(()) => "系统休眠中，已暂交固件自动调速".into(),
            Err(error) => format!("系统休眠前恢复自动失败：{error}"),
        };
        Some(active)
    }

    fn settings_path() -> Result<PathBuf, String> {
        let base = std::env::var_os("LOCALAPPDATA").ok_or("无法定位本地应用数据目录")?;
        Ok(PathBuf::from(base)
            .join("XiaoXinFanControl")
            .join("settings.json"))
    }

    #[cfg(feature = "gui")]
    pub fn save_user_settings(settings: &Settings) -> Result<(), String> {
        let mutex = NamedMutex::open(r"Local\XiaoXinFanControl_Settings_v1")?;
        let _lock = mutex.lock()?;
        let mut updated = settings.clone();
        if updated.profiles.is_empty() {
            updated.ensure_profiles();
        } else {
            updated.sync_active_profile();
        }
        updated.last_mode = Self::load().map_or(Mode::Automatic, |stored| stored.last_mode);
        Self::write_settings(&updated)
    }

    pub fn select_profile(index: usize) -> Result<Settings, String> {
        let mutex = NamedMutex::open(r"Local\XiaoXinFanControl_Settings_v1")?;
        let _lock = mutex.lock()?;
        let mut settings = Self::load()?;
        if !settings.select_profile(index) {
            return Err("所选调速预设不存在".into());
        }
        Self::write_settings(&settings)?;
        Ok(settings)
    }

    pub fn record_last_mode(mode: Mode) -> Result<(), String> {
        let mutex = NamedMutex::open(r"Local\XiaoXinFanControl_Settings_v1")?;
        let _lock = mutex.lock()?;
        let mut settings = Self::load()?;
        if settings.last_mode == mode {
            return Ok(());
        }
        settings.last_mode = mode;
        Self::write_settings(&settings)
    }

    fn write_settings(settings: &Settings) -> Result<(), String> {
        valid_targets(settings.manual)?;
        valid_curve(&settings.curve)?;
        for profile in &settings.profiles {
            valid_targets(profile.manual)?;
            valid_curve(&profile.curve)?;
        }
        let path = Self::settings_path()?;
        let bytes = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
        write_atomic(&path, &bytes).map_err(|e| format!("保存失败：{e}"))
    }
    pub fn load() -> Result<Settings, String> {
        let bytes = match fs::read(Self::settings_path()?) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
            Err(err) => return Err(format!("读取配置失败：{err}")),
        };
        let mut settings: Settings =
            serde_json::from_slice(&bytes).map_err(|e| format!("配置格式错误：{e}"))?;
        valid_targets(settings.manual)?;
        migrate_curve(&mut settings.curve)?;
        for profile in &mut settings.profiles {
            valid_targets(profile.manual)?;
            migrate_curve(&mut profile.curve)?;
        }
        settings.ensure_profiles();
        Ok(settings)
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // Never touch another program's manual mode on an ordinary window close.
        if let Some(guard) = self.guard.take() {
            drop(guard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_interpolates_both_fans_and_clamps() {
        let points = [
            Point {
                temp: 40,
                rpm: [2000, 2400],
            },
            Point {
                temp: 60,
                rpm: [3800, 4400],
            },
        ];
        assert!(valid_curve(&points).is_ok());
        assert_eq!(target_at(&points, 30.), [2000, 2400]);
        assert_eq!(target_at(&points, 49.), [2800, 3300]);
        assert_eq!(target_at(&points, 70.), [3800, 4400]);
    }

    #[test]
    fn curve_rises_immediately_and_filters_brief_or_small_decreases() {
        let start = Instant::now();
        let t = |seconds| start + Duration::from_secs(seconds);
        let mut filter = CurveResponse::default();
        assert_eq!(filter.temperature(Some(60.), t(0)), Some(60.));
        assert_eq!(filter.temperature(Some(67.), t(1)), Some(67.));
        assert_eq!(filter.temperature(Some(66.), t(2)), Some(67.));
        assert_eq!(filter.temperature(Some(64.), t(3)), Some(67.));
        assert_eq!(filter.temperature(Some(66.), t(5)), Some(67.));
        assert_eq!(filter.temperature(Some(63.), t(8)), Some(67.));
        assert_eq!(filter.temperature(None, t(12)), None);
        assert_eq!(filter.temperature(Some(63.), t(13)), Some(67.));
        assert_eq!(filter.temperature(Some(63.), t(18)), Some(63.));
        assert_eq!(filter.temperature(Some(70.), t(19)), Some(70.));
    }

    #[test]
    fn legacy_curve_and_settings_keep_reachable_targets_and_default_to_no_resume() {
        let raw = r#"{"manual":[3500,3700],"curve":[{"temp":80,"rpm":[4500,5000]},{"temp":95,"rpm":[6000,6500]}]}"#;
        let mut old: Settings = serde_json::from_str(raw).unwrap();
        assert!(!old.resume_on_launch);
        assert_eq!(old.last_mode, Mode::Automatic);
        let original = old.curve.clone();
        migrate_curve(&mut old.curve).unwrap();
        assert_eq!(old.curve.last().unwrap().temp, MAX_CURVE_TEMP);
        assert_eq!(target_at(&old.curve, 89.), target_at(&original, 89.));
        assert_eq!(target_at(&old.curve, 83.), target_at(&original, 83.));
        let mut high = vec![
            Point {
                temp: 95,
                rpm: [4500, 5000],
            },
            Point {
                temp: 100,
                rpm: [5000, 6000],
            },
        ];
        migrate_curve(&mut high).unwrap();
        assert_eq!(target_at(&high, 82.), [4500, 5000]);
    }

    #[test]
    fn hot_targets_stay_at_max_until_uninterrupted_cooling() {
        let temps = |cpu, gpu| Temperatures {
            cpu_c: Some(cpu),
            gpu_c: Some(gpu),
            gpu_standby: false,
            gpu_absent: false,
        };
        let manual = Control::Manual([3500, 3700]);
        let curve = Control::Curve(Settings::default().curve);
        let mut boost = ThermalBoost::default();
        let start = Instant::now();
        let t = |seconds| start + Duration::from_secs(seconds);
        let applied = [4000, 4200];
        assert!(!boost.update(temps(89.9, 84.9), t(0)));
        for (time, hot_temps) in [(1, temps(90., 60.)), (2, temps(70., 85.))] {
            let boosting = boost.update(hot_temps, t(time));
            assert_eq!(
                manual.target(hot_temps.paired_c(), boosting, applied),
                [MAX_RPM; 2]
            );
            assert_eq!(
                curve.target(hot_temps.paired_c(), boosting, applied),
                [MAX_RPM; 2]
            );
        }
        assert!(boost.update(temps(84., 79.), t(3)));
        assert!(boost.update(temps(84., 79.), t(30))); // sleep or polling delay
        for i in 31..40 {
            assert!(boost.update(temps(84., 79.), t(i)));
        }
        assert!(boost.update(temps(84., 82.), t(40))); // recovery hysteresis
        for i in 41..61 {
            assert!(boost.update(temps(84., 79.), t(i)));
        }
        let boosting = boost.update(temps(84., 79.), t(61));
        assert_eq!(manual.target(Some(84.), boosting, applied), [3500, 3700]);
        assert_eq!(curve.target(Some(84.), boosting, applied), [6300, 6400]);
    }

    #[test]
    fn missing_temperatures_hold_both_targets_until_readings_resume() {
        let manual = Control::Manual([3500, 3700]);
        let curve = Control::Curve(Settings::default().curve);
        let now = Instant::now();
        let applied = [3800, 4200];
        let mut boost = ThermalBoost::default();
        for (cpu_c, gpu_c, gpu_standby) in [
            (None, Some(65.), false),
            (Some(55.), None, false),
            (Some(55.), None, true),
            (None, None, false),
        ] {
            let temps = Temperatures {
                cpu_c,
                gpu_c,
                gpu_standby,
                gpu_absent: false,
            };
            let boosting = boost.update(temps, now);
            assert_eq!(manual.target(temps.paired_c(), boosting, applied), applied);
            assert_eq!(curve.target(temps.paired_c(), boosting, applied), applied);
        }
        let temps = Temperatures {
            cpu_c: Some(55.),
            gpu_c: Some(60.),
            ..Default::default()
        };
        let boosting = boost.update(temps, now);
        assert_eq!(
            manual.target(temps.paired_c(), boosting, applied),
            [3500, 3700]
        );
        assert_eq!(
            curve.target(temps.paired_c(), boosting, applied),
            [3700, 3800]
        );
    }

    #[test]
    fn missing_temperature_keeps_confirmed_thermal_boost_active() {
        let mut boost = ThermalBoost::default();
        let manual = Control::Manual([3500, 3700]);
        let start = Instant::now();
        let t = |seconds| start + Duration::from_secs(seconds);
        let hot = Temperatures {
            cpu_c: Some(92.),
            ..Default::default()
        };
        assert_eq!(
            manual.target(hot.paired_c(), boost.update(hot, t(0)), [3500, 3700]),
            [MAX_RPM; 2]
        );
        let cool = Temperatures {
            cpu_c: Some(84.),
            gpu_c: Some(79.),
            ..Default::default()
        };
        for i in 1..21 {
            assert!(boost.update(cool, t(i)));
        }
        let standby = Temperatures {
            gpu_c: None,
            gpu_standby: true,
            ..cool
        };
        assert!(boost.update(standby, t(21)));
        for i in 22..42 {
            assert!(boost.update(cool, t(i)));
        }
        assert!(!boost.update(cool, t(42)));
    }

    #[test]
    fn curve_rejects_unordered_and_unsafe_points() {
        let mut points = Settings::default().curve;
        points[2].temp = points[1].temp;
        assert!(valid_curve(&points).is_err());
        points[2].temp += 1;
        points[2].rpm[1] = 2000;
        assert!(valid_curve(&points).is_err());
        assert!(valid_targets([0, 7300]).is_err());
        assert!(valid_targets([2201, 4000]).is_err());
    }

    #[test]
    fn uma_gpu_absent_boost_cools_on_cpu_alone() {
        let mut boost = ThermalBoost::default();
        let start = Instant::now();
        let t = |seconds| start + Duration::from_secs(seconds);
        let hot = Temperatures {
            cpu_c: Some(91.0),
            gpu_c: None,
            gpu_standby: false,
            gpu_absent: true,
        };
        assert!(boost.update(hot, t(0)));
        let warm = Temperatures {
            cpu_c: Some(86.0),
            ..hot
        };
        assert!(boost.update(warm, t(1)));
        let cool = Temperatures {
            cpu_c: Some(85.0),
            ..hot
        };
        for sec in 2..22 {
            assert!(boost.update(cool, t(sec)));
        }
        assert!(!boost.update(cool, t(22)));
    }

    #[test]
    fn profiles_migrate_legacy_settings_and_detect_unsaved_tuning() {
        let builtin = Settings::builtin_profiles();
        assert_eq!(builtin.len(), 3);
        for profile in &builtin {
            assert!(valid_targets(profile.manual).is_ok());
            assert!(valid_curve(&profile.curve).is_ok());
        }

        // Legacy JSON with customized manual target migrates losslessly as active profile.
        let raw = r#"{"manual":[4100,4300],"curve":[{"temp":45,"rpm":[2600,2600]},{"temp":80,"rpm":[5600,5800]}]}"#;
        let mut legacy: Settings = serde_json::from_str(raw).unwrap();
        legacy.ensure_profiles();
        assert_eq!(legacy.profiles.len(), 4);
        assert_eq!(legacy.active_profile, 0);
        assert_eq!(legacy.manual, [4100, 4300]);

        let saved = legacy.clone();
        assert!(!legacy.has_unsaved_tuning(&saved));

        // Selecting another profile updates top-level manual/curve and marks dirty.
        assert!(legacy.select_profile(1));
        assert_eq!(legacy.manual, builtin[0].manual);
        assert!(legacy.has_unsaved_tuning(&saved));
        assert!(!legacy.select_profile(99));

        // Sync writes top-level edits back into active profile.
        legacy.manual = [3000, 3100];
        legacy.sync_active_profile();
        assert_eq!(legacy.profiles[1].manual, [3000, 3100]);

        // resume_on_launch / last_mode alone do not trigger unsaved tuning warning.
        let mut launch_only = saved.clone();
        launch_only.resume_on_launch = !saved.resume_on_launch;
        launch_only.last_mode = Mode::Curve;
        assert!(!launch_only.has_unsaved_tuning(&saved));
    }

    #[test]
    fn write_atomic_creates_and_replaces_file_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "xiaoxin-atomic-test-{}",
            std::process::id()
        ));
        let path = dir.join("settings.json");
        write_atomic(&path, br#"{"v":1}"#).unwrap();
        assert_eq!(fs::read(&path).unwrap(), br#"{"v":1}"#);
        write_atomic(&path, br#"{"v":2}"#).unwrap();
        assert_eq!(fs::read(&path).unwrap(), br#"{"v":2}"#);
        let _ = fs::remove_dir_all(&dir);
    }
}
