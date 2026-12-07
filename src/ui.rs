mod preferences_page;

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Layout,
    Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, ViewportCommand,
};
use eframe::App as _;

use crate::{
    control::{Mode, Point, Profile, Settings, MAX_CURVE_TEMP},
    engine::{Panel, Sample},
    startup,
    window_preferences::{ThemeMode, WindowPreferences},
};

const MIN_CURVE_TEMP: i32 = 20;
const MIN_RPM: u32 = 2000;
const MAX_RPM: u32 = 7300;
const MAX_PROFILES: usize = 12;
const SMALL_TEXT: f32 = 13.0;
const BODY_TEXT: f32 = 15.0;
const SECTION_TEXT: f32 = 18.0;
const HEADING_TEXT: f32 = 28.0;
const RPM_TEXT: f32 = 38.0;
const MAX_CONTENT_WIDTH: f32 = 1040.0;
const THEME_POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub dark: bool,
    pub ink: Color32,
    pub muted: Color32,
    pub rule: Color32,
    pub surface: Color32,
    pub surface_container: Color32,
    pub card: Color32,
    pub primary: Color32,
    pub primary_container: Color32,
    pub on_primary: Color32,
    pub secondary: Color32,
    pub warning: Color32,
    pub warning_container: Color32,
    pub error: Color32,
    pub error_container: Color32,
}

impl Palette {
    const LIGHT: Self = Self {
        dark: false,
        ink: Color32::from_rgb(25, 37, 31),
        muted: Color32::from_rgb(71, 86, 78),
        rule: Color32::from_rgb(212, 223, 214),
        surface: Color32::from_rgb(244, 248, 242),
        surface_container: Color32::from_rgb(233, 240, 234),
        card: Color32::from_rgb(253, 255, 252),
        primary: Color32::from_rgb(31, 99, 75),
        primary_container: Color32::from_rgb(216, 239, 224),
        on_primary: Color32::WHITE,
        secondary: Color32::from_rgb(134, 82, 41),
        warning: Color32::from_rgb(148, 88, 24),
        warning_container: Color32::from_rgb(254, 242, 219),
        error: Color32::from_rgb(155, 47, 48),
        error_container: Color32::from_rgb(255, 223, 222),
    };

    const DARK: Self = Self {
        dark: true,
        ink: Color32::from_rgb(225, 236, 229),
        muted: Color32::from_rgb(148, 168, 157),
        rule: Color32::from_rgb(51, 67, 59),
        surface: Color32::from_rgb(18, 25, 22),
        surface_container: Color32::from_rgb(34, 46, 40),
        card: Color32::from_rgb(25, 34, 30),
        primary: Color32::from_rgb(104, 196, 156),
        primary_container: Color32::from_rgb(34, 68, 55),
        on_primary: Color32::from_rgb(13, 30, 23),
        secondary: Color32::from_rgb(224, 164, 108),
        warning: Color32::from_rgb(232, 184, 102),
        warning_container: Color32::from_rgb(60, 46, 24),
        error: Color32::from_rgb(235, 128, 126),
        error_container: Color32::from_rgb(72, 34, 35),
    };

    fn for_dark(dark: bool) -> Self {
        if dark {
            Self::DARK
        } else {
            Self::LIGHT
        }
    }

    fn fan_colors(self) -> [Color32; 2] {
        [self.primary, self.secondary]
    }
}

#[cfg(feature = "live-verification")]
struct LayoutProbe {
    page: Page,
    editor: Editor,
    dark: bool,
    size: [f32; 2],
    output: std::path::PathBuf,
    started: Instant,
    screenshot_requested: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "live-verification")]
static LAYOUT_PROBE: std::sync::OnceLock<LayoutProbe> = std::sync::OnceLock::new();

#[cfg(feature = "live-verification")]
pub fn verify_layout(
    controller: Panel,
    view: &str,
    size: [f32; 2],
    output: std::path::PathBuf,
) -> Result<(), String> {
    let (page, editor, dark) = match view {
        "control" => (Page::Control, Editor::Manual, false),
        "curve" => (Page::Control, Editor::Curve, false),
        "curve-dark" => (Page::Control, Editor::Curve, true),
        "settings" => (Page::Settings, Editor::Manual, false),
        _ => return Err("未知界面".into()),
    };
    LAYOUT_PROBE
        .set(LayoutProbe {
            page,
            editor,
            dark,
            size,
            output,
            started: Instant::now(),
            screenshot_requested: std::sync::atomic::AtomicBool::new(false),
        })
        .map_err(|_| "已启动布局验收".to_owned())?;
    run(move |_| Ok(controller))
}

pub fn run(
    make_panel: impl FnOnce(&egui::Context) -> Result<Panel, String> + 'static,
) -> Result<(), String> {
    let font = crate::font::interface_font()?;
    let viewport = egui::ViewportBuilder::default()
        .with_title("小新风扇控制")
        .with_inner_size([940.0, 780.0])
        .with_min_inner_size([510.0, 445.0])
        .with_decorations(false)
        .with_resizable(true);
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
            set_window_icon(cc);
            install_fonts(&cc.egui_ctx, font);
            let icon = cc.egui_ctx.load_texture(
                "fan-app-icon",
                egui::ColorImage::from_rgba_unmultiplied(
                    [64, 64],
                    include_bytes!("../assets/fan-app.rgba"),
                ),
                egui::TextureOptions::LINEAR,
            );
            let mut app = FanApp::new(make_panel(&cc.egui_ctx)?, icon);
            app.sync_theme(&cc.egui_ctx, true);
            #[cfg(feature = "live-verification")]
            let app = app.with_layout_probe(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|err| format!("启动图形界面失败：{err}"))
}

fn set_window_icon(context: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SendMessageW, ICON_BIG, ICON_SMALL, SM_CXICON, SM_CXSMICON, SM_CYICON,
        SM_CYSMICON, WM_SETICON,
    };

    let Ok(handle) = context.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    for (kind, cx, cy) in [
        (ICON_BIG, SM_CXICON, SM_CYICON),
        (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
    ] {
        unsafe {
            let icon = crate::tray::load_app_icon(GetSystemMetrics(cx), GetSystemMetrics(cy));
            if !icon.is_null() {
                SendMessageW(
                    handle.hwnd.get() as _,
                    WM_SETICON,
                    kind as usize,
                    icon as isize,
                );
            }
        }
    }
}

fn install_fonts(ctx: &egui::Context, font: egui::FontData) {
    let mut fonts = egui::FontDefinitions::empty();
    let key = "Windows Chinese UI".to_owned();
    fonts.font_data.insert(key.clone(), font.into());
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push(key.clone());
    }
    ctx.set_fonts(fonts);
}

