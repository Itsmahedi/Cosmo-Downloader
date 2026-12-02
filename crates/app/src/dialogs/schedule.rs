use eframe::egui::{self, pos2, Color32, Pos2, Rect, RichText, Stroke, Vec2};
use rustget_core::{
    db::{DownloadRecord, FileSchedule, ScheduleRepeat},
    queue::FileScheduleParams,
    speed::SpeedTracker,
};

use crate::dialogs::settings::toggle_switch;
use crate::icons;
use crate::theme::{shapes, ThemeColors};

pub const SCHEDULE_DIALOG_WIDTH: f32 = 480.0;
pub const CONTROL_COL_WIDTH: f32 = 200.0;
pub const CONTROL_HEIGHT: f32 = 30.0;

const CONTENT_PAD_X: f32 = 16.0;
const BODY_PAD_TOP: f32 = 16.0;
const CARD_HEIGHT: f32 = 56.0;
const CARD_TO_ROWS_GAP: f32 = 8.0;
const ROW_PAD_Y: f32 = 12.0;
const ROW_TITLE_LINE_H: f32 = 20.0;
const ROW_HELPER_LINE_H: f32 = 14.0;
const ROW_INNER_H: f32 = ROW_TITLE_LINE_H + ROW_HELPER_LINE_H; // 34.0
const ROW_TOTAL_H: f32 = ROW_PAD_Y * 2.0 + ROW_INNER_H; // 58.0
const DIVIDER_SPACE_H: f32 = 1.0; // 0.5px stroke drawn at vertical center
const ERROR_ROW_H: f32 = 20.0;
const BODY_PAD_BOTTOM: f32 = 4.0;
const TITLE_BAR_H: f32 = 36.0;
const FOOTER_H: f32 = 52.0;

/// Exact content-fitted dialog height (never stretches with empty space).
pub fn schedule_dialog_height(is_valid: bool) -> f32 {
    let err_h = if is_valid { 0.0 } else { ERROR_ROW_H };
    TITLE_BAR_H
        + BODY_PAD_TOP
        + CARD_HEIGHT
        + CARD_TO_ROWS_GAP
        + (ROW_TOTAL_H * 5.0)
        + (DIVIDER_SPACE_H * 4.0)
        + err_h
        + BODY_PAD_BOTTOM
        + FOOTER_H
}

/// Recorded control rectangles from the most recent render pass (for layout verification tests).
#[derive(Clone, Copy, Debug, Default)]
pub struct ScheduleControlGeometry {
    pub card_rect: Option<Rect>,
    pub row_rects: [Option<Rect>; 5],
    pub time_format_rect: Option<Rect>,
    pub start_left_rect: Option<Rect>,
    pub start_right_rect: Option<Rect>,
    pub repeat_rect: Option<Rect>,
    pub stop_left_rect: Option<Rect>,
    pub stop_right_rect: Option<Rect>,
    pub dropdown_rect: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeFormat {
    H12,
    H24,
}

impl TimeFormat {
    pub fn from_use_12h(use_12h: bool) -> Self {
        if use_12h { Self::H12 } else { Self::H24 }
    }

    pub fn is_12h(self) -> bool {
        matches!(self, Self::H12)
    }
}

#[derive(Clone, Debug)]
pub struct ScheduleDialogState {
    pub target_ids: Vec<String>,
    pub primary_filename: String,
    pub primary_category: String,
    pub total_size: Option<u64>,
    pub time_format: TimeFormat,
    pub start_hour_input: String,
    pub start_minute_input: String,
    pub start_is_pm: bool,
    pub repeat: ScheduleRepeat,
    pub stop_enabled: bool,
    pub stop_hour_input: String,
    pub stop_minute_input: String,
    pub stop_is_pm: bool,
    pub on_complete_action: String,
    pub last_geometry: ScheduleControlGeometry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleDialogOutcome {
    None,
    Cancel,
    Schedule(FileScheduleParams),
}

pub fn parse_valid_hour(input: &str) -> Option<u8> {
    let t = input.trim();
    if t.is_empty() || t.len() > 2 || !t.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse::<u8>().ok().filter(|&h| h <= 23)
}

pub fn parse_valid_hour_12h(input: &str) -> Option<u8> {
    let t = input.trim();
    if t.is_empty() || t.len() > 2 || !t.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse::<u8>().ok().filter(|&h| (1..=12).contains(&h))
}

pub fn parse_valid_minute(input: &str) -> Option<u8> {
    let t = input.trim();
    if t.is_empty() || t.len() > 2 || !t.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse::<u8>().ok().filter(|&m| m <= 59)
}

/// Convert 24-hour (0..=23) to 12-hour (1..=12, is_pm).
pub fn hour_24_to_12(hour24: u8) -> (u8, bool) {
    let h = hour24.min(23);
    match h {
        0 => (12, false),
        1..=11 => (h, false),
        12 => (12, true),
        _ => (h - 12, true),
    }
}

/// Convert 12-hour (1..=12, is_pm) to 24-hour (0..=23).
pub fn hour_12_to_24(hour12: u8, is_pm: bool) -> u8 {
    let h = hour12.clamp(1, 12);
    match (h, is_pm) {
        (12, false) => 0,
        (12, true) => 12,
        (_, false) => h,
        (_, true) => h + 12,
    }
}

/// Format a 24-hour time for display in the table status column.
pub fn format_schedule_time(hour24: u8, minute: u8, use_12h: bool) -> String {
    let m = minute.min(59);
    if use_12h {
        let (h12, is_pm) = hour_24_to_12(hour24);
        let suffix = if is_pm { "PM" } else { "AM" };
        format!("{:02}:{:02} {}", h12, m, suffix)
    } else {
        format!("{:02}:{:02}", hour24.min(23), m)
    }
}

impl ScheduleDialogState {
    pub fn from_records(
        records: &[&DownloadRecord],
        existing_schedule: Option<&FileSchedule>,
    ) -> Self {
        Self::from_records_with_format(records, existing_schedule, false)
    }

