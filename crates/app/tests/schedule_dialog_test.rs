use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use chrono::Utc;
use eframe::egui::{self, Context};
use tokio::sync::mpsc;

use rustget_app::{
    components::download_table::{render_download_table, SortColumn},
    dialogs::schedule::{
        format_schedule_time, hour_12_to_24, hour_24_to_12, parse_valid_hour,
        parse_valid_hour_12h, parse_valid_minute, render_schedule_dialog_content,
        ScheduleDialogOutcome, ScheduleDialogState, TimeFormat,
    },
    theme,
};
use rustget_core::{
    db::{Database, DownloadRecord, FileSchedule, ScheduleRepeat},
    queue::QueueManager,
};

fn sample_record(id: &str, filename: &str, size: Option<u64>, status: &str) -> DownloadRecord {
    DownloadRecord {
        id: id.to_string(),
        url: format!("https://example.com/{}", filename),
        filename: filename.to_string(),
        target_path: format!("/tmp/{}", filename),
        part_path: format!("/tmp/{}.cosmo.part", filename),
        category: "Video".to_string(),
        total_size: size,
        downloaded_bytes: 0,
        status: status.to_string(),
        num_segments: 8,
        expected_sha256: None,
        custom_headers: None,
        user_agent: None,
        referer: None,
        cookie: None,
        max_speed_bps: 0,
        retry_count: 0,
        max_retries: 5,
        error_message: None,
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
    }
}

#[test]
fn test_time_validation_hours_and_minutes() {
    assert_eq!(parse_valid_hour("0"), Some(0));
    assert_eq!(parse_valid_hour("00"), Some(0));
    assert_eq!(parse_valid_hour("02"), Some(2));
    assert_eq!(parse_valid_hour("23"), Some(23));
    assert_eq!(parse_valid_hour("24"), None);
    assert_eq!(parse_valid_hour("99"), None);
    assert_eq!(parse_valid_hour(""), None);
    assert_eq!(parse_valid_hour("ab"), None);
    assert_eq!(parse_valid_hour("000"), None);

    assert_eq!(parse_valid_minute("0"), Some(0));
    assert_eq!(parse_valid_minute("00"), Some(0));
    assert_eq!(parse_valid_minute("59"), Some(59));
    assert_eq!(parse_valid_minute("60"), None);
    assert_eq!(parse_valid_minute(""), None);
    assert_eq!(parse_valid_minute("1a"), None);

    let r = sample_record("id-1", "movie.mp4", Some(104_857_600), "paused");
    let mut state = ScheduleDialogState::from_records(&[&r], None);
    assert!(state.is_valid());
    assert_eq!(state.repeat, ScheduleRepeat::Once);
    assert!(state.stop_enabled);
    assert_eq!(state.stop_hour_input, "06");
    assert_eq!(state.stop_minute_input, "00");
    assert_eq!(state.on_complete_action, "none");

    // Invalid start hour blocks submission
    state.start_hour_input = "25".to_string();
    assert!(!state.is_valid());
    assert!(state.to_params().is_none());

    state.start_hour_input = "23".to_string();
    state.stop_minute_input = "60".to_string();
    assert!(!state.is_valid());

    // Turning off Stop toggle ignores stop time validation
    state.stop_enabled = false;
    assert!(state.is_valid());
    let params = state.to_params().unwrap();
    assert_eq!(params.start_hour, 23);
    assert!(!params.stop_enabled);
}