fn apply_theme(ctx: &egui::Context, palette: Palette) {
    let mut style = (*ctx.style()).clone();
    style.visuals = if palette.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    style.visuals.panel_fill = palette.surface;
    style.visuals.window_fill = palette.card;
    style.visuals.extreme_bg_color = if palette.dark {
        palette.surface
    } else {
        palette.card
    };
    style.visuals.faint_bg_color = palette.surface_container;
    style.visuals.window_stroke = Stroke::new(1.0_f32, palette.rule);
    style.visuals.widgets.inactive.weak_bg_fill = palette.surface_container;
    style.visuals.widgets.inactive.bg_fill = palette.surface_container;
    style.visuals.widgets.hovered.weak_bg_fill = palette.primary_container;
    style.visuals.widgets.hovered.bg_fill = palette.primary_container;
    style.visuals.widgets.active.weak_bg_fill = palette.primary_container;
    style.visuals.widgets.active.bg_fill = palette.primary_container;
    style.visuals.selection.bg_fill = palette.primary_container;
    style.visuals.selection.stroke.color = palette.primary;
    style.visuals.widgets.noninteractive.bg_stroke.color = palette.rule;
    style.visuals.widgets.noninteractive.fg_stroke.color = palette.ink;
    for widget in [
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
    ] {
        widget.corner_radius = CornerRadius::same(12);
        widget.bg_stroke.color = palette.rule;
        widget.fg_stroke.color = palette.ink;
    }
    style.visuals.override_text_color = Some(palette.ink);
    style.spacing.item_spacing = Vec2::new(10.0, 8.0);
    style.spacing.button_padding = Vec2::new(14.0, 7.0);
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(BODY_TEXT));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(SMALL_TEXT));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(BODY_TEXT));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, FontId::monospace(BODY_TEXT));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, FontId::proportional(SECTION_TEXT));
    ctx.set_style(style);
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
    controller: Panel,
    draft: Settings,
    saved: Settings,
    editor: Editor,
    page: Page,
    icon: egui::TextureHandle,
    startup: Option<startup::State>,
    startup_job: Option<Receiver<Result<startup::State, String>>>,
    startup_error: Option<String>,
    window_preferences: WindowPreferences,
    window_preferences_error: Option<String>,
    applied_dark: bool,
    last_theme_check: Instant,
    minimized: bool,
    pending_message: Option<&'static str>,
    resume_error: Option<String>,
    feedback: Option<(bool, String)>,
    dragging_anchor: Option<(usize, usize)>,
    renaming_profile: Option<String>,
    rename_focus_needed: bool,
}

impl FanApp {
    #[cfg(feature = "live-verification")]
    fn with_layout_probe(mut self, ctx: &egui::Context) -> Self {
        if let Some(probe) = LAYOUT_PROBE.get() {
            self.page = probe.page;
            self.editor = probe.editor;
            self.draft = Settings::default();
            self.draft.ensure_profiles();
            self.saved = self.draft.clone();
            self.feedback = None;
            self.window_preferences = WindowPreferences {
                minimize_to_tray: false,
                theme: if probe.dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
            };
            self.window_preferences_error = None;
            self.sync_theme(ctx, true);
            if self.page == Page::Settings {
                self.run_startup_job(ctx, startup::status);
            } else {
                // Layout verification uses a disconnected Panel. Include both RPM traces
                // and status widths without touching the real controller or requesting IPC.
                let curve_active = probe.editor == Editor::Curve;
                self.controller.mode = if curve_active {
                    Mode::Curve
                } else {
                    Mode::Automatic
                };
                self.controller.applied = if curve_active { [2900, 2900] } else { [0, 0] };
                self.controller.status = if curve_active {
                    "正在按温控曲线调速".into()
                } else {
                    "固件自动调速".into()
                };
                self.controller.reading = Some(crate::hardware::Reading {
                    rpm: [2914, 2876],
                    firmware: [2700, 2600],
                    manual: curve_active,
                    read_only: false,
                });
                self.controller.temps.cpu_c = Some(46.5);
                self.controller.temps.gpu_c = Some(41.0);
                self.controller.temps.gpu_standby = false;
                self.controller.temps.gpu_absent = false;
                self.controller.history = (0..60)
                    .rev()
                    .map(|age| Sample {
                        age: age as f32,
                        rpm: Some([2500 + (age + 3) * 67 % 900, 2400 + age * 53 % 850]),
                    })
                    .collect();
            }
        }
        self
    }

    fn new(controller: Panel, icon: egui::TextureHandle) -> Self {
        let (mut draft, feedback) = match controller.load() {
            Ok(draft) => (draft, None),
            Err(error) => (Settings::default(), Some((false, error))),
        };
        draft.ensure_profiles();
        let saved = draft.clone();
        let (window_preferences, window_preferences_error) = match WindowPreferences::load() {
            Ok(settings) => (settings, None),
            Err(err) => (WindowPreferences::default(), Some(err)),
        };
        let applied_dark = window_preferences.theme.is_dark();
        Self {
            controller,
            draft,
            saved,
            editor: Editor::Manual,
            page: Page::Control,
            icon,
            startup: None,
            startup_job: None,
            startup_error: None,
            window_preferences,
            window_preferences_error,
            applied_dark,
            last_theme_check: Instant::now(),
            minimized: false,
            pending_message: None,
            resume_error: None,
            feedback,
            dragging_anchor: None,
            renaming_profile: None,
            rename_focus_needed: false,
        }
    }

    pub(super) fn palette(&self) -> Palette {
        Palette::for_dark(self.applied_dark)
    }

    pub(super) fn sync_theme(&mut self, ctx: &egui::Context, force: bool) {
        if !force
            && (self.window_preferences.theme != ThemeMode::System
                || self.last_theme_check.elapsed() < THEME_POLL_INTERVAL)
        {
            return;
        }
        self.last_theme_check = Instant::now();
        let dark = self.window_preferences.theme.is_dark();
        if force || dark != self.applied_dark {
            self.applied_dark = dark;
            apply_theme(ctx, Palette::for_dark(dark));
        }
    }

    fn is_read_only(&self) -> bool {
        self.controller.reading.is_some_and(|r| r.read_only)
    }

    fn notify(&mut self, result: Result<(), String>, message: &str) {
        self.feedback = Some(match result {
            Ok(()) => (true, message.to_owned()),
            Err(error) => (false, error),
        });
    }

    fn queued(&mut self, result: Result<(), String>, message: &'static str) {
        match result {
            Ok(()) => {
                self.pending_message = Some(message);
                self.feedback = None;
            }
            Err(error) => self.feedback = Some((false, error)),
        }
    }

    fn tick(&mut self) {
        self.controller.tick();
        if let Some(result) = self.controller.take_result() {
            let message = self.pending_message.take().unwrap_or("后台控制请求已完成");
            self.notify(result, message);
        }
    }

    fn caption(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette();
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
            "关闭面板，后台继续运行",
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
                (palette.error_container, palette.error)
            } else if response.hovered() || response.has_focus() {
                (palette.primary_container, palette.primary)
            } else {
                (palette.surface_container, palette.muted)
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
                    0 if self.window_preferences.minimize_to_tray => {
                        ctx.send_viewport_cmd(ViewportCommand::Close)
                    }
                    0 => {
                        self.on_window_minimized(true);
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                    }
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
            FontId::proportional(SECTION_TEXT),
            palette.ink,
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
        let palette = self.palette();
        ui.horizontal(|ui| {
            for (page, label) in [(Page::Control, "风扇控制"), (Page::Settings, "设置")] {
                if ui
                    .add(segment(label, self.page == page, palette))
                    .clicked()
                    && self.page != page
                {
                    self.page = page;
                    if page == Page::Settings
                        && self.startup.is_none()
                        && self.startup_job.is_none()
                        && self.startup_error.is_none()
                    {
                        self.run_startup_job(ui.ctx(), startup::status);
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new("小新 Pro 16ACH 2021  ·  82L5")
                        .size(SMALL_TEXT)
                        .color(palette.muted),
                );
            });
        });
    }