    pub fn from_records_with_format(
        records: &[&DownloadRecord],
        existing_schedule: Option<&FileSchedule>,
        use_12h: bool,
    ) -> Self {
        let target_ids: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
        let primary_filename = records
            .first()
            .map(|r| r.filename.clone())
            .unwrap_or_else(|| "Download".to_string());

        let primary_category = if records.len() <= 1 {
            records
                .first()
                .map(|r| r.category.clone())
                .unwrap_or_else(|| "Other".to_string())
        } else {
            let first_cat = &records[0].category;
            if records.iter().all(|r| r.category.eq_ignore_ascii_case(first_cat)) {
                first_cat.clone()
            } else {
                "All".to_string()
            }
        };

        let total_size = if records.len() == 1 {
            records[0].total_size.or_else(|| {
                if records[0].downloaded_bytes > 0 {
                    Some(records[0].downloaded_bytes)
                } else {
                    None
                }
            })
        } else {
            let mut sum = 0u64;
            let mut any_known = false;
            for r in records {
                if let Some(sz) = r.total_size {
                    sum = sum.saturating_add(sz);
                    any_known = true;
                } else if r.downloaded_bytes > 0 {
                    sum = sum.saturating_add(r.downloaded_bytes);
                    any_known = true;
                }
            }
            if any_known { Some(sum) } else { None }
        };

        let (start_h24, start_m, repeat, stop_enabled, stop_h24, stop_m, on_complete_action) =
            if let Some(sched) = existing_schedule {
                (
                    sched.start_hour.min(23),
                    sched.start_minute.min(59),
                    sched.repeat,
                    sched.stop_enabled,
                    sched.stop_hour.min(23),
                    sched.stop_minute.min(59),
                    sched.on_complete_action.clone(),
                )
            } else {
                (2, 0, ScheduleRepeat::Once, true, 6, 0, "none".to_string())
            };

        let time_format = TimeFormat::from_use_12h(use_12h);
        let (start_h_disp, start_is_pm) = if use_12h {
            hour_24_to_12(start_h24)
        } else {
            (start_h24, start_h24 >= 12)
        };
        let (stop_h_disp, stop_is_pm) = if use_12h {
            hour_24_to_12(stop_h24)
        } else {
            (stop_h24, stop_h24 >= 12)
        };

        Self {
            target_ids,
            primary_filename,
            primary_category,
            total_size,
            time_format,
            start_hour_input: format!("{:02}", start_h_disp),
            start_minute_input: format!("{:02}", start_m),
            start_is_pm,
            repeat,
            stop_enabled,
            stop_hour_input: format!("{:02}", stop_h_disp),
            stop_minute_input: format!("{:02}", stop_m),
            stop_is_pm,
            on_complete_action,
            last_geometry: ScheduleControlGeometry::default(),
        }
    }

    pub fn set_time_format(&mut self, new_format: TimeFormat) {
        if self.time_format == new_format {
            return;
        }
        let convert_pair = |hour_str: &mut String, is_pm: &mut bool, from: TimeFormat| {
            match (from, new_format) {
                (TimeFormat::H24, TimeFormat::H12) => {
                    if let Some(h24) = parse_valid_hour(hour_str) {
                        let (h12, pm) = hour_24_to_12(h24);
                        *hour_str = format!("{:02}", h12);
                        *is_pm = pm;
                    }
                }
                (TimeFormat::H12, TimeFormat::H24) => {
                    if let Some(h12) = parse_valid_hour_12h(hour_str) {
                        let h24 = hour_12_to_24(h12, *is_pm);
                        *hour_str = format!("{:02}", h24);
                    }
                }
                _ => {}
            }
        };

        let old_format = self.time_format;
        convert_pair(&mut self.start_hour_input, &mut self.start_is_pm, old_format);
        convert_pair(&mut self.stop_hour_input, &mut self.stop_is_pm, old_format);
        self.time_format = new_format;
    }

    fn parse_hour_24(&self, input: &str, is_pm: bool) -> Option<u8> {
        match self.time_format {
            TimeFormat::H24 => parse_valid_hour(input),
            TimeFormat::H12 => parse_valid_hour_12h(input).map(|h12| hour_12_to_24(h12, is_pm)),
        }
    }

