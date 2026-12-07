use crate::{
    control::{Controller, Mode, Settings},
    engine::{self, Engine},
    ipc,
    tray::{self, Instance, TrayCommand, TrayStatus},
};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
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
    let server = ipc::Server::start(handle.clone(), false)
        .map_err(|err| format!("无法建立面板通信：{err}"))?;
    #[cfg(feature = "live-verification")]
    let diagnostic = ipc::Server::start(handle.clone(), true)
        .map_err(|err| format!("无法建立诊断通信：{err}"))?;
    let mut panel = PanelProcess {
        path: panel_path,
        child: None,
    };
    let command_lock = Arc::new(Mutex::new(()));
    let result = instance.run_tray(
        !tray_only,
        || {
            let (active_profile, profiles) = match Controller::load() {
                Ok(settings) => {
                    handle.set_active_profile(settings.active_profile);
                    (
                        settings.active_profile,
                        settings
                            .profiles
                            .into_iter()
                            .map(|profile| profile.name)
                            .collect(),
                    )
                }
                Err(_) => {
                    let fallback = Settings::default();
                    let active = handle.active_profile().min(fallback.profiles.len() - 1);
                    (
                        active,
                        fallback
                            .profiles
                            .into_iter()
                            .map(|profile| profile.name)
                            .collect(),
                    )
                }
            };
            TrayStatus {
                mode: handle.current_mode(),
                active_profile,
                profiles,
            }
        },
        |notifier| {
            handle.set_on_mode_change(Some(Arc::new(move || {
                notifier.refresh();
            })));
        },
        {
            let handle = handle.clone();
            move |notifier| {
                handle.suspend();
                notifier.refresh();
            }
        },
        |command, notifier| match command {
            TrayCommand::Open => {
                if let Err(error) = panel.open() {
                    notifier.report_error(error);
                }
            }
            TrayCommand::Resume => {
                handle.resume();
                notifier.refresh();
            }
            TrayCommand::Automatic
            | TrayCommand::Manual
            | TrayCommand::Curve
            | TrayCommand::SelectProfile(_) => {
                let handle = handle.clone();
                let notifier = notifier.clone();
                let lock = Arc::clone(&command_lock);
                let _ = thread::Builder::new().name("tray-command".into()).spawn(move || {
                    let _serial = lock.lock();
                    let outcome = match command {
                        TrayCommand::Automatic => handle.send(engine::Request::Automatic),
                        TrayCommand::Manual => Controller::load()
                            .and_then(|s| handle.send(engine::saved_request(Mode::Manual, s))),
                        TrayCommand::Curve => Controller::load()
                            .and_then(|s| handle.send(engine::saved_request(Mode::Curve, s))),
                        TrayCommand::SelectProfile(index) => {
                            Controller::select_profile(index).and_then(|settings| {
                                handle.set_active_profile(settings.active_profile);
                                match handle.current_mode() {
                                    Mode::Automatic => Ok(()),
                                    Mode::Manual => {
                                        handle.send(engine::Request::Manual(settings.manual))
                                    }
                                    Mode::Curve => {
                                        handle.send(engine::Request::Curve(settings.curve))
                                    }
                                }
                            })
                        }
                        TrayCommand::Open | TrayCommand::Resume => Ok(()),
                    };
                    notifier.refresh();
                    if let Err(error) = outcome {
                        notifier.report_error(error);
                    }
                });
            }
        },
    );
    handle.set_on_mode_change(None);
    drop(server);
    #[cfg(feature = "live-verification")]
    drop(diagnostic);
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