    fn heading(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette();
        let read_only = self.is_read_only();
        let (mode, accent) = match (self.controller.mode, self.controller.reading.as_ref()) {
            (_, None) => ("等待读取设备", palette.muted),
            (_, Some(r)) if r.read_only => ("只读监控（BIOS 未验证）", palette.warning),
            (Mode::Automatic, Some(r)) if r.manual => ("设备处于手动模式", palette.secondary),
            (Mode::Automatic, _) => ("固件自动", palette.primary),
            (Mode::Manual, _) => ("手动调速", palette.primary),
            (Mode::Curve, _) => ("温控曲线", palette.primary),
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("散热控制")
                    .size(HEADING_TEXT)
                    .strong()
                    .color(palette.ink),
            );
            ui.add_space(4.0);
            marker(ui, accent);
            ui.label(RichText::new(mode).size(BODY_TEXT).strong().color(accent));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let hover = if read_only {
                    "当前 BIOS 版本尚未经过调速验证，已锁定为只读监控模式"
                } else {
                    "立即释放两路风扇控制权"
                };
                if ui
                    .add_enabled(
                        !self.controller.pending() && !read_only,
                        tonal_button("恢复固件自动", palette),
                    )
                    .on_hover_text(hover)
                    .on_disabled_hover_text(hover)
                    .clicked()
                {
                    let result = self.controller.automatic();
                    self.queued(result, "已恢复固件自动控制");
                }
            });
        });
        if read_only {
            notice_banner(
                ui,
                "当前 BIOS 版本尚未经过调速验证，仅开放转速与温度只读监控，已禁止写入 EC 调速寄存器。",
                palette.warning,
                palette.warning_container,
            );
        }
        let status = self.controller.status.as_str();
        if !status.is_empty() && status != mode && status != "固件自动调速" {
            ui.label(RichText::new(status).size(SMALL_TEXT).color(palette.muted));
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

    fn fan_card(&self, ui: &mut egui::Ui, fan: usize, palette: Palette) {
        let reading = self.controller.reading.as_ref();
        let fan_colors = palette.fan_colors();
        ui.scope(|ui| {
            ui.set_min_width(ui.available_width().max(0.0));
            ui.horizontal(|ui| {
                marker(ui, fan_colors[fan]);
                ui.label(
                    RichText::new(format!("风扇 {}", fan + 1))
                        .size(BODY_TEXT)
                        .strong()
                        .color(palette.ink),
                );
            });
            ui.horizontal(|ui| {
                let rpm = reading.map_or_else(|| "—".into(), |r| r.rpm[fan].to_string());
                ui.label(RichText::new(rpm).size(RPM_TEXT).strong().color(palette.ink));
                ui.label(RichText::new("RPM").size(SMALL_TEXT).color(palette.muted));
            });
            let firmware = reading.map_or_else(|| "—".into(), |r| r.firmware[fan].to_string());
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("固件目标 {firmware} RPM"))
                            .size(SMALL_TEXT)
                            .color(palette.muted),
                    )
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
                if self.controller.mode != Mode::Automatic && reading.is_some() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("生效目标 {} RPM", self.controller.applied[fan]))
                                .size(SMALL_TEXT)
                                .strong()
                                .color(fan_colors[fan]),
                        )
                        .wrap_mode(egui::TextWrapMode::Extend),
                    );
                }
            });
        });
    }

    fn readings(&self, ui: &mut egui::Ui) {
        let palette = self.palette();
        panel(palette).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.columns(2, |columns| {
                self.fan_card(&mut columns[0], 0, palette);
                self.fan_card(&mut columns[1], 1, palette);
            });
            ui.separator();
            ui.columns(2, |columns| {
                temperature(
                    &mut columns[0],
                    "CPU 温度",
                    self.controller.temps.cpu_c,
                    false,
                    false,
                    palette,
                );
                temperature(
                    &mut columns[1],
                    "GPU 温度",
                    self.controller.temps.gpu_c,
                    self.controller.temps.gpu_standby,
                    self.controller.temps.gpu_absent,
                    palette,
                );
            });
        });
    }

    fn monitor(&self, ui: &mut egui::Ui) {
        let palette = self.palette();
        self.readings(ui);
        panel(palette).show(ui, |ui| plot(ui, &self.controller.history, palette));
    }

    fn control_page(&mut self, ui: &mut egui::Ui) {
        self.heading(ui);
        ui.add_space(4.0);
        if ui.available_width() >= 960.0 {
            ui.columns(2, |columns| {
                self.monitor(&mut columns[0]);
                self.editor_panel(&mut columns[1]);
            });
        } else {
            self.monitor(ui);
            self.editor_panel(ui);
        }
    }

    fn editor_panel(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette();
        panel(palette).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            self.editor(ui);
        });
    }

    fn profile_bar(&mut self, ui: &mut egui::Ui, palette: Palette) {
        self.draft.ensure_profiles();
        let mut selected = None;
        let mut create_new = false;
        let mut toggle_rename = false;
        let mut delete_active = false;
        let active = self.draft.active_profile;
        let profile_count = self.draft.profiles.len();

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("预设").size(SMALL_TEXT).color(palette.muted));
            for (index, profile) in self.draft.profiles.iter().enumerate() {
                if ui
                    .add(profile_pill(&profile.name, index == active, palette))
                    .clicked()
                    && index != active
                {
                    selected = Some(index);
                }
            }
            ui.add_space(2.0);
            if ui
                .add_enabled(
                    profile_count < MAX_PROFILES,
                    compact_action_button("+ 新建", palette),
                )
                .on_hover_text("基于当前手动转速与温控曲线新建一套预设")
                .clicked()
            {
                create_new = true;
            }
            if ui
                .add(compact_action_button("重命名", palette))
                .on_hover_text("修改当前激活预设的名称")
                .clicked()
            {
                toggle_rename = true;
            }
            if ui
                .add_enabled(profile_count > 1, compact_action_button("删除", palette))
                .on_hover_text("删除当前激活预设（至少保留 1 套预设）")
                .clicked()
            {
                delete_active = true;
            }
        });

        if let Some(index) = selected {
            self.draft.select_profile(index);
            self.renaming_profile = None;
            self.dragging_anchor = None;
        } else if create_new {
            let name = next_custom_profile_name(&self.draft.profiles);
            self.draft.sync_active_profile();
            self.draft.profiles.push(Profile {
                name: name.clone(),
                manual: self.draft.manual,
                curve: self.draft.curve.clone(),
            });
            let next_index = self.draft.profiles.len() - 1;
            self.draft.select_profile(next_index);
            self.renaming_profile = Some(name);
            self.rename_focus_needed = true;
            self.dragging_anchor = None;
        } else if toggle_rename {
            if self.renaming_profile.is_some() {
                self.renaming_profile = None;
            } else if let Some(current) = self.draft.profiles.get(self.draft.active_profile) {
                self.renaming_profile = Some(current.name.clone());
                self.rename_focus_needed = true;
            }
        } else if delete_active && self.draft.profiles.len() > 1 {
            let removed = self.draft.active_profile;
            self.draft.profiles.remove(removed);
            let next_index = removed.min(self.draft.profiles.len() - 1);
            self.draft.select_profile(next_index);
            self.renaming_profile = None;
            self.dragging_anchor = None;
        }

        if let Some(mut name) = self.renaming_profile.take() {
            let mut commit = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("预设名称")
                        .size(SMALL_TEXT)
                        .color(palette.muted),
                );
                let response = ui.add(
                    egui::TextEdit::singleline(&mut name)
                        .desired_width(170.0)
                        .char_limit(24),
                );
                if self.rename_focus_needed {
                    response.request_focus();
                    self.rename_focus_needed = false;
                }
                if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
                if ui.add(compact_action_button("确定", palette)).clicked() {
                    commit = true;
                }
                if ui.add(compact_action_button("取消", palette)).clicked() {
                    cancel = true;
                }
            });
            if commit {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    self.feedback = Some((false, "预设名称不能为空".into()));
                    self.renaming_profile = Some(name);
                } else if let Some(profile) = self.draft.profiles.get_mut(self.draft.active_profile)
                {
                    profile.name = trimmed.to_owned();
                }
            } else if !cancel {
                self.renaming_profile = Some(name);
            }
        }
    }

    fn editor(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette();
        let fan_colors = palette.fan_colors();
        let read_only = self.is_read_only();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("调速设置")
                    .size(SECTION_TEXT)
                    .strong()
                    .color(palette.ink),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(segment("温控曲线", self.editor == Editor::Curve, palette))
                    .clicked()
                {
                    self.editor = Editor::Curve;
                }
                if ui
                    .add(segment("手动目标", self.editor == Editor::Manual, palette))
                    .clicked()
                {
                    self.editor = Editor::Manual;
                }
            });
        });
        ui.separator();
        self.profile_bar(ui, palette);
        ui.separator();

        if self.editor == Editor::Manual {
            let mut changed = false;
            for fan in 0..2 {
                ui.horizontal(|ui| {
                    marker(ui, fan_colors[fan]);
                    ui.label(
                        RichText::new(format!("风扇 {}", fan + 1))
                            .strong()
                            .color(palette.ink),
                    );
                    ui.spacing_mut().slider_width = (ui.available_width() - 136.0).max(70.0);
                    if ui
                        .add(
                            egui::Slider::new(&mut self.draft.manual[fan], MIN_RPM..=MAX_RPM)
                                .step_by(100.0)
                                .suffix(" RPM"),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });
            }
            if changed {
                self.draft.sync_active_profile();
            }
            ui.label(
                RichText::new("实际目标至少为固件当前要求的散热转速。")
                    .small()
                    .color(palette.muted),
            );
        } else {
            self.curve_editor(ui);
        }

        ui.separator();
        let unsaved = self.draft.has_unsaved_tuning(&self.saved);
        if unsaved {
            let notice = if self.draft.resume_on_launch {
                "当前修改尚未保存，点击“保存配置”后下次启动才会按新参数恢复"
            } else {
                "当前修改尚未保存到用户配置文件"
            };
            notice_banner(ui, notice, palette.warning, palette.warning_container);
        }

        ui.horizontal_wrapped(|ui| {
            let apply_text = match self.editor {
                Editor::Manual => "应用手动目标",
                Editor::Curve => "应用温控曲线",
            };
            let apply_disabled_hint = if read_only {
                "当前 BIOS 版本尚未经过调速验证，已禁用调速写入"
            } else {
                "正在等待后台确认"
            };
            if ui
                .add_enabled(
                    !self.controller.pending() && !read_only,
                    filled_button(apply_text, palette),
                )
                .on_disabled_hover_text(apply_disabled_hint)
                .clicked()
            {
                let result = match self.editor {
                    Editor::Manual => self.controller.apply_manual(self.draft.manual),
                    Editor::Curve => self.controller.apply_curve(&self.draft.curve),
                };
                self.queued(result, "调速设置已应用");
            }
            let save_label = if unsaved {
                "保存配置 *"
            } else {
                "保存配置"
            };
            if ui
                .add_enabled(
                    !self.controller.pending(),
                    tonal_button(save_label, palette),
                )
                .on_hover_text("将当前编辑的手动目标、温控曲线和全部预设保存到用户配置")
                .clicked()
            {
                self.draft.sync_active_profile();
                let result = self.controller.save(&self.draft);
                if result.is_ok() {
                    self.saved = self.draft.clone();
                }
                self.notify(result, "已保存调速配置与预设");
            }
            if ui
                .add_enabled(
                    !self.controller.pending(),
                    tonal_button("读取配置", palette),
                )
                .on_hover_text("用已保存的配置替换编辑区")
                .clicked()
            {
                match self.controller.load() {
                    Ok(mut settings) => {
                        settings.ensure_profiles();
                        self.draft = settings.clone();
                        self.saved = settings;
                        self.renaming_profile = None;
                        self.dragging_anchor = None;
                        self.feedback = Some((true, "已读取配置，点击应用后生效".into()));
                    }
                    Err(error) => self.feedback = Some((false, error)),
                }
            }
        });
        if read_only {
            ui.label(
                RichText::new("只读监控模式：可预览或保存配置方案，但无法向未验证 BIOS 写入风扇目标。")
                    .size(SMALL_TEXT)
                    .color(palette.warning),
            );
        }
        if self.controller.pending() {
            ui.label(RichText::new("正在等待后台确认…").color(palette.muted));
        } else if let Some((ok, text)) = &self.feedback {
            ui.colored_label(if *ok { palette.primary } else { palette.error }, text);
        }
    }

    fn curve_plot(&mut self, ui: &mut egui::Ui, palette: Palette) {
        const PLOT_MIN_TEMP: f32 = 20.0;
        const PLOT_MAX_TEMP: f32 = 90.0;
        const PLOT_MIN_RPM: f32 = MIN_RPM as f32;
        const PLOT_MAX_RPM: f32 = MAX_RPM as f32;

        let fan_colors = palette.fan_colors();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("曲线预览（可拖拽锚点）")
                    .size(SMALL_TEXT)
                    .color(palette.muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new("风扇 2（虚线/空心）")
                        .size(SMALL_TEXT)
                        .color(fan_colors[1]),
                );
                hollow_marker(ui, fan_colors[1], palette.card);
                ui.add_space(4.0);
                ui.label(
                    RichText::new("风扇 1（实线/实心）")
                        .size(SMALL_TEXT)
                        .color(fan_colors[0]),
                );
                marker(ui, fan_colors[0]);
            });
        });

        let (rect, response) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), 168.0),
            Sense::click_and_drag(),
        );
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 12, palette.surface);
        p.rect_stroke(
            rect,
            12,
            Stroke::new(1.0_f32, palette.rule),
            StrokeKind::Inside,
        );

        let inner = Rect::from_min_max(
            rect.min + Vec2::new(48.0, 24.0),
            rect.max - Vec2::new(14.0, 24.0),
        );
        if inner.width() <= 10.0 || inner.height() <= 10.0 {
            return;
        }

        let temp_to_x = |temp: f32| {
            inner.left()
                + ((temp - PLOT_MIN_TEMP) / (PLOT_MAX_TEMP - PLOT_MIN_TEMP)).clamp(0.0, 1.0)
                    * inner.width()
        };
        let rpm_to_y = |rpm: f32| {
            inner.bottom()
                - ((rpm - PLOT_MIN_RPM) / (PLOT_MAX_RPM - PLOT_MIN_RPM)).clamp(0.0, 1.0)
                    * inner.height()
        };
        let x_to_temp = |x: f32| {
            let ratio = ((x - inner.left()) / inner.width()).clamp(0.0, 1.0);
            (PLOT_MIN_TEMP + ratio * (PLOT_MAX_TEMP - PLOT_MIN_TEMP)).round() as i32
        };
        let y_to_rpm = |y: f32| {
            let ratio = ((inner.bottom() - y) / inner.height()).clamp(0.0, 1.0);
            let raw = PLOT_MIN_RPM + ratio * (PLOT_MAX_RPM - PLOT_MIN_RPM);
            ((raw / 100.0).round() as u32 * 100).clamp(MIN_RPM, MAX_RPM)
        };

        let small_font = FontId::proportional(SMALL_TEXT - 1.0);

        // Horizontal RPM gridlines
        for rpm in [2000u32, 3500, 5000, 6500, 7300] {
            let y = rpm_to_y(rpm as f32);
            p.line_segment(
                [Pos2::new(inner.left(), y), Pos2::new(inner.right(), y)],
                Stroke::new(1.0_f32, palette.rule),
            );
            p.text(
                Pos2::new(inner.left() - 6.0, y),
                Align2::RIGHT_CENTER,
                rpm.to_string(),
                small_font.clone(),
                palette.muted,
            );
        }

        // Vertical temperature gridlines
        for temp in [20, 35, 50, 65, 80, 90] {
            let x = temp_to_x(temp as f32);
            p.line_segment(
                [Pos2::new(x, inner.top()), Pos2::new(x, inner.bottom())],
                Stroke::new(1.0_f32, palette.rule),
            );
            p.text(
                Pos2::new(x, inner.bottom() + 4.0),
                if temp == 20 {
                    Align2::LEFT_TOP
                } else if temp == 90 {
                    Align2::RIGHT_TOP
                } else {
                    Align2::CENTER_TOP
                },
                format!("{temp}°"),
                small_font.clone(),
                palette.muted,
            );
        }

        // Thermal boost boundary lines: 85°C (GPU) & 90°C (CPU)
        // Place labels near the lower-right inside the plot where fan curves stay high,
        // keeping the top margin dedicated to the live control temperature badge.
        if !self.controller.temps.gpu_absent {
            let x85 = temp_to_x(85.0);
            p.extend(egui::Shape::dashed_line(
                &[Pos2::new(x85, inner.top()), Pos2::new(x85, inner.bottom())],
                Stroke::new(1.2_f32, palette.warning.gamma_multiply(0.8)),
                4.0,
                3.0,
            ));
            p.text(
                Pos2::new(x85 - 4.0, inner.bottom() - 20.0),
                Align2::RIGHT_BOTTOM,
                "85° GPU强冷",
                small_font.clone(),
                palette.warning,
            );
        }
        let x90 = temp_to_x(90.0);
        p.extend(egui::Shape::dashed_line(
            &[Pos2::new(x90, inner.top()), Pos2::new(x90, inner.bottom())],
            Stroke::new(1.4_f32, palette.error.gamma_multiply(0.85)),
            4.0,
            3.0,
        ));
        p.text(
            Pos2::new(x90 - 4.0, inner.bottom() - 4.0),
            Align2::RIGHT_BOTTOM,
            "90° CPU强冷",
            small_font.clone(),
            palette.error,
        );

        // Pointer hit-testing and drag handling
        let pointer_pos = response.interact_pointer_pos().or_else(|| response.hover_pos());
        let find_nearest_anchor =
            |curve: &[Point], cursor: Pos2, max_dist: f32| -> Option<(usize, usize)> {
                let mut best: Option<(usize, usize, f32)> = None;
                for (idx, pt) in curve.iter().enumerate() {
                    let x = temp_to_x(pt.temp as f32);
                    for fan in 0..2 {
                        let y = rpm_to_y(pt.rpm[fan] as f32);
                        let dist = cursor.distance(Pos2::new(x, y));
                        if dist <= max_dist && best.is_none_or(|(_, _, best_d)| dist < best_d) {
                            best = Some((idx, fan, dist));
                        }
                    }
                }
                best.map(|(idx, fan, _)| (idx, fan))
            };

        if response.drag_started() {
            if let Some(cursor) = response.interact_pointer_pos() {
                self.dragging_anchor = find_nearest_anchor(&self.draft.curve, cursor, 15.0);
            }
        }
        if response.dragged() {
            if let (Some((idx, fan)), Some(cursor)) =
                (self.dragging_anchor, response.interact_pointer_pos())
            {
                if idx < self.draft.curve.len() {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    let raw_temp = x_to_temp(cursor.x);
                    let raw_rpm = y_to_rpm(cursor.y);
                    let (next_temp, next_rpm) =
                        clamp_curve_drag(&self.draft.curve, idx, fan, raw_temp, raw_rpm);
                    let pt = &mut self.draft.curve[idx];
                    if pt.temp != next_temp || pt.rpm[fan] != next_rpm {
                        pt.temp = next_temp;
                        pt.rpm[fan] = next_rpm;
                        self.draft.sync_active_profile();
                    }
                }
            }
        } else if response.drag_stopped() || !ui.input(|i| i.pointer.primary_down()) {
            self.dragging_anchor = None;
        }

        let hovered_anchor = if self.dragging_anchor.is_some() {
            self.dragging_anchor
        } else {
            pointer_pos.and_then(|cursor| find_nearest_anchor(&self.draft.curve, cursor, 13.0))
        };
        if self.dragging_anchor.is_none() && hovered_anchor.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }

        // Live control temperature vertical dashed cursor
        if let Some(live_temp) = self.controller.temps.control_c() {
            let clamped = live_temp.clamp(PLOT_MIN_TEMP, PLOT_MAX_TEMP);
            let cx = temp_to_x(clamped);
            p.extend(egui::Shape::dashed_line(
                &[Pos2::new(cx, inner.top()), Pos2::new(cx, inner.bottom())],
                Stroke::new(1.5_f32, palette.primary),
                4.0,
                3.0,
            ));
            let badge_text = format!("当前 {live_temp:.1}°C");
            let galley = p.layout_no_wrap(badge_text, small_font.clone(), palette.primary);
            let pad = Vec2::new(6.0, 2.0);
            let badge_size = galley.size() + pad * 2.0;
            let badge_x = (cx - badge_size.x * 0.5)
                .clamp(inner.left(), (inner.right() - badge_size.x).max(inner.left()));
            let badge_rect =
                Rect::from_min_size(Pos2::new(badge_x, rect.top() + 3.0), badge_size);
            p.rect_filled(badge_rect, 6, palette.primary_container);
            p.galley(badge_rect.min + pad, galley, palette.primary);
        }

        // Draw curves (Fan 1 solid, Fan 2 dashed) including flat clamped extensions
        if let (Some(first), Some(last)) = (self.draft.curve.first(), self.draft.curve.last()) {
            for (fan, color) in fan_colors.into_iter().enumerate() {
                let mut main_pts: Vec<Pos2> = Vec::with_capacity(self.draft.curve.len());
                for pt in &self.draft.curve {
                    main_pts.push(Pos2::new(
                        temp_to_x(pt.temp as f32),
                        rpm_to_y(pt.rpm[fan] as f32),
                    ));
                }
                let muted_stroke = Stroke::new(1.4_f32, color.gamma_multiply(0.45));
                if first.temp > MIN_CURVE_TEMP {
                    let start = Pos2::new(temp_to_x(PLOT_MIN_TEMP), main_pts[0].y);
                    if fan == 0 {
                        p.line_segment([start, main_pts[0]], muted_stroke);
                    } else {
                        p.extend(egui::Shape::dashed_line(
                            &[start, main_pts[0]],
                            muted_stroke,
                            4.0,
                            3.0,
                        ));
                    }
                }
                if (last.temp as f32) < PLOT_MAX_TEMP {
                    let end = Pos2::new(
                        temp_to_x(PLOT_MAX_TEMP),
                        main_pts[main_pts.len() - 1].y,
                    );
                    let tail_start = main_pts[main_pts.len() - 1];
                    if fan == 0 {
                        p.line_segment([tail_start, end], muted_stroke);
                    } else {
                        p.extend(egui::Shape::dashed_line(
                            &[tail_start, end],
                            muted_stroke,
                            4.0,
                            3.0,
                        ));
                    }
                }
                if main_pts.len() > 1 {
                    if fan == 0 {
                        p.add(egui::Shape::line(main_pts, Stroke::new(2.2_f32, color)));
                    } else {
                        p.extend(egui::Shape::dashed_line(
                            &main_pts,
                            Stroke::new(2.0_f32, color),
                            6.0,
                            3.5,
                        ));
                    }
                }
            }

            // Draw interactive anchors
            for (idx, pt) in self.draft.curve.iter().enumerate() {
                let x = temp_to_x(pt.temp as f32);
                let y0 = rpm_to_y(pt.rpm[0] as f32);
                let y1 = rpm_to_y(pt.rpm[1] as f32);
                let overlapping = (y0 - y1).abs() < 3.0;

                // Fan 1: solid filled anchor
                let active0 = hovered_anchor == Some((idx, 0));
                if active0 {
                    p.circle_filled(
                        Pos2::new(x, y0),
                        10.5,
                        fan_colors[0].gamma_multiply(0.24),
                    );
                }
                let r0 = if active0 { 6.0 } else { 4.8 };
                p.circle(
                    Pos2::new(x, y0),
                    r0,
                    fan_colors[0],
                    Stroke::new(1.3_f32, palette.card),
                );

                // Fan 2: hollow / double-ring anchor
                let active1 = hovered_anchor == Some((idx, 1));
                if active1 {
                    p.circle_filled(
                        Pos2::new(x, y1),
                        11.0,
                        fan_colors[1].gamma_multiply(0.24),
                    );
                }
                if overlapping {
                    let r1 = if active1 { 8.0 } else { 7.0 };
                    p.circle_stroke(Pos2::new(x, y1), r1, Stroke::new(2.0_f32, fan_colors[1]));
                } else {
                    let r1 = if active1 { 6.2 } else { 5.0 };
                    p.circle(
                        Pos2::new(x, y1),
                        r1,
                        palette.card,
                        Stroke::new(2.1_f32, fan_colors[1]),
                    );
                    p.circle_filled(Pos2::new(x, y1), 1.6, fan_colors[1]);
                }
            }

            // Draw hover/drag tooltip bubble
            if let Some((idx, fan)) = hovered_anchor {
                if let Some(pt) = self.draft.curve.get(idx) {
                    let anchor = Pos2::new(
                        temp_to_x(pt.temp as f32),
                        rpm_to_y(pt.rpm[fan] as f32),
                    );
                    let tip_text = if pt.rpm[0] == pt.rpm[1] && self.dragging_anchor.is_none() {
                        format!("{} °C · 双风扇 {} RPM", pt.temp, pt.rpm[0])
                    } else {
                        format!("风扇 {} · {} °C / {} RPM", fan + 1, pt.temp, pt.rpm[fan])
                    };
                    let galley = p.layout_no_wrap(tip_text, small_font, palette.ink);
                    let pad = Vec2::new(8.0, 4.0);
                    let size = galley.size() + pad * 2.0;
                    let mut tip_x = anchor.x - size.x * 0.5;
                    tip_x = tip_x.clamp(
                        rect.left() + 6.0,
                        (rect.right() - size.x - 6.0).max(rect.left() + 6.0),
                    );
                    let tip_y = if anchor.y - size.y - 12.0 >= rect.top() + 4.0 {
                        anchor.y - size.y - 12.0
                    } else {
                        (anchor.y + 12.0).min(rect.bottom() - size.y - 4.0)
                    };
                    let tip_rect = Rect::from_min_size(Pos2::new(tip_x, tip_y), size);
                    p.rect_filled(tip_rect, 8, palette.card);
                    p.rect_stroke(
                        tip_rect,
                        8,
                        Stroke::new(1.0_f32, fan_colors[fan]),
                        StrokeKind::Inside,
                    );
                    p.galley(tip_rect.min + pad, galley, palette.ink);
                }
            }
        }
    }

    fn curve_editor(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette();
        let fan_colors = palette.fan_colors();
        let intro = if self.controller.temps.gpu_absent {
            "当前为集显机型，按 CPU 温度线性调速。缺少温度读数时保持当前转速目标。"
        } else {
            "按 CPU 与 GPU 中较高的温度线性调速。缺少温度读数或独显休眠时保持当前转速目标。"
        };
        ui.label(RichText::new(intro).color(palette.muted));

        self.curve_plot(ui, palette);
        ui.add_space(4.0);

        let count = self.draft.curve.len();
        let mut remove = None;
        let mut mutated = false;
        egui::Grid::new("curve-points")
            .striped(true)
            .spacing([14.0, 4.0])
            .show(ui, |ui| {
                ui.strong("温度");
                ui.colored_label(fan_colors[0], "风扇 1");
                ui.colored_label(fan_colors[1], "风扇 2");
                ui.end_row();
                for (index, point) in self.draft.curve.iter_mut().enumerate() {
                    if ui
                        .add(
                            egui::DragValue::new(&mut point.temp)
                                .range(MIN_CURVE_TEMP..=MAX_CURVE_TEMP)
                                .suffix(" °C"),
                        )
                        .changed()
                    {
                        mutated = true;
                    }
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
                            mutated = true;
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
            self.dragging_anchor = None;
            mutated = true;
        }
        let mut add_point = false;
        ui.horizontal(|ui| {
            add_point = ui
                .add_enabled(self.draft.curve.len() < 12, egui::Button::new("添加温度点"))
                .clicked();
        });
        if add_point {
            if let Some((index, point)) = next_point(&self.draft.curve) {
                self.draft.curve.insert(index, point);
                self.dragging_anchor = None;
                mutated = true;
            } else {
                self.feedback = Some((false, "请先将温度点按从低到高排列".into()));
            }
        }
        if mutated {
            self.draft.sync_active_profile();
        }
        ui.label(
            RichText::new("可直接在上方曲线图拖拽圆点，或在表格中精确输入；温度须递增，转速须持平或递增。")
                .small()
                .color(palette.muted),
        );
    }
}

fn clamp_curve_drag(
    curve: &[Point],
    idx: usize,
    fan: usize,
    raw_temp: i32,
    raw_rpm: u32,
) -> (i32, u32) {
    let current = curve[idx];
    let min_temp = if idx > 0 {
        curve[idx - 1].temp.saturating_add(1)
    } else {
        MIN_CURVE_TEMP
    };
    let max_temp = if idx + 1 < curve.len() {
        curve[idx + 1].temp.saturating_sub(1)
    } else {
        MAX_CURVE_TEMP
    };
    let next_temp = if min_temp <= max_temp {
        raw_temp
            .clamp(min_temp, max_temp)
            .clamp(MIN_CURVE_TEMP, MAX_CURVE_TEMP)
    } else {
        current.temp
    };

    let snapped_rpm = ((raw_rpm.saturating_add(50)) / 100 * 100).clamp(MIN_RPM, MAX_RPM);
    let min_rpm = if idx > 0 {
        curve[idx - 1].rpm[fan]
    } else {
        MIN_RPM
    };
    let max_rpm = if idx + 1 < curve.len() {
        curve[idx + 1].rpm[fan]
    } else {
        MAX_RPM
    };
    let next_rpm = if min_rpm <= max_rpm {
        snapped_rpm.clamp(min_rpm, max_rpm).clamp(MIN_RPM, MAX_RPM)
    } else {
        current.rpm[fan]
    };
    (next_temp, next_rpm)
}

fn next_custom_profile_name(profiles: &[Profile]) -> String {
    for index in 1..=99 {
        let candidate = format!("自定义 {index}");
        if !profiles.iter().any(|profile| profile.name == candidate) {
            return candidate;
        }
    }
    "新预设".to_owned()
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
    if last.temp < MAX_CURVE_TEMP {
        return Some((
            curve.len(),
            Point {
                temp: (last.temp + 5).min(MAX_CURVE_TEMP),
                rpm: last.rpm,
            },
        ));
    }
    (first.temp > MIN_CURVE_TEMP).then(|| {
        (
            0,
            Point {
                temp: (first.temp - 5).max(MIN_CURVE_TEMP),
                rpm: first.rpm,
            },
        )
    })
}

pub(super) fn panel(palette: Palette) -> Frame {
    Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0_f32, palette.rule))
        .inner_margin(Margin::symmetric(18, 12))
        .corner_radius(20)
}