    pub fn is_start_hour_valid(&self) -> bool {
        self.parse_hour_24(&self.start_hour_input, self.start_is_pm).is_some()
    }

    pub fn is_start_minute_valid(&self) -> bool {
        parse_valid_minute(&self.start_minute_input).is_some()
    }

    pub fn is_stop_hour_valid(&self) -> bool {
        !self.stop_enabled || self.parse_hour_24(&self.stop_hour_input, self.stop_is_pm).is_some()
    }

    pub fn is_stop_minute_valid(&self) -> bool {
        !self.stop_enabled || parse_valid_minute(&self.stop_minute_input).is_some()
    }

    pub fn is_valid(&self) -> bool {
        self.is_start_hour_valid()
            && self.is_start_minute_valid()
            && self.is_stop_hour_valid()
            && self.is_stop_minute_valid()
    }

    pub fn to_params(&self) -> Option<FileScheduleParams> {
        let start_hour = self.parse_hour_24(&self.start_hour_input, self.start_is_pm)?;
        let start_minute = parse_valid_minute(&self.start_minute_input)?;
        let (stop_hour, stop_minute) = if self.stop_enabled {
            (
                self.parse_hour_24(&self.stop_hour_input, self.stop_is_pm)?,
                parse_valid_minute(&self.stop_minute_input)?,
            )
        } else {
            (
                self.parse_hour_24(&self.stop_hour_input, self.stop_is_pm).unwrap_or(6),
                parse_valid_minute(&self.stop_minute_input).unwrap_or(0),
            )
        };

        Some(FileScheduleParams {
            start_hour,
            start_minute,
            repeat: self.repeat,
            stop_enabled: self.stop_enabled,
            stop_hour,
            stop_minute,
            on_complete_action: self.on_complete_action.clone(),
        })
    }
}

/// Renders a single time input box inside an exact `box_rect` (height 30px, `shapes::R_SM` rounding)
/// with zero margin expansion so its left/right edges are pixel-exact.
#[allow(clippy::too_many_arguments)]
fn render_time_part_box(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    id_salt: &str,
    box_rect: Rect,
    value: &mut String,
    min_val: u8,
    max_val: u8,
    enabled: bool,
    is_valid: bool,
) {
    let edit_id = ui.make_persistent_id(id_salt);
    let has_focus = enabled && ui.memory(|m| m.has_focus(edit_id));
    let hovered = enabled && ui.rect_contains_pointer(box_rect);

    let bg = if enabled { pal.bg } else { pal.bg.gamma_multiply(0.55) };
    let stroke = if !enabled {
        Stroke::new(1.0_f32, pal.line.gamma_multiply(0.5))
    } else if !is_valid {
        Stroke::new(if has_focus { 1.5_f32 } else { 1.2_f32 }, pal.danger)
    } else if has_focus || hovered {
        Stroke::new(1.2_f32, pal.accent)
    } else {
        Stroke::new(1.0_f32, pal.line)
    };

    ui.painter().rect(box_rect, shapes::R_SM, bg, stroke);

    let text_color = if enabled {
        pal.text
    } else {
        pal.muted.gamma_multiply(0.45)
    };

    let inner_rect = box_rect.shrink2(Vec2::new(4.0, 4.0));
    let mut box_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner_rect)
            .layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight)),
    );
    box_ui.set_clip_rect(inner_rect);

    let edit = egui::TextEdit::singleline(value)
        .id(edit_id)
        .frame(false)
        .char_limit(3)
        .horizontal_align(egui::Align::Center)
        .vertical_align(egui::Align::Center)
        .font(egui::FontId::proportional(13.0))
        .text_color(text_color)
        .desired_width(inner_rect.width());

    let resp = box_ui.add_enabled(enabled, edit);

    if enabled && hovered && ui.input(|i| i.pointer.primary_clicked()) && !resp.has_focus() {
        ui.memory_mut(|m| m.request_focus(edit_id));
    }

    if enabled && resp.has_focus() {
        let cur = value
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|&v| v >= min_val && v <= max_val);
        if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
            let next = match cur {
                Some(v) if v >= max_val => min_val,
                Some(v) => v + 1,
                None => min_val,
            };
            *value = format!("{:02}", next);
        } else if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
            let next = match cur {
                Some(v) if v <= min_val => max_val,
                Some(v) => v - 1,
                None => max_val,
            };
            *value = format!("{:02}", next);
        }
    } else if enabled && !resp.has_focus() {
        if let Ok(v) = value.trim().parse::<u8>() {
            if v >= min_val && v <= max_val && value.len() != 2 {
                *value = format!("{:02}", v);
            }
        }
    }
}

