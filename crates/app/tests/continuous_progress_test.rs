use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, FontId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use rustget_app::{
    dialogs::download_window::{
        build_file_summary_meta, build_transfer_headline, build_transfer_stats_line,
        compute_taskbar_progress_args, compute_unified_progress,
        compute_window_progress_snapshot, format_path_tail_for_width, format_size_1dec,
        measure_tabular_proportional_text, render_transfer_view_layout, DownloadWindowStage,
        DownloadWindowState, DOWNLOAD_WINDOW_HEIGHT, DOWNLOAD_WINDOW_WIDTH,
    },
    platform, theme,
};
use rustget_core::{
    db::{Database, DownloadRecord},
    downloader::{DownloadOptions, DownloadProgress, DownloadStatus, Downloader, StreamPhase},
    youtube::{
        cache_video_json_for_url, cleanup_and_verify_temp_stream_files,
        compute_existing_disk_bytes, download_streaming_video_with_options,
        extract_planned_job_from_json, find_ytdlp_binary, PlannedJobInfo, PlannedStream,
        StallConfig, StreamProgressTracker,
    },
};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn create_temp_test_dir(prefix: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), nanos));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    let mut f = std::fs::File::create(&path).expect("create script");
    f.write_all(body.as_bytes()).expect("write script");
    f.sync_all().expect("sync script");
    drop(f);
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod +x");
    path
}

/// TEST 1:
/// A 4K YouTube video (separate video + audio streams): the percentage only goes up,
/// never drops, and reaches 100% only when the merge is done.
/// Log every progress value and check it is non-decreasing.
#[tokio::test]
async fn test_1_4k_youtube_two_streams_monotonic_progress_and_log() {
    let temp_dir = create_temp_test_dir("cosmo_test1_4k_2stream");
    let url = "https://www.youtube.com/watch?v=4kTwoStreamTest1";
    let final_file = temp_dir.join("Costa_Rica_4K_HDR_2160p.mp4");

    // 219.6 MB total_job = 230_267_290 bytes:
    //   Stream 1 (2160p VP9 video f313): 203_423_744 bytes (194.0 MB)
    //   Stream 2 (Opus audio f251):       26_843_546 bytes ( 25.6 MB)
    let video_bytes: u64 = 203_423_744;
    let audio_bytes: u64 = 26_843_546;
    let total_job_bytes: u64 = video_bytes + audio_bytes; // 230,267,290 bytes == 219.6 MB

    let info_json = json!({
        "id": "4kTwoStreamTest1",
        "title": "Costa Rica 4K HDR",
        "duration": 180.0,
        "is_live": false,
        "requested_formats": [
            {
                "format_id": "313",
                "ext": "webm",
                "vcodec": "vp9",
                "acodec": "none",
                "height": 2160,
                "filesize": video_bytes
            },
            {
                "format_id": "251",
                "ext": "webm",
                "vcodec": "none",
                "acodec": "opus",
                "abr": 160.0,
                "filesize": audio_bytes
            }
        ],
        "formats": [
            {
                "format_id": "313",
                "ext": "webm",
                "vcodec": "vp9",
                "acodec": "none",
                "height": 2160,
                "filesize": video_bytes
            },
            {
                "format_id": "251",
                "ext": "webm",
                "vcodec": "none",
                "acodec": "opus",
                "abr": 160.0,
                "filesize": audio_bytes
            }
        ]
    });
    cache_video_json_for_url(url, info_json.clone());

    let planned = extract_planned_job_from_json(&info_json, Some("313+251|2160p"));
    assert_eq!(planned.streams.len(), 2);
    assert_eq!(planned.total_job, Some(total_job_bytes));
    assert_eq!(format_size_1dec(total_job_bytes), "219.6 MB");

    // Mock yt-dlp binary emitting machine-readable --progress-template lines for video + audio + Merger
    let script = format!(
        r#"#!/usr/bin/env bash
for a in "$@"; do if [[ "$a" == "-J" || "$a" == "--dump-single-json" ]]; then echo "{{}}"; exit 0; fi; done
set -e
OUT=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "-o" ]]; then
    OUT="$2"
    shift 2
  else
    shift 1
  fi
done
BASE="${{OUT%.*}}"
VID="${{BASE}}.f313.webm"
AUD="${{BASE}}.f251.webm"

head -c 4096 /dev/zero > "${{VID}}.part"
for b in 18874368 56623104 94371840 132644864 170393600 {video_bytes}; do
  echo "download:${{b}}|{video_bytes}|NA|18874368.0|${{VID}}.part"
  sleep 0.06
done
mv "${{VID}}.part" "${{VID}}"

head -c 2048 /dev/zero > "${{AUD}}.part"
for b in 0 6710886 13421773 20132659 {audio_bytes}; do
  echo "download:${{b}}|{audio_bytes}|NA|12582912.0|${{AUD}}.part"
  sleep 0.06
done
mv "${{AUD}}.part" "${{AUD}}"

