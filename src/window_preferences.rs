use crate::{control::write_atomic, hardware::NamedMutex};
use serde::{Deserialize, Serialize};
use std::{
    ffi::c_void,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    ptr,
};

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        key: isize,
        subkey: *const u16,
        name: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        bytes: *mut u32,
    ) -> i32;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn is_dark(self) -> bool {
        match self {
            Self::System => system_prefers_dark(),
            Self::Light => false,
            Self::Dark => true,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }
}

fn system_prefers_dark() -> bool {
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
    let subkey: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
        .encode_utf16()
        .chain([0])
        .collect();
    let name: Vec<u16> = "AppsUseLightTheme".encode_utf16().chain([0]).collect();
    let mut value: u32 = 1;
    let mut size = std::mem::size_of_val(&value) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            ptr::addr_of_mut!(value).cast(),
            &mut size,
        )
    };
    status == 0 && size == std::mem::size_of_val(&value) as u32 && value == 0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct WindowPreferences {
    pub minimize_to_tray: bool,
    pub theme: ThemeMode,
}

impl WindowPreferences {
    pub fn load() -> Result<Self, String> {
        Self::read(&preferences_path()?)
    }

    pub fn save(self) -> Result<(), String> {
        let mutex = NamedMutex::open(r"Local\XiaoXinFanControl_Window_v1")?;
        let _lock = mutex.lock()?;
        self.write(&preferences_path()?)
    }

    fn read(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|err| format!("窗口设置格式错误：{err}"))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("无法读取窗口设置：{err}")),
        }
    }

    fn write(self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self).map_err(|err| err.to_string())?;
        write_atomic(path, &bytes).map_err(|err| format!("无法保存窗口设置：{err}"))
    }
}

fn preferences_path() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or("无法定位本地应用数据目录")?;
    Ok(PathBuf::from(base)
        .join("XiaoXinFanControl")
        .join("window.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_settings_default_to_taskbar_and_system_theme_and_changes_persist() {
        let dir = std::env::temp_dir().join(format!("xiaoxin-window-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("window.json");

        let initial = WindowPreferences::read(&path).unwrap();
        assert_eq!(
            initial,
            WindowPreferences {
                minimize_to_tray: false,
                theme: ThemeMode::System,
            }
        );

        let dark_tray = WindowPreferences {
            minimize_to_tray: true,
            theme: ThemeMode::Dark,
        };
        dark_tray.write(&path).unwrap();
        assert_eq!(WindowPreferences::read(&path).unwrap(), dark_tray);

        let light_taskbar = WindowPreferences {
            minimize_to_tray: false,
            theme: ThemeMode::Light,
        };
        light_taskbar.write(&path).unwrap();
        assert_eq!(WindowPreferences::read(&path).unwrap(), light_taskbar);

        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("window.json")]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn legacy_window_json_without_theme_defaults_to_system() {
        let parsed: WindowPreferences =
            serde_json::from_str(r#"{"minimize_to_tray":true}"#).unwrap();
        assert_eq!(
            parsed,
            WindowPreferences {
                minimize_to_tray: true,
                theme: ThemeMode::System,
            }
        );

        let empty: WindowPreferences = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, WindowPreferences::default());
        assert!(!ThemeMode::Light.is_dark());
        assert!(ThemeMode::Dark.is_dark());
    }

    #[test]
    fn window_preferences_mutex_can_be_opened_and_locked() {
        let mutex = NamedMutex::open(r"Local\XiaoXinFanControl_Window_v1").unwrap();
        let _lock = mutex.lock().unwrap();
    }
}