pub(super) fn segment(label: &str, selected: bool, palette: Palette) -> egui::Button<'_> {
    let color = if selected {
        palette.primary
    } else {
        palette.muted
    };
    egui::Button::new(RichText::new(label).strong().color(color))
        .fill(if selected {
            palette.primary_container
        } else {
            Color32::TRANSPARENT
        })
        .corner_radius(18)
        .min_size(Vec2::new(74.0, 32.0))
}

fn profile_pill(label: &str, selected: bool, palette: Palette) -> egui::Button<'_> {
    let color = if selected {
        palette.primary
    } else {
        palette.ink
    };
    egui::Button::new(RichText::new(label).size(SMALL_TEXT).strong().color(color))
        .fill(if selected {
            palette.primary_container
        } else {
            palette.surface_container
        })
        .stroke(Stroke::new(
            1.0_f32,
            if selected {
                palette.primary
            } else {
                palette.rule
            },
        ))
        .corner_radius(14)
        .min_size(Vec2::new(0.0, 28.0))
}

fn compact_action_button(label: &str, palette: Palette) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).size(SMALL_TEXT).color(palette.muted))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::new(1.0_f32, palette.rule))
        .corner_radius(14)
        .min_size(Vec2::new(0.0, 28.0))
}

fn filled_button(label: &str, palette: Palette) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).strong().color(palette.on_primary))
        .fill(palette.primary)
        .corner_radius(20)
        .min_size(Vec2::new(114.0, 38.0))
}