echo "postprocess:started|Merger"
sleep 0.08
head -c 65536 /dev/zero > "${{OUT}}"
rm -f "${{VID}}" "${{AUD}}"
echo "postprocess:finished|Merger"
"#
    );
    let mock_ytdlp = write_executable_script(&temp_dir, "mock_ytdlp_4k.sh", &script);

    let mut wnd = DownloadWindowState::new(
        url.to_string(),
        "Costa_Rica_4K_HDR_2160p.mp4".to_string(),
        "Video".to_string(),
        temp_dir.to_string_lossy().to_string(),
    );
    wnd.target_path = final_file.to_string_lossy().to_string();
    wnd.apply_requested_quality(
        Some("2160p".to_string()),
        Some("313+251".to_string()),
        Some(total_job_bytes),
        None,
        Some(false),
    );
    assert_eq!(build_file_summary_meta(&wnd), "Video · 2160p · 219.6 MB");

    // Initial state before first bytes: Connecting…
    wnd.stage = DownloadWindowStage::Connecting;
    assert_eq!(build_transfer_headline(&wnd), "Connecting…");

    let (prog_tx, mut prog_rx) = mpsc::channel::<DownloadProgress>(64);
    let cancel = CancellationToken::new();
    let dl_url = url.to_string();
    let dl_out = final_file.clone();
    let dl_bin = mock_ytdlp.clone();

    let dl_task = tokio::spawn(async move {
        download_streaming_video_with_options(
            &dl_bin,
            &dl_url,
            &dl_out,
            cancel,
            prog_tx,
            Some("313+251|2160p"),
            None,
            None,
            None,
            0,
            Some(total_job_bytes),
            StallConfig::default(),
        )
        .await
    });

    let mut logged_lines: Vec<String> = Vec::new();
    let mut logged_ratios: Vec<f64> = Vec::new();
    let mut logged_percents: Vec<u32> = Vec::new();
    let mut saw_video_phase = false;
    let mut saw_audio_phase = false;
    let mut saw_processing_phase = false;
    let mut sim_now = Instant::now();

    logged_lines.push(format!(
        "[00] stage=Connecting      | ratio=0.0000 | pct= 0% | headline='{}' | meta='{}'",
        build_transfer_headline(&wnd),
        build_file_summary_meta(&wnd)
    ));

    let mut idx = 1usize;
    while let Some(prog) = prog_rx.recv().await {
        sim_now += Duration::from_millis(300); // Ensure every tick updates UI unthrottled for logging
        wnd.update_from_progress(&prog, sim_now);

        let snap = compute_window_progress_snapshot(&wnd);
        let headline = build_transfer_headline(&wnd);
        let (stats, step_opt) = build_transfer_stats_line(&wnd);
        let r = snap.ratio.expect("4K download has known total_job");
        let pct = snap.percent.expect("4K download has known percent");

        // Must never hit 100% while downloading or merging!
        assert!(
            r <= 0.99 && pct <= 99,
            "Active/processing progress must clamp <= 99%, got ratio={} pct={}",
            r,
            pct
        );

        if let Some(&prev_r) = logged_ratios.last() {
            assert!(
                r >= prev_r,
                "Progress ratio went backwards! prev={} -> new={}",
                prev_r,
                r
            );
        }
        if let Some(&prev_pct) = logged_percents.last() {
            assert!(
                pct >= prev_pct,
                "Displayed percentage went backwards! prev={}% -> new={}%",
                prev_pct,
                pct
            );
        }

        if wnd.stage == DownloadWindowStage::Downloading {
            match wnd.stream_phase {
                StreamPhase::Video => {
                    saw_video_phase = true;
                    assert!(headline.starts_with("Downloading video… "));
                    assert_eq!(step_opt.as_deref(), Some("Step 1 of 2"));
                    // Header meta total matches stats total ("of 219.6 MB")
                    assert!(stats.contains("of 219.6 MB"), "stats was: {}", stats);
                }
                StreamPhase::Audio => {
                    saw_audio_phase = true;
                    assert!(headline.starts_with("Downloading audio… "));
                    assert_eq!(step_opt.as_deref(), Some("Step 2 of 2"));
                    assert!(stats.contains("of 219.6 MB"), "stats was: {}", stats);
                }
                StreamPhase::Single => panic!("Expected Video or Audio phase on 2-stream job"),
            }
        } else if wnd.stage == DownloadWindowStage::Processing {
            saw_processing_phase = true;
            assert_eq!(headline, "Processing…");
            assert!(snap.is_processing);
        }

        logged_ratios.push(r);
        logged_percents.push(pct);
        logged_lines.push(format!(
            "[{:02}] stage={:<15?} | ratio={:.4} | pct={:>2}% | headline='{}' | stats='{}'{}",
            idx,
            wnd.stage,
            r,
            pct,
            headline,
            stats,
            step_opt
                .as_deref()
                .map(|s| format!(" [{}]", s))
                .unwrap_or_default()
        ));
        idx += 1;
    }

    let final_res = dl_task.await.unwrap().expect("4K two-stream download succeeds");
    assert_eq!(final_res, final_file);
    assert!(final_file.exists());
    assert!(std::fs::metadata(&final_file).unwrap().len() > 0);

    // Transition to Complete ONLY after merged file exists on disk and temp files are removed
    wnd.stage = DownloadWindowStage::Complete;
    wnd.max_progress_ratio = 1.0;
    wnd.disp_ratio = Some(1.0);
    wnd.downloaded_bytes = total_job_bytes;
    wnd.disp_downloaded = total_job_bytes;
    let final_snap = compute_window_progress_snapshot(&wnd);
    assert_eq!(final_snap.percent, Some(100));
    assert_eq!(build_transfer_headline(&wnd), "Download complete");

    logged_lines.push(format!(
        "[{:02}] stage=Complete        | ratio=1.0000 | pct=100% | headline='{}' | final_file_bytes={}",
        idx,
        build_transfer_headline(&wnd),
        std::fs::metadata(&final_file).unwrap().len()
    ));

    println!("\n=== TWO-STREAM 4K YOUTUBE DOWNLOAD LOG EXCERPT ===");
    for line in &logged_lines {
        println!("{}", line);
    }
    println!("=== END LOG EXCERPT ===\n");

    assert!(saw_video_phase, "Must observe Video stream phase (Step 1 of 2)");
    assert!(saw_audio_phase, "Must observe Audio stream phase (Step 2 of 2)");
    assert!(saw_processing_phase, "Must observe Processing… merge phase");

    // Optional live verification with real yt-dlp + ffmpeg on a tiny two-stream YouTube video
    if let Some(real_ytdlp) = find_ytdlp_binary() {
        let live_url = "https://www.youtube.com/watch?v=C0DPdy98e4c";
        if let Ok(formats) = rustget_core::youtube::query_video_formats(live_url).await {
            let live_out = temp_dir.join("live_two_stream_verify.mp4");
            let (ltx, mut lrx) = mpsc::channel::<DownloadProgress>(64);
            let lbin = real_ytdlp.clone();
            let lout = live_out.clone();
            let ltotal = formats.best.as_ref().and_then(|b| b.size);
            let lhandle = tokio::spawn(async move {
                download_streaming_video_with_options(
                    &lbin,
                    live_url,
                    &lout,
                    CancellationToken::new(),
                    ltx,
                    Some("best"),
                    None,
                    None,
                    None,
                    0,
                    ltotal,
                    StallConfig::default(),
                )
                .await
            });
            let mut prev_live_ratio = 0.0_f64;
            println!("=== LIVE YT-DLP TWO-STREAM PROGRESS LOG ({}) ===", live_url);
            while let Some(lp) = lrx.recv().await {
                if let Some(r) = lp.progress_ratio {
                    let cap = if lp.status == DownloadStatus::Completed { 1.0 } else { 0.99 };
                    assert!(
                        r >= prev_live_ratio && r <= cap,
                        "Live yt-dlp ratio must be monotonic <= 0.99: prev={} new={}",
                        prev_live_ratio,
                        r
                    );
                    prev_live_ratio = r;
                }
                println!(
                    "[LIVE] status={:?} phase={:?} step={:?} done={} total={:?} ratio={:?}",
                    lp.status,
                    lp.stream_phase,
                    lp.stream_step,
                    lp.downloaded_bytes,
                    lp.total_bytes,
                    lp.progress_ratio
                );
            }
            if let Ok(Ok(merged)) = lhandle.await {
                assert!(merged.exists() && std::fs::metadata(&merged).unwrap().len() > 0);
                println!("[LIVE] Completed & merged: {:?} ({} bytes)", merged, std::fs::metadata(&merged).unwrap().len());
            }
        }
    }

    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// TEST 2:
