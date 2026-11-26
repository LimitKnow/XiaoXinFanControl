use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct WindowPreferences {
    pub minimize_to_tray: bool,
}

impl WindowPreferences {
    pub fn load() -> Result<Self, String> {
        Self::read(&preferences_path()?)
    }

    pub fn save(self) -> Result<(), String> {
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
        let parent = path.parent().ok_or("找不到窗口设置目录")?;
        fs::create_dir_all(parent).map_err(|err| format!("无法创建窗口设置目录：{err}"))?;
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(&self).map_err(|err| err.to_string())?;
        let result = fs::write(&temporary, bytes).and_then(|_| fs::rename(&temporary, path));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|err| format!("无法保存窗口设置：{err}"))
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
    fn missing_settings_default_to_taskbar_and_changes_persist() {
        let temp = std::env::temp_dir();
        let path = temp.join(format!("xiaoxin-window-test-{}.json", std::process::id()));
        assert!(!WindowPreferences::read(&path).unwrap().minimize_to_tray);
        WindowPreferences {
            minimize_to_tray: true,
        }
        .write(&path)
        .unwrap();
        assert!(WindowPreferences::read(&path).unwrap().minimize_to_tray);
        WindowPreferences {
            minimize_to_tray: false,
        }
        .write(&path)
        .unwrap();
        assert!(!WindowPreferences::read(&path).unwrap().minimize_to_tray);
        fs::remove_file(path).unwrap();
    }
}