/// Renders a two-option segmented switch inside an exact `outer_rect` (`shapes::R_SM` rounding).
#[allow(clippy::too_many_arguments)]
fn render_segmented_pair_in_rect<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    id_salt: &str,
    outer_rect: Rect,
    enabled: bool,
    current: &mut T,
    left: (T, &str),
    right: (T, &str),
) {
    let bg = if enabled { pal.bg } else { pal.bg.gamma_multiply(0.55) };
    let border = if enabled { pal.line } else { pal.line.gamma_multiply(0.5) };
    ui.painter()
        .rect(outer_rect, shapes::R_SM, bg, Stroke::new(1.0_f32, border));

    let inner = outer_rect.shrink(2.0);
    let half_w = inner.width() * 0.5;
    let options = [
        (
            left.0,
            left.1,
            Rect::from_min_size(inner.min, Vec2::new(half_w, inner.height())),
        ),
        (
            right.0,
            right.1,
            Rect::from_min_size(
                Pos2::new(inner.left() + half_w, inner.top()),
                Vec2::new(half_w, inner.height()),
            ),
        ),
    ];

    for (mode, label, seg_rect) in options {
        let is_selected = *current == mode;
        let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
        let mut resp = ui.interact(seg_rect, ui.id().with((id_salt, label)), sense);
        if enabled {
            resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                *current = mode;
            }
        }

        if is_selected {
            let fill = if enabled {
                pal.accent_soft
            } else {
                pal.accent_soft.gamma_multiply(0.45)
            };
            let stroke_c = if enabled {
                pal.accent
            } else {
                pal.line.gamma_multiply(0.6)
            };
            ui.painter().rect(
                seg_rect,
                egui::Rounding::same(4.5),
                fill,
                Stroke::new(1.0_f32, stroke_c),
            );
        } else if enabled && resp.hovered() {
            ui.painter()
                .rect_filled(seg_rect, egui::Rounding::same(4.5), pal.raise);
        }

        let text_color = if !enabled {
            pal.muted.gamma_multiply(0.45)
        } else if is_selected {
            pal.accent
        } else if resp.hovered() {
            pal.text
        } else {
            pal.muted
        };
        ui.painter().text(
            seg_rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(12.5),
            text_color,
        );
    }
}

/// Renders `[HH] : [MM]` (24h) or `[HH] : [MM] [AM|PM]` (12h) filling `col_rect` (`200x30`) exactly.
/// Returns `(first_control_rect, last_control_rect)` for edge-alignment verification.
#[allow(clippy::too_many_arguments)]
fn render_time_inputs_in_rect(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    id_prefix: &str,
    col_rect: Rect,
    time_format: TimeFormat,
    hour_input: &mut String,
    minute_input: &mut String,
    is_pm: &mut bool,
    enabled: bool,
    hour_valid: bool,
    minute_valid: bool,
) -> (Rect, Rect) {
    let total_w = col_rect.width(); // 200.0
    let h = col_rect.height(); // 30.0
    let y = col_rect.top();
    let x0 = col_rect.left();

    let colon_c = if enabled {
        pal.text
    } else {
        pal.muted.gamma_multiply(0.45)
    };

    match time_format {
        TimeFormat::H24 => {
            // [HH (91)] [ : (18) ] [MM (91)] = 200.0 exact
            let colon_span = 18.0;
            let box_w = (total_w - colon_span) * 0.5;
            let hh_rect = Rect::from_min_size(pos2(x0, y), Vec2::new(box_w, h));
            let colon_rect = Rect::from_min_size(pos2(hh_rect.right(), y), Vec2::new(colon_span, h));
            let mm_rect = Rect::from_min_max(pos2(colon_rect.right(), y), col_rect.max);

            render_time_part_box(
                ui,
                pal,
                &format!("{}_hour", id_prefix),
                hh_rect,
                hour_input,
                0,
                23,
                enabled,
                hour_valid,
            );
            ui.painter().text(
                colon_rect.center(),
                egui::Align2::CENTER_CENTER,
                ":",
                egui::FontId::proportional(13.5),
                colon_c,
            );
            render_time_part_box(
                ui,
                pal,
                &format!("{}_min", id_prefix),
                mm_rect,
                minute_input,
                0,
                59,
                enabled,
                minute_valid,
            );
            (hh_rect, mm_rect)
        }
        TimeFormat::H12 => {
            // [HH (52)] [ : (14) ] [MM (52)] [gap (6)] [AM|PM (76)] = 200.0 exact
            let colon_span = 14.0;
            let ampm_gap = 6.0;
            let ampm_w = 76.0;
            let box_w = (total_w - colon_span - ampm_gap - ampm_w) * 0.5;

            let hh_rect = Rect::from_min_size(pos2(x0, y), Vec2::new(box_w, h));
            let colon_rect = Rect::from_min_size(pos2(hh_rect.right(), y), Vec2::new(colon_span, h));
            let mm_rect = Rect::from_min_size(pos2(colon_rect.right(), y), Vec2::new(box_w, h));
            let ampm_rect = Rect::from_min_max(pos2(mm_rect.right() + ampm_gap, y), col_rect.max);

            render_time_part_box(
                ui,
                pal,
                &format!("{}_hour", id_prefix),
                hh_rect,
                hour_input,
                1,
                12,
                enabled,
                hour_valid,
            );
            ui.painter().text(
                colon_rect.center(),
                egui::Align2::CENTER_CENTER,
                ":",
                egui::FontId::proportional(13.5),
                colon_c,
            );
            render_time_part_box(
                ui,
                pal,
                &format!("{}_min", id_prefix),
                mm_rect,
                minute_input,
                0,
                59,
                enabled,
                minute_valid,
            );
            render_segmented_pair_in_rect(
                ui,
                pal,
                &format!("{}_ampm", id_prefix),
                ampm_rect,
                enabled,
                is_pm,
                (false, "AM"),
                (true, "PM"),
            );
            (hh_rect, ampm_rect)
        }
    }
}

