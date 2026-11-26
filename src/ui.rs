mod preferences_page;

use std::{
    collections::VecDeque,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, Pos2,
    Rect, RichText, Sense, Stroke, StrokeKind, Vec2, ViewportCommand,
};

use crate::{
    control::{Mode, Point, Settings},
    engine::Engine,
    startup,
    tray::WindowTray,
    window_preferences::WindowPreferences,
};

const INK: Color32 = Color32::from_rgb(25, 37, 31);
const MUTED: Color32 = Color32::from_rgb(71, 86, 78);
const RULE: Color32 = Color32::from_rgb(212, 223, 214);
const SURFACE: Color32 = Color32::from_rgb(244, 248, 242);
const SURFACE_CONTAINER: Color32 = Color32::from_rgb(233, 240, 234);
const CARD: Color32 = Color32::from_rgb(253, 255, 252);
const PRIMARY: Color32 = Color32::from_rgb(31, 99, 75);
const PRIMARY_CONTAINER: Color32 = Color32::from_rgb(216, 239, 224);
const SECONDARY: Color32 = Color32::from_rgb(134, 82, 41);
const ERROR: Color32 = Color32::from_rgb(155, 47, 48);
const ERROR_CONTAINER: Color32 = Color32::from_rgb(255, 223, 222);
const FAN_COLOR: [Color32; 2] = [PRIMARY, SECONDARY];
const MIN_RPM: u32 = 2000;
const MAX_RPM: u32 = 7300;
const TICK_INTERVAL: Duration = Duration::from_secs(1);
const MAX_CONTENT_WIDTH: f32 = 1040.0;

#[cfg(feature = "live-verification")]
static TRAY_PROBE: std::sync::OnceLock<(std::path::PathBuf, Instant)> = std::sync::OnceLock::new();

#[cfg(feature = "live-verification")]
struct LayoutProbe {
    page: Page,
    editor: Editor,
    size: [f32; 2],
    output: std::path::PathBuf,
    started: Instant,
    screenshot_requested: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "live-verification")]
static LAYOUT_PROBE: std::sync::OnceLock<LayoutProbe> = std::sync::OnceLock::new();

#[cfg(feature = "live-verification")]
pub fn verify_layout(
    controller: Engine,
    view: &str,
    size: [f32; 2],
    output: std::path::PathBuf,
) -> Result<(), String> {
    let (page, editor) = match view {
        "control" => (Page::Control, Editor::Manual),
        "curve" => (Page::Control, Editor::Curve),
        "settings" => (Page::Settings, Editor::Manual),
        _ => return Err("未知界面".into()),
    };
    LAYOUT_PROBE
        .set(LayoutProbe {
            page,
            editor,
            size,
            output,
            started: Instant::now(),
            screenshot_requested: std::sync::atomic::AtomicBool::new(false),
        })
        .map_err(|_| "已启动布局验收".to_owned())?;
    run(controller)
}

#[cfg(feature = "live-verification")]
pub fn verify_tray(controller: Engine, path: std::path::PathBuf) -> Result<(), String> {
    TRAY_PROBE
        .set((path, Instant::now()))
        .map_err(|_| "已启动托盘验收".to_owned())?;
    run(controller)
}

