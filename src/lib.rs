mod control;
mod daemon;
mod engine;
#[cfg(feature = "gui")]
mod font;
mod guard;
mod hardware;
mod ipc;
mod sensors;
#[cfg(feature = "gui")]
mod startup;
mod tray;
#[cfg(feature = "gui")]
mod ui;
#[cfg(feature = "gui")]
mod window_preferences;

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(
        owner: *mut std::ffi::c_void,
        text: *const u16,
        title: *const u16,
        flags: u32,
    ) -> i32;
}

#[cfg(feature = "gui")]
pub fn run() {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("--guard") => {
            if let Err(error) = guard::serve() {
                println!("{}", error.replace(['\r', '\n'], " "));
                std::process::exit(1);
            }
        }
        Some("--diagnose") => diagnostic(args.next(), false),
        #[cfg(feature = "live-verification")]
        Some("--verify-live") => diagnostic(args.next(), true),
        #[cfg(feature = "live-verification")]
        Some("--verify-startup") => verify_startup(args.next()),
        #[cfg(feature = "live-verification")]
        Some("--verify-ipc") => {
            let result = (|| -> Result<(), String> {
                let pid = args
                    .next()
                    .and_then(|arg| arg.to_str()?.parse().ok())
                    .ok_or("需要后台进程编号")?;
                let output = args.next().ok_or("需要诊断文件路径")?;
                let mut reply =
                    ipc::call(pid, &engine::Request::Snapshot).map_err(|err| err.to_string())?;
                if args.next().as_deref().and_then(|arg| arg.to_str()) == Some("--manual-test") {
                    let snapshot = reply.snapshot.as_ref().ok_or("后台尚无读数")?;
                    let reading = snapshot.reading.ok_or("风扇暂时不可读取")?;
                    if snapshot.mode != control::Mode::Automatic
                        || reading.manual
                        || reading.rpm[0].max(reading.firmware[0]) > 3800
                        || reading.rpm[1].max(reading.firmware[1]) > 4200
                        || !snapshot.temps.control_c().is_some_and(|temp| temp < 84.)
                    {
                        return Err("当前读数超出短时调速验收范围".into());
                    }
                    reply = ipc::call(pid, &engine::Request::Manual([3800, 4200]))
                        .map_err(|err| err.to_string())?;
                    reply.result.clone()?;
                }
                let snapshot = serde_json::to_vec_pretty(&reply).map_err(|err| err.to_string())?;
                std::fs::write(output, snapshot).map_err(|err| err.to_string())
            })();
            if result.is_err() {
                std::process::exit(1);
            }
        }
        #[cfg(feature = "live-verification")]
        Some("--verify-layout") => {
            let result = (|| -> Result<(), String> {
                let view = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or("需要页面名")?;
                let mut dimension = || -> Result<f32, String> {
                    args.next()
                        .and_then(|value| value.to_str()?.parse::<u16>().ok())
                        .map(f32::from)
                        .ok_or("需要窗口尺寸".into())
                };
                let size = [dimension()?, dimension()?];
                let output = args.next().ok_or("需要截图路径")?;
                ui::verify_layout(engine::Panel::preview(), &view, size, output.into())
            })();
            if result.is_err() {
                std::process::exit(1);
            }
        }
        Some("--panel") => {
            let result = (|| {
                let daemon_pid = args
                    .next()
                    .and_then(|value| value.to_str()?.parse::<u32>().ok())
                    .filter(|pid| *pid != 0)
                    .ok_or("需要有效的后台进程编号")?;
                ui::run(engine::Panel::connect(daemon_pid)?)
            })();
            if let Err(error) = result {
                show_error(&error);
            }
        }
        command => {
            if let Err(error) = daemon::launch(command == Some("--tray")) {
                show_error(&error);
            }
        }
    }
}

pub fn run_daemon() {
    let command = std::env::args().nth(1);
    if command.as_deref() == Some("--guard") {
        if let Err(error) = guard::serve() {
            println!("{}", error.replace(['\r', '\n'], " "));
            std::process::exit(1);
        }
    } else if let Err(error) = daemon::run(command.as_deref() == Some("--tray")) {
        show_error(&error);
    }
}

fn show_error(error: &str) {
    let message: Vec<u16> = error.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "小新风扇控制".encode_utf16().chain([0]).collect();
    unsafe { MessageBoxW(std::ptr::null_mut(), message.as_ptr(), title.as_ptr(), 0x10) };
}