/// Renders the "When finished" dropdown inside an exact `col_rect` (`200x30`, `shapes::R_SM`)
/// with a downward arrow (▼) when closed and upward arrow (▲) only while open.
fn render_when_finished_dropdown_in_rect(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    col_rect: Rect,
    action: &mut String,
) {
    let action_label = match action.as_str() {
        "exit" => "Exit Cosmo Downloader",
        "shutdown" => "Shut down computer",
        _ => "Do nothing",
    };

    let popup_id = ui.make_persistent_id("file_sched_on_complete_popup");
    let resp = ui
        .interact(
            col_rect,
            ui.id().with("file_sched_on_complete_btn"),
            egui::Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    if resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }
    let is_open = ui.memory(|m| m.is_popup_open(popup_id));

    let stroke = if is_open || resp.hovered() {
        Stroke::new(1.2_f32, pal.accent)
    } else {
        Stroke::new(1.0_f32, pal.line)
    };
    ui.painter().rect(col_rect, shapes::R_SM, pal.bg, stroke);

    let text_clip = Rect::from_min_max(
        pos2(col_rect.left() + 10.0, col_rect.top()),
        pos2(col_rect.right() - 26.0, col_rect.bottom()),
    );
    ui.painter().with_clip_rect(text_clip).text(
        pos2(col_rect.left() + 10.0, col_rect.center().y),
        egui::Align2::LEFT_CENTER,
        action_label,
        egui::FontId::proportional(12.5),
        pal.text,
    );

    // Arrow: points down (▼) when closed, and up (▲) only while the list is open.
    let arrow_c = if is_open || resp.hovered() {
        pal.text
    } else {
        pal.muted
    };
    let cx = col_rect.right() - 13.0;
    let cy = col_rect.center().y;
    let pts = if is_open {
        vec![pos2(cx - 4.2, cy + 2.4), pos2(cx + 4.2, cy + 2.4), pos2(cx, cy - 2.6)]
    } else {
        vec![pos2(cx - 4.2, cy - 2.2), pos2(cx + 4.2, cy - 2.2), pos2(cx, cy + 2.8)]
    };
    ui.painter().add(egui::Shape::convex_polygon(pts, arrow_c, Stroke::NONE));

    egui::popup_below_widget(
        ui,
        popup_id,
        &resp,
        egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            ui.set_min_width(CONTROL_COL_WIDTH - 12.0);
            ui.spacing_mut().item_spacing.y = 2.0;
            for (val, label) in [
                ("none", "Do nothing"),
                ("exit", "Exit Cosmo Downloader"),
                ("shutdown", "Shut down computer"),
            ] {
                let is_sel = action.as_str() == val || (val == "none" && action.as_str() != "exit" && action.as_str() != "shutdown");
                if ui.selectable_label(is_sel, label).clicked() {
                    *action = val.to_string();
                    ui.memory_mut(|m| m.close_popup());
                }
            }
        },
    );
}

