mod control;
mod engine;
mod font;
mod guard;
mod hardware;
mod sensors;
mod startup;
mod tray;
mod ui;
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
                ui::verify_layout(engine::Engine::new()?, &view, size, output.into())
            })();
            if result.is_err() {
                std::process::exit(1);
            }
        }
        #[cfg(feature = "live-verification")]
        Some("--verify-tray") => {
            let result = (|| {
                let _instance =
                    tray::Instance::acquire(false, false)?.ok_or("请先关闭其他小新风扇控制窗口")?;
                let path = args.next().ok_or("需要诊断文件路径")?;
                ui::verify_tray(engine::Engine::new()?, path.into())
            })();
            if result.is_err() {
                std::process::exit(1);
            }
        }
        command => {
            if let Err(error) = run_app(command == Some("--tray")) {
                let message: Vec<u16> = error.encode_utf16().chain([0]).collect();
                let title: Vec<u16> = "小新风扇控制".encode_utf16().chain([0]).collect();
                unsafe {
                    MessageBoxW(std::ptr::null_mut(), message.as_ptr(), title.as_ptr(), 0x10);
                }
            }
        }
    }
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

fn run_app(tray_only: bool) -> Result<(), String> {
    let Some(instance) = tray::Instance::acquire(false, tray_only)? else {
        return Ok(());
    };
    if tray_only {
        match instance.wait_in_tray() {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            // An unavailable notification area must leave a usable window.
            Err(_) => {}
        }
    }
    ui::run(engine::Engine::new()?)
}

fn window_icon() -> std::sync::Arc<eframe::egui::IconData> {
    std::sync::Arc::new(
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/fan-app.png"))
            .expect("embedded application icon"),
    )
}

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
