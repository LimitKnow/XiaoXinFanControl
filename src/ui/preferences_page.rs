use eframe::egui::{
    self, Align2, Color32, FontId, Frame, Margin, Pos2, RichText, Sense, Stroke, StrokeKind, Vec2,
    WidgetInfo, WidgetType,
};

use super::{
    panel, FanApp, BODY_TEXT, ERROR, ERROR_CONTAINER, HEADING_TEXT, INK, MUTED, PRIMARY,
    PRIMARY_CONTAINER, RULE, SECTION_TEXT, SMALL_TEXT, SURFACE_CONTAINER,
};
use crate::{startup, window_preferences::WindowPreferences};

impl FanApp {
    pub(super) fn settings(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("设置").size(HEADING_TEXT).color(INK));

        panel().show(ui, |ui| {
            section_title(ui, "开机启动");
            let (enabled, tray) = self
                .startup
                .as_ref()
                .map_or((false, false), |state| (state.enabled, state.tray));
            let editable = self.startup.is_some() && self.startup_job.is_none();
            let toggle_enabled = switch_row(
                ui,
                "开机自启",
                "登录 Windows 后启动小新风扇控制。",
                enabled,
                editable,
            );
            ui.separator();
            let toggle_tray = switch_row(
                ui,
                "自启后缩到系统托盘",
                if enabled {
                    "启动后可从系统托盘打开窗口。"
                } else {
                    "开启「开机自启」后可用。"
                },
                tray,
                editable && enabled,
            );

            if toggle_enabled || toggle_tray {
                let next_enabled = enabled ^ toggle_enabled;
                let next_tray = (tray ^ toggle_tray) && next_enabled;
                self.run_startup_job(ui.ctx(), move || {
                    startup::configure(next_enabled, next_tray)
                });
            }
            if self.startup_job.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("正在读取或更新启动设置…")
                            .size(SMALL_TEXT)
                            .color(MUTED),
                    );
                });
            }
            if let Some(error) = &self.startup_error {
                error_notice(ui, error);
                if ui.small_button("重新读取").clicked() {
                    self.run_startup_job(ui.ctx(), startup::status);
                }
            }
        });

        panel().show(ui, |ui| {
            section_title(ui, "调速偏好");
            if switch_row(
                ui,
                "启动时恢复上次调速模式",
                "后台启动后检查温度与风扇，再用已保存的配置恢复上次模式。",
                self.draft.resume_on_launch,
                !self.controller.pending(),
            ) {
                let enabled = !self.draft.resume_on_launch;
                // A settings-page toggle must not implicitly commit an unsaved curve.
                let save = self.controller.load().and_then(|mut stored| {
                    stored.resume_on_launch = enabled;
                    self.controller.save(&stored)
                });
                match save {
                    Ok(()) => {
                        self.draft.resume_on_launch = enabled;
                        self.resume_error = None;
                    }
                    Err(error) => self.resume_error = Some(error),
                }
            }
            if let Some(error) = &self.resume_error {
                error_notice(ui, error);
            }
        });

        panel().show(ui, |ui| {
            section_title(ui, "窗口行为");
            if switch_row(
                ui,
                "最小化到系统托盘",
                "最小化时关闭面板，从托盘重新打开。后台继续调速。",
                self.window_preferences.minimize_to_tray,
                true,
            ) {
                let next = WindowPreferences {
                    minimize_to_tray: !self.window_preferences.minimize_to_tray,
                };
                match next.save() {
                    Ok(()) => {
                        self.window_preferences = next;
                        self.window_preferences_error = None;
                    }
                    Err(error) => self.window_preferences_error = Some(error),
                }
            }
            ui.label(
                RichText::new("从托盘菜单退出程序，会将两颗风扇交还固件。")
                    .small()
                    .color(MUTED),
            );
            if let Some(error) = &self.window_preferences_error {
                error_notice(ui, error);
            }
        });
    }
}

fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).size(SECTION_TEXT).strong().color(INK));
    ui.add_space(1.0);
}

fn switch_row(ui: &mut egui::Ui, title: &str, description: &str, on: bool, enabled: bool) -> bool {
    let width = ui.available_width();
    let label_width = (width - 76.0).max(16.0);
    let title_text = ui.painter().layout(
        title.to_owned(),
        FontId::proportional(BODY_TEXT),
        if enabled { INK } else { MUTED },
        label_width,
    );
    let detail_text = ui.painter().layout(
        description.to_owned(),
        FontId::proportional(SMALL_TEXT),
        MUTED,
        label_width,
    );
    let text_height = title_text.size().y + 3.0 + detail_text.size().y;
    let (row, response) = ui
        .add_enabled_ui(enabled, |ui| {
            ui.allocate_exact_size(
                Vec2::new(width, (text_height + 12.0).max(48.0)),
                Sense::click(),
            )
        })
        .inner;
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, on, title));

    let painter = ui.painter_at(row);
    if enabled && (response.hovered() || response.has_focus()) {
        painter.rect_filled(row, 12, SURFACE_CONTAINER);
    }
    if response.has_focus() {
        painter.rect_stroke(row, 12, Stroke::new(1.0_f32, PRIMARY), StrokeKind::Inside);
    }
    let text_top = Pos2::new(row.left() + 8.0, row.center().y - text_height / 2.0);
    let detail_top = text_top + Vec2::new(0.0, title_text.size().y + 3.0);
    painter.galley(text_top, title_text, INK);
    painter.galley(detail_top, detail_text, MUTED);

    let track = Align2::RIGHT_CENTER.anchor_size(
        Pos2::new(row.right() - 8.0, row.center().y),
        Vec2::new(52.0, 30.0),
    );
    let (track_color, thumb) = match (enabled, on) {
        (true, true) => (PRIMARY, Color32::WHITE),
        (true, false) => (SURFACE_CONTAINER, MUTED),
        (false, true) => (PRIMARY_CONTAINER, MUTED),
        (false, false) => (SURFACE_CONTAINER, RULE),
    };
    painter.rect_filled(track, 15, track_color);
    if !enabled || !on {
        painter.rect_stroke(track, 15, Stroke::new(1.0_f32, RULE), StrokeKind::Inside);
    }
    let progress = ui.ctx().animate_bool_with_time(response.id, on, 0.12);
    let thumb_center = Pos2::new(track.left() + 15.0 + 22.0 * progress, track.center().y);
    painter.circle_filled(thumb_center, 7.5 + 3.0 * progress, thumb);
    response.clicked()
}

fn error_notice(ui: &mut egui::Ui, error: &str) {
    Frame::new()
        .fill(ERROR_CONTAINER)
        .corner_radius(12)
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.label(RichText::new(error).size(SMALL_TEXT).color(ERROR));
        });
}