pub fn run(controller: Engine) -> Result<(), String> {
    let icon = crate::window_icon();
    let app_icon = icon.clone();
    let viewport = egui::ViewportBuilder::default()
        .with_title("小新风扇控制")
        .with_inner_size([940.0, 780.0])
        .with_min_inner_size([510.0, 445.0])
        .with_decorations(false)
        .with_resizable(true)
        .with_icon(icon);
    #[cfg(feature = "live-verification")]
    let viewport = if let Some(probe) = LAYOUT_PROBE.get() {
        viewport
            .with_title("小新风扇控制 · 布局验收")
            .with_active(false)
            .with_inner_size(probe.size)
    } else {
        viewport
    };
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "小新风扇控制",
        options,
        Box::new(move |cc| {
            install_style(&cc.egui_ctx);
            let icon = cc.egui_ctx.load_texture(
                "fan-app-icon",
                egui::ColorImage::from_rgba_unmultiplied(
                    [app_icon.width as usize, app_icon.height as usize],
                    &app_icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            );
            let app = FanApp::new(controller, icon);
            #[cfg(feature = "live-verification")]
            let app = app.with_layout_probe(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|err| format!("启动图形界面失败：{err}"))
}

fn install_style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Some(data) = crate::font::yahei() {
        let key = "Microsoft YaHei".to_owned();
        fonts.font_data.insert(key.clone(), data.into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push(key.clone());
        }
    }
    ctx.set_fonts(fonts);
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::light();
    style.visuals.panel_fill = SURFACE;
    style.visuals.window_fill = CARD;
    style.visuals.extreme_bg_color = CARD;
    style.visuals.widgets.inactive.weak_bg_fill = SURFACE_CONTAINER;
    style.visuals.widgets.hovered.weak_bg_fill = PRIMARY_CONTAINER;
    style.visuals.selection.bg_fill = PRIMARY_CONTAINER;
    style.visuals.selection.stroke.color = PRIMARY;
    style.visuals.widgets.active.weak_bg_fill = PRIMARY_CONTAINER;
    style.visuals.widgets.noninteractive.bg_stroke.color = RULE;
    for widget in [
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
    ] {
        widget.corner_radius = CornerRadius::same(12);
        widget.bg_stroke.color = RULE;
        widget.fg_stroke.color = INK;
    }
    style.visuals.override_text_color = Some(INK);
    style.spacing.item_spacing = Vec2::new(10.0, 8.0);
    style.spacing.button_padding = Vec2::new(14.0, 7.0);
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(15.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(12.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(15.0));
    ctx.set_style(style);
}

struct Sample {
    at: Instant,
    rpm: Option<[u32; 2]>,
}

#[derive(Clone, Copy, PartialEq)]
enum Editor {
    Manual,
    Curve,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Control,
    Settings,
}

struct FanApp {
    window_tray: Option<WindowTray>,
    controller: Engine,
    draft: Settings,
    editor: Editor,
    page: Page,
    icon: egui::TextureHandle,
    startup: Option<startup::State>,
    startup_job: Option<Receiver<Result<startup::State, String>>>,
    startup_error: Option<String>,
    window_preferences: WindowPreferences,
    window_preferences_error: Option<String>,
    tray_error: Option<String>,
    last_tick: Option<Instant>,
    history: VecDeque<Sample>,
    feedback: Option<(bool, String)>,
}

impl FanApp {
    #[cfg(feature = "live-verification")]
    fn with_layout_probe(mut self, ctx: &egui::Context) -> Self {
        if let Some(probe) = LAYOUT_PROBE.get() {
            self.page = probe.page;
            self.editor = probe.editor;
            if self.page == Page::Settings {
                self.run_startup_job(ctx, startup::status);
            } else {
                // A fixed history checks overlapping lines without modifying the hardware.
                let now = Instant::now();
                self.history.extend((1..=58).rev().map(|seconds| Sample {
                    at: now - Duration::from_secs(seconds),
                    rpm: Some([
                        2400 + ((seconds + 3) * 71 % 1200) as u32,
                        2200 + (seconds * 59 % 1100) as u32,
                    ]),
                }));
            }
        }
        self
    }

    fn new(controller: Engine, icon: egui::TextureHandle) -> Self {
        let (draft, feedback) = match controller.load() {
            Ok(draft) => (draft, None),
            Err(error) => (Settings::default(), Some((false, error))),
        };
        let (window_preferences, window_preferences_error) = match WindowPreferences::load() {
            Ok(settings) => (settings, None),
            Err(err) => (WindowPreferences::default(), Some(err)),
        };
        Self {
            window_tray: None,
            controller,
            draft,
            editor: Editor::Manual,
            page: Page::Control,
            icon,
            startup: None,
            startup_job: None,
            startup_error: None,
            window_preferences,
            window_preferences_error,
            tray_error: None,
            last_tick: None,
            history: VecDeque::new(),
            feedback,
        }
    }

    fn notify(&mut self, result: Result<(), String>, message: &str) {
        self.feedback = Some(match result {
            Ok(()) => (true, message.to_owned()),
            Err(error) => (false, error),
        });
    }

    fn tick(&mut self, now: Instant) {
        if self
            .last_tick
            .is_some_and(|last| now.duration_since(last) < TICK_INTERVAL)
        {
            return;
        }
        self.controller.tick();
        self.last_tick = Some(now);
        self.history.push_back(Sample {
            at: now,
            rpm: self.controller.reading.as_ref().map(|value| value.rpm),
        });
        self.history
            .retain(|sample| now.duration_since(sample.at) <= Duration::from_secs(60));
    }

    fn caption(&mut self, ui: &mut egui::Ui) {
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 50.0), Sense::hover());
        let ctx = ui.ctx();
        let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
        for (index, label) in [
            if self.window_preferences.minimize_to_tray {
                "最小化到系统托盘"
            } else {
                "最小化到任务栏"
            },
            if maximized {
                "还原窗口"
            } else {
                "最大化"
            },
            "关闭",
        ]
        .into_iter()
        .enumerate()
        {
            let center = Pos2::new(rect.right() - 105.0 + index as f32 * 41.0, rect.center().y);
            let bounds = Rect::from_center_size(center, Vec2::new(37.0, 33.0));
            let response = ui
                .interact(
                    bounds,
                    ui.id().with(("caption-button", index)),
                    Sense::click(),
                )
                .on_hover_text(label);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
            let (background, foreground) = if index == 2 && response.hovered() {
                (ERROR_CONTAINER, ERROR)
            } else if response.hovered() || response.has_focus() {
                (PRIMARY_CONTAINER, PRIMARY)
            } else {
                (SURFACE_CONTAINER, MUTED)
            };
            let painter = ui.painter();
            painter.rect_filled(bounds, 14, background);
            let stroke = Stroke::new(1.5_f32, foreground);
            match index {
                0 => painter.line_segment(
                    [center + Vec2::new(-5.0, 2.0), center + Vec2::new(5.0, 2.0)],
                    stroke,
                ),
                1 if maximized => {
                    let back =
                        Rect::from_center_size(center + Vec2::new(2.0, -2.0), Vec2::splat(9.0));
                    let front =
                        Rect::from_center_size(center + Vec2::new(-2.0, 2.0), Vec2::splat(9.0));
                    painter.rect_stroke(back, 1, stroke, StrokeKind::Inside);
                    painter.rect_filled(front, 1, background);
                    painter.rect_stroke(front, 1, stroke, StrokeKind::Inside)
                }
                1 => painter.rect_stroke(
                    Rect::from_center_size(center, Vec2::splat(10.0)),
                    1,
                    stroke,
                    StrokeKind::Inside,
                ),
                _ => {
                    let diagonal = Vec2::splat(4.4);
                    let other = Vec2::new(-diagonal.x, diagonal.y);
                    painter.line_segment([center - diagonal, center + diagonal], stroke);
                    painter.line_segment([center - other, center + other], stroke)
                }
            };
            if response.clicked() {
                match index {
                    0 if self.window_preferences.minimize_to_tray => self.request_tray(),
                    0 => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                    1 => ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized)),
                    _ => ctx.send_viewport_cmd(ViewportCommand::Close),
                }
            }
        }
        let painter = ui.painter();
        let icon = Rect::from_center_size(
            Pos2::new(rect.left() + 18.0, rect.center().y),
            Vec2::splat(30.0),
        );
        painter.image(
            self.icon.id(),
            icon,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        let title = painter.text(
            Pos2::new(rect.left() + 41.0, rect.center().y),
            Align2::LEFT_CENTER,
            "小新风扇控制",
            FontId::proportional(17.0),
            INK,
        );
        let drag = Rect::from_min_max(
            Pos2::new(title.right() + 9.0, rect.top() + 4.0),
            Pos2::new(rect.right() - 127.0, rect.bottom() - 4.0),
        );
        if drag.is_positive() {
            let response = ui.interact(drag, ui.id().with("caption-drag"), Sense::click_and_drag());
            if response.double_clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            } else if response.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
        }
    }

    fn navigation(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (page, label) in [(Page::Control, "风扇控制"), (Page::Settings, "设置")] {
                if ui.add(segment(label, self.page == page)).clicked() && self.page != page {
                    self.page = page;
                    if page == Page::Settings && self.startup_job.is_none() {
                        self.run_startup_job(ui.ctx(), startup::status);
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new("小新 Pro 16ACH 2021  ·  82L5")
                        .size(12.0)
                        .color(MUTED),
                );
            });
        });
    }

    fn heading(&mut self, ui: &mut egui::Ui) {
        let (mode, accent) = match (self.controller.mode, self.controller.reading.as_ref()) {
            (_, None) => ("等待读取设备", MUTED),
            (Mode::Automatic, Some(r)) if r.manual => ("设备处于手动模式", SECONDARY),
            (Mode::Automatic, _) => ("固件自动", PRIMARY),
            (Mode::Manual, _) => ("手动调速", PRIMARY),
            (Mode::Curve, _) => ("温控曲线", PRIMARY),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("散热控制").size(28.0).strong());
            ui.add_space(4.0);
            marker(ui, accent);
            ui.label(RichText::new(mode).size(14.0).strong().color(accent));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(tonal_button("恢复固件自动"))
                    .on_hover_text("立即释放两路风扇控制权")
                    .clicked()
                {
                    let result = self.controller.automatic();
                    self.notify(result, "已恢复固件自动控制");
                }
            });
        });
        let status = self.controller.status.as_str();
        if !status.is_empty() && status != mode && status != "固件自动调速" {
            ui.label(RichText::new(status).size(13.0).color(MUTED));
        }
        if let Some(error) = &self.tray_error {
            ui.colored_label(ERROR, error);
        }
    }

    fn run_startup_job(
        &mut self,
        ctx: &egui::Context,
        task: impl FnOnce() -> Result<startup::State, String> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        self.startup_error = None;
        match std::thread::Builder::new()
            .name("startup-settings".into())
            .spawn(move || {
                let _ = tx.send(task());
                repaint.request_repaint();
            }) {
            Ok(_) => self.startup_job = Some(rx),
            Err(error) => self.startup_error = Some(format!("无法读取或更新启动设置：{error}")),
        }
    }

    fn poll_startup_job(&mut self) {
        let Some(rx) = &self.startup_job else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("启动设置未能完成".into()),
        };
        self.startup_job = None;
        match result {
            Ok(state) => self.startup = Some(state),
            Err(error) => self.startup_error = Some(error),
        }
    }

    fn request_tray(&mut self) {
        let result = self.hide_window_in_tray();
        self.tray_error = result.err();
    }

    fn hide_window_in_tray(&mut self) -> Result<(), String> {
        let tray = match self.window_tray.as_mut() {
            Some(tray) => tray,
            None => self.window_tray.insert(WindowTray::start()?),
        };
        tray.hide()
    }

    #[cfg(feature = "live-verification")]
    fn run_tray_probe(&mut self) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static DONE: AtomicBool = AtomicBool::new(false);
        let Some((report, started)) = TRAY_PROBE.get() else {
            return;
        };
        if started.elapsed() < Duration::from_millis(2500) || DONE.swap(true, Ordering::Relaxed) {
            return;
        }
        let result = (|| -> Result<[u32; 2], String> {
            let reading = self.controller.reading.ok_or("风扇暂时不可读取")?;
            if reading.manual
                || reading.rpm[0] > 3500
                || reading.rpm[1] > 3900
                || reading.firmware[0] > 3500
                || reading.firmware[1] > 3900
            {
                return Err("基线超出试验范围".into());
            }
            self.controller.apply_manual([3800, 4200])?;
            if let Err(error) = self.hide_window_in_tray() {
                self.controller.automatic()?;
                return Err(error);
            }
            Ok(self.controller.applied)
        })();
        let _ = std::fs::write(report, format!("{result:?}\n"));
    }

    fn fan_card(&self, ui: &mut egui::Ui, fan: usize) {
        let reading = self.controller.reading.as_ref();
        ui.scope(|ui| {
            ui.set_min_width(ui.available_width().max(0.0));
            ui.horizontal(|ui| {
                marker(ui, FAN_COLOR[fan]);
                ui.label(
                    RichText::new(format!("风扇 {}", fan + 1))
                        .size(14.0)
                        .strong(),
                );
            });
            ui.horizontal(|ui| {
                let rpm = reading.map_or_else(|| "—".into(), |r| r.rpm[fan].to_string());
                ui.label(RichText::new(rpm).size(38.0).strong());
                ui.label(RichText::new("RPM").size(13.0).color(MUTED));
            });
            let firmware = reading.map_or_else(|| "—".into(), |r| r.firmware[fan].to_string());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("固件目标 {firmware} RPM"))
                        .size(13.0)
                        .color(MUTED),
                );
                if self.controller.mode != Mode::Automatic && reading.is_some() {
                    ui.label(
                        RichText::new(format!("生效目标 {} RPM", self.controller.applied[fan]))
                            .size(13.0)
                            .strong()
                            .color(FAN_COLOR[fan]),
                    );
                }
            });
        });
    }

    fn readings(&self, ui: &mut egui::Ui) {
        panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.columns(2, |columns| {
                self.fan_card(&mut columns[0], 0);
                self.fan_card(&mut columns[1], 1);
            });
            ui.separator();
            ui.columns(2, |columns| {
                temperature(&mut columns[0], "CPU 温度", self.controller.temps.cpu_c);
                temperature(&mut columns[1], "GPU 温度", self.controller.temps.gpu_c);
            });
        });
    }

    fn monitor(&self, ui: &mut egui::Ui, now: Instant) {
        self.readings(ui);
        panel().show(ui, |ui| plot(ui, &self.history, now));
    }

    fn control_page(&mut self, ui: &mut egui::Ui, now: Instant) {
        self.heading(ui);
        ui.add_space(4.0);
        if ui.available_width() >= 960.0 {
            ui.columns(2, |columns| {
                self.monitor(&mut columns[0], now);
                self.editor_panel(&mut columns[1]);
            });
        } else {
            self.monitor(ui, now);
            self.editor_panel(ui);
        }
    }

    fn editor_panel(&mut self, ui: &mut egui::Ui) {
        panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            self.editor(ui);
        });
    }

    fn editor(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("调速设置").size(19.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(segment("温控曲线", self.editor == Editor::Curve))
                    .clicked()
                {
                    self.editor = Editor::Curve;
                }
                if ui
                    .add(segment("手动目标", self.editor == Editor::Manual))
                    .clicked()
                {
                    self.editor = Editor::Manual;
                }
            });
        });
        ui.separator();
        if self.editor == Editor::Manual {
            for fan in 0..2 {
                ui.horizontal(|ui| {
                    marker(ui, FAN_COLOR[fan]);
                    ui.label(RichText::new(format!("风扇 {}", fan + 1)).strong());
                    ui.spacing_mut().slider_width = (ui.available_width() - 136.0).max(70.0);
                    ui.add(
                        egui::Slider::new(&mut self.draft.manual[fan], MIN_RPM..=MAX_RPM)
                            .step_by(100.0)
                            .suffix(" RPM"),
                    );
                });
            }
            ui.label(
                RichText::new("实际目标至少为固件当前要求的散热转速。")
                    .small()
                    .color(MUTED),
            );
        } else {
            self.curve_editor(ui);
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let apply_text = match self.editor {
                Editor::Manual => "应用手动目标",
                Editor::Curve => "应用温控曲线",
            };
            if ui.add(filled_button(apply_text)).clicked() {
                let result = match self.editor {
                    Editor::Manual => self.controller.apply_manual(self.draft.manual),
                    Editor::Curve => self.controller.apply_curve(&self.draft.curve),
                };
                self.notify(result, "调速设置已应用");
            }
            if ui
                .add(tonal_button("保存配置"))
                .on_hover_text("将当前编辑的手动目标和曲线保存到用户配置")
                .clicked()
            {
                let result = self.controller.save(&self.draft);
                self.notify(result, "已保存手动目标和温控曲线");
            }
            if ui
                .add(tonal_button("读取配置"))
                .on_hover_text("用已保存的配置替换编辑区")
                .clicked()
            {
                match self.controller.load() {
                    Ok(settings) => {
                        self.draft = settings;
                        self.feedback = Some((true, "已读取配置，点击应用后生效".into()));
                    }
                    Err(error) => self.feedback = Some((false, error)),
                }
            }
        });
        if let Some((ok, text)) = &self.feedback {
            ui.colored_label(if *ok { PRIMARY } else { ERROR }, text);
        }
    }

    fn curve_editor(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("按 CPU 与 GPU 中较高的温度，在相邻点间线性调速。").color(MUTED));
        let count = self.draft.curve.len();
        let mut remove = None;
        egui::Grid::new("curve-points")
            .striped(true)
            .spacing([14.0, 4.0])
            .show(ui, |ui| {
                ui.strong("温度");
                ui.colored_label(PRIMARY, "风扇 1");
                ui.colored_label(SECONDARY, "风扇 2");
                ui.end_row();
                for (index, point) in self.draft.curve.iter_mut().enumerate() {
                    ui.add(
                        egui::DragValue::new(&mut point.temp)
                            .range(20..=100)
                            .suffix(" °C"),
                    );
                    for rpm in &mut point.rpm {
                        let mut hundreds = *rpm / 100;
                        let response = ui.add(
                            egui::DragValue::new(&mut hundreds)
                                .range(20..=73)
                                .speed(0.12)
                                .custom_formatter(|value, _| {
                                    format!("{} RPM", value.round() as i32 * 100)
                                })
                                .custom_parser(|text| {
                                    text.trim()
                                        .trim_end_matches("RPM")
                                        .trim()
                                        .parse::<f64>()
                                        .ok()
                                        .map(|v| (v / 100.0).round())
                                }),
                        );
                        if response.changed() {
                            *rpm = hundreds * 100;
                        }
                    }
                    if ui
                        .add_enabled(count > 2, egui::Button::new("移除"))
                        .clicked()
                    {
                        remove = Some(index);
                    }
                    ui.end_row();
                }
            });
        if let Some(index) = remove {
            self.draft.curve.remove(index);
        }
        if ui
            .add_enabled(self.draft.curve.len() < 12, egui::Button::new("添加温度点"))
            .clicked()
        {
            if let Some((index, point)) = next_point(&self.draft.curve) {
                self.draft.curve.insert(index, point);
            } else {
                self.feedback = Some((false, "请先将温度点按从低到高排列".into()));
            }
        }
        ui.label(
            RichText::new("温度须递增，各风扇目标须持平或递增。拖动数值或点击输入。")
                .small()
                .color(MUTED),
        );
    }
}

