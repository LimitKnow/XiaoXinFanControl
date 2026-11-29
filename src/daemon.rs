use crate::{
    control::{Controller, Mode},
    engine::{self, Engine},
    ipc,
    tray::{self, Instance, TrayCommand},
};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

fn companion(install_name: &str, cargo_name: &str) -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(|err| err.to_string())?;
    let cargo_build = current.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("xiaoxin-fan.exe")
            || name.eq_ignore_ascii_case("xiaoxin-fan-daemon.exe")
    });
    let adjacent = current.with_file_name(if cargo_build {
        cargo_name
    } else {
        install_name
    });
    let metadata = fs::symlink_metadata(&adjacent)
        .map_err(|err| format!("找不到配套程序 {}：{err}", adjacent.display()))?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("配套程序必须是同一安装目录内的普通文件".into());
    }
    Ok(adjacent)
}

fn spawn(path: &PathBuf) -> Command {
    let mut command = Command::new(path);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(feature = "gui")]
pub fn launch(tray_only: bool) -> Result<(), String> {
    let path = companion("XiaoXinFanControlDaemon.exe", "xiaoxin-fan-daemon.exe")?;
    spawn(&path)
        .arg(if tray_only { "--tray" } else { "--open-panel" })
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("无法启动风扇后台：{err}"))
}

pub fn run(tray_only: bool) -> Result<(), String> {
    let Some(instance) = Instance::acquire(tray_only)? else {
        return Ok(());
    };
    let panel_path = companion("XiaoXinFanControl.exe", "xiaoxin-fan.exe")?;
    let engine = Engine::new()?;
    let handle = engine.handle();
    let messages = handle.clone();
    let server = ipc::Server::start(move |request| messages.respond(request))
        .map_err(|err| format!("无法建立面板通信：{err}"))?;
    let mut panel = PanelProcess {
        path: panel_path,
        child: None,
    };
    let result = instance.run_tray(!tray_only, |command| {
        let mode = match command {
            TrayCommand::Open => return panel.open(),
            TrayCommand::Automatic => return handle.send(engine::Request::Automatic),
            TrayCommand::Manual => Mode::Manual,
            TrayCommand::Curve => Mode::Curve,
        };
        handle.send(engine::saved_request(mode, Controller::load()?))
    });
    drop(server);
    drop(handle);
    drop(engine);
    panel.close();
    result
}

struct PanelProcess {
    path: PathBuf,
    child: Option<Child>,
}

impl PanelProcess {
    fn open(&mut self) -> Result<(), String> {
        if let Some(child) = &mut self.child {
            if child.try_wait().map_err(|err| err.to_string())?.is_none() {
                tray::focus_panel(child.id());
                return Ok(());
            }
        }
        self.child = Some(
            spawn(&self.path)
                .arg("--panel")
                .arg(std::process::id().to_string())
                .spawn()
                .map_err(|err| format!("无法启动控制面板：{err}"))?,
        );
        Ok(())
    }

    fn close(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut notified = false;
        while child.try_wait().is_ok_and(|state| state.is_none()) && Instant::now() < deadline {
            if !notified {
                notified = tray::close_panel(child.id());
            }
            thread::sleep(Duration::from_millis(40));
        }
        // The panel has no control handles; the engine and guard are shut down.
        if child.try_wait().is_ok_and(|state| state.is_none()) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
