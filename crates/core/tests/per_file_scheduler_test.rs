use std::sync::Arc;
use chrono::{Local, NaiveDate, NaiveTime, TimeZone, Utc};
use tempfile::tempdir;
use tokio::sync::mpsc;

use rustget_core::{
    compute_next_occurrence_after,
    db::{Database, DownloadRecord, ScheduleRepeat},
    downloader::DownloadOptions,
    queue::{FileScheduleParams, QueueManager, SchedulerConfig},
};

fn local_dt(year: i32, month: u32, day: u32, h: u32, m: u32, s: u32) -> chrono::DateTime<Local> {
    let ndt = NaiveDate::from_ymd_opt(year, month, day)
        .unwrap()
        .and_time(NaiveTime::from_hms_opt(h, m, s).unwrap());
    Local.from_local_datetime(&ndt).earliest().unwrap()
}

#[tokio::test]
async fn test_schedule_pauses_file_and_computes_today_or_tomorrow() {
    let db = Database::open_in_memory().unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let queue = Arc::new(QueueManager::new(db, 3, 0, tx));

    let id = queue
        .add_download(
            DownloadOptions {
                url: "https://example.com/archive.zip".to_string(),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // Now is 2026-12-01 15:02:22
    let now = local_dt(2026, 12, 1, 15, 2, 22);

    // 1) Start time 16:00 (not passed today) -> today 16:00
    let sched_today = queue
        .schedule_download_at(
            &id,
            FileScheduleParams {
                start_hour: 16,
                start_minute: 0,
                repeat: ScheduleRepeat::Once,
                stop_enabled: true,
                stop_hour: 18,
                stop_minute: 0,
                on_complete_action: "none".to_string(),
            },
            now,
        )
        .await
        .unwrap();

    let rec = queue.db().get_download(&id).await.unwrap().unwrap();
    assert_eq!(rec.status, "paused");
    assert!(!sched_today.is_active_window);
    let expected_today = local_dt(2026, 12, 1, 16, 0, 0)
        .with_timezone(&Utc)
        .to_rfc3339();
    assert_eq!(sched_today.next_start_at.as_deref(), Some(expected_today.as_str()));

    // 2) Start time 02:00 (already passed today) -> tomorrow 2026-12-02 02:00
    let sched_tomorrow = queue
        .schedule_download_at(
            &id,
            FileScheduleParams {
                start_hour: 2,
                start_minute: 0,
                repeat: ScheduleRepeat::Once,
                stop_enabled: true,
                stop_hour: 6,
                stop_minute: 0,
                on_complete_action: "none".to_string(),
            },
            now,
        )
        .await
        .unwrap();

    let expected_tomorrow = local_dt(2026, 12, 2, 2, 0, 0)
        .with_timezone(&Utc)
        .to_rfc3339();
    assert_eq!(
        sched_tomorrow.next_start_at.as_deref(),
        Some(expected_tomorrow.as_str())
    );
}

#[tokio::test]
async fn test_completed_file_cannot_be_scheduled() {
    let db = Database::open_in_memory().unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let queue = Arc::new(QueueManager::new(db.clone(), 3, 0, tx));

    let rec = DownloadRecord {
        id: "done-1".to_string(),
        url: "https://example.com/done.iso".to_string(),
        filename: "done.iso".to_string(),
        target_path: "/tmp/done.iso".to_string(),
        part_path: "/tmp/done.iso.cosmo.part".to_string(),
        category: "Compressed".to_string(),
        total_size: Some(1024),
        downloaded_bytes: 1024,
        status: "completed".to_string(),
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
    };
    db.insert_download(&rec).await.unwrap();

    let res = queue
        .schedule_download("done-1", FileScheduleParams::default())
        .await;
    assert!(res.is_err());
    assert!(db.get_file_schedule("done-1").await.unwrap().is_none());
}

#[tokio::test]
async fn test_once_schedule_overnight_stop_and_removal() {
    let db = Database::open_in_memory().unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let queue = Arc::new(QueueManager::new(db.clone(), 3, 0, tx));

    let id = queue
        .add_download(
            DownloadOptions {
                url: "https://example.com/large_movie.mkv".to_string(),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // Schedule at 22:00 for 23:00 -> 06:00 (overnight: stop < start)
    let created_time = local_dt(2026, 12, 1, 22, 0, 0);
    queue
        .schedule_download_at(
            &id,
            FileScheduleParams {
                start_hour: 23,
                start_minute: 0,
                repeat: ScheduleRepeat::Once,
                stop_enabled: true,
                stop_hour: 6,
                stop_minute: 0,
                on_complete_action: "none".to_string(),
            },
            created_time,
        )
        .await
        .unwrap();

    // At 23:00:01 -> file starts (queued), stop is next day 06:00
    queue
        .tick_file_schedules_at(local_dt(2026, 12, 1, 23, 0, 1))
        .await;
    let rec_started = db.get_download(&id).await.unwrap().unwrap();
    assert_eq!(rec_started.status, "queued");

    let active_sched = queue.get_file_schedule(&id).await.unwrap();
    assert!(active_sched.is_active_window);
    let expected_stop = local_dt(2026, 12, 2, 6, 0, 0)
        .with_timezone(&Utc)
        .to_rfc3339();
    assert_eq!(active_sched.active_stop_at.as_deref(), Some(expected_stop.as_str()));

    // At 02:30 next morning -> still within overnight window
    queue
        .tick_file_schedules_at(local_dt(2026, 12, 2, 2, 30, 0))
        .await;
    assert_eq!(db.get_download(&id).await.unwrap().unwrap().status, "queued");
    assert!(queue.get_file_schedule(&id).await.is_some());

    // At 06:00 next morning -> pauses and removes Once schedule
    queue
        .tick_file_schedules_at(local_dt(2026, 12, 2, 6, 0, 0))
        .await;
    assert_eq!(db.get_download(&id).await.unwrap().unwrap().status, "paused");
    assert!(queue.get_file_schedule(&id).await.is_none());
    assert!(db.get_file_schedule(&id).await.unwrap().is_none());
}

#[tokio::test]
async fn test_daily_schedule_repeats_every_day_and_cancel_schedule() {
    let db = Database::open_in_memory().unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let queue = Arc::new(QueueManager::new(db.clone(), 3, 0, tx));

    let id = queue
        .add_download(
            DownloadOptions {
                url: "https://example.com/dataset.tar.gz".to_string(),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    queue
        .schedule_download_at(
            &id,
            FileScheduleParams {
                start_hour: 2,
                start_minute: 0,
                repeat: ScheduleRepeat::Daily,
                stop_enabled: true,
                stop_hour: 6,
                stop_minute: 0,
                on_complete_action: "none".to_string(),
            },
            local_dt(2026, 12, 1, 1, 0, 0),
        )
        .await
        .unwrap();

    // Day 1 02:00 -> resumes
    queue
        .tick_file_schedules_at(local_dt(2026, 12, 1, 2, 0, 0))
        .await;
    assert_eq!(db.get_download(&id).await.unwrap().unwrap().status, "queued");

    // Day 1 06:00 -> pauses and schedules Day 2 02:00
    queue
        .tick_file_schedules_at(local_dt(2026, 12, 1, 6, 0, 0))
        .await;
    assert_eq!(db.get_download(&id).await.unwrap().unwrap().status, "paused");
    let sched_after_stop = queue.get_file_schedule(&id).await.unwrap();
    assert!(!sched_after_stop.is_active_window);
    let expected_day2 = local_dt(2026, 12, 2, 2, 0, 0)
        .with_timezone(&Utc)
        .to_rfc3339();
    assert_eq!(
        sched_after_stop.next_start_at.as_deref(),
        Some(expected_day2.as_str())
    );

    // Day 2 02:00 -> resumes again
    queue
        .tick_file_schedules_at(local_dt(2026, 12, 2, 2, 0, 0))
        .await;
    assert_eq!(db.get_download(&id).await.unwrap().unwrap().status, "queued");

    // Cancel schedule -> returns to normal Paused status and clears schedule
    queue.cancel_schedule(&id).await.unwrap();
    assert_eq!(db.get_download(&id).await.unwrap().unwrap().status, "paused");
    assert!(queue.get_file_schedule(&id).await.is_none());
    assert!(db.get_file_schedule(&id).await.unwrap().is_none());
}

#[tokio::test]
async fn test_disk_persistence_and_missed_start_when_app_closed() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("test_schedules.db");

    let (once_id, daily_id) = {
        let db = Database::open(&db_path).unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let queue = Arc::new(QueueManager::new(db, 3, 0, tx));

        let once_id = queue
            .add_download(
                DownloadOptions {
                    url: "https://example.com/once.bin".to_string(),
                    ..Default::default()
                },
                None,
                0,
            )
            .await
            .unwrap();
        let daily_id = queue
            .add_download(
                DownloadOptions {
                    url: "https://example.com/daily.bin".to_string(),
                    ..Default::default()
                },
                None,
                0,
            )
            .await
            .unwrap();

        let evening = local_dt(2026, 12, 1, 22, 0, 0);
        queue
            .schedule_download_at(
                &once_id,
                FileScheduleParams {
                    start_hour: 2,
                    start_minute: 0,
                    repeat: ScheduleRepeat::Once,
                    stop_enabled: true,
                    stop_hour: 6,
                    stop_minute: 0,
                    on_complete_action: "none".to_string(),
                },
                evening,
            )
            .await
            .unwrap();
        queue
            .schedule_download_at(
                &daily_id,
                FileScheduleParams {
                    start_hour: 2,
                    start_minute: 0,
                    repeat: ScheduleRepeat::Daily,
                    stop_enabled: true,
                    stop_hour: 6,
                    stop_minute: 0,
                    on_complete_action: "none".to_string(),
                },
                evening,
            )
            .await
            .unwrap();

        (once_id, daily_id)
    };

    // Reopen database on 2026-12-02 at 09:30 AM (after 02:00 start passed while closed)
    let db_reopened = Database::open(&db_path).unwrap();
    let (tx2, mut rx2) = mpsc::channel(64);
    tokio::spawn(async move { while rx2.recv().await.is_some() {} });
    let queue_reopened = Arc::new(QueueManager::new(db_reopened.clone(), 3, 0, tx2));

    let reopen_time = local_dt(2026, 12, 2, 9, 30, 0);
    queue_reopened
        .reconcile_schedules_on_startup_at(reopen_time)
        .await;

    // Once: runs when app opens ("queued" + active window)
    let once_rec = db_reopened.get_download(&once_id).await.unwrap().unwrap();
    assert_eq!(once_rec.status, "queued");
    let once_sched = queue_reopened.get_file_schedule(&once_id).await.unwrap();
    assert!(once_sched.is_active_window);

    // Daily: waits for next occurrence (2026-12-03 02:00) and stays paused
    let daily_rec = db_reopened.get_download(&daily_id).await.unwrap().unwrap();
    assert_eq!(daily_rec.status, "paused");
    let daily_sched = queue_reopened.get_file_schedule(&daily_id).await.unwrap();
    assert!(!daily_sched.is_active_window);
    let expected_next = compute_next_occurrence_after(reopen_time, 2, 0)
        .with_timezone(&Utc)
        .to_rfc3339();
    assert_eq!(
        daily_sched.next_start_at.as_deref(),
        Some(expected_next.as_str())
    );
}

#[tokio::test]
async fn test_start_queue_respects_waiting_per_file_schedule() {
    let db = Database::open_in_memory().unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let queue = Arc::new(QueueManager::new(db.clone(), 3, 0, tx));

    queue
        .set_scheduler_config(SchedulerConfig {
            enabled: true,
            start_hour: 1,
            start_minute: 0,
            stop_enabled: true,
            stop_hour: 5,
            stop_minute: 0,
            on_complete_action: "none".to_string(),
        })
        .await;

    let id_scheduled = queue
        .add_download(
            DownloadOptions {
                url: "https://example.com/scheduled.zip".to_string(),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let id_normal = queue
        .add_download(
            DownloadOptions {
                url: "https://example.com/normal.zip".to_string(),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    queue.pause(&id_normal).await.unwrap();
    queue
        .schedule_download_at(
            &id_scheduled,
            FileScheduleParams {
                start_hour: 14,
                start_minute: 0,
                repeat: ScheduleRepeat::Once,
                stop_enabled: true,
                stop_hour: 16,
                stop_minute: 0,
                on_complete_action: "none".to_string(),
            },
            local_dt(2026, 12, 1, 10, 0, 0),
        )
        .await
        .unwrap();

    // Global `start_queue` moves normal paused download to queued, but leaves per-file scheduled one paused
    let moved = queue.start_queue().await.unwrap();
    assert_eq!(moved, 1);
    assert_eq!(db.get_download(&id_normal).await.unwrap().unwrap().status, "queued");
    assert_eq!(db.get_download(&id_scheduled).await.unwrap().unwrap().status, "paused");
}

#[tokio::test]
async fn test_per_file_schedule_wins_over_global_scheduler_and_fires_on_complete() {
    use chrono::Timelike;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let body = vec![42u8; 4096];
        while let Ok((mut stream, _)) = listener.accept().await {
            let body_clone = body.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let is_head = req_str.starts_with("HEAD ");
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: none\r\nConnection: close\r\n\r\n",
                    body_clone.len()
                );
                let _ = stream.write_all(hdr.as_bytes()).await;
                if !is_head {
                    let _ = stream.write_all(&body_clone).await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });

    let dir = tempdir().unwrap();
    let db = Database::open(&dir.path().join("e2e.db")).unwrap();
    let (tx, mut rx) = mpsc::channel(128);
    let queue = Arc::new(QueueManager::new(db.clone(), 3, 0, tx));

    // Configure global scheduler to a 1-minute window 2 hours BEFORE now so it is strictly OUTSIDE global hours.
    let now = Local::now();
    let blocked_start_h = ((now.hour() + 21) % 24) as u8;
    let blocked_stop_h = ((now.hour() + 22) % 24) as u8;
    queue
        .set_scheduler_config(SchedulerConfig {
            enabled: true,
            start_hour: blocked_start_h,
            start_minute: 0,
            stop_enabled: true,
            stop_hour: blocked_stop_h,
            stop_minute: 0,
            on_complete_action: "none".to_string(),
        })
        .await;
    assert!(!queue.scheduler_config().await.is_now_within_schedule());

    let out_file = dir.path().join("payload.bin");
    let id = queue
        .add_download(
            DownloadOptions {
                url: format!("http://{}/payload.bin", addr),
                output_path: Some(out_file.clone()),
                num_segments: 1,
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // Schedule this file with a start time 5 minutes ago relative to a reference 10 minutes ago,
    // so when `tick_file_schedules_at(now)` runs in `run_queue_worker`, it triggers immediately!
    let ten_mins_ago = now - chrono::Duration::minutes(10);
    let five_mins_ago = now - chrono::Duration::minutes(5);
    let stop_two_hours_ahead = now + chrono::Duration::hours(2);
    queue
        .schedule_download_at(
            &id,
            FileScheduleParams {
                start_hour: five_mins_ago.hour() as u8,
                start_minute: five_mins_ago.minute() as u8,
                repeat: ScheduleRepeat::Once,
                stop_enabled: true,
                stop_hour: stop_two_hours_ahead.hour() as u8,
                stop_minute: stop_two_hours_ahead.minute() as u8,
                on_complete_action: "exit".to_string(),
            },
            ten_mins_ago,
        )
        .await
        .unwrap();

    let worker_cancel = CancellationToken::new();
    let q_worker = Arc::clone(&queue);
    let wc = worker_cancel.clone();
    tokio::spawn(async move {
        q_worker.run_queue_worker(wc).await;
    });

    let mut saw_completed = false;
    let mut saw_exit_action = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline && (!saw_completed || !saw_exit_action) {
        if let Ok(Some(ev)) = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await {
            match ev {
                rustget_core::QueueEvent::TaskCompleted(cid) if cid == id => {
                    saw_completed = true;
                }
                rustget_core::QueueEvent::QueueFinished { action } if action == "exit" => {
                    saw_exit_action = true;
                }
                _ => {}
            }
        }
    }
    worker_cancel.cancel();

    assert!(saw_completed, "Per-file scheduled download should complete even outside global scheduler hours");
    assert!(saw_exit_action, "Per-file on_complete_action ('exit') should fire upon completion");
    assert!(db.get_file_schedule(&id).await.unwrap().is_none(), "Once schedule must be removed after running");
    assert!(out_file.exists());
}