fn next_point(curve: &[Point]) -> Option<(usize, Point)> {
    let first = curve.first()?;
    let last = curve.last()?;
    if curve.windows(2).any(|pair| pair[0].temp >= pair[1].temp) {
        return None;
    }
    if let Some((index, pair)) = curve
        .windows(2)
        .enumerate()
        .max_by_key(|(_, p)| p[1].temp - p[0].temp)
    {
        if pair[1].temp - pair[0].temp > 1 {
            let rpm =
                std::array::from_fn(|i| ((pair[0].rpm[i] + pair[1].rpm[i] + 100) / 200) * 100);
            return Some((
                index + 1,
                Point {
                    temp: (pair[0].temp + pair[1].temp) / 2,
                    rpm,
                },
            ));
        }
    }
    if last.temp < 100 {
        return Some((
            curve.len(),
            Point {
                temp: (last.temp + 5).min(100),
                rpm: last.rpm,
            },
        ));
    }
    (first.temp > 20).then(|| {
        (
            0,
            Point {
                temp: (first.temp - 5).max(20),
                rpm: first.rpm,
            },
        )
    })
}

fn panel() -> Frame {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, RULE))
        .inner_margin(Margin::symmetric(18, 12))
        .corner_radius(20)
}

fn segment(label: &str, selected: bool) -> egui::Button<'_> {
    let color = if selected { PRIMARY } else { MUTED };
    egui::Button::new(RichText::new(label).strong().color(color))
        .fill(if selected {
            PRIMARY_CONTAINER
        } else {
            Color32::TRANSPARENT
        })
        .corner_radius(18)
        .min_size(Vec2::new(74.0, 32.0))
}