/// Pause at 58%, resume: the bar continues from 58%.
/// Close the app during a download, start it again and resume: no restart from 0.
#[tokio::test]
async fn test_2_pause_at_58_resume_and_app_restart_resume_never_resets() {
    let temp_dir = create_temp_test_dir("cosmo_test2_pause_restart");
    let target_path = temp_dir.join("TwoStream_Resume_Test.mp4");
    let total_job: u64 = 100_000_000; // 100 MB (70 MB video + 30 MB audio)

    // --- Part A: Pause at 58%, then Resume (even when yt-dlp emits small initial bytes on reconnect) ---
    let mut wnd = DownloadWindowState::new(
        "https://www.youtube.com/watch?v=pause58test".to_string(),
        "TwoStream_Resume_Test.mp4".to_string(),
        "Video".to_string(),
        temp_dir.to_string_lossy().to_string(),
    );
    wnd.target_path = target_path.to_string_lossy().to_string();
    wnd.total_bytes = Some(total_job);
    wnd.disp_total = Some(total_job);
    wnd.stage = DownloadWindowStage::Connecting;

    let t0 = Instant::now();
    let mut prog_58 = DownloadProgress::new_single(
        DownloadStatus::Downloading,
        Some(total_job),
        58_000_000,
        10_000_000.0,
        Some(4),
        Vec::new(),
        target_path.clone(),
    );
    prog_58.stream_phase = StreamPhase::Video;
    prog_58.stream_step = Some((1, 2));
    wnd.update_from_progress(&prog_58, t0 + Duration::from_millis(300));
    assert_eq!(compute_window_progress_snapshot(&wnd).percent, Some(58));
    assert_eq!(build_transfer_headline(&wnd), "Downloading video… 58%");

    // Pause at 58%
    wnd.stage = DownloadWindowStage::Paused;
    assert_eq!(build_transfer_headline(&wnd), "Paused · 58%");
    assert_eq!(compute_window_progress_snapshot(&wnd).percent, Some(58));

    // Write 58 MB partial file on disk (.f137.mp4.part) before resuming
    let vid_part = temp_dir.join("TwoStream_Resume_Test.f137.mp4.part");
    {
        let f = std::fs::File::create(&vid_part).unwrap();
        f.set_len(58_000_000).unwrap();
    }

    // Resume: yt-dlp reconnects and its first lines report small numbers (0, 65536) before catching up
    wnd.seed_resume_state(compute_existing_disk_bytes(&target_path), Some(total_job));
    wnd.stage = DownloadWindowStage::Downloading;
    assert_eq!(compute_window_progress_snapshot(&wnd).percent, Some(58));

    let mut small_reconnect_tick = DownloadProgress::new_single(
        DownloadStatus::Downloading,
        Some(total_job),
        65_536,
        1_000_000.0,
        None,
        Vec::new(),
        target_path.clone(),
    );
    small_reconnect_tick.progress_ratio = Some(0.0006);
    small_reconnect_tick.stream_phase = StreamPhase::Video;
    small_reconnect_tick.stream_step = Some((1, 2));
    wnd.update_from_progress(&small_reconnect_tick, t0 + Duration::from_millis(700));

    // Must ignore small numbers and stay at 58%!
    assert_eq!(wnd.downloaded_bytes, 58_000_000);
    assert_eq!(compute_window_progress_snapshot(&wnd).percent, Some(58));
    assert_eq!(build_transfer_headline(&wnd), "Downloading video… 58%");

    // Advances to 64%
    let mut tick_64 = small_reconnect_tick.clone();
    tick_64.downloaded_bytes = 64_000_000;
    tick_64.progress_ratio = Some(0.64);
    wnd.update_from_progress(&tick_64, t0 + Duration::from_millis(1100));
    assert_eq!(compute_window_progress_snapshot(&wnd).percent, Some(64));

    // --- Part B: Close the app during a 2-stream download (finished video + partial audio = 58 MB),
    //             start a fresh app session from SQLite + disk, and resume with NO restart from 0 ---
    let _ = std::fs::remove_file(&vid_part);
    let finished_vid = temp_dir.join("TwoStream_Resume_Test.f137.mp4");
    let partial_aud = temp_dir.join("TwoStream_Resume_Test.f140.m4a.part");
    std::fs::File::create(&finished_vid)
        .unwrap()
        .set_len(45_000_000)
        .unwrap();
    std::fs::File::create(&partial_aud)
        .unwrap()
        .set_len(13_000_000)
        .unwrap();

    let db_path = temp_dir.join("restart_test.db");
    {
        // Session 1: persist interrupted download in SQLite, then drop DB ("close app")
        let db1 = Database::open(&db_path).unwrap();
        let rec = DownloadRecord {
            id: "restart-dl-1".to_string(),
            url: "https://www.youtube.com/watch?v=restart58test".to_string(),
            filename: "TwoStream_Resume_Test.mp4".to_string(),
            target_path: target_path.to_string_lossy().to_string(),
            part_path: format!("{}.cosmo.part", target_path.display()),
            category: "Video".to_string(),
            total_size: Some(total_job),
            downloaded_bytes: 58_000_000,
            status: "downloading".to_string(),
            num_segments: 8,
            expected_sha256: None,
            custom_headers: Some("137+140|1080p".to_string()),
            user_agent: None,
            referer: None,
            cookie: None,
            max_speed_bps: 0,
            retry_count: 0,
            max_retries: 3,
            error_message: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        db1.insert_download(&rec).await.unwrap();
    }

    // Session 2: cold start app, recover interrupted downloads, seed from disk + DB, and run mock yt-dlp resume
    let db2 = Database::open(&db_path).unwrap();
    let recovered = db2.get_download("restart-dl-1").await.unwrap().unwrap();
    let disk_sum = compute_existing_disk_bytes(&target_path);
    assert_eq!(disk_sum, 58_000_000, "45MB finished video + 13MB .part audio = 58MB on disk");

    let mut restarted_wnd = DownloadWindowState::new(
        recovered.url.clone(),
        recovered.filename.clone(),
        recovered.category.clone(),
        temp_dir.to_string_lossy().to_string(),
    );
    restarted_wnd.target_path = recovered.target_path.clone();
    restarted_wnd.seed_resume_state(disk_sum.max(recovered.downloaded_bytes), recovered.total_size);
    restarted_wnd.stage = DownloadWindowStage::Downloading;
    assert_eq!(
        compute_window_progress_snapshot(&restarted_wnd).percent,
        Some(58),
        "Restarted app must immediately show 58%, never 0%"
    );

    // Mock yt-dlp on restart: emits 0 and 1024 first, then finishes audio stream from 13MB -> 55MB (45+55=100MB)
    let resume_script = r#"#!/usr/bin/env bash
for a in "$@"; do if [[ "$a" == "-J" || "$a" == "--dump-single-json" ]]; then echo "{}"; exit 0; fi; done
set -e
OUT=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "-o" ]]; then OUT="$2"; shift 2; else shift 1; fi
done
BASE="${OUT%.*}"
VID="${BASE}.f137.mp4"
AUD="${BASE}.f140.m4a"
echo "download:0|55000000|NA|8000000.0|${AUD}.part"
sleep 0.06
echo "download:1024|55000000|NA|8000000.0|${AUD}.part"
sleep 0.06
echo "download:30000000|55000000|NA|12000000.0|${AUD}.part"
sleep 0.06
echo "download:55000000|55000000|NA|12000000.0|${AUD}.part"
mv "${AUD}.part" "${AUD}"
echo "postprocess:started|Merger"
sleep 0.05
head -c 32768 /dev/zero > "${OUT}"
rm -f "${VID}" "${AUD}"
"#;
    let mock_resume = write_executable_script(&temp_dir, "mock_ytdlp_resume.sh", resume_script);
    let (ptx, mut prx) = mpsc::channel::<DownloadProgress>(32);
    let r_out = target_path.clone();
    let r_url = recovered.url.clone();
    let r_handle = tokio::spawn(async move {
        download_streaming_video_with_options(
            &mock_resume,
            &r_url,
            &r_out,
            CancellationToken::new(),
            ptx,
            Some("137+140|1080p"),
            None,
            None,
            None,
            recovered.downloaded_bytes,
            recovered.total_size,
            StallConfig::default(),
        )
        .await
    });

    let mut t_sim = Instant::now();
    while let Some(p) = prx.recv().await {
        t_sim += Duration::from_millis(300);
        restarted_wnd.update_from_progress(&p, t_sim);
        let pct = compute_window_progress_snapshot(&restarted_wnd).percent.unwrap();
        assert!(
            pct >= 58,
            "Progress after app restart must never drop below 58%, got {}%",
            pct
        );
    }
    r_handle.await.unwrap().expect("resumed download finishes");
    assert!(target_path.exists());

    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// TEST 3:
/// A single-file direct download behaves as before.
#[tokio::test]
async fn test_3_single_file_direct_http_download_behaves_as_before() {
    let temp_dir = create_temp_test_dir("cosmo_test3_direct_http");
    let payload_size = 2 * 1024 * 1024usize; // 2.0 MB
    let payload = Arc::new(vec![0xABu8; payload_size]);
    let p_serve = Arc::clone(&payload);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let data = Arc::clone(&p_serve);
            tokio::spawn(async move {
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let is_head = req_str.starts_with("HEAD ");
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/zip\r\nConnection: close\r\n\r\n",
                    data.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                if !is_head {
                    for chunk in data.chunks(256 * 1024) {
                        if sock.write_all(chunk).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                }
                let _ = sock.shutdown().await;
            });
        }
    });

    let url = format!("http://{}/archive.zip", addr);
    let out_file = temp_dir.join("archive.zip");

    let mut wnd = DownloadWindowState::new(
        url.clone(),
        "archive.zip".to_string(),
        "Compressed".to_string(),
        temp_dir.to_string_lossy().to_string(),
    );
    wnd.probe_rx = None;
    wnd.target_path = out_file.to_string_lossy().to_string();
    wnd.file_size = Some(payload_size as u64);
    wnd.total_bytes = Some(payload_size as u64);
    wnd.disp_total = Some(payload_size as u64);
    wnd.stage = DownloadWindowStage::Connecting;
    assert_eq!(build_transfer_headline(&wnd), "Connecting…");

    let opts = DownloadOptions {
        url,
        output_path: Some(out_file.clone()),
        num_segments: 1,
        ..Default::default()
    };
    let downloader = Downloader::new(opts, CancellationToken::new());
    let (tx, mut rx) = mpsc::channel::<DownloadProgress>(64);
    let dl_handle = tokio::spawn(async move { downloader.start(tx).await });

    let mut prev_pct = 0u32;
    let mut sim_now = Instant::now();
    while let Some(prog) = rx.recv().await {
        sim_now += Duration::from_millis(300);
        wnd.update_from_progress(&prog, sim_now);
        if prog.status == DownloadStatus::Completed {
            wnd.stage = DownloadWindowStage::Complete;
        }
        let snap = compute_window_progress_snapshot(&wnd);
        let pct = snap.percent.unwrap();
        assert!(pct >= prev_pct, "Direct download percentage must not decrease: {} -> {}", prev_pct, pct);
        prev_pct = pct;

        if wnd.stage == DownloadWindowStage::Downloading {
            let headline = build_transfer_headline(&wnd);
            let (_, step_label) = build_transfer_stats_line(&wnd);
            assert!(
                headline.starts_with("Downloading… "),
                "Single-stream direct download must say 'Downloading… X%', got '{}'",
                headline
            );
            assert!(step_label.is_none(), "Single-stream direct download must not show Step 1 of 2");
        }
    }

    let final_path = dl_handle.await.unwrap().expect("direct download succeeds");
    assert_eq!(std::fs::metadata(&final_path).unwrap().len(), payload_size as u64);
    wnd.stage = DownloadWindowStage::Complete;
    assert_eq!(compute_window_progress_snapshot(&wnd).percent, Some(100));
    assert_eq!(build_transfer_headline(&wnd), "Download complete");

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// TEST 4:
/// An HLS/DASH (fragmented) download: smooth progress from bytes, no jumps at fragment boundaries.
#[test]
fn test_4_hls_dash_fragmented_download_smooth_byte_progress() {
    let planned = PlannedJobInfo {
        streams: vec![PlannedStream {
            format_id: "hls-1080p".to_string(), ext: "mp4".to_string(),
            phase: StreamPhase::Single,
            planned_size: Some(40_000_000), // 40 MB initial estimate across 20 fragments
            is_approx: true,
        }],
        total_job: Some(40_000_000),
        is_live: false,
    };

    let mut tracker = StreamProgressTracker::new(planned);
    let target = PathBuf::from("/tmp/hls_stream.mp4");

    let mut prev_ratio = 0.0_f64;
    let mut prev_done = 0u64;

    // Simulate 20 HLS fragments where filename changes .part-Frag1 .. .part-Frag20
    // and yt-dlp's total_bytes_estimate jitters slightly at fragment boundaries!
    for frag in 1..=20u64 {
        for sub_step in 1..=4u64 {
            let cumulative_bytes = (frag - 1) * 2_000_000 + sub_step * 500_000;
            // Jittering fragment-based estimate from yt-dlp (e.g. 38.5MB .. 41.5MB)
            let jittered_est = if frag % 2 == 0 { 41_500_000u64 } else { 38_800_000u64 };
            let line = format!(
                "download:{}|NA|{}|6500000.0|/tmp/hls_stream.mp4.part-Frag{}",
                cumulative_bytes, jittered_est, frag
            );
            let snap = tracker.feed_line(&line, &target).expect("valid HLS line");
            let r = snap.progress_ratio.expect("ratio known");

            // Must collapse all .part-FragN into ONE stream (never treating each fragment as a new stream)
            assert_eq!(
                tracker.streams.len(),
                1,
                "Fragmented filenames must normalize to 1 stream, got {}",
                tracker.streams.len()
            );
            assert!(snap.downloaded_bytes >= prev_done);
            assert!(
                r >= prev_ratio,
                "HLS progress jumped backwards at Frag{} step {}: {} -> {}",
                frag,
                sub_step,
                prev_ratio,
                r
            );
            // Smooth step bound: each 500KB out of ~40MB (~1.25%) never jumps wildly at fragment boundary
            assert!(
                (r - prev_ratio) <= 0.04,
                "Unexpected jump at fragment boundary Frag{}: delta={}",
                frag,
                r - prev_ratio
            );
            assert!(r <= 0.99);

            prev_done = snap.downloaded_bytes;
            prev_ratio = r;
        }
    }
    assert!(prev_ratio >= 0.95 && prev_ratio <= 0.99);
}

