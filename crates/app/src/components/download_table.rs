use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use eframe::egui::{self, pos2, Color32, Painter, Pos2, Rect, Rounding, Stroke, Vec2};
use rustget_core::{
    db::{DownloadRecord, FileSchedule},
    downloader::DownloadProgress,
    queue::QueueManager,
    speed::SpeedTracker,
};
use crate::icons;
use crate::platform;
use crate::theme::{shapes, ThemeColors};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Added,
    Name,
    Size,
    Progress,
    Speed,
    Status,
}

#[derive(Default)]
pub struct TableAction {
    pub request_delete_ids: Vec<String>,
    pub request_schedule_ids: Vec<String>,
    pub cancel_schedule_ids: Vec<String>,
    pub add_download_clicked: bool,
    pub clear_filters_clicked: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn render_download_table(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    rows: &[&DownloadRecord],
    total_downloads: usize,
    progress_map: &HashMap<String, DownloadProgress>,
    ema_speeds: &HashMap<String, f64>,
    file_schedules: &HashMap<String, FileSchedule>,
    schedule_use_12h: bool,
    selected_ids: &mut HashSet<String>,
    queue: &Arc<QueueManager>,
    sort_col: &mut SortColumn,
    sort_asc: &mut bool,
) -> TableAction {
    let mut table_action = TableAction::default();
    let screen_w = ui.ctx().screen_rect().width();
    let avail_w = ui.available_width();
    let compact = screen_w < 860.0 || avail_w < 620.0;

    // Header (.th, 34px)
    let th_rect = ui.allocate_space(Vec2::new(avail_w, 34.0)).1;
    ui.painter().rect_filled(th_rect, 0.0, pal.surface);
    ui.painter().rect_filled(
        Rect::from_min_max(Pos2::new(th_rect.left(), th_rect.bottom() - 1.0), th_rect.max),
        0.0,
        pal.line,
    );

    let cols = compute_columns(th_rect, compact);

    // Header select-all checkbox
    let mut all_selected = !rows.is_empty() && rows.iter().all(|r| selected_ids.contains(&r.id));
    let cb_rect = Rect::from_center_size(pos2(cols.cb_x + 8.0, th_rect.center().y), Vec2::splat(16.0));
    if draw_checkbox(ui, ui.id().with("hdr_cb"), cb_rect, pal, all_selected) {
        all_selected = !all_selected;
        if all_selected {
            for r in rows {
                selected_ids.insert(r.id.clone());
            }
        } else {
            for r in rows {
                selected_ids.remove(&r.id);
            }
        }
    }

    draw_sort_header(ui, pal, th_rect, cols.name_x, cols.name_w, "File name", SortColumn::Name, sort_col, sort_asc);
    if !compact {
        draw_sort_header(ui, pal, th_rect, cols.size_x, 92.0, "Size", SortColumn::Size, sort_col, sort_asc);
    }
    if cols.show_prog {
        draw_sort_header(ui, pal, th_rect, cols.prog_x, cols.prog_w, "Progress", SortColumn::Progress, sort_col, sort_asc);
    }
    if !compact {
        draw_sort_header(ui, pal, th_rect, cols.speed_x, 100.0, "Speed", SortColumn::Speed, sort_col, sort_asc);
    }
    let status_w = if compact { 118.0 } else { 134.0 };
    draw_sort_header(ui, pal, th_rect, cols.status_x, status_w, "Status", SortColumn::Status, sort_col, sort_asc);

    // Rows area (.rows)
    if rows.is_empty() {
        if total_downloads > 0 {
            let subtitle = format!(
                "{} saved download{} hidden by the active filter",
                total_downloads,
                if total_downloads == 1 { "" } else { "s" }
            );
            if crate::components::empty_state::render_empty_state(
                ui,
                pal,
                "No downloads in this view",
                &subtitle,
                "Show All Downloads",
            ) {
                table_action.clear_filters_clicked = true;
            }
        } else if crate::components::empty_state::render_empty_state(
            ui,
            pal,
            "No downloads yet",
            "Paste a link or browser download to get started",
            "Add URL",
        ) {
            table_action.add_download_clicked = true;
        }
        return table_action;
    }

    egui::ScrollArea::vertical()
        .id_salt("download_table_rows")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for record in rows {
                let row_act = render_table_row(
                    ui,
                    pal,
                    record,
                    rows,
                    progress_map,
                    ema_speeds,
                    file_schedules,
                    schedule_use_12h,
                    selected_ids,
                    queue,
                    compact,
                );
                if let Some(del_id) = row_act.delete_id {
                    table_action.request_delete_ids.push(del_id);
                }
                if !row_act.schedule_ids.is_empty() {
                    table_action.request_schedule_ids = row_act.schedule_ids;
                }
                if !row_act.cancel_schedule_ids.is_empty() {
                    table_action.cancel_schedule_ids = row_act.cancel_schedule_ids;
                }
            }
        });

    table_action
}