/// Uniform two-column row:
/// - Exact height `ROW_TOTAL_H` (12px top pad + 34px centered content + 12px bottom pad)
/// - Left column: `[Title (+ optional inline widget)]` + `[Helper text]`, vertically centered
/// - Right column: fixed `200px x 30px` `Rect`, right-aligned to the dialog's 16px content padding
/// - Optional 0.5px divider line below the row
fn render_schedule_row<T, R>(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    helper_text: &str,
    dim_helper: bool,
    add_divider: bool,
    render_title: T,
    render_right: R,
) -> (Rect, Rect)
where
    T: FnOnce(&mut egui::Ui, &ThemeColors),
    R: FnOnce(&mut egui::Ui, &ThemeColors, Rect),
{
    let avail_w = ui.available_width();
    let (row_rect, _) =
        ui.allocate_exact_size(Vec2::new(avail_w, ROW_TOTAL_H), egui::Sense::hover());

    let col_gap = 16.0;
    let left_w = (avail_w - CONTROL_COL_WIDTH - col_gap).max(100.0);
    let mid_y = row_rect.center().y;

    // Left label block: vertically centered around mid_y (12px top pad, 12px bottom pad)
    let left_block_rect = Rect::from_min_size(
        pos2(row_rect.left(), mid_y - ROW_INNER_H * 0.5),
        Vec2::new(left_w, ROW_INNER_H),
    );
    let title_line_rect = Rect::from_min_size(
        left_block_rect.min,
        Vec2::new(left_w, ROW_TITLE_LINE_H),
    );
    let helper_line_rect = Rect::from_min_size(
        pos2(left_block_rect.left(), title_line_rect.bottom()),
        Vec2::new(left_w, ROW_HELPER_LINE_H),
    );

    {
        let mut title_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(title_line_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        title_ui.spacing_mut().item_spacing.x = 8.0;
        render_title(&mut title_ui, pal);
    }

    {
        let hc = if dim_helper {
            pal.muted.gamma_multiply(0.45)
        } else {
            pal.muted
        };
        let mut helper_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(helper_line_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        helper_ui.set_clip_rect(helper_line_rect);
        helper_ui.add(
            egui::Label::new(RichText::new(helper_text).size(11.5).color(hc))
                .truncate()
                .selectable(false),
        );
    }

    // Right control column: fixed 200x30, vertically centered around mid_y, flush right
    let right_col_rect = Rect::from_min_size(
        pos2(
            row_rect.right() - CONTROL_COL_WIDTH,
            mid_y - CONTROL_HEIGHT * 0.5,
        ),
        Vec2::new(CONTROL_COL_WIDTH, CONTROL_HEIGHT),
    );
    render_right(ui, pal, right_col_rect);

    if add_divider {
        let (div_rect, _) =
            ui.allocate_exact_size(Vec2::new(avail_w, DIVIDER_SPACE_H), egui::Sense::hover());
        let y = div_rect.center().y;
        ui.painter().line_segment(
            [pos2(div_rect.left(), y), pos2(div_rect.right(), y)],
            Stroke::new(0.5_f32, pal.line),
        );
    }

    (row_rect, right_col_rect)
}

pub fn render_schedule_dialog_content(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    state: &mut ScheduleDialogState,
) -> ScheduleDialogOutcome {
    let mut outcome = ScheduleDialogOutcome::None;

    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        return ScheduleDialogOutcome::Cancel;
    }

    let is_valid_before = state.is_valid();
    let total_width = SCHEDULE_DIALOG_WIDTH;
    let total_height = schedule_dialog_height(is_valid_before);
    let mut geom = ScheduleControlGeometry::default();

    ui.allocate_ui_with_layout(
        Vec2::new(total_width, total_height),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;

            // ----------------------------------------------------------------
            // 1. Title Bar (36px, matching Options window)
            // ----------------------------------------------------------------
            let bar_rect = ui.allocate_space(Vec2::new(total_width, TITLE_BAR_H)).1;
            let top_rounding = egui::Rounding {
                nw: shapes::R.nw,
                ne: shapes::R.ne,
                sw: 0.0,
                se: 0.0,
            };
            ui.painter().rect_filled(bar_rect, top_rounding, pal.raise);
            ui.painter().rect_filled(
                Rect::from_min_max(
                    pos2(bar_rect.left(), bar_rect.bottom() - 1.0),
                    bar_rect.max,
                ),
                0.0,
                pal.line,
            );

            let wc_width = 46.0;
            let mid_y = bar_rect.center().y;
            let icon_rect =
                Rect::from_center_size(pos2(bar_rect.left() + 20.0, mid_y), Vec2::splat(17.0));
            icons::draw_calendar_clock(ui.painter(), icon_rect, pal.accent);

            ui.painter().text(
                pos2(bar_rect.left() + 38.0, mid_y),
                egui::Align2::LEFT_CENTER,
                "Schedule download",
                egui::FontId::proportional(13.0),
                pal.text,
            );

            let close_rect = Rect::from_min_size(
                pos2(bar_rect.right() - wc_width, bar_rect.top()),
                Vec2::new(wc_width, TITLE_BAR_H),
            );
            let close_resp = ui
                .interact(
                    close_rect,
                    ui.id().with("schedule_dialog_close_btn"),
                    egui::Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if close_resp.hovered() {
                let btn_rounding = egui::Rounding {
                    nw: 0.0,
                    ne: shapes::R.ne,
                    sw: 0.0,
                    se: 0.0,
                };
                ui.painter().rect_filled(close_rect, btn_rounding, pal.danger);
                icons::draw_close(
                    ui.painter(),
                    Rect::from_center_size(close_rect.center(), Vec2::splat(14.0)),
                    Color32::WHITE,
                );
            } else {
                icons::draw_close(
                    ui.painter(),
                    Rect::from_center_size(close_rect.center(), Vec2::splat(14.0)),
                    pal.muted,
                );
            }
            if close_resp.clicked() {
                outcome = ScheduleDialogOutcome::Cancel;
            }

            // ----------------------------------------------------------------
            // 2. Main Body Area (content-fitted, 16px horizontal padding)
            // ----------------------------------------------------------------
            let body_height = total_height - TITLE_BAR_H - FOOTER_H;
            let (body_rect, _) =
                ui.allocate_exact_size(Vec2::new(total_width, body_height), egui::Sense::hover());
            ui.painter().rect_filled(body_rect, 0.0, pal.surface);

            let content_rect = Rect::from_min_max(
                pos2(body_rect.left() + CONTENT_PAD_X, body_rect.top() + BODY_PAD_TOP),
                pos2(body_rect.right() - CONTENT_PAD_X, body_rect.bottom() - BODY_PAD_BOTTOM),
            );
            ui.allocate_new_ui(
                egui::UiBuilder::new()
                    .max_rect(content_rect)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
                |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;

                    // --- Top File Summary Card ---
                    let (card_rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), CARD_HEIGHT),
                        egui::Sense::hover(),
                    );
                    geom.card_rect = Some(card_rect);
                    ui.painter().rect(
                        card_rect,
                        shapes::R_SM,
                        pal.bg,
                        Stroke::new(1.0_f32, pal.line),
                    );

                    let badge_rect = Rect::from_center_size(
                        pos2(card_rect.left() + 12.0 + 18.0, card_rect.center().y),
                        Vec2::splat(36.0),
                    );
                    ui.painter()
                        .rect_filled(badge_rect, shapes::R_SM, pal.accent_soft);
                    let sym_rect = Rect::from_center_size(badge_rect.center(), Vec2::splat(18.0));
                    if state.primary_category.eq_ignore_ascii_case("All") {
                        icons::draw_all(ui.painter(), sym_rect, pal.accent);
                    } else {
                        icons::draw_category_symbol(
                            ui.painter(),
                            sym_rect,
                            &state.primary_category,
                            pal.accent,
                        );
                    }

                    let file_count = state.target_ids.len();
                    let title_text = if file_count > 1 {
                        format!("{} files selected", file_count)
                    } else {
                        state.primary_filename.clone()
                    };
                    let size_text = match (file_count > 1, state.total_size) {
                        (false, Some(sz)) => SpeedTracker::format_bytes(sz),
                        (false, None) => "Unknown size".to_string(),
                        (true, Some(sz)) => {
                            format!("{} · Total {}", state.primary_filename, SpeedTracker::format_bytes(sz))
                        }
                        (true, None) => format!("Includes {}", state.primary_filename),
                    };

                    crate::dialogs::download_window::paint_tile_two_line_text(
                        ui,
                        pal,
                        badge_rect,
                        card_rect.right() - 12.0,
                        &title_text,
                        13.5,
                        pal.text,
                        Some(&size_text),
                    );

                    // Only 8px between the file card and the rows
                    ui.add_space(CARD_TO_ROWS_GAP);

                    // --- Row 1: Time format ---
                    let (r0, c0) = render_schedule_row(
                        ui,
                        pal,
                        "Applies to all schedule times.",
                        false,
                        true,
                        |ui, pal| {
                            ui.label(RichText::new("Time format").strong().size(13.0).color(pal.text));
                        },
                        |ui, pal, right_rect| {
                            let mut fmt = state.time_format;
                            render_segmented_pair_in_rect(
                                ui,
                                pal,
                                "sched_time_format",
                                right_rect,
                                true,
                                &mut fmt,
                                (TimeFormat::H12, "12h"),
                                (TimeFormat::H24, "24h"),
                            );
                            if fmt != state.time_format {
                                state.set_time_format(fmt);
                            }
                        },
                    );
                    geom.row_rects[0] = Some(r0);
                    geom.time_format_rect = Some(c0);

                    // --- Row 2: Start at ---
                    let start_h_ok = state.is_start_hour_valid();
                    let start_m_ok = state.is_start_minute_valid();
                    let start_helper = match state.time_format {
                        TimeFormat::H12 => "12-hour local time.",
                        TimeFormat::H24 => "24-hour local time.",
                    };
                    let mut s_left = Rect::NOTHING;
                    let mut s_right = Rect::NOTHING;
                    let (r1, _c1) = render_schedule_row(
                        ui,
                        pal,
                        start_helper,
                        false,
                        true,
                        |ui, pal| {
                            ui.label(RichText::new("Start at").strong().size(13.0).color(pal.text));
                        },
                        |ui, pal, right_rect| {
                            let (l, r) = render_time_inputs_in_rect(
                                ui,
                                pal,
                                "sched_start",
                                right_rect,
                                state.time_format,
                                &mut state.start_hour_input,
                                &mut state.start_minute_input,
                                &mut state.start_is_pm,
                                true,
                                start_h_ok,
                                start_m_ok,
                            );
                            s_left = l;
                            s_right = r;
                        },
                    );
                    geom.row_rects[1] = Some(r1);
                    geom.start_left_rect = Some(s_left);
                    geom.start_right_rect = Some(s_right);

                    // --- Row 3: Repeat ---
                    let (r2, c2) = render_schedule_row(
                        ui,
                        pal,
                        "Run once or repeat every day.",
                        false,
                        true,
                        |ui, pal| {
                            ui.label(RichText::new("Repeat").strong().size(13.0).color(pal.text));
                        },
                        |ui, pal, right_rect| {
                            render_segmented_pair_in_rect(
                                ui,
                                pal,
                                "sched_repeat_seg",
                                right_rect,
                                true,
                                &mut state.repeat,
                                (ScheduleRepeat::Once, "Once"),
                                (ScheduleRepeat::Daily, "Daily"),
                            );
                        },
                    );
                    geom.row_rects[2] = Some(r2);
                    geom.repeat_rect = Some(c2);

                    // --- Row 4: Stop at (toggle next to label on left) ---
                    let stop_en = state.stop_enabled;
                    let stop_h_ok = state.is_stop_hour_valid();
                    let stop_m_ok = state.is_stop_minute_valid();
                    let mut e_left = Rect::NOTHING;
                    let mut e_right = Rect::NOTHING;
                    let (r3, _c3) = render_schedule_row(
                        ui,
                        pal,
                        "Pauses this file again at the stop time.",
                        !stop_en,
                        true,
                        |ui, pal| {
                            ui.label(RichText::new("Stop at").strong().size(13.0).color(pal.text));
                            toggle_switch(ui, &mut state.stop_enabled, true, pal);
                        },
                        |ui, pal, right_rect| {
                            let (l, r) = render_time_inputs_in_rect(
                                ui,
                                pal,
                                "sched_stop",
                                right_rect,
                                state.time_format,
                                &mut state.stop_hour_input,
                                &mut state.stop_minute_input,
                                &mut state.stop_is_pm,
                                stop_en,
                                stop_h_ok,
                                stop_m_ok,
                            );
                            e_left = l;
                            e_right = r;
                        },
                    );
                    geom.row_rects[3] = Some(r3);
                    geom.stop_left_rect = Some(e_left);
                    geom.stop_right_rect = Some(e_right);

                    // --- Row 5: When finished ---
                    let (r4, c4) = render_schedule_row(
                        ui,
                        pal,
                        "Action after scheduled download completes.",
                        false,
                        false,
                        |ui, pal| {
                            ui.label(RichText::new("When finished").strong().size(13.0).color(pal.text));
                        },
                        |ui, pal, right_rect| {
                            render_when_finished_dropdown_in_rect(
                                ui,
                                pal,
                                right_rect,
                                &mut state.on_complete_action,
                            );
                        },
                    );
                    geom.row_rects[4] = Some(r4);
                    geom.dropdown_rect = Some(c4);

                    if !is_valid_before {
                        let err_msg = match state.time_format {
                            TimeFormat::H12 => {
                                "Enter valid 12-hour times (01–12 for hours, 00–59 for minutes)."
                            }
                            TimeFormat::H24 => {
                                "Enter valid 24-hour times (00–23 for hours, 00–59 for minutes)."
                            }
                        };
                        let (err_rect, _) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), ERROR_ROW_H),
                            egui::Sense::hover(),
                        );
                        ui.painter().text(
                            pos2(err_rect.left(), err_rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            err_msg,
                            egui::FontId::proportional(11.5),
                            pal.danger,
                        );
                    }
                },
            );

            // ----------------------------------------------------------------
            // 3. Footer (52px, matching Options window, 16px horizontal padding)
            // ----------------------------------------------------------------
            let (ft_rect, _) =
                ui.allocate_exact_size(Vec2::new(total_width, FOOTER_H), egui::Sense::hover());
            let bot_rounding = egui::Rounding {
                nw: 0.0,
                ne: 0.0,
                sw: shapes::R.sw,
                se: shapes::R.se,
            };
            ui.painter().rect_filled(ft_rect, bot_rounding, pal.surface);
            ui.painter().rect_filled(
                Rect::from_min_max(
                    ft_rect.min,
                    pos2(ft_rect.right(), ft_rect.top() + 1.0),
                ),
                0.0,
                pal.line,
            );

            let ft_ui_rect = ft_rect.shrink2(Vec2::new(CONTENT_PAD_X, 10.0));
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(ft_ui_rect), |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let is_valid = state.is_valid();

                    let sched_btn = egui::Button::new(
                        RichText::new("Schedule").size(12.5).color(if is_valid {
                            pal.on_accent
                        } else {
                            pal.on_accent.gamma_multiply(0.5)
                        }),
                    )
                    .fill(if is_valid {
                        pal.accent
                    } else {
                        pal.accent.gamma_multiply(0.4)
                    })
                    .min_size(Vec2::new(88.0, 30.0))
                    .rounding(shapes::R_SM);

                    if ui.add_enabled(is_valid, sched_btn).clicked() {
                        if let Some(params) = state.to_params() {
                            outcome = ScheduleDialogOutcome::Schedule(params);
                        }
                    }

                    ui.add_space(8.0);

                    let cancel_btn = egui::Button::new(
                        RichText::new("Cancel").size(12.5).color(pal.text),
                    )
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::new(1.0_f32, pal.line))
                    .min_size(Vec2::new(72.0, 30.0))
                    .rounding(shapes::R_SM);

                    if ui.add(cancel_btn).clicked() {
                        outcome = ScheduleDialogOutcome::Cancel;
                    }

                    if is_valid
                        && !ui.ctx().wants_keyboard_input()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    {
                        if let Some(params) = state.to_params() {
                            outcome = ScheduleDialogOutcome::Schedule(params);
                        }
                    }
                });
            });
        },
    );

    state.last_geometry = geom;
    outcome
}