fn filled_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).strong().color(Color32::WHITE))
        .fill(PRIMARY)
        .corner_radius(20)
        .min_size(Vec2::new(114.0, 38.0))
}

fn tonal_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).strong().color(PRIMARY))
        .fill(SURFACE_CONTAINER)
        .corner_radius(19)
        .min_size(Vec2::new(0.0, 38.0))
}

fn marker(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

fn temperature(ui: &mut egui::Ui, name: &str, value: Option<f32>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).size(13.0).color(MUTED));
        let text = value.map_or_else(|| "暂无读数".to_owned(), |v| format!("{v:.1} °C"));
        ui.label(RichText::new(text).size(17.0).strong());
    });
}

#[cfg(feature = "live-verification")]
fn capture_layout(ctx: &egui::Context) {
    use std::{io::Write, sync::atomic::Ordering};
    let Some(probe) = LAYOUT_PROBE.get() else {
        return;
    };
    if probe.started.elapsed() < Duration::from_millis(1600) {
        return;
    }
    if !probe.screenshot_requested.swap(true, Ordering::Relaxed) {
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
        return;
    }
    let captured = ctx.input(|input| {
        input.events.iter().find_map(|event| match event {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        })
    });
    if let Some(image) = captured {
        let write = (|| -> std::io::Result<()> {
            let mut file = std::io::BufWriter::new(std::fs::File::create(&probe.output)?);
            writeln!(file, "P6\n{} {}\n255", image.size[0], image.size[1])?;
            for pixel in &image.pixels {
                file.write_all(&[pixel.r(), pixel.g(), pixel.b()])?;
            }
            file.flush()
        })();
        if write.is_err() {
            std::process::exit(1);
        }
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
}

fn resize_handle(ctx: &egui::Context) {
    if ctx.input(|input| input.viewport().maximized == Some(true)) {
        return;
    }
    egui::Area::new(egui::Id::new("window-resize"))
        .anchor(Align2::RIGHT_BOTTOM, [-1.0, -1.0])
        .order(egui::Order::Foreground)
        .movable(false)
        .show(ctx, |ui| {
            let (rect, response) = ui.allocate_exact_size(Vec2::splat(17.0), Sense::drag());
            let response = response.on_hover_cursor(egui::CursorIcon::ResizeNwSe);
            let color = if response.hovered() { PRIMARY } else { RULE };
            for length in [10.0, 5.0] {
                ui.painter().line_segment(
                    [
                        rect.max - Vec2::new(length + 2.0, 2.0),
                        rect.max - Vec2::new(2.0, length + 2.0),
                    ],
                    Stroke::new(1.0_f32, color),
                );
            }
            if response.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(
                    egui::viewport::ResizeDirection::SouthEast,
                ));
            }
        });
}