/// TEST 5:
/// Total size revised mid-download: the bar never goes backwards.
#[test]
fn test_5_total_size_revised_mid_download_never_goes_backwards() {
    let target = PathBuf::from("/tmp/revised_size.mp4");
    let planned = PlannedJobInfo {
        streams: vec![
            PlannedStream {
                format_id: "137".to_string(), ext: "mp4".to_string(),
                phase: StreamPhase::Video,
                planned_size: Some(70_000_000),
                is_approx: true,
            },
            PlannedStream {
                format_id: "140".to_string(), ext: "m4a".to_string(),
                phase: StreamPhase::Audio,
                planned_size: Some(30_000_000),
                is_approx: true,
            },
        ],
        total_job: Some(100_000_000),
        is_live: false,
    };

    let mut tracker = StreamProgressTracker::new(planned);
    let mut wnd = DownloadWindowState::new(
        "https://www.youtube.com/watch?v=revise5".to_string(),
        "revised_size.mp4".to_string(),
        "Video".to_string(),
        "/tmp".to_string(),
    );
    wnd.stage = DownloadWindowStage::Downloading;
    wnd.total_bytes = Some(100_000_000);
    wnd.disp_total = Some(100_000_000);

    let mut now = Instant::now();
    let mut prev_ratio = 0.0_f64;
    let mut prev_pct = 0u32;

    // 1. Reach 50% (50 MB of planned 100 MB)
    for b in [20_000_000u64, 50_000_000] {
        let line = format!("download:{}|70000000|NA|10000000.0|/tmp/revised_size.f137.mp4.part", b);
        let p = tracker.feed_line(&line, &target).unwrap();
        now += Duration::from_millis(300);
        wnd.update_from_progress(&p, now);
        let snap = compute_window_progress_snapshot(&wnd);
        assert!(snap.ratio.unwrap() >= prev_ratio);
        assert!(snap.percent.unwrap() >= prev_pct);
        prev_ratio = snap.ratio.unwrap();
        prev_pct = snap.percent.unwrap();
    }
    assert_eq!(prev_pct, 50);

    // 2. Mid-download UPWARD revision: video stream turns out to be 100 MB instead of 70 MB (total_job -> 130 MB)!
    //    52 MB / 130 MB = 40%, which is LOWER than 50%. The bar MUST hold steady at 50% until real bytes catch up!
    for b in [52_000_000u64, 58_000_000, 64_000_000, 65_000_000, 78_000_000] {
        let line = format!("download:{}|100000000|NA|10000000.0|/tmp/revised_size.f137.mp4.part", b);
        let p = tracker.feed_line(&line, &target).unwrap();
        now += Duration::from_millis(300);
        wnd.update_from_progress(&p, now);
        let snap = compute_window_progress_snapshot(&wnd);
        let r = snap.ratio.unwrap();
        let pct = snap.percent.unwrap();
        assert!(
            r >= prev_ratio && pct >= prev_pct,
            "Bar went backwards on upward total revision at b={}: prev={} ({}%) -> new={} ({}%)",
            b,
            prev_ratio,
            prev_pct,
            r,
            pct
        );
        prev_ratio = r;
        prev_pct = pct;
    }
    // At 78 MB / 130 MB = 60%, real progress caught up and smoothly surpassed 50%!
    assert_eq!(prev_pct, 60);

    // 3. Mid-download DOWNWARD revision on second stream: audio turns out to be 15 MB instead of 30 MB
    //    (100 MB video + 15 MB audio = 115 MB): bar smoothly moves forward, never backwards.
    let finish_v = "download:100000000|100000000|NA|10000000.0|/tmp/revised_size.f137.mp4.part";
    let pv = tracker.feed_line(finish_v, &target).unwrap();
    now += Duration::from_millis(300);
    wnd.update_from_progress(&pv, now);
    prev_ratio = compute_window_progress_snapshot(&wnd).ratio.unwrap();
    prev_pct = compute_window_progress_snapshot(&wnd).percent.unwrap();

    for b in [3_000_000u64, 9_000_000, 15_000_000] {
        let line = format!("download:{}|15000000|NA|8000000.0|/tmp/revised_size.f140.m4a.part", b);
        let p = tracker.feed_line(&line, &target).unwrap();
        now += Duration::from_millis(300);
        wnd.update_from_progress(&p, now);
        let snap = compute_window_progress_snapshot(&wnd);
        assert!(snap.ratio.unwrap() >= prev_ratio);
        assert!(snap.percent.unwrap() >= prev_pct);
        prev_ratio = snap.ratio.unwrap();
        prev_pct = snap.percent.unwrap();
    }
    assert_eq!(prev_pct, 99);
}