#[allow(clippy::too_many_arguments)]
fn draw_sort_header(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    th_rect: Rect,
    x: f32,
    width: f32,
    label: &str,
    col: SortColumn,
    sort_col: &mut SortColumn,
    sort_asc: &mut bool,
) {
    let rect = Rect::from_min_max(pos2(x, th_rect.top()), pos2(x + width, th_rect.bottom()));
    let resp = ui.interact(rect, ui.id().with(("hdr_sort", label)), egui::Sense::click());
    let text = if *sort_col == col {
        let arrow = if *sort_asc { "▲" } else { "▼" };
        format!("{} {}", label, arrow)
    } else {
        label.to_string()
    };
    let color = if *sort_col == col || resp.hovered() {
        pal.text
    } else {
        pal.muted
    };
    let mut header_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    header_ui.set_clip_rect(rect);
    header_ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .size(12.0)
                .color(color),
        )
        .truncate()
        .selectable(false),
    );
    if resp.clicked() {
        if *sort_col == col {
            if *sort_asc {
                *sort_asc = false;
            } else {
                *sort_col = SortColumn::Added;
                *sort_asc = false;
            }
        } else {
            *sort_col = col;
            *sort_asc = true;
        }
    }
}

struct ColLayout {
    cb_x: f32,
    name_x: f32,
    name_w: f32,
    size_x: f32,
    prog_x: f32,
    prog_w: f32,
    show_prog: bool,
    speed_x: f32,
    status_x: f32,
}

fn compute_columns(row_rect: Rect, compact: bool) -> ColLayout {
    let pad = 16.0;
    let gap = 12.0;
    let left = row_rect.left() + pad;
    let right = row_rect.right() - pad;

    let cb_w = 36.0;
    let size_w = if compact { 0.0 } else { 92.0 };
    let speed_w = if compact { 0.0 } else { 100.0 };
    let status_w = if compact { 118.0 } else { 134.0 };

    let cb_x = left;
    let name_x = cb_x + cb_w + gap;
    let status_x = (right - status_w).max(name_x + gap);
    let speed_x = if compact { status_x } else { status_x - gap - speed_w };

    // Only show Progress if there is enough room for a readable File name (>= 100px) + Progress (>= 80px)
    let avail_for_name_and_prog = speed_x - name_x;
    let desired_prog_w = if compact { 150.0 } else { 170.0 };
    let (show_prog, prog_w) = if compact && avail_for_name_and_prog < 192.0 {
        (false, 0.0)
    } else if compact && avail_for_name_and_prog < desired_prog_w + gap + 100.0 {
        (true, (avail_for_name_and_prog - gap - 100.0).max(80.0))
    } else {
        (true, desired_prog_w)
    };

    let prog_x = if show_prog { speed_x - gap - prog_w } else { speed_x };
    let size_x = if compact { prog_x } else { prog_x - gap - size_w };

    let name_right = if compact {
        if show_prog { prog_x - gap } else { status_x - gap }
    } else {
        size_x - gap
    };
    let name_w = (name_right - name_x).max(0.0);

    ColLayout {
        cb_x,
        name_x,
        name_w,
        size_x,
        prog_x,
        prog_w,
        show_prog,
        speed_x,
        status_x,
    }
}

#[derive(Default)]
struct RowAction {
    delete_id: Option<String>,
    schedule_ids: Vec<String>,
    cancel_schedule_ids: Vec<String>,
}

fn context_menu_icon_button(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    label: &str,
    draw_icon: fn(&Painter, Rect, Color32),
) -> bool {
    let desired_w = ui.available_width().max(168.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(desired_w, 24.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, shapes::R_SM, pal.raise);
    }
    let icon_color = if resp.hovered() { pal.text } else { pal.accent };
    let icon_rect = Rect::from_center_size(pos2(rect.left() + 13.0, rect.center().y), Vec2::splat(14.5));
    draw_icon(ui.painter(), icon_rect, icon_color);
    ui.painter().text(
        pos2(rect.left() + 26.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.5),
        pal.text,
    );
    resp.clicked()
}