fn plot(ui: &mut egui::Ui, history: &VecDeque<Sample>, now: Instant) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("转速走势").size(18.0).strong());
        ui.label(RichText::new("近 60 秒 · RPM").size(12.0).color(MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            for (fan, color) in FAN_COLOR.into_iter().enumerate().rev() {
                ui.label(
                    RichText::new(format!("风扇 {}", fan + 1))
                        .size(13.0)
                        .color(color),
                );
                marker(ui, color);
            }
        });
    });
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 118.0), Sense::hover());
    let p = ui.painter_at(rect);
    let inner = Rect::from_min_max(
        rect.min + Vec2::new(44.0, 9.0),
        rect.max - Vec2::new(8.0, 19.0),
    );
    if inner.width() <= 0.0 {
        return;
    }
    let font = FontId::proportional(11.0);
    for value in [0, 2000, 4000, 6000, 8000] {
        let y = inner.bottom() - value as f32 / 8000.0 * inner.height();
        p.line_segment(
            [Pos2::new(inner.left(), y), Pos2::new(inner.right(), y)],
            Stroke::new(1.0_f32, RULE),
        );
        p.text(
            Pos2::new(inner.left() - 5.0, y),
            Align2::RIGHT_CENTER,
            value.to_string(),
            font.clone(),
            MUTED,
        );
    }
    p.text(
        Pos2::new(inner.left(), rect.bottom()),
        Align2::LEFT_BOTTOM,
        "−60 s",
        font.clone(),
        MUTED,
    );
    p.text(
        Pos2::new(inner.center().x, rect.bottom()),
        Align2::CENTER_BOTTOM,
        "−30 s",
        font.clone(),
        MUTED,
    );
    p.text(
        Pos2::new(inner.right(), rect.bottom()),
        Align2::RIGHT_BOTTOM,
        "现在",
        font.clone(),
        MUTED,
    );
    if !history.iter().any(|sample| sample.rpm.is_some()) {
        p.text(
            inner.center(),
            Align2::CENTER_CENTER,
            "等待读取转速",
            font,
            MUTED,
        );
        return;
    }
    for (fan, color) in FAN_COLOR.iter().copied().enumerate() {
        let mut previous = None;
        let mut points = Vec::with_capacity(history.len());
        let draw = |points: &[Pos2]| {
            let stroke = Stroke::new(2.0_f32, color);
            if points.len() > 1 {
                if fan == 0 {
                    p.add(egui::Shape::line(points.to_vec(), stroke));
                } else {
                    p.extend(egui::Shape::dashed_line(points, stroke, 6.0, 3.0));
                }
            }
            if let Some(last) = points.last() {
                p.circle_filled(*last, 2.4, color);
            }
        };
        for sample in history {
            let Some(rpm) = sample.rpm else {
                draw(&points);
                points.clear();
                previous = None;
                continue;
            };
            let age = now.saturating_duration_since(sample.at).as_secs_f32();
            if age > 60.0 {
                continue;
            }
            let pos = Pos2::new(
                inner.right() - age / 60.0 * inner.width(),
                inner.bottom() - (rpm[fan] as f32 / 8000.0).clamp(0.0, 1.0) * inner.height(),
            );
            if previous.is_some_and(|at| sample.at.duration_since(at) >= Duration::from_secs(3)) {
                draw(&points);
                points.clear();
            }
            points.push(pos);
            previous = Some(sample.at);
        }
        draw(&points);
    }
}

