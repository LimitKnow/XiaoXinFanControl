use eframe::egui::{
    self, Align, Align2, FontId, Frame, Layout, Margin, Pos2, RichText, Sense, Stroke, StrokeKind,
    Vec2, WidgetInfo, WidgetType,
};

use super::{
    panel, segment, FanApp, Palette, BODY_TEXT, HEADING_TEXT, SECTION_TEXT, SMALL_TEXT,
};
use crate::{
    startup,
    window_preferences::{ThemeMode, WindowPreferences},
};

impl FanApp {
    pub(super) fn settings(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette();
        ui.heading(RichText::new("设置").size(HEADING_TEXT).color(palette.ink));

        panel(palette).show(ui, |ui| {
            section_title(ui, "开机启动", palette);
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
                palette,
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
                palette,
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
                            .color(palette.muted),
                    );
                });
            }
            if let Some(error) = &self.startup_error {
                error_notice(ui, error, palette);
                if ui.small_button("重新读取").clicked() {
                    self.run_startup_job(ui.ctx(), startup::status);
                }
            }
        });

        panel(palette).show(ui, |ui| {
            section_title(ui, "调速偏好", palette);
            if switch_row(
                ui,
                "启动时恢复上次调速模式",
                "后台启动后检查温度与风扇，再用已保存的配置恢复上次模式。",
                self.draft.resume_on_launch,
                !self.controller.pending(),
                palette,
            ) {
                let enabled = !self.draft.resume_on_launch;
                // A settings-page toggle must not implicitly commit an unsaved curve.
                let save = self.controller.load().and_then(|mut stored| {
                    stored.ensure_profiles();
                    stored.resume_on_launch = enabled;
                    self.controller.save(&stored).map(|()| stored)
                });
                match save {
                    Ok(stored) => {
                        self.draft.resume_on_launch = enabled;
                        self.saved = stored;
                        self.resume_error = None;
                    }
                    Err(error) => self.resume_error = Some(error),
                }
            }
            if let Some(error) = &self.resume_error {
                error_notice(ui, error, palette);
            }
        });

        panel(palette).show(ui, |ui| {
            section_title(ui, "窗口行为", palette);
            if switch_row(
                ui,
                "最小化到系统托盘",
                "最小化时关闭面板，从托盘重新打开。后台继续调速。",
                self.window_preferences.minimize_to_tray,
                true,
                palette,
            ) {
                let next = WindowPreferences {
                    minimize_to_tray: !self.window_preferences.minimize_to_tray,
                    ..self.window_preferences
                };
                match next.save() {
                    Ok(()) => {
                        self.window_preferences = next;
                        self.window_preferences_error = None;
                    }
                    Err(error) => self.window_preferences_error = Some(error),
                }
            }
            ui.separator();
            if let Some(mode) = theme_row(ui, self.window_preferences.theme, palette) {
                if mode != self.window_preferences.theme {
                    let next = WindowPreferences {
                        theme: mode,
                        ..self.window_preferences
                    };
                    match next.save() {
                        Ok(()) => {
                            self.window_preferences = next;
                            self.window_preferences_error = None;
                            self.sync_theme(ui.ctx(), true);
                        }
                        Err(error) => self.window_preferences_error = Some(error),
                    }
                }
            }
            ui.add_space(2.0);
            ui.label(
                RichText::new("从托盘菜单退出程序，会将两颗风扇交还固件。")
                    .small()
                    .color(palette.muted),
            );
            if let Some(error) = &self.window_preferences_error {
                error_notice(ui, error, palette);
            }
        });
    }
}

fn section_title(ui: &mut egui::Ui, title: &str, palette: Palette) {
    ui.label(
        RichText::new(title)
            .size(SECTION_TEXT)
            .strong()
            .color(palette.ink),
    );
    ui.add_space(1.0);
}

fn theme_row(ui: &mut egui::Ui, current: ThemeMode, palette: Palette) -> Option<ThemeMode> {
    let mut picked = None;
    let wide = ui.available_width() >= 520.0;
    let mut show_buttons = |ui: &mut egui::Ui| {
        for mode in ThemeMode::ALL {
            if ui
                .add(segment(mode.label(), current == mode, palette))
                .clicked()
            {
                picked = Some(mode);
            }
        }
    };

    if wide {
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.label(RichText::new("界面主题").size(BODY_TEXT).color(palette.ink));
                ui.label(
                    RichText::new("支持跟随 Windows 主题，或手动切换浅色与护眼墨绿深色。")
                        .size(SMALL_TEXT)
                        .color(palette.muted),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                for mode in ThemeMode::ALL.into_iter().rev() {
                    if ui
                        .add(segment(mode.label(), current == mode, palette))
                        .clicked()
                    {
                        picked = Some(mode);
                    }
                }
            });
        });
    } else {
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new("界面主题").size(BODY_TEXT).color(palette.ink));
                    ui.label(
                        RichText::new("支持跟随 Windows 主题，或手动切换浅色与护眼墨绿深色。")
                            .size(SMALL_TEXT)
                            .color(palette.muted),
                    );
                });
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.add_space(8.0);
                show_buttons(ui);
            });
        });
    }
    picked
}

fn switch_row(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    on: bool,
    enabled: bool,
    palette: Palette,
) -> bool {
    let width = ui.available_width();
    let label_width = (width - 76.0).max(16.0);
    let title_text = ui.painter().layout(
        title.to_owned(),
        FontId::proportional(BODY_TEXT),
        if enabled { palette.ink } else { palette.muted },
        label_width,
    );
    let detail_text = ui.painter().layout(
        description.to_owned(),
        FontId::proportional(SMALL_TEXT),
        palette.muted,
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
        painter.rect_filled(row, 12, palette.surface_container);
    }
    if response.has_focus() {
        painter.rect_stroke(
            row,
            12,
            Stroke::new(1.0_f32, palette.primary),
            StrokeKind::Inside,
        );
    }
    let text_top = Pos2::new(row.left() + 8.0, row.center().y - text_height / 2.0);
    let detail_top = text_top + Vec2::new(0.0, title_text.size().y + 3.0);
    painter.galley(text_top, title_text, palette.ink);
    painter.galley(detail_top, detail_text, palette.muted);

    let track = Align2::RIGHT_CENTER.anchor_size(
        Pos2::new(row.right() - 8.0, row.center().y),
        Vec2::new(52.0, 30.0),
    );
    let (track_color, thumb) = match (enabled, on) {
        (true, true) => (palette.primary, palette.on_primary),
        (true, false) => (palette.surface_container, palette.muted),
        (false, true) => (palette.primary_container, palette.muted),
        (false, false) => (palette.surface_container, palette.rule),
    };
    painter.rect_filled(track, 15, track_color);
    if !enabled || !on {
        painter.rect_stroke(
            track,
            15,
            Stroke::new(1.0_f32, palette.rule),
            StrokeKind::Inside,
        );
    }
    let progress = ui.ctx().animate_bool_with_time(response.id, on, 0.12);
    let thumb_center = Pos2::new(track.left() + 15.0 + 22.0 * progress, track.center().y);
    painter.circle_filled(thumb_center, 7.5 + 3.0 * progress, thumb);
    response.clicked()
}

fn error_notice(ui: &mut egui::Ui, error: &str, palette: Palette) {
    Frame::new()
        .fill(palette.error_container)
        .corner_radius(12)
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.label(RichText::new(error).size(SMALL_TEXT).color(palette.error));
        });
}