#[test]
fn test_12h_24h_conversion_validation_and_formatting() {
    assert_eq!(hour_24_to_12(0), (12, false));
    assert_eq!(hour_24_to_12(2), (2, false));
    assert_eq!(hour_24_to_12(12), (12, true));
    assert_eq!(hour_24_to_12(14), (2, true));
    assert_eq!(hour_24_to_12(23), (11, true));

    assert_eq!(hour_12_to_24(12, false), 0);
    assert_eq!(hour_12_to_24(2, false), 2);
    assert_eq!(hour_12_to_24(12, true), 12);
    assert_eq!(hour_12_to_24(2, true), 14);
    assert_eq!(hour_12_to_24(11, true), 23);

    assert_eq!(parse_valid_hour_12h("00"), None);
    assert_eq!(parse_valid_hour_12h("01"), Some(1));
    assert_eq!(parse_valid_hour_12h("12"), Some(12));
    assert_eq!(parse_valid_hour_12h("13"), None);

    assert_eq!(format_schedule_time(2, 0, false), "02:00");
    assert_eq!(format_schedule_time(2, 0, true), "02:00 AM");
    assert_eq!(format_schedule_time(14, 30, true), "02:30 PM");
    assert_eq!(format_schedule_time(0, 0, true), "12:00 AM");

    let r = sample_record("id-1", "movie.mp4", Some(104_857_600), "paused");
    let mut state = ScheduleDialogState::from_records_with_format(&[&r], None, false);
    state.start_hour_input = "14".to_string();
    state.start_minute_input = "30".to_string();
    state.stop_hour_input = "00".to_string();
    state.stop_minute_input = "00".to_string();

    // 24h -> 12h: 14:30 -> 02:30 PM, 00:00 -> 12:00 AM
    state.set_time_format(TimeFormat::H12);
    assert_eq!(state.start_hour_input, "02");
    assert_eq!(state.start_minute_input, "30");
    assert!(state.start_is_pm);
    assert_eq!(state.stop_hour_input, "12");
    assert_eq!(state.stop_minute_input, "00");
    assert!(!state.stop_is_pm);
    assert!(state.is_valid());

    // 12h rejects 00 and 13
    state.start_hour_input = "00".to_string();
    assert!(!state.is_valid());
    state.start_hour_input = "13".to_string();
    assert!(!state.is_valid());
    state.start_hour_input = "02".to_string();
    assert!(state.is_valid());

    // 12h -> 24h: 02:30 PM -> 14:30, 12:00 AM -> 00:00
    state.set_time_format(TimeFormat::H24);
    assert_eq!(state.start_hour_input, "14");
    assert_eq!(state.stop_hour_input, "00");
    let params = state.to_params().unwrap();
    assert_eq!(params.start_hour, 14);
    assert_eq!(params.start_minute, 30);
    assert_eq!(params.stop_hour, 0);
    assert_eq!(params.stop_minute, 0);
}

#[test]
fn test_schedule_dialog_prefill_and_multifile() {
    let r1 = sample_record("id-1", "part1.mkv", Some(50_000_000), "paused");
    let r2 = sample_record("id-2", "part2.mkv", Some(75_000_000), "queued");
    let existing = FileSchedule {
        download_id: "id-1".to_string(),
        start_hour: 1,
        start_minute: 30,
        repeat: ScheduleRepeat::Daily,
        stop_enabled: true,
        stop_hour: 5,
        stop_minute: 45,
        on_complete_action: "exit".to_string(),
        next_start_at: None,
        active_stop_at: None,
        is_active_window: false,
    };

    let state = ScheduleDialogState::from_records(&[&r1, &r2], Some(&existing));
    assert_eq!(state.target_ids, vec!["id-1".to_string(), "id-2".to_string()]);
    assert_eq!(state.total_size, Some(125_000_000));
    assert_eq!(state.start_hour_input, "01");
    assert_eq!(state.start_minute_input, "30");
    assert_eq!(state.repeat, ScheduleRepeat::Daily);
    assert_eq!(state.stop_hour_input, "05");
    assert_eq!(state.stop_minute_input, "45");
    assert_eq!(state.on_complete_action, "exit");
}