impl eframe::App for FanApp {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        // This panel only draws text and simple shapes. A 16K-wide atlas,
        // chosen from the GPU's maximum texture size, wastes memory here.
        input.max_texture_side = Some(input.max_texture_side.unwrap_or(2048).min(2048));
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        self.tick(now);
        #[cfg(feature = "live-verification")]
        self.run_tray_probe();
        self.poll_startup_job();
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(SURFACE)
                    .inner_margin(Margin::symmetric(22, 5)),
            )
            .show(ctx, |ui| {
                self.caption(ui);
                let width = ui.available_width().min(MAX_CONTENT_WIDTH);
                let inset = (ui.available_width() - width) * 0.5;
                ui.horizontal_top(|ui| {
                    ui.add_space(inset);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, ui.available_height()),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_max_width(width);
                            self.navigation(ui);
                            ui.separator();
                            egui::ScrollArea::vertical()
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    match self.page {
                                        Page::Control => self.control_page(ui, now),
                                        Page::Settings => self.settings(ui),
                                    }
                                    ui.add_space(8.0);
                                });
                        },
                    );
                });
            });
        resize_handle(ctx);
        #[cfg(feature = "live-verification")]
        capture_layout(ctx);
        let elapsed = self.last_tick.map_or(Duration::ZERO, |last| last.elapsed());
        ctx.request_repaint_after(TICK_INTERVAL.saturating_sub(elapsed));
    }
}