#[cfg(feature = "live-verification")]
fn verify_startup(path: Option<std::ffi::OsString>) {
    use std::io::Write;
    let result = (|| -> Result<(), String> {
        let mut log = std::fs::File::create(path.ok_or("需要诊断文件路径")?)
            .map_err(|err| err.to_string())?;
        let original = startup::status()?;
        let verify = (|| {
            let window = startup::configure(true, false)?;
            let tray = startup::configure(true, true)?;
            writeln!(log, "window={window:?}\ntray={tray:?}").map_err(|err| err.to_string())?;
            if !window.enabled || window.tray || !tray.enabled || !tray.tray {
                return Err("读回的任务模式与请求不一致".into());
            }
            Ok(())
        })();
        let restored = startup::configure(original.enabled, original.tray)?;
        writeln!(log, "verify={verify:?}\nrestored={restored:?}").map_err(|err| err.to_string())?;
        verify
    })();
    if result.is_err() {
        std::process::exit(1)
    }
}

#[cfg(feature = "gui")]
fn window_icon() -> std::sync::Arc<eframe::egui::IconData> {
    const SIZE: usize = 64;
    const PIXELS: &[u8; 4 * SIZE * SIZE] = include_bytes!("../assets/fan-app.rgba");
    std::sync::Arc::new(eframe::egui::IconData {
        rgba: PIXELS.to_vec(),
        width: SIZE as u32,
        height: SIZE as u32,
    })
}

#[cfg(feature = "gui")]
fn diagnostic(path: Option<std::ffi::OsString>, verify: bool) {
    use std::io::Write;
    let result = (|| -> Result<(), String> {
        let path = path.ok_or("需要指定诊断报告路径")?;
        let mut log = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let mut controller = control::Controller::new();
        std::thread::sleep(std::time::Duration::from_millis(1800));
        controller.tick();
        writeln!(
            log,
            "reading={:?}\ntemperatures={:?}",
            controller.reading, controller.temps
        )
        .map_err(|e| e.to_string())?;
        let result = if verify {
            #[cfg(feature = "live-verification")]
            {
                verify_live(&mut controller, &mut log)
            }
            #[cfg(not(feature = "live-verification"))]
            {
                Err("此构建仅支持诊断".into())
            }
        } else if controller.reading.is_none() || controller.temps.control_c().is_none() {
            Err(controller.status.clone())
        } else {
            Ok(())
        };
        writeln!(log, "result={result:?}").map_err(|e| e.to_string())?;
        result
    })();
    if result.is_err() {
        std::process::exit(1);
    }
}

#[cfg(feature = "live-verification")]
fn verify_live(
    controller: &mut control::Controller,
    log: &mut std::fs::File,
) -> Result<(), String> {
    use std::{io::Write, thread::sleep, time::Duration};
    let baseline = controller.reading.ok_or("EC 不可用")?;
    if baseline.manual || baseline.rpm[0] > 3500 || baseline.rpm[1] > 3800 {
        return Err("当前转速或模式不适合短时试验".into());
    }
    controller.apply_manual([3900, 4300])?;
    for _ in 0..6 {
        sleep(Duration::from_millis(950));
        controller.tick();
    }
    let manual = controller.reading.ok_or("手动调速后无法读取 EC")?;
    writeln!(log, "manual={manual:?}").map_err(|e| e.to_string())?;
    if !manual.manual || manual.rpm[0].abs_diff(3900) > 350 || manual.rpm[1].abs_diff(4300) > 350 {
        return Err("双风扇实测转速未达到目标附近".into());
    }
    controller.automatic()?;
    writeln!(log, "normal_release={:?}", controller.reading).map_err(|e| e.to_string())?;
    let temperature = controller.temps.control_c().ok_or("传感器不可用")?;
    let curve = [
        control::Point {
            temp: 20,
            rpm: [3400, 3600],
        },
        control::Point {
            temp: 80,
            rpm: [4900, 5100],
        },
    ];
    controller.apply_curve(&curve)?;
    sleep(Duration::from_millis(1200));
    controller.tick();
    writeln!(
        log,
        "curve temperature={temperature} target={:?} reading={:?}",
        controller.applied, controller.reading
    )
    .map_err(|e| e.to_string())?;
    if controller.mode != control::Mode::Curve
        || !controller.reading.is_some_and(|reading| reading.manual)
    {
        return Err("曲线未接管".into());
    }
    log.flush().map_err(|e| e.to_string())?;
    // Exit 42 skips GUI destructors, exercising the independent pipe-EOF recovery.
    std::process::exit(42);
}
