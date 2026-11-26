use crate::{
    guard::Guard,
    hardware::{Hardware, Reading, MAX_RPM, MIN_RPM},
    sensors::{SensorMonitor, Temperatures},
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Automatic,
    Manual,
    Curve,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Point {
    pub temp: i32,
    pub rpm: [u32; 2],
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Settings {
    pub manual: [u32; 2],
    pub curve: Vec<Point>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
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
                    temp: 90,
                    rpm: [6800, 6900],
                },
            ],
        }
    }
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

fn valid_curve(points: &[Point]) -> Result<(), String> {
    if !(2..=12).contains(&points.len()) {
        return Err("温控曲线需要 2–12 个点".into());
    }
    for point in points {
        valid_targets(point.rpm)?;
        if !(20..=100).contains(&point.temp) {
            return Err("曲线温度须在 20–100 °C 之间".into());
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

enum Control {
    Automatic,
    Manual([u32; 2]),
    Curve(Vec<Point>),
}

pub struct Controller {
    hw: Option<Hardware>,
    guard: Option<Guard>,
    monitor: SensorMonitor,
    control: Control,
    slow_since: [Option<Instant>; 2],
    pub mode: Mode,
    pub status: String,
    pub reading: Option<Reading>,
    pub temps: Temperatures,
    pub applied: [u32; 2],
}

impl Controller {
    pub fn new() -> Self {
        let mut controller = Self {
            hw: None,
            guard: None,
            monitor: SensorMonitor::start(),
            control: Control::Automatic,
            slow_since: [None; 2],
            mode: Mode::Automatic,
            status: "正在连接本机风扇".into(),
            reading: None,
            temps: Temperatures::default(),
            applied: [0; 2],
        };
        controller.tick();
        controller
    }

    fn refresh(&mut self) -> Result<Reading, String> {
        self.temps = self.monitor.latest();
        let result = (|| {
            if self.hw.is_none() {
                self.hw = Some(Hardware::open()?)
            }
            self.hw.as_ref().unwrap().read()
        })();
        self.reading = result.as_ref().ok().copied();
        if result.is_err() {
            self.hw = None;
        }
        result
    }

    fn safe_temperature(&self) -> Result<f32, String> {
        let temperature = self.temps.control_c().ok_or("CPU 或 GPU 温度暂时不可用")?;
        if self.temps.cpu_c.unwrap() >= 90. || self.temps.gpu_c.unwrap() >= 85. {
            return Err("达到保护温度（CPU 90 °C 或 GPU 85 °C）".into());
        }
        Ok(temperature)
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
            guard.ping()?;
        }
        self.applied = target;
        Ok(())
    }

    pub fn tick(&mut self) {
        let checked = self.refresh().and_then(|reading| {
            if matches!(self.control, Control::Automatic) {
                if self.status == "正在连接本机风扇" || self.status.starts_with("连接失败")
                {
                    self.status = if reading.manual {
                        "检测到外部手动控制".into()
                    } else {
                        "固件自动调速".into()
                    };
                }
                return Ok(());
            }
            let temperature = self.safe_temperature()?;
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
            let desired = match &self.control {
                Control::Manual(rpm) => *rpm,
                Control::Curve(points) => target_at(points, temperature),
                Control::Automatic => unreachable!(),
            };
            self.write(desired, reading)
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
        let temperature = self.safe_temperature()?;
        let (mode, desired, status) = match &control {
            Control::Manual(rpm) => (Mode::Manual, *rpm, "正在按两路手动目标调速"),
            Control::Curve(points) => (
                Mode::Curve,
                target_at(points, temperature),
                "正在按温控曲线调速",
            ),
            Control::Automatic => unreachable!(),
        };
        if let Err(error) = self.write(desired, reading) {
            if self.mode != Mode::Automatic {
                self.stop_after_error(&error);
            } else {
                // The worker alone knows whether a failed first SET reached the EC.
                drop(self.guard.take());
            }
            return Err(error);
        }
        self.control = control;
        self.mode = mode;
        self.status = status.into();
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
        let result = self.release();
        self.status = match &result {
            Ok(()) => "已恢复固件自动调速".into(),
            Err(error) => format!("无法确认自动调速：{error}"),
        };
        result
    }

    fn settings_path() -> Result<PathBuf, String> {
        let base = std::env::var_os("LOCALAPPDATA").ok_or("无法定位本地应用数据目录")?;
        Ok(PathBuf::from(base)
            .join("XiaoXinFanControl")
            .join("settings.json"))
    }

    pub fn save(settings: &Settings) -> Result<(), String> {
        valid_targets(settings.manual)?;
        valid_curve(&settings.curve)?;
        let path = Self::settings_path()?;
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
        let result = fs::write(&temporary, bytes).and_then(|_| fs::rename(&temporary, &path));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|e| format!("保存失败：{e}"))
    }
    pub fn load() -> Result<Settings, String> {
        let bytes = match fs::read(Self::settings_path()?) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
            Err(err) => return Err(format!("读取配置失败：{err}")),
        };
        let settings: Settings =
            serde_json::from_slice(&bytes).map_err(|e| format!("配置格式错误：{e}"))?;
        valid_targets(settings.manual)?;
        valid_curve(&settings.curve)?;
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
}