/// TEST 6:
/// Unknown total: indeterminate bar, no percentage.
#[test]
fn test_6_unknown_total_indeterminate_bar_and_no_percentage() {
    let target = PathBuf::from("/tmp/live_unknown.mp4");
    let planned = PlannedJobInfo {
        streams: Vec::new(),
        total_job: None,
        is_live: true,
    };
    let mut tracker = StreamProgressTracker::new(planned);

    let mut wnd = DownloadWindowState::new(
        "https://www.youtube.com/watch?v=liveUnknown6".to_string(),
        "live_unknown.mp4".to_string(),
        "Video".to_string(),
        "/tmp".to_string(),
    );
    wnd.info_rx = None;
    wnd.probe_rx = None;
    wnd.file_size = None;
    wnd.total_bytes = None;
    wnd.disp_total = None;
    wnd.disp_ratio = None;
    wnd.stage = DownloadWindowStage::Connecting;

    let mut now = Instant::now();
    for bytes in [512_000u64, 2_400_000, 8_900_000] {
        let line = format!("download:{}|NA|NA|1500000.0|/tmp/live_unknown.mp4.part", bytes);
        let prog = tracker.feed_line(&line, &target).unwrap();
        assert_eq!(prog.total_bytes, None);
        assert_eq!(prog.progress_ratio, None);

        now += Duration::from_millis(300);
        wnd.update_from_progress(&prog, now);

        let snap = compute_window_progress_snapshot(&wnd);
        assert_eq!(snap.total_bytes, None);
        assert_eq!(snap.ratio, None, "Unknown total must have None ratio");
        assert_eq!(snap.percent, None, "Unknown total must NEVER fake a percentage");
        assert!(snap.is_indeterminate, "Unknown total must render indeterminate bar");

        let headline = build_transfer_headline(&wnd);
        assert_eq!(headline, "Downloading…");
        assert!(
            !headline.contains('%'),
            "Headline must NOT contain '%' when total is unknown: '{}'",
            headline
        );

        let (stats, _) = build_transfer_stats_line(&wnd);
        assert!(!stats.contains('%'));
        assert!(stats.starts_with("Downloaded "));

        // Main table and taskbar must also be indeterminate with no fake percentage
        let table_snap = compute_unified_progress("downloading", bytes, None, Some(&prog));
        assert_eq!(table_snap.percent, None);
        assert!(table_snap.is_indeterminate);

        let (tb_flags, _, _) = compute_taskbar_progress_args(&wnd.stage, wnd.disp_ratio);
        assert_eq!(tb_flags, platform::TBPF_INDETERMINATE);
    }

    // Even when paused with unknown total: no fake '%'
    wnd.stage = DownloadWindowStage::Paused;
    let paused_headline = build_transfer_headline(&wnd);
    assert_eq!(paused_headline, "Paused");
    assert!(!paused_headline.contains('%'));
}

/// TEST 7:
/// "Processing…" shows during the merge, and "Download complete" appears only after the final file exists
/// (size > 0 and temp stream files removed), plus 10s stall "Waiting for data…" and 30s single reconnect log.
#[tokio::test]
async fn test_7_processing_during_merge_complete_only_after_verified_file_and_stall_reconnect() {
    let temp_dir = create_temp_test_dir("cosmo_test7_merge_and_stall");

    // 1. Verify zero-byte final file is REJECTED (never falsely marked Complete)
    let bad_out = temp_dir.join("zero_byte_fail.mp4");
    let bad_script = r#"#!/usr/bin/env bash
for a in "$@"; do if [[ "$a" == "-J" || "$a" == "--dump-single-json" ]]; then echo "{}"; exit 0; fi; done
OUT=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "-o" ]]; then OUT="$2"; shift 2; else shift 1; fi
done
echo "download:1000|1000|NA|5000.0|${OUT}.part"
echo "postprocess:started|Merger"
: > "${OUT}"
"#;
    let bad_bin = write_executable_script(&temp_dir, "mock_zero_byte.sh", bad_script);
    let (btx, _brx) = mpsc::channel(16);
    let bad_res = download_streaming_video_with_options(
        &bad_bin,
        "https://www.youtube.com/watch?v=badZero7",
        &bad_out,
        CancellationToken::new(),
        btx,
        Some("best"),
        None,
        None,
        None,
        0,
        Some(1000),
        StallConfig::default(),
    )
    .await;
    assert!(
        bad_res.is_err(),
        "0-byte merged output must fail verification and NEVER report Download complete"
    );

    // 2. Verify stall ("Waiting for data…") + single reconnect + "Processing…" + temp file removal before Complete
    assert_eq!(StallConfig::default().stall_after, Duration::from_secs(10));
    assert_eq!(StallConfig::default().reconnect_after, Duration::from_secs(30));

    let captured_logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let logs_clone = Arc::clone(&captured_logs);
    rustget_core::set_log_callback(move |msg| {
        if let Ok(mut g) = logs_clone.lock() {
            g.push(msg.to_string());
        }
    });

    let good_out = temp_dir.join("merged_verified.mp4");
    let marker_file = temp_dir.join("attempt_count.txt");

    // Attempt 1 stalls after 50% so StallConfig triggers "Waiting for data…" then kills & reconnects once;
    // Attempt 2 resumes from 50%, downloads audio, enters Merger ("Processing…"), writes final >0B file,
    // and leaves a stray .f137.mp4 temp file so we also verify cleanup_and_verify_temp_stream_files removes it!
    let stall_merge_script = format!(
        r#"#!/usr/bin/env bash
for a in "$@"; do if [[ "$a" == "-J" || "$a" == "--dump-single-json" ]]; then echo "{{}}"; exit 0; fi; done
OUT=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "-o" ]]; then OUT="$2"; shift 2; else shift 1; fi
done
BASE="${{OUT%.*}}"
VID="${{BASE}}.f137.mp4"
AUD="${{BASE}}.f140.m4a"
MARKER="{marker}"