#[allow(clippy::too_many_arguments)]
fn render_table_row(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    record: &DownloadRecord,
    all_rows: &[&DownloadRecord],
    progress_map: &HashMap<String, DownloadProgress>,
    ema_speeds: &HashMap<String, f64>,
    file_schedules: &HashMap<String, FileSchedule>,
    schedule_use_12h: bool,
    selected_ids: &mut HashSet<String>,
    queue: &Arc<QueueManager>,
    compact: bool,
) -> RowAction {
    let mut row_action = RowAction::default();
    let row_rect = ui.allocate_space(Vec2::new(ui.available_width(), 48.0)).1;
    let cols = compute_columns(row_rect, compact);

    let is_selected = selected_ids.contains(&record.id);
    let cb_rect = Rect::from_center_size(pos2(cols.cb_x + 8.0, row_rect.center().y), Vec2::splat(16.0));

    let row_resp = ui.interact(row_rect, ui.id().with(("dl_row", &record.id)), egui::Sense::click());
    let hovered = row_resp.hovered();

    let bg = if is_selected {
        pal.accent_soft
    } else if hovered {
        pal.raise
    } else {
        pal.surface
    };
    ui.painter().rect_filled(row_rect, 0.0, bg);
    ui.painter().rect_filled(
        Rect::from_min_max(Pos2::new(row_rect.left(), row_rect.bottom() - 1.0), row_rect.max),
        0.0,
        pal.line,
    );

    // Checkbox (visually drawn; clicking anywhere on row toggles selection)
    draw_checkbox_visual(ui.painter(), cb_rect, pal, is_selected);

    if row_resp.clicked() {
        if is_selected {
            selected_ids.remove(&record.id);
        } else {
            selected_ids.insert(record.id.clone());
        }
    }

    if row_resp.double_clicked() {
        selected_ids.insert(record.id.clone());
        let dbl_key = egui::Id::new("cosmo_row_dblclick_debounce");
        let now = std::time::Instant::now();
        let allow_open = ui.ctx().data_mut(|d| {
            if let Some(prev) = d.get_temp::<std::time::Instant>(dbl_key) {
                if now.duration_since(prev) < std::time::Duration::from_millis(650) {
                    return false;
                }
            }
            d.insert_temp(dbl_key, now);
            true
        });
        if allow_open {
            let path_to_show = if std::path::Path::new(&record.target_path).exists() {
                &record.target_path
            } else if !record.part_path.is_empty() && std::path::Path::new(&record.part_path).exists() {
                &record.part_path
            } else {
                &record.target_path
            };
            platform::shell_open_folder_and_select(path_to_show);
        }
    }

    if record.status == "failed" {
        if let Some(ref err_msg) = record.error_message {
            if !err_msg.is_empty() {
                row_resp.clone().on_hover_text(err_msg);
            }
        }
    }

    row_resp.context_menu(|ui| {
        ui.set_min_width(184.0);
        if record.status == "completed" {
            if ui.button("Open file").clicked() {
                platform::shell_open_file(&record.target_path);
                ui.close_menu();
            }
            if ui.button("Show in folder").clicked() {
                platform::shell_open_folder_and_select(&record.target_path);
                ui.close_menu();
            }
            ui.separator();
        } else {
            if record.status == "downloading" || record.status == "queued" {
                if ui.button("Pause").clicked() {
                    queue.request_pause(&record.id);
                    ui.close_menu();
                }
            } else if record.status == "paused" || record.status == "failed" {
                let lbl = if record.status == "failed" { "Retry" } else { "Resume" };
                if ui.button(lbl).clicked() {
                    queue.request_resume(&record.id);
                    ui.close_menu();
                }
            }

            let target_ids: Vec<String> = if selected_ids.contains(&record.id) && selected_ids.len() > 1 {
                let mut ids = vec![record.id.clone()];
                for r in all_rows {
                    if r.id != record.id && r.status != "completed" && selected_ids.contains(&r.id) {
                        ids.push(r.id.clone());
                    }
                }
                ids
            } else {
                vec![record.id.clone()]
            };

            let is_scheduled = file_schedules.contains_key(&record.id)
                || (target_ids.len() > 1 && target_ids.iter().all(|id| file_schedules.contains_key(id)));
            let any_scheduled = target_ids.iter().any(|id| file_schedules.contains_key(id));

            let sched_label = if is_scheduled {
                "Edit schedule..."
            } else {
                "Schedule download..."
            };
            if context_menu_icon_button(ui, pal, sched_label, icons::draw_calendar_clock) {
                row_action.schedule_ids = target_ids.clone();
                ui.close_menu();
            }
            if any_scheduled && ui.button("Cancel schedule").clicked() {
                row_action.cancel_schedule_ids = target_ids;
                ui.close_menu();
            }
        }
        if ui.button("Copy download link").clicked() {
            ui.output_mut(|o| o.copied_text = record.url.clone());
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Delete").clicked() {
            row_action.delete_id = Some(record.id.clone());
            ui.close_menu();
        }
    });

    let live_prog = progress_map.get(&record.id);
    let unified = crate::dialogs::download_window::compute_unified_progress(
        &record.status,
        record.downloaded_bytes,
        record.total_size,
        live_prog,
    );
    let downloaded = unified.done_bytes;
    let total = unified.total_bytes;

    let mid_y = row_rect.center().y;

    // Col 2: Category icon (18x18) + Filename (truncated)
    let icon_rect = Rect::from_center_size(pos2(cols.name_x + 9.0, mid_y), Vec2::splat(18.0));
    icons::draw_category_symbol(ui.painter(), icon_rect, &record.category, pal.muted);

    let text_rect = Rect::from_min_max(
        pos2(cols.name_x + 18.0 + 12.0, row_rect.top()),
        pos2(cols.name_x + cols.name_w, row_rect.bottom()),
    );
    let mut name_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    name_ui.set_clip_rect(text_rect);
    name_ui.set_max_width(text_rect.width());
    name_ui.add(
        egui::Label::new(
            egui::RichText::new(&record.filename)
                .size(14.0)
                .color(pal.text),
        )
        .truncate()
        .selectable(false),
    );

    // Col 3: Size
    if !compact {
        let size_str = total
            .map(SpeedTracker::format_bytes)
            .unwrap_or_else(|| {
                if downloaded > 0 {
                    SpeedTracker::format_bytes(downloaded)
                } else {
                    "—".to_string()
                }
            });
        ui.painter().text(
            pos2(cols.size_x, mid_y),
            egui::Align2::LEFT_CENTER,
            size_str,
            egui::FontId::proportional(12.0),
            pal.muted,
        );
    }

    // Col 4: Progress bar (3px) + 5px gap + pct
    if cols.show_prog {
        let bar_y = row_rect.top() + 13.0;
        let bar_rect = Rect::from_min_size(pos2(cols.prog_x, bar_y), Vec2::new(cols.prog_w, 3.0));
        let track_color = if hovered { pal.line } else { pal.raise };
        ui.painter().rect_filled(bar_rect, Rounding::same(2.0), track_color);

        let is_paused = record.status == "paused";
        let fill_color = if is_paused { pal.muted } else { pal.accent };

        if unified.is_processing {
            ui.painter()
                .rect_filled(bar_rect, Rounding::same(2.0), pal.accent);
            let time = ui.ctx().input(|i| i.time);
            let cycle = (time * 0.9).fract() as f32;
            let band_w = (cols.prog_w * 0.3).max(12.0);
            let start_x = bar_rect.left() + (cols.prog_w + band_w) * cycle - band_w;
            let shimmer_rect = Rect::from_min_size(
                pos2(start_x.clamp(bar_rect.left(), bar_rect.right()), bar_y),
                Vec2::new(band_w, 3.0),
            )
            .intersect(bar_rect);
            ui.painter().rect_filled(
                shimmer_rect,
                Rounding::same(2.0),
                eframe::egui::Color32::from_rgba_unmultiplied(255, 255, 255, 96),
            );
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(33));
        } else if unified.is_indeterminate {
            let time = ui.ctx().input(|i| i.time);
            let cycle = (time * 0.8).fract() as f32;
            let band_w = (cols.prog_w * 0.3).max(12.0);
            let start_x = bar_rect.left() + (cols.prog_w + band_w) * cycle - band_w;
            let ind_rect = Rect::from_min_size(
                pos2(start_x.clamp(bar_rect.left(), bar_rect.right()), bar_y),
                Vec2::new(band_w, 3.0),
            )
            .intersect(bar_rect);
            ui.painter()
                .rect_filled(ind_rect, Rounding::same(2.0), fill_color);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(33));
        } else if let Some(r) = unified.ratio {
            let ratio = (r as f32).clamp(0.0, 1.0);
            let fill_w = (cols.prog_w * ratio).max(if ratio > 0.0 { 2.0 } else { 0.0 });
            if fill_w > 0.0 {
                ui.painter().rect_filled(
                    Rect::from_min_size(bar_rect.min, Vec2::new(fill_w, 3.0)),
                    Rounding::same(2.0),
                    fill_color,
                );
            }
        }

        let pct_text = match unified.percent {
            Some(pct) => format!("{}%", pct),
            None => "—".to_string(),
        };
        ui.painter().text(
            pos2(cols.prog_x, bar_y + 3.0 + 5.0),
            egui::Align2::LEFT_TOP,
            pct_text,
            egui::FontId::proportional(12.0),
            pal.muted,
        );
    }

    // Col 5: Speed
    if !compact {
        let is_stalled = live_prog.map(|p| p.stalled).unwrap_or(false);
        let speed_str = if record.status == "downloading" && !is_stalled && !unified.is_processing {
            let speed = live_prog
                .map(|p| ema_speeds.get(&record.id).copied().unwrap_or(p.speed_bps))
                .unwrap_or(0.0);
            SpeedTracker::format_speed(speed)
        } else {
            "—".to_string()
        };
        ui.painter().text(
            pos2(cols.speed_x, mid_y),
            egui::Align2::LEFT_CENTER,
            speed_str,
            egui::FontId::proportional(12.0),
            pal.muted,
        );
    }

    // Col 6: Status
    let waiting_schedule = if record.status == "paused" {
        file_schedules
            .get(&record.id)
            .filter(|fs| !fs.is_active_window)
    } else {
        None
    };

    let status_rect = Rect::from_min_max(
        pos2(cols.status_x, row_rect.top()),
        pos2(row_rect.right() - 8.0, row_rect.bottom()),
    );
    let mut status_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(status_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    status_ui.set_clip_rect(status_rect);
    status_ui.spacing_mut().item_spacing.x = 0.0;

    if let Some(sched) = waiting_schedule {
        let amber = crate::dialogs::settings::warn_color(pal);
        let sched_text = format!(
            "Starts {}",
            crate::dialogs::schedule::format_schedule_time(
                sched.start_hour,
                sched.start_minute,
                schedule_use_12h
            )
        );
        let (clock_rect, _) = status_ui.allocate_exact_size(Vec2::splat(13.0), egui::Sense::hover());
        icons::draw_clock(status_ui.painter(), clock_rect, amber);
        status_ui.add_space(5.0);
        status_ui.add(
            egui::Label::new(
                egui::RichText::new(sched_text)
                    .size(12.0)
                    .color(amber),
            )
            .truncate()
            .selectable(false),
        );
    } else {
        let status_label = if unified.is_processing && record.status == "downloading" {
            "Processing…"
        } else {
            match record.status.as_str() {
                "downloading" => "Downloading",
                "paused" => "Paused",
                "completed" => "Completed",
                "queued" => "Queued",
                "failed" => "Failed",
                other => other,
            }
        };
        let status_color = if record.status == "failed" {
            pal.danger
        } else if record.status == "downloading" {
            pal.accent
        } else {
            pal.muted
        };
        status_ui.add(
            egui::Label::new(
                egui::RichText::new(status_label)
                    .size(12.0)
                    .color(status_color),
            )
            .truncate()
            .selectable(false),
        );
    }
    row_action
}

fn draw_checkbox(
    ui: &mut egui::Ui,
    id: egui::Id,
    rect: Rect,
    pal: &ThemeColors,
    checked: bool,
) -> bool {
    let resp = ui.interact(rect.expand(4.0), id, egui::Sense::click());
    draw_checkbox_visual(ui.painter(), rect, pal, checked);
    resp.clicked()
}

fn draw_checkbox_visual(
    painter: &egui::Painter,
    rect: Rect,
    pal: &ThemeColors,
    checked: bool,
) {
    let r = Rounding::same(3.5);
    if checked {
        painter.rect_filled(rect, r, pal.accent);
        let s = Stroke::new(1.8_f32, pal.on_accent);
        let p1 = pos2(rect.left() + 3.5, rect.center().y);
        let p2 = pos2(rect.left() + 6.5, rect.bottom() - 4.0);
        let p3 = pos2(rect.right() - 3.0, rect.top() + 4.0);
        painter.line_segment([p1, p2], s);
        painter.line_segment([p2, p3], s);
    } else {
        painter.rect_filled(rect, r, pal.surface);
        painter.rect_stroke(rect, r, Stroke::new(1.2_f32, pal.muted));
    }
}