#[test]
fn test_schedule_dialog_and_table_render_without_panic() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();

    let db = Database::open_in_memory().unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let queue = Arc::new(QueueManager::new(db, 3, 0, tx));

    let r1 = sample_record("id-1", "ubuntu.iso", Some(2_147_483_648), "paused");
    let r2 = sample_record("id-2", "done.mp4", Some(10_485_760), "completed");

    let mut schedules = HashMap::new();
    schedules.insert(
        "id-1".to_string(),
        FileSchedule {
            download_id: "id-1".to_string(),
            start_hour: 2,
            start_minute: 0,
            repeat: ScheduleRepeat::Once,
            stop_enabled: true,
            stop_hour: 6,
            stop_minute: 0,
            on_complete_action: "none".to_string(),
            next_start_at: Some(Utc::now().to_rfc3339()),
            active_stop_at: None,
            is_active_window: false,
        },
    );

    let ctx = Context::default();
    for is_dark in [true, false] {
        for use_12h in [false, true] {
            let pal = theme::palette(is_dark);
            let mut dlg_state =
                ScheduleDialogState::from_records_with_format(&[&r1], schedules.get("id-1"), use_12h);
            let mut selected = HashSet::new();
            let mut sort_col = SortColumn::Added;
            let mut sort_asc = false;

            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let out = render_schedule_dialog_content(ui, pal, &mut dlg_state);
                    assert_eq!(out, ScheduleDialogOutcome::None);

                    let _tbl = render_download_table(
                        ui,
                        pal,
                        &[&r1, &r2],
                        2,
                        &HashMap::new(),
                        &HashMap::new(),
                        &schedules,
                        use_12h,
                        &mut selected,
                        &queue,
                        &mut sort_col,
                        &mut sort_asc,
                    );
                });
            });
        }
    }
}

#[test]
fn test_schedule_dialog_control_edges_match_in_12h_and_24h_modes() {
    let r1 = sample_record("id-1", "ubuntu-24.04-desktop-amd64.iso", Some(5_000_000_000), "paused");
    let ctx = Context::default();
    let pal = theme::palette(true);

    for use_12h in [false, true] {
        for stop_on in [true, false] {
            let mut state = ScheduleDialogState::from_records_with_format(&[&r1], None, use_12h);
            state.stop_enabled = stop_on;

            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::none())
                    .show(ctx, |ui| {
                        let _ = render_schedule_dialog_content(ui, pal, &mut state);
                    });
            });

            let g = state.last_geometry;
            let card = g.card_rect.expect("card_rect recorded");
            let r0 = g.row_rects[0].expect("row 0 recorded");

            // 1. Only 8px gap between file card and first row (no 150px empty gap)
            assert!(
                (r0.top() - card.bottom() - 8.0).abs() < 0.01,
                "Expected 8px gap between card and first row, got {}",
                r0.top() - card.bottom()
            );

            // 2. All 5 rows have identical height (58px = 12px top + 34px content + 12px bottom)
            for idx in 0..5 {
                let rr = g.row_rects[idx].expect("row rect recorded");
                assert!(
                    (rr.height() - 58.0).abs() < 0.01,
                    "Row {} height expected 58.0, got {}",
                    idx,
                    rr.height()
                );
            }

            // 3. Left and right edges of all controls match in both 12h and 24h mode (200px wide, 30px tall, 16px right padding)
            let tf = g.time_format_rect.unwrap();
            let s_l = g.start_left_rect.unwrap();
            let s_r = g.start_right_rect.unwrap();
            let rep = g.repeat_rect.unwrap();
            let e_l = g.stop_left_rect.unwrap();
            let e_r = g.stop_right_rect.unwrap();
            let dd = g.dropdown_rect.unwrap();

            let expected_right = card.right();
            let expected_left = expected_right - 200.0;

            for (name, left, right, height) in [
                ("time_format", tf.left(), tf.right(), tf.height()),
                ("start_at", s_l.left(), s_r.right(), s_l.height()),
                ("repeat", rep.left(), rep.right(), rep.height()),
                ("stop_at", e_l.left(), e_r.right(), e_l.height()),
                ("when_finished", dd.left(), dd.right(), dd.height()),
            ] {
                assert!(
                    (left - expected_left).abs() < 0.01,
                    "[use_12h={}, stop_on={}] {} left edge {} != expected {}",
                    use_12h,
                    stop_on,
                    name,
                    left,
                    expected_left
                );
                assert!(
                    (right - expected_right).abs() < 0.01,
                    "[use_12h={}, stop_on={}] {} right edge {} != expected {}",
                    use_12h,
                    stop_on,
                    name,
                    right,
                    expected_right
                );
                assert!(
                    (right - left - 200.0).abs() < 0.01,
                    "[use_12h={}, stop_on={}] {} span {} != 200.0",
                    use_12h,
                    stop_on,
                    name,
                    right - left
                );
                assert!(
                    (height - 30.0).abs() < 0.01,
                    "[use_12h={}, stop_on={}] {} height {} != 30.0",
                    use_12h,
                    stop_on,
                    name,
                    height
                );
            }
        }
    }
}