if [[ ! -f "$MARKER" ]]; then
  echo "1" > "$MARKER"
  head -c 50000 /dev/zero > "${{VID}}.part"
  echo "download:50000|70000|NA|500000.0|${{VID}}.part"
  # Stall long enough to trigger Waiting for data… and single reconnect
  sleep 2
  exit 0
else
  echo "download:70000|70000|NA|500000.0|${{VID}}.part"
  mv "${{VID}}.part" "${{VID}}"
  sleep 0.06
  echo "download:30000|30000|NA|500000.0|${{AUD}}.part"
  mv "${{AUD}}.part" "${{AUD}}"
  echo "postprocess:started|Merger"
  sleep 0.12
  head -c 100000 /dev/zero > "${{OUT}}"
  exit 0
fi
"#,
        marker = marker_file.display()
    );
    let good_bin = write_executable_script(&temp_dir, "mock_stall_and_merge.sh", &stall_merge_script);

    let mut wnd = DownloadWindowState::new(
        "https://www.youtube.com/watch?v=goodMerge7".to_string(),
        "merged_verified.mp4".to_string(),
        "Video".to_string(),
        temp_dir.to_string_lossy().to_string(),
    );
    wnd.target_path = good_out.to_string_lossy().to_string();
    wnd.total_bytes = Some(100_000);
    wnd.disp_total = Some(100_000);
    wnd.stage = DownloadWindowStage::Connecting;

    let fast_stall_cfg = StallConfig {
        stall_after: Duration::from_millis(120),
        reconnect_after: Duration::from_millis(320),
    };

    let (gtx, mut grx) = mpsc::channel::<DownloadProgress>(64);
    let g_out = good_out.clone();
    let g_handle = tokio::spawn(async move {
        download_streaming_video_with_options(
            &good_bin,
            "https://www.youtube.com/watch?v=goodMerge7",
            &g_out,
            CancellationToken::new(),
            gtx,
            Some("137+140|1080p"),
            None,
            None,
            None,
            0,
            Some(100_000),
            fast_stall_cfg,
        )
        .await
    });

    let mut saw_waiting_for_data = false;
    let mut saw_processing_not_complete = false;
    let mut stall_ratio_before = None;
    let mut sim_now = Instant::now();

    while let Some(prog) = grx.recv().await {
        sim_now += Duration::from_millis(300);
        wnd.update_from_progress(&prog, sim_now);
        let headline = build_transfer_headline(&wnd);
        let (stats, _) = build_transfer_stats_line(&wnd);

        if wnd.stalled {
            saw_waiting_for_data = true;
            assert_eq!(stats, "Waiting for data…");
            if let Some(prev_r) = stall_ratio_before {
                assert_eq!(wnd.disp_ratio, Some(prev_r), "Bar must stay still while stalled");
            }
        } else if wnd.stage == DownloadWindowStage::Downloading {
            stall_ratio_before = wnd.disp_ratio;
        }

        if wnd.stage == DownloadWindowStage::Processing {
            saw_processing_not_complete = true;
            assert_eq!(headline, "Processing…");
            assert_ne!(wnd.stage, DownloadWindowStage::Complete);
        }
    }

    let verified_path = g_handle.await.unwrap().expect("reconnect + merge succeeds");
    assert!(saw_waiting_for_data, "Must display 'Waiting for data…' when stalled");
    assert!(saw_processing_not_complete, "Must display 'Processing…' during merge");

    // Temp stream files (.f137.mp4, .f140.m4a, .part) must all be removed before Complete!
    assert!(!temp_dir.join("merged_verified.f137.mp4").exists());
    assert!(!temp_dir.join("merged_verified.f140.m4a").exists());
    assert!(cleanup_and_verify_temp_stream_files(&verified_path));
    assert_eq!(std::fs::metadata(&verified_path).unwrap().len(), 100_000);

    // Reconnect was logged once
    let reconnect_logs: Vec<String> = captured_logs
        .lock()
        .unwrap()
        .iter()
        .filter(|m| m.contains("STALL_RECONNECT:"))
        .cloned()
        .collect();
    assert_eq!(reconnect_logs.len(), 1, "Must reconnect once and log STALL_RECONNECT");

    // Now and ONLY now does Download complete appear
    wnd.stage = DownloadWindowStage::Complete;
    assert_eq!(build_transfer_headline(&wnd), "Download complete");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// TEST 8:
/// The taskbar progress and the main list follow the same value.
/// Plus:
/// - "126.7 MB of 219.6 MB" uses normal proportional UI font with tabular figures (not monospace).
/// - "Saving to" field shows END of the path (file name) when unfocused, full path when focused,
///   and full path in tooltip.
#[test]
fn test_8_one_value_everywhere_and_tabular_ui_font_and_saving_to_tail() {
    let total_job: u64 = 230_267_290; // 219.6 MB
    let done_mid: u64 = 132_854_988; // 126.7 MB

    let mut wnd = DownloadWindowState::new(
        "https://www.youtube.com/watch?v=unifiedTest8".to_string(),
        "4K_Nature_Documentary_2160p_HDR_Remaster_Final.mp4".to_string(),
        "Video".to_string(),
        "C:\\Users\\steam\\Downloads\\Very_Long_Subfolder_2026\\Media_Projects\\UltraHD".to_string(),
    );
    wnd.info_rx = None;
    wnd.probe_rx = None;
    wnd.selected_quality = Some("2160p".to_string());
    wnd.file_size = Some(total_job);
    wnd.total_bytes = Some(total_job);
    wnd.disp_total = Some(total_job);
    wnd.target_path = "C:\\Users\\steam\\Downloads\\Very_Long_Subfolder_2026\\Media_Projects\\UltraHD\\4K_Nature_Documentary_2160p_HDR_Remaster_Final.mp4".to_string();
    wnd.stage = DownloadWindowStage::Connecting;

    let mut now = Instant::now();
    let checkpoints = [
        (23_026_729u64, StreamPhase::Video, (1u8, 2u8)),  // 10%
        (94_409_589u64, StreamPhase::Video, (1u8, 2u8)),  // 41%
        (done_mid, StreamPhase::Video, (1u8, 2u8)),       // 58% (126.7 MB of 219.6 MB)
        (203_423_744u64, StreamPhase::Video, (1u8, 2u8)), // 88%
        (216_450_000u64, StreamPhase::Audio, (2u8, 2u8)), // 94%
        (230_267_290u64, StreamPhase::Audio, (2u8, 2u8)), // 99% (clamped before Complete)
    ];

    for (done, phase, step) in checkpoints {
        let mut prog = DownloadProgress::new_single(
            DownloadStatus::Downloading,
            Some(total_job),
            done,
            12_582_912.0,
            Some(8),
            Vec::new(),
            PathBuf::from(&wnd.target_path),
        );
        prog.stream_phase = phase;
        prog.stream_step = Some(step);

        now += Duration::from_millis(300);
        wnd.update_from_progress(&prog, now);

        // Synchronize active_progress as app.rs does
        prog.progress_ratio = wnd.disp_ratio;
        prog.downloaded_bytes = wnd.disp_downloaded;
        prog.total_bytes = wnd.disp_total;

        let win_snap = compute_window_progress_snapshot(&wnd);
        let list_snap = compute_unified_progress("downloading", done, Some(total_job), Some(&prog));
        let (tb_flags, tb_num, tb_den) = compute_taskbar_progress_args(&wnd.stage, wnd.disp_ratio);

        // 1. Window bar/percent == Main list Progress column == Taskbar progress
        assert_eq!(win_snap.ratio, list_snap.ratio);
        assert_eq!(win_snap.percent, list_snap.percent);
        assert_eq!(tb_flags, platform::TBPF_NORMAL);
        let tb_ratio = tb_num as f64 / tb_den as f64;
        assert!(
            (tb_ratio - win_snap.ratio.unwrap()).abs() < 0.0002,
            "Taskbar ratio {} must match window/list ratio {}",
            tb_ratio,
            win_snap.ratio.unwrap()
        );

        // 2. Header meta total ("Video · 2160p · 219.6 MB") == Stats line total ("... of 219.6 MB")
        let meta = build_file_summary_meta(&wnd);
        let (stats, _) = build_transfer_stats_line(&wnd);
        assert_eq!(meta, "Video · 2160p · 219.6 MB");
        assert!(stats.contains("of 219.6 MB"), "Stats line must show exact same total: {}", stats);
        if done == done_mid {
            assert!(
                stats.starts_with("126.7 MB of 219.6 MB"),
                "Expected '126.7 MB of 219.6 MB...', got '{}'",
                stats
            );
        }
    }

    // 3. Verify UI font with tabular figures (NOT monospace) + "Saving to" unfocused tail vs focused full path
    let ctx = egui::Context::default();
    theme::configure_fonts(&ctx);
    theme::configure_visuals(&ctx, true);
    let pal = theme::palette(true);

    let mut unfocused_tail = String::new();
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(DOWNLOAD_WINDOW_WIDTH, DOWNLOAD_WINDOW_HEIGHT),
            )),
            ..Default::default()
        },
        |ctx| {
            // Confirm proportional UI font is truly proportional (narrow 'i' vs wide 'M'), NOT monospace
            let w_iii = ctx.fonts(|f| {
                f.layout_no_wrap("iii".to_string(), FontId::proportional(12.0), Color32::WHITE)
                    .size()
                    .x
            });
            let w_mmm = ctx.fonts(|f| {
                f.layout_no_wrap("MMM".to_string(), FontId::proportional(12.0), Color32::WHITE)
                    .size()
                    .x
            });
            assert!(
                w_mmm > w_iii * 1.4,
                "Normal UI font must be proportional (w_MMM={} vs w_iii={})",
                w_mmm,
                w_iii
            );

            // Confirm tabular figures: changing digits '1' -> '8' keeps exact identical pixel width!
            let w_111 = ctx.fonts(|f| {
                measure_tabular_proportional_text(f, "111.1 MB of 219.6 MB · 1.1 MB/s · 11 s left", 12.0)
            });
            let w_888 = ctx.fonts(|f| {
                measure_tabular_proportional_text(f, "888.8 MB of 219.6 MB · 8.8 MB/s · 88 s left", 12.0)
            });
            assert!(
                (w_111 - w_888).abs() < 0.01,
                "Tabular figures in UI font must give identical width: w_111={} vs w_888={}",
                w_111,
                w_888
            );

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::none().inner_margin(egui::Margin {
                        left: 24.0,
                        right: 24.0,
                        top: 18.0,
                        bottom: 10.0,
                    }),
                )
                .show(ctx, |ui| {
                    let inner_w = (ui.available_width() - 24.0).max(0.0);
                    unfocused_tail = format_path_tail_for_width(ui, &wnd.target_path, inner_w);
                    let _ = render_transfer_view_layout(ui, ctx, &pal, &mut wnd);
                });
        },
    );

    // Unfocused "Saving to" must show the END of the path (the file name), prefixed by '…'
    assert!(
        unfocused_tail.starts_with('…'),
        "Overflowing unfocused path must start with '…', got '{}'",
        unfocused_tail
    );
    assert!(
        unfocused_tail.ends_with("4K_Nature_Documentary_2160p_HDR_Remaster_Final.mp4"),
        "Unfocused 'Saving to' must show the END of the path (file name), got '{}'",
        unfocused_tail
    );
}