fn tonal_button(label: &str, palette: Palette) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).strong().color(palette.primary))
        .fill(palette.surface_container)
        .corner_radius(19)
        .min_size(Vec2::new(0.0, 38.0))
}

fn notice_banner(ui: &mut egui::Ui, text: &str, foreground: Color32, background: Color32) {
    Frame::new()
        .fill(background)
        .corner_radius(12)
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(SMALL_TEXT).color(foreground));
        });
}

fn marker(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

fn hollow_marker(ui: &mut egui::Ui, color: Color32, fill: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    ui.painter()
        .circle(rect.center(), 3.8, fill, Stroke::new(1.8_f32, color));
}

fn temperature(
    ui: &mut egui::Ui,
    name: &str,
    value: Option<f32>,
    standby: bool,
    absent: bool,
    palette: Palette,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).size(SMALL_TEXT).color(palette.muted));
        let (text, color) = match value {
            Some(v) => (format!("{v:.1} °C"), palette.ink),
            None if absent => ("无独立显卡".to_owned(), palette.muted),
            None if standby => ("独显休眠".to_owned(), palette.muted),
            None => ("暂无读数".to_owned(), palette.muted),
        };
        ui.label(RichText::new(text).size(SECTION_TEXT).strong().color(color));
    });
}

#[cfg(feature = "live-verification")]
fn capture_layout(ctx: &egui::Context) {
    use std::{io::Write, sync::atomic::Ordering};
    let Some(probe) = LAYOUT_PROBE.get() else {
        return;
    };
    if probe.started.elapsed() < Duration::from_millis(1600) {
        ctx.request_repaint_after(
            Duration::from_millis(1600).saturating_sub(probe.started.elapsed()),
        );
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

fn resize_edges(ctx: &egui::Context, palette: Palette) {
    use egui::viewport::ResizeDirection as Dir;

    if ctx.input(|input| input.viewport().maximized == Some(true)) {
        return;
    }
    let screen = ctx.screen_rect();
    const EDGE: f32 = 6.0;
    const CORNER: f32 = 14.0;

    let zones = [
        (
            "nw",
            Rect::from_min_size(screen.left_top(), Vec2::splat(CORNER)),
            Dir::NorthWest,
            CursorIcon::ResizeNwSe,
            false,
        ),
        (
            "ne",
            Rect::from_min_size(
                Pos2::new(screen.right() - CORNER, screen.top()),
                Vec2::splat(CORNER),
            ),
            Dir::NorthEast,
            CursorIcon::ResizeNeSw,
            false,
        ),
        (
            "sw",
            Rect::from_min_size(
                Pos2::new(screen.left(), screen.bottom() - CORNER),
                Vec2::splat(CORNER),
            ),
            Dir::SouthWest,
            CursorIcon::ResizeNeSw,
            false,
        ),
        (
            "se",
            Rect::from_min_size(
                Pos2::new(screen.right() - CORNER, screen.bottom() - CORNER),
                Vec2::splat(CORNER),
            ),
            Dir::SouthEast,
            CursorIcon::ResizeNwSe,
            true,
        ),
        (
            "n",
            Rect::from_min_max(
                Pos2::new(screen.left() + CORNER, screen.top()),
                Pos2::new(screen.right() - CORNER, screen.top() + EDGE),
            ),
            Dir::North,
            CursorIcon::ResizeVertical,
            false,
        ),
        (
            "s",
            Rect::from_min_max(
                Pos2::new(screen.left() + CORNER, screen.bottom() - EDGE),
                Pos2::new(screen.right() - CORNER, screen.bottom()),
            ),
            Dir::South,
            CursorIcon::ResizeVertical,
            false,
        ),
        (
            "w",
            Rect::from_min_max(
                Pos2::new(screen.left(), screen.top() + CORNER),
                Pos2::new(screen.left() + EDGE, screen.bottom() - CORNER),
            ),
            Dir::West,
            CursorIcon::ResizeHorizontal,
            false,
        ),
        (
            "e",
            Rect::from_min_max(
                Pos2::new(screen.right() - EDGE, screen.top() + CORNER),
                Pos2::new(screen.right(), screen.bottom() - CORNER),
            ),
            Dir::East,
            CursorIcon::ResizeHorizontal,
            false,
        ),
    ];

    for (tag, zone, direction, cursor, draw_grip) in zones {
        if zone.width() <= 0.0 || zone.height() <= 0.0 {
            continue;
        }
        egui::Area::new(egui::Id::new(("window-resize", tag)))
            .fixed_pos(zone.min)
            .constrain(false)
            .order(egui::Order::Foreground)
            .movable(false)
            .show(ctx, |ui| {
                let (rect, response) = ui.allocate_exact_size(zone.size(), Sense::drag());
                let response = response.on_hover_cursor(cursor);
                if draw_grip {
                    let color = if response.hovered() {
                        palette.primary
                    } else {
                        palette.rule
                    };
                    for length in [9.0, 4.5] {
                        ui.painter().line_segment(
                            [
                                rect.max - Vec2::new(length + 2.0, 2.0),
                                rect.max - Vec2::new(2.0, length + 2.0),
                            ],
                            Stroke::new(1.2_f32, color),
                        );
                    }
                }
                if response.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
                }
            });
    }
}

fn plot(ui: &mut egui::Ui, history: &[Sample], palette: Palette) {
    let fan_colors = palette.fan_colors();
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("转速走势")
                .size(SECTION_TEXT)
                .strong()
                .color(palette.ink),
        );
        ui.label(
            RichText::new("近 60 秒 · RPM")
                .size(SMALL_TEXT)
                .color(palette.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            for (fan, color) in fan_colors.into_iter().enumerate().rev() {
                ui.label(
                    RichText::new(format!("风扇 {}", fan + 1))
                        .size(SMALL_TEXT)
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
    let font = FontId::proportional(SMALL_TEXT);
    for value in [0, 2000, 4000, 6000, 8000] {
        let y = inner.bottom() - value as f32 / 8000.0 * inner.height();
        p.line_segment(
            [Pos2::new(inner.left(), y), Pos2::new(inner.right(), y)],
            Stroke::new(1.0_f32, palette.rule),
        );
        p.text(
            Pos2::new(inner.left() - 5.0, y),
            Align2::RIGHT_CENTER,
            value.to_string(),
            font.clone(),
            palette.muted,
        );
    }
    p.text(
        Pos2::new(inner.left(), rect.bottom()),
        Align2::LEFT_BOTTOM,
        "−60 s",
        font.clone(),
        palette.muted,
    );
    p.text(
        Pos2::new(inner.center().x, rect.bottom()),
        Align2::CENTER_BOTTOM,
        "−30 s",
        font.clone(),
        palette.muted,
    );
    p.text(
        Pos2::new(inner.right(), rect.bottom()),
        Align2::RIGHT_BOTTOM,
        "现在",
        font.clone(),
        palette.muted,
    );
    if !history.iter().any(|sample| sample.rpm.is_some()) {
        p.text(
            inner.center(),
            Align2::CENTER_CENTER,
            "等待读取转速",
            font,
            palette.muted,
        );
        return;
    }
    for (fan, color) in fan_colors.iter().copied().enumerate() {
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
            let age = sample.age;
            if age > 60.0 {
                continue;
            }
            let pos = Pos2::new(
                inner.right() - age / 60.0 * inner.width(),
                inner.bottom() - (rpm[fan] as f32 / 8000.0).clamp(0.0, 1.0) * inner.height(),
            );
            if previous.is_some_and(|last: f32| (last - age).abs() >= 3.0) {
                draw(&points);
                points.clear();
            }
            points.push(pos);
            previous = Some(age);
        }
        draw(&points);
    }
}

impl eframe::App for FanApp {
    fn on_window_minimized(&mut self, minimized: bool) {
        self.minimized = minimized;
        self.controller
            .observe(!minimized && self.page == Page::Control);
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        // This panel only draws text and simple shapes. A 16K-wide atlas,
        // chosen from the GPU's maximum texture size, wastes memory here.
        input.max_texture_side = Some(input.max_texture_side.unwrap_or(2048).min(2048));
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync_theme(ctx, false);
        self.tick();
        self.poll_startup_job();
        let palette = self.palette();
        let maximized = ctx.input(|input| input.viewport().maximized == Some(true));
        let outer_stroke = if maximized {
            Stroke::NONE
        } else {
            Stroke::new(1.0_f32, palette.rule)
        };
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.surface)
                    .stroke(outer_stroke)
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
                                        Page::Control => self.control_page(ui),
                                        Page::Settings => self.settings(ui),
                                    }
                                    ui.add_space(8.0);
                                });
                        },
                    );
                });
            });
        resize_edges(ctx, palette);
        #[cfg(feature = "live-verification")]
        capture_layout(ctx);
        self.controller
            .observe(!self.minimized && self.page == Page::Control);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_drag_enforces_monotonic_temp_rpm_and_100_step_without_panicking() {
        let curve = vec![
            Point {
                temp: 40,
                rpm: [2500, 2600],
            },
            Point {
                temp: 55,
                rpm: [3500, 3600],
            },
            Point {
                temp: 70,
                rpm: [5000, 5200],
            },
        ];

        // Middle point clamped strictly between 41..=69 °C and 2500..=5000 RPM, snapped to 100.
        assert_eq!(clamp_curve_drag(&curve, 1, 0, 35, 2240), (41, 2500));
        assert_eq!(clamp_curve_drag(&curve, 1, 0, 80, 5660), (69, 5000));
        assert_eq!(clamp_curve_drag(&curve, 1, 1, 60, 4160), (60, 4200));

        // Endpoints clamped to global [20..=89] and [2000..=7300].
        assert_eq!(clamp_curve_drag(&curve, 0, 0, 10, 1500), (20, 2000));
        assert_eq!(clamp_curve_drag(&curve, 2, 1, 95, 8000), (89, 7300));

        // Edge case: 2-point curve with 1°C separation must not panic.
        let tight = vec![
            Point {
                temp: 40,
                rpm: [3000, 3000],
            },
            Point {
                temp: 41,
                rpm: [3000, 3000],
            },
        ];
        assert_eq!(clamp_curve_drag(&tight, 0, 0, 50, 3200), (40, 3000));
        assert_eq!(clamp_curve_drag(&tight, 1, 0, 30, 2500), (41, 3000));

        // Edge case: temporarily non-monotonic points from manual table edit must not panic.
        let inverted = vec![
            Point {
                temp: 60,
                rpm: [4500, 4500],
            },
            Point {
                temp: 50,
                rpm: [4000, 4000],
            },
            Point {
                temp: 40,
                rpm: [3500, 3500],
            },
        ];
        assert_eq!(clamp_curve_drag(&inverted, 1, 0, 55, 4200), (50, 4000));
    }

    #[test]
    fn custom_profile_name_skips_existing_names() {
        let profiles = vec![
            Profile {
                name: "静音".into(),
                manual: [2500, 2500],
                curve: vec![],
            },
            Profile {
                name: "自定义 1".into(),
                manual: [3000, 3000],
                curve: vec![],
            },
        ];
        assert_eq!(next_custom_profile_name(&profiles), "自定义 2");
    }
}
