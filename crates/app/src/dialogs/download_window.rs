use std::collections::VecDeque;
use std::time::{Duration, Instant};
use eframe::egui::{self, Color32, Margin, Pos2, Rect, Stroke, Vec2};
use crate::theme::{shapes, ThemeColors};
use crate::icons;
use crate::components::title_bar;
use crate::dialogs::add_download::{
    render_add_download_body,
    AddDialogOutcome, AddDialogState,
};

pub const DOWNLOAD_WINDOW_WIDTH: f32 = 560.0;
pub const DOWNLOAD_WINDOW_HEIGHT: f32 = 350.0;
pub const FILE_SUMMARY_ROW_HEIGHT: f32 = 48.0;
pub const SUMMARY_TILE_SIZE: f32 = 36.0;
pub const SUMMARY_TILE_TEXT_GAP: f32 = 12.0;
pub const SECTION_GAP: f32 = 16.0;

static NEXT_DIALOG_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static SHARED_PROBE_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();

fn get_shared_probe_client() -> &'static reqwest::Client {
    SHARED_PROBE_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

impl Drop for DownloadWindowState {
    fn drop(&mut self) {
        if let Some(ref abort) = self.info_abort {
            abort.abort();
        }
        if let Some(ref abort) = self.probe_abort {
            abort.abort();
        }
        self.info_rx = None;
        self.probe_rx = None;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum InfoLookupStatus {
    ReadingInfo,
    Success,
    Failed { error: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum DownloadWindowStage {
    /// Initial "Download File Info" dialog
    Info,
    /// Connecting to server (before first bytes)
    Connecting,
    /// View A: Downloading
    Downloading,
    /// View B: Paused
    Paused,
    /// Processing/merging (yt-dlp merge phase)
    Processing,
    /// View C: Complete
    Complete,
    /// View D: Failed
    Failed { reason: String },
}

pub struct DownloadWindowState {
    pub id: u64,
    pub dialog_id: String,
    pub created_at: Instant,
    pub topmost_cleared: bool,
    pub info_status: InfoLookupStatus,
    pub info_rx: Option<tokio::sync::mpsc::Receiver<Result<rustget_core::youtube::StreamingVideoInfo, String>>>,
    pub probe_rx: Option<tokio::sync::mpsc::Receiver<Result<rustget_core::probe::FileInfo, String>>>,
    pub info_abort: Option<tokio::task::AbortHandle>,
    pub probe_abort: Option<tokio::task::AbortHandle>,
    pub task_id: String,
    pub stage: DownloadWindowStage,
    pub url: String,
    pub filename: String,
    pub category: String,
    pub save_dir: String,
    pub target_path: String,
    pub connections: usize,
    pub speed_limit_kb: u64,
    pub checksum: String,
    pub remember_category: bool,
    pub description: String,
    pub file_size: Option<u64>,
    pub selected_quality: Option<String>,
    pub selected_format_id: Option<String>,
    pub is_size_approx: Option<bool>,
    pub formatted_size: Option<String>,
    pub is_probing: bool,
    pub error_message: Option<String>,
    pub show_notes_expanded: bool,
    pub show_advanced_expanded: bool,

    // Runtime download metrics
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub max_progress_ratio: f64,
    pub stream_phase: rustget_core::StreamPhase,
    pub stream_step: Option<(u8, u8)>,
    pub stalled: bool,
    pub speed_bps: f64,
    pub eta_seconds: Option<u64>,
    pub speed_samples: VecDeque<(Instant, u64)>,

    // Throttled UI display metrics (updated at most 4x/sec = 250ms)
    pub last_ui_update: Instant,
    pub disp_downloaded: u64,
    pub disp_total: Option<u64>,
    pub disp_ratio: Option<f64>,
    pub disp_speed_bps: f64,
    pub disp_eta_seconds: Option<u64>,

    // UI state
    pub is_open: bool,
    pub has_painted: bool,
    pub initial_pos_applied: bool,
    pub copy_button_copied_at: Option<Instant>,
    pub confirming_cancel: bool,
    pub cascade_index: usize,
    pub host: String,
    pub window_pos: Option<Pos2>,
    pub cookies: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub proxy_url: Option<String>,
    pub folder_per_category: bool,
    pub page_title: Option<String>,
    pub user_edited_filename: bool,
    pub user_changed_category: bool,
    pub download_started_at: Option<Instant>,
    pub accumulated_elapsed: Duration,
    pub completed_elapsed: Option<Duration>,
}

impl DownloadWindowState {
    pub fn viewport_id(&self) -> egui::ViewportId {
        egui::ViewportId::from_hash_of(("dialog", self.id))
    }

    pub fn new(url: String, mut filename: String, category: String, save_dir: String) -> Self {
        let host = extract_host(&url);
        let now = Instant::now();
        let id = NEXT_DIALOG_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dialog_id = id.to_string();

        let is_torrent = rustget_core::torrent::is_torrent_url(&url);
        let mut torrent_size = None;
        if is_torrent {
            if let Some((meta_name, size)) = rustget_core::torrent::read_torrent_file_metadata(&url) {
                if filename.is_empty() || filename.eq_ignore_ascii_case("download") || filename.ends_with(".torrent") || filename.ends_with(".TORRENT") {
                    filename = meta_name;
                }
                torrent_size = Some(size);
            } else if filename.is_empty() || filename.eq_ignore_ascii_case("download") {
                filename = rustget_core::torrent::extract_torrent_name(&url);
            }
        }

        let is_stream = !is_torrent && rustget_core::youtube::is_streaming_site(&url);
        let has_real_filename = !filename.is_empty()
            && !filename.eq_ignore_ascii_case("YouTube_Video.mp4")
            && !filename.eq_ignore_ascii_case("watch.mp4")
            && !filename.eq_ignore_ascii_case("video.mp4");

        let mut info_abort = None;
        let mut probe_abort = None;

        let (info_status, info_rx, probe_rx) = if is_stream && !url.trim().is_empty() {
            if has_real_filename {
                crate::platform::log_daemon(&format!(
                    "STEP: video info lookup bypassed (real filename provided by extension): url='{}', filename='{}'",
                    url, filename
                ));
                (InfoLookupStatus::Success, None, None)
            } else {
                crate::platform::log_daemon(&format!(
                    "STEP: video info lookup started for url='{}' on dialog_id='{}'",
                    url, dialog_id
                ));
                let (tx, rx) = tokio::sync::mpsc::channel(1);
                let lookup_url = url.clone();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let task = handle.spawn(async move {
                        let res = rustget_core::youtube::query_streaming_video_info(&lookup_url).await;
                        let _ = tx.send(res).await;
                    });
                    info_abort = Some(task.abort_handle());
                } else {
                    std::thread::spawn(move || {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build();
                        if let Ok(rt) = rt {
                            let res = rt.block_on(rustget_core::youtube::query_streaming_video_info(&lookup_url));
                            let _ = tx.blocking_send(res);
                        }
                    });
                }
                (InfoLookupStatus::ReadingInfo, Some(rx), None)
            }
        } else if !url.trim().is_empty() && (url.starts_with("http://") || url.starts_with("https://")) {
            crate::platform::log_daemon(&format!(
                "STEP: generic file probe started for url='{}' on dialog_id='{}'",
                url, dialog_id
            ));
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            let probe_url_str = url.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let task = handle.spawn(async move {
                    let parsed_res = rustget_core::probe::validate_http_url(&probe_url_str);
                    match parsed_res {
                        Ok(parsed) => {
                            let client = get_shared_probe_client();
                            let res = rustget_core::probe::probe_url(client, &parsed, &reqwest::header::HeaderMap::new()).await;
                            match res {
                                Ok(fi) => { let _ = tx.send(Ok(fi)).await; }
                                Err(e) => { let _ = tx.send(Err(e.to_string())).await; }
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e.to_string())).await;
                        }
                    }
                });
                probe_abort = Some(task.abort_handle());
            } else {
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    if let Ok(rt) = rt {
                        rt.block_on(async {
                            let parsed_res = rustget_core::probe::validate_http_url(&probe_url_str);
                            match parsed_res {
                                Ok(parsed) => {
                                    let client = get_shared_probe_client();
                                    let res = rustget_core::probe::probe_url(client, &parsed, &reqwest::header::HeaderMap::new()).await;
                                    match res {
                                        Ok(fi) => { let _ = tx.send(Ok(fi)).await; }
                                        Err(e) => { let _ = tx.send(Err(e.to_string())).await; }
                                    }
                                }
                                Err(e) => {
                                    let _ = tx.send(Err(e.to_string())).await;
                                }
                            }
                        });
                    }
                });
            }
            (InfoLookupStatus::ReadingInfo, None, Some(rx))
        } else {
            (InfoLookupStatus::Success, None, None)
        };

        let (cached_quality, cached_size, cached_size_formatted, cached_approx, cached_fid) =
            if is_stream {
                if let Some(cached) = rustget_core::youtube::get_cached_video_formats(&url) {
                    if let Some(ref best) = cached.best {
                        (
                            Some(best.label.clone()),
                            best.size,
                            Some(best.size_formatted.clone()),
                            Some(best.is_approx),
                            Some(best.format_id.clone()),
                        )
                    } else {
                        (None, None, None, None, None)
                    }
                } else {
                    (None, None, None, None, None)
                }
            } else if let Some(sz) = torrent_size {
                (
                    None,
                    Some(sz),
                    Some(format_size_1dec(sz)),
                    Some(false),
                    None,
                )
            } else {
                (None, None, None, None, None)
            };

        Self {
            id,
            dialog_id,
            created_at: now,
            topmost_cleared: false,
            info_status,
            info_rx,
            probe_rx,
            info_abort,
            probe_abort,
            task_id: String::new(),
            stage: DownloadWindowStage::Info,
            url,
            filename,
            category,
            save_dir,
            target_path: String::new(),
            connections: 8,
            speed_limit_kb: 0,
            checksum: String::new(),
            remember_category: true,
            description: String::new(),
            file_size: cached_size,
            selected_quality: cached_quality,
            selected_format_id: cached_fid,
            is_size_approx: cached_approx,
            formatted_size: cached_size_formatted,
            is_probing: false,
            error_message: None,
            show_notes_expanded: false,
            show_advanced_expanded: false,

            downloaded_bytes: 0,
            total_bytes: cached_size,
            max_progress_ratio: 0.0,
            stream_phase: rustget_core::StreamPhase::Single,
            stream_step: None,
            stalled: false,
            speed_bps: 0.0,
            eta_seconds: None,
            speed_samples: VecDeque::new(),

            last_ui_update: now - Duration::from_millis(300),
            disp_downloaded: 0,
            disp_total: cached_size,
            disp_ratio: cached_size.filter(|&s| s > 0).map(|_| 0.0),
            disp_speed_bps: 0.0,
            disp_eta_seconds: None,

            is_open: true,
            has_painted: false,
            initial_pos_applied: false,
            copy_button_copied_at: None,
            confirming_cancel: false,
            cascade_index: 0,
            host,
            window_pos: None,
            cookies: None,
            referer: None,
            user_agent: None,
            proxy_url: None,
            folder_per_category: false,
            page_title: None,
            user_edited_filename: false,
            user_changed_category: false,
            download_started_at: None,
            accumulated_elapsed: Duration::ZERO,
            completed_elapsed: None,
        }
    }

    pub fn start_generic_probe(&mut self) {
        if let Some(ref abort) = self.probe_abort {
            abort.abort();
            self.probe_abort = None;
        }
        self.probe_rx = None;
        let url_trimmed = self.url.trim().to_string();
        if url_trimmed.is_empty()
            || (!url_trimmed.starts_with("http://") && !url_trimmed.starts_with("https://"))
            || rustget_core::youtube::is_streaming_site(&url_trimmed)
            || rustget_core::torrent::is_torrent_url(&url_trimmed)
        {
            self.is_probing = false;
            return;
        }

        let (tx, rx) = tokio::sync::mpsc::channel(1);
        self.probe_rx = Some(rx);
        self.is_probing = true;
        self.info_status = InfoLookupStatus::ReadingInfo;

        let cookies = self.cookies.clone();
        let referer = self.referer.clone();
        let user_agent = self.user_agent.clone();
        let proxy_url = self.proxy_url.clone();

        let run_probe = async move {
            let parsed = match rustget_core::probe::validate_http_url(&url_trimmed) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(Err(e.to_string())).await;
                    return;
                }
            };
            let mut headers = reqwest::header::HeaderMap::new();
            if let Some(ref ua) = user_agent {
                if let Ok(hv) = reqwest::header::HeaderValue::from_str(ua) {
                    headers.insert(reqwest::header::USER_AGENT, hv);
                }
            }
            if let Some(ref r) = referer {
                if let Ok(hv) = reqwest::header::HeaderValue::from_str(r) {
                    headers.insert(reqwest::header::REFERER, hv);
                }
            }
            if let Some(ref ck) = cookies {
                if let Ok(hv) = reqwest::header::HeaderValue::from_str(ck) {
                    headers.insert(reqwest::header::COOKIE, hv);
                }
            }

            let custom_client = proxy_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|p| reqwest::Proxy::all(p).ok())
                .and_then(|proxy| {
                    reqwest::Client::builder()
                        .timeout(Duration::from_secs(4))
                        .redirect(reqwest::redirect::Policy::limited(10))
                        .proxy(proxy)
                        .build()
                        .ok()
                });
            let client_ref = custom_client.as_ref().unwrap_or_else(|| get_shared_probe_client());
            match rustget_core::probe::probe_url(client_ref, &parsed, &headers).await {
                Ok(fi) => {
                    let _ = tx.send(Ok(fi)).await;
                }
                Err(e) => {
                    let _ = tx.send(Err(e.to_string())).await;
                }
            }
        };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(run_probe);
            self.probe_abort = Some(task.abort_handle());
        } else {
            std::thread::spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    rt.block_on(run_probe);
                }
            });
        }
    }

    pub fn apply_requested_quality(
        &mut self,
        quality: Option<String>,
        format_id: Option<String>,
        size: Option<u64>,
        size_formatted: Option<String>,
        is_approx: Option<bool>,
    ) {
        let req_quality = quality
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let req_fid = format_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if req_quality.is_none() && req_fid.is_none() {
            return;
        }

        let cached = if rustget_core::youtube::is_streaming_site(&self.url) {
            rustget_core::youtube::get_cached_video_formats(&self.url)
        } else {
            None
        };

        let matched = cached.as_ref().and_then(|c| {
            if let Some(ref q) = req_quality {
                let q_low = q.to_ascii_lowercase();
                if q_low == "audio" || q_low == "audio only" {
                    return c.audio.as_ref();
                }
                if q_low == "best"
                    || q_low == "best available"
                    || q_low == "best quality"
                    || q_low == "stream"
                    || q_low.starts_with("best (")
                    || q_low.starts_with("auto")
                {
                    return c.best.as_ref();
                }
                if let Some(opt) = c
                    .qualities
                    .iter()
                    .find(|item| item.format.eq_ignore_ascii_case(q) || item.label.eq_ignore_ascii_case(q))
                {
                    return Some(opt);
                }
            }
            if let Some(ref fid) = req_fid {
                if let Some(opt) = c.qualities.iter().find(|item| item.format_id == *fid) {
                    return Some(opt);
                }
                if let Some(ref audio) = c.audio {
                    if audio.format_id == *fid {
                        return Some(audio);
                    }
                }
                if let Some(ref best) = c.best {
                    if best.format_id == *fid {
                        return Some(best);
                    }
                }
            }
            None
        });

        let display_quality = match req_quality.as_deref() {
            Some(q) => {
                let q_low = q.to_ascii_lowercase();
                if q_low == "audio" || q_low == "audio only" {
                    Some("Audio only".to_string())
                } else if q_low == "best"
                    || q_low == "best available"
                    || q_low == "best quality"
                    || q_low.starts_with("auto")
                {
                    if let Some(h) = matched.and_then(|m| m.height) {
                        Some(format!("Best ({}p)", h))
                    } else {
                        Some("Best available".to_string())
                    }
                } else {
                    Some(q.to_string())
                }
            }
            None => matched.map(|m| m.label.clone()),
        };

        let resolved_fid = req_fid.or_else(|| matched.map(|m| m.format_id.clone()));
        let resolved_size = size.or_else(|| matched.and_then(|m| m.size));
        let resolved_approx = is_approx.or_else(|| matched.map(|m| m.is_approx));
        let clean_size_fmt = size_formatted
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let resolved_size_fmt = if let Some(sz) = resolved_size {
            if let Some(ref sf) = clean_size_fmt {
                if sf.starts_with("Auto · ") {
                    Some(rustget_core::youtube::format_quality_size(
                        Some(sz),
                        resolved_approx.unwrap_or(false),
                    ))
                } else {
                    Some(sf.clone())
                }
            } else {
                Some(
                    matched
                        .map(|m| m.size_formatted.clone())
                        .filter(|s| !s.starts_with("Auto · "))
                        .unwrap_or_else(|| {
                            rustget_core::youtube::format_quality_size(
                                Some(sz),
                                resolved_approx.unwrap_or(false),
                            )
                        }),
                )
            }
        } else {
            clean_size_fmt.or_else(|| matched.map(|m| m.size_formatted.clone()))
        };

        self.selected_quality = display_quality;
        self.selected_format_id = resolved_fid;
        let planned_size = resolved_size.or_else(|| {
            let raw = rustget_core::youtube::get_cached_raw_video_json(&self.url)?;
            let sel = rustget_core::youtube::combine_format_selector(
                self.selected_format_id.as_deref(),
                self.selected_quality.as_deref(),
            );
            rustget_core::youtube::extract_planned_job_from_json(&raw, sel.as_deref()).total_job
        });
        self.file_size = planned_size;
        self.total_bytes = planned_size;
        self.disp_total = planned_size;
        self.disp_ratio = planned_size.filter(|&s| s > 0).map(|_| self.max_progress_ratio);
        self.formatted_size = resolved_size_fmt;
        self.is_size_approx = resolved_approx;
    }

    pub fn poll_info_rx(&mut self) {
        let _ = self.poll_probes();
    }

    pub fn poll_probes(&mut self) -> bool {
        let mut updated = false;
        if let Some(ref mut rx) = self.info_rx {
            if let Ok(res) = rx.try_recv() {
                match res {
                    Ok(info) => {
                        crate::platform::log_daemon(&format!(
                            "STEP: video info lookup finished for url='{}': title='{}', size={:?}",
                            self.url, info.title, info.filesize_approx
                        ));
                        let is_audio_dl = self
                            .selected_quality
                            .as_deref()
                            .map(|q| q.eq_ignore_ascii_case("audio") || q.eq_ignore_ascii_case("audio only"))
                            .unwrap_or(false)
                            || self.filename.to_ascii_lowercase().ends_with(".mp3");
                        if is_audio_dl {
                            let mut path_buf = std::path::PathBuf::from(&info.filename);
                            path_buf.set_extension("mp3");
                            self.filename = path_buf.to_string_lossy().to_string();
                        } else {
                            self.filename = info.filename;
                        }
                        if self.selected_quality.is_none() {
                            if let Some(cached) = rustget_core::youtube::get_cached_video_formats(&self.url) {
                                if let Some(ref best) = cached.best {
                                    self.selected_quality = Some(best.label.clone());
                                    self.formatted_size = Some(best.size_formatted.clone());
                                    self.is_size_approx = Some(best.is_approx);
                                    self.selected_format_id = Some(best.format_id.clone());
                                    if let Some(sz) = best.size {
                                        self.file_size = Some(sz);
                                        self.total_bytes = Some(sz);
                                        self.disp_total = Some(sz);
                                        self.disp_ratio = Some(self.max_progress_ratio);
                                    }
                                }
                            }
                        } else if self.selected_format_id.is_none() || self.file_size.is_none() {
                            self.apply_requested_quality(
                                self.selected_quality.clone(),
                                self.selected_format_id.clone(),
                                self.file_size,
                                self.formatted_size.clone(),
                                self.is_size_approx,
                            );
                        }
                        if self.file_size.is_none() {
                            if let Some(raw) = rustget_core::youtube::get_cached_raw_video_json(&self.url) {
                                let sel = rustget_core::youtube::combine_format_selector(
                                    self.selected_format_id.as_deref(),
                                    self.selected_quality.as_deref(),
                                );
                                if let Some(sz) = rustget_core::youtube::extract_planned_job_from_json(&raw, sel.as_deref()).total_job {
                                    self.file_size = Some(sz);
                                    self.total_bytes = Some(sz);
                                    self.disp_total = Some(sz);
                                    self.disp_ratio = Some(self.max_progress_ratio);
                                }
                            }
                        }
                        let is_best_selected = self
                            .selected_quality
                            .as_deref()
                            .map(|q| {
                                let low = q.to_ascii_lowercase();
                                low == "best" || low.starts_with("best")
                            })
                            .unwrap_or(true);
                        if is_best_selected && self.file_size.is_none() {
                            if let Some(sz) = info.filesize_approx {
                                self.file_size = Some(sz);
                                self.total_bytes = Some(sz);
                                self.disp_total = Some(sz);
                                self.disp_ratio = Some(self.max_progress_ratio);
                            }
                        }
                        self.info_status = InfoLookupStatus::Success;
                    }
                    Err(err) => {
                        crate::platform::log_daemon(&format!(
                            "STEP: video info lookup failed for url='{}': {}",
                            self.url, err
                        ));
                        self.info_status = InfoLookupStatus::Failed { error: err };
                    }
                }
                self.info_rx = None;
                updated = true;
            }
        }
        if let Some(ref mut rx) = self.probe_rx {
            if let Ok(res) = rx.try_recv() {
                self.is_probing = false;
                match res {
                    Ok(info) => {
                        crate::platform::log_daemon(&format!(
                            "STEP: generic file probe finished for url='{}': suggested_filename='{}', from_cd={}, size={:?}",
                            self.url, info.suggested_filename, info.from_content_disposition, info.content_length
                        ));
                        self.host = extract_host(info.url.as_str());
                        let cur_name = self.filename.trim().to_ascii_lowercase();
                        let is_script_ext = cur_name.ends_with(".php")
                            || cur_name.ends_with(".asp")
                            || cur_name.ends_with(".aspx")
                            || cur_name.ends_with(".jsp")
                            || cur_name.ends_with(".cgi")
                            || cur_name.ends_with(".htm")
                            || cur_name.ends_with(".html");
                        let suggested_low = info.suggested_filename.trim().to_ascii_lowercase();
                        let suggested_is_real = !suggested_low.is_empty()
                            && suggested_low != "download"
                            && suggested_low != "download.bin"
                            && !suggested_low.ends_with(".htm")
                            && !suggested_low.ends_with(".html");
                        let redirected = info.url.as_str().trim_end_matches('/') != self.url.trim().trim_end_matches('/');

                        if !self.user_edited_filename
                            && (info.from_content_disposition
                                || cur_name.is_empty()
                                || cur_name == "download"
                                || cur_name == "download.bin"
                                || cur_name == "watch"
                                || cur_name == "video"
                                || (!self.filename.contains('.') && info.suggested_filename.contains('.'))
                                || (is_script_ext && suggested_is_real && info.suggested_filename.contains('.'))
                                || (redirected && suggested_is_real))
                        {
                            self.filename = info.suggested_filename;
                        }
                        if !self.user_changed_category {
                            let detected = rustget_core::categorize(
                                Some(&self.filename),
                                info.mime_type.as_deref(),
                            );
                            self.category = detected.name().to_string();
                            self.save_dir = detected
                                .default_dir_for(self.folder_per_category)
                                .to_string_lossy()
                                .to_string();
                        }
                        self.file_size = info.content_length;
                        self.total_bytes = info.content_length;
                        self.disp_total = info.content_length;
                        self.disp_ratio = info.content_length.filter(|&s| s > 0).map(|_| self.max_progress_ratio);
                        self.info_status = InfoLookupStatus::Success;
                    }
                    Err(err) => {
                        crate::platform::log_daemon(&format!(
                            "STEP: generic file probe failed (fallback to unknown size) for url='{}': {}",
                            self.url, err
                        ));
                        self.file_size = None;
                        self.total_bytes = None;
                        self.disp_total = None;
                        self.disp_ratio = None;
                        self.info_status = InfoLookupStatus::Success;
                    }
                }
                self.probe_rx = None;
                updated = true;
            }
        }
        updated
    }

    pub fn retry_info_lookup(&mut self) {
        if let Some(ref abort) = self.info_abort {
            abort.abort();
            self.info_abort = None;
        }
        self.info_rx = None;
        if let Some(ref abort) = self.probe_abort {
            abort.abort();
            self.probe_abort = None;
        }
        self.probe_rx = None;

        if self.url.trim().is_empty() {
            self.is_probing = false;
            self.file_size = None;
            self.info_status = InfoLookupStatus::Success;
            return;
        }

        if rustget_core::youtube::is_streaming_site(&self.url) {
            crate::platform::log_daemon(&format!(
                "STEP: video info lookup retried for url='{}' on dialog_id='{}'",
                self.url, self.dialog_id
            ));
            self.info_status = InfoLookupStatus::ReadingInfo;
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            self.info_rx = Some(rx);
            let lookup_url = self.url.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let task = handle.spawn(async move {
                    let res = rustget_core::youtube::query_streaming_video_info(&lookup_url).await;
                    let _ = tx.send(res).await;
                });
                self.info_abort = Some(task.abort_handle());
            } else {
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    if let Ok(rt) = rt {
                        let res = rt.block_on(rustget_core::youtube::query_streaming_video_info(&lookup_url));
                        let _ = tx.blocking_send(res);
                    }
                });
            }
        } else if self.url.trim().starts_with("http://") || self.url.trim().starts_with("https://") {
            self.file_size = None;
            self.start_generic_probe();
        }
    }

    pub fn use_link_as_is(&mut self) {
        if let Some(ref abort) = self.info_abort {
            abort.abort();
            self.info_abort = None;
        }
        if let Some(ref abort) = self.probe_abort {
            abort.abort();
            self.probe_abort = None;
        }
        crate::platform::log_daemon(&format!(
            "STEP: video info lookup skipped, using link as is for url='{}'",
            self.url
        ));
        self.info_status = InfoLookupStatus::Success;
        self.info_rx = None;
        self.probe_rx = None;
        if self.filename.is_empty() || self.filename == "video.mp4" {
            self.filename = "download.mp4".to_string();
        }
    }

    pub fn mark_download_started(&mut self, now: Instant) {
        self.download_started_at = Some(now);
        self.accumulated_elapsed = Duration::ZERO;
        self.completed_elapsed = None;
    }

    pub fn mark_download_paused(&mut self, now: Instant) {
        if let Some(t0) = self.download_started_at.take() {
            self.accumulated_elapsed += now.saturating_duration_since(t0);
        }
    }

    pub fn mark_download_resumed(&mut self, now: Instant) {
        if self.download_started_at.is_none() {
            self.download_started_at = Some(now);
        }
    }

    pub fn mark_download_completed(&mut self, now: Instant) {
        let extra = self
            .download_started_at
            .take()
            .map(|t0| now.saturating_duration_since(t0))
            .unwrap_or(Duration::ZERO);
        let total = self.accumulated_elapsed + extra;
        if self.completed_elapsed.is_none() && total > Duration::ZERO {
            self.completed_elapsed = Some(total);
        }
    }

    pub fn seed_resume_state(&mut self, done_bytes: u64, total_bytes: Option<u64>) {
        self.downloaded_bytes = self.downloaded_bytes.max(done_bytes);
        if let Some(tot) = total_bytes {
            let eff_tot = tot.max(self.downloaded_bytes);
            self.total_bytes = Some(eff_tot);
            if self.file_size.is_none() {
                self.file_size = Some(eff_tot);
            }
        }
        self.disp_downloaded = self.downloaded_bytes;
        self.disp_total = self.total_bytes;
        if let Some(tot) = self.total_bytes.filter(|&t| t > 0) {
            let r = (self.downloaded_bytes as f64 / tot as f64).clamp(0.0, 0.99);
            self.max_progress_ratio = self.max_progress_ratio.max(r).clamp(0.0, 0.99);
            self.disp_ratio = Some(self.max_progress_ratio);
        } else {
            self.disp_ratio = None;
        }
    }

    pub fn update_progress(&mut self, downloaded: u64, total: Option<u64>, now: Instant) {
        let prog = rustget_core::DownloadProgress::new_single(
            rustget_core::DownloadStatus::Downloading,
            total,
            downloaded,
            0.0,
            None,
            Vec::new(),
            std::path::PathBuf::from(&self.target_path),
        );
        self.update_from_progress(&prog, now);
    }

    pub fn update_from_progress(&mut self, prog: &rustget_core::DownloadProgress, now: Instant) {
        if self.download_started_at.is_none()
            && matches!(
                self.stage,
                DownloadWindowStage::Connecting
                    | DownloadWindowStage::Downloading
                    | DownloadWindowStage::Processing
            )
        {
            self.download_started_at = Some(now);
        }

        let prev_stage = self.stage.clone();
        let prev_phase = self.stream_phase;
        let prev_step = self.stream_step;
        let prev_stalled = self.stalled;

        // Monotonically non-decreasing done_job bytes across stream switches and resumes
        let monotonic_done = self.downloaded_bytes.max(prog.downloaded_bytes);
        self.downloaded_bytes = monotonic_done;

        if let Some(tot) = prog.total_bytes {
            self.total_bytes = Some(tot.max(monotonic_done));
        } else if matches!(prog.status, rustget_core::DownloadStatus::Downloading)
            && self.file_size.is_none()
            && prog.progress_ratio.is_none()
        {
            self.total_bytes = None;
        }

        let computed_ratio = if prog.status == rustget_core::DownloadStatus::Completed {
            self.max_progress_ratio = 1.0;
            Some(1.0)
        } else if let Some(tot) = self.total_bytes.filter(|&t| t > 0) {
            let raw = prog
                .progress_ratio
                .unwrap_or_else(|| (monotonic_done as f64 / tot as f64).clamp(0.0, 0.99))
                .clamp(0.0, 0.99);
            self.max_progress_ratio = self.max_progress_ratio.max(raw).clamp(0.0, 0.99);
            Some(self.max_progress_ratio)
        } else {
            None
        };

        self.stream_phase = prog.stream_phase;
        self.stream_step = prog.stream_step;
        self.stalled = prog.stalled;

        if !matches!(
            self.stage,
            DownloadWindowStage::Info
                | DownloadWindowStage::Paused
                | DownloadWindowStage::Complete
                | DownloadWindowStage::Failed { .. }
        ) {
            match prog.status {
                rustget_core::DownloadStatus::Processing
                | rustget_core::DownloadStatus::Verifying => {
                    self.stage = DownloadWindowStage::Processing;
                }
                rustget_core::DownloadStatus::Probing
                | rustget_core::DownloadStatus::Allocating
                    if monotonic_done == 0 =>
                {
                    self.stage = DownloadWindowStage::Connecting;
                }
                rustget_core::DownloadStatus::Downloading
                | rustget_core::DownloadStatus::Probing
                | rustget_core::DownloadStatus::Allocating
                    if monotonic_done > 0 =>
                {
                    self.stage = DownloadWindowStage::Downloading;
                }
                _ => {}
            }
        }

        // Add to speed samples (using overall done_job bytes)
        self.speed_samples.push_back((now, monotonic_done));
        let three_sec_ago = now.checked_sub(Duration::from_secs(3)).unwrap_or(now);
        while self.speed_samples.len() > 1
            && self
                .speed_samples
                .front()
                .map(|(t, _)| *t < three_sec_ago)
                .unwrap_or(false)
        {
            self.speed_samples.pop_front();
        }

        // Moving average speed over the last 3 seconds
        if self.stalled {
            self.speed_bps = 0.0;
        } else if let (Some((first_t, first_b)), Some((last_t, last_b))) =
            (self.speed_samples.front(), self.speed_samples.back())
        {
            let dt = (*last_t - *first_t).as_secs_f64();
            if dt > 0.05 && *last_b >= *first_b {
                self.speed_bps = (*last_b - *first_b) as f64 / dt;
            } else if prog.speed_bps > 0.0 {
                self.speed_bps = prog.speed_bps;
            }
        } else if prog.speed_bps > 0.0 {
            self.speed_bps = prog.speed_bps;
        }

        // Time left = (total_job - done_job) / average speed
        if self.stalled {
            self.eta_seconds = None;
        } else if let Some(tot) = self.total_bytes {
            if tot > monotonic_done && self.speed_bps > 10.0 {
                let remaining = tot - monotonic_done;
                self.eta_seconds = Some((remaining as f64 / self.speed_bps).ceil() as u64);
            } else if tot <= monotonic_done {
                self.eta_seconds = Some(0);
            } else {
                self.eta_seconds = None;
            }
        } else {
            self.eta_seconds = None;
        }

        let state_changed = self.stage != prev_stage
            || self.stream_phase != prev_phase
            || self.stream_step != prev_step
            || self.stalled != prev_stalled;

        // Throttle numeric UI updates to at most 4 times per second (250ms),
        // while immediately reflecting phase/stage/stall transitions.
        if state_changed || now.saturating_duration_since(self.last_ui_update) >= Duration::from_millis(250) {
            self.last_ui_update = now;
            self.disp_downloaded = self.downloaded_bytes;
            self.disp_total = self.total_bytes;
            self.disp_ratio = computed_ratio;
            self.disp_speed_bps = if self.stalled { 0.0 } else { self.speed_bps };
            self.disp_eta_seconds = if self.stalled { None } else { self.eta_seconds };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadWindowOutcome {
    None,
    StartDownload,
    DownloadLater,
    UrlChanged,
    CategoryChanged,
    OpenSettings,
    Pause,
    Resume,
    RunInBackground,
    CancelClicked,
    ConfirmCancel,
    DismissCancel,
    OpenFile,
    ShowInFolder,
    Retry,
    Close,
    Minimize,
}

pub fn extract_host(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(h) = parsed.host_str() {
            return h.to_string();
        }
    }
    "download".to_string()
}

pub fn format_size_1dec(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn format_speed_1dec(bps: f64) -> String {
    if bps < 1024.0 {
        format!("{:.0} B/s", bps)
    } else if bps < 1024.0 * 1024.0 {
        format!("{:.1} KB/s", bps / 1024.0)
    } else if bps < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB/s", bps / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB/s", bps / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn format_time_left(seconds: u64) -> String {
    if seconds < 60 {
        format!("{} s", seconds)
    } else if seconds < 3600 {
        let mins = seconds / 60;
        let secs = seconds % 60;
        if secs > 0 {
            format!("{} min {} s", mins, secs)
        } else {
            format!("{} min", mins)
        }
    } else {
        let hours = seconds / 3600;
        let remaining_mins = (seconds % 3600) / 60;
        if remaining_mins > 0 {
            format!("{} h {} min", hours, remaining_mins)
        } else {
            format!("{} h", hours)
        }
    }
}

pub fn format_failed_reason(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("connection lost") || lower.contains("connection reset") || lower.contains("network") || lower.contains("timed out") || lower.contains("timeout") || lower.contains("broken pipe") {
        "Connection lost (resumable)".to_string()
    } else if lower.contains("403") || lower.contains("410") || lower.contains("forbidden") || lower.contains("expired") || lower.contains("gone") {
        "Link expired or forbidden (HTTP 403/410)".to_string()
    } else if lower.contains("space") || lower.contains("disk full") || lower.contains("no space left") {
        "Disk full".to_string()
    } else if lower.contains("access denied") || lower.contains("permission denied") || lower.contains("not writable") || lower.contains("readonly") {
        "Access denied or path not writable".to_string()
    } else if lower.contains("antivirus") || lower.contains("virus") || lower.contains("operation did not complete successfully because the file contains a virus") || lower.contains("locked") {
        "File locked by antivirus".to_string()
    } else {
        raw.to_string()
    }
}

pub fn build_file_summary_meta(state: &DownloadWindowState) -> String {
    let disp_cat = if state.category.eq_ignore_ascii_case("General") {
        "Other"
    } else {
        state.category.as_str()
    };

    let size_str = if let Some(tot) = state.disp_total.or(state.total_bytes).or(state.file_size) {
        Some(format_size_1dec(tot))
    } else if let Some(ref fs) = state.formatted_size {
        Some(fs.clone())
    } else {
        None
    };

    let quality = state.selected_quality.as_deref();
    let host_opt = url::Url::parse(state.url.trim())
        .ok()
        .and_then(|parsed| {
            parsed
                .host_str()
                .map(|h| h.trim_start_matches("www.").to_string())
        })
        .filter(|h| !h.is_empty());

    match (quality, size_str, host_opt) {
        (Some(q), Some(s), _) => format!("{} · {} · {}", disp_cat, q, s),
        (Some(q), None, _) => format!("{} · {}", disp_cat, q),
        (None, Some(s), Some(h)) => format!("{} · {} · {}", disp_cat, s, h),
        (None, Some(s), None) => format!("{} · {}", disp_cat, s),
        (None, None, Some(h)) => format!("{} · {}", disp_cat, h),
        (None, None, None) => format!("{} · File", disp_cat),
    }
}

/// Builds the second line of the Complete view status row:
/// `"Finished in 12 s · 7.4 MB/s average"` from real elapsed time and bytes.
/// Returns `None` when the elapsed time is unknown (never repeats the size).
pub fn build_complete_status_subtitle(state: &DownloadWindowState) -> Option<String> {
    let dur = state.completed_elapsed?;
    let secs_f64 = dur.as_secs_f64();
    if secs_f64 <= 0.0 {
        return None;
    }
    let display_secs = secs_f64.round().max(1.0) as u64;
    let time_str = format_time_left(display_secs);
    let bytes = state
        .total_bytes
        .or(state.file_size)
        .unwrap_or(state.downloaded_bytes);
    if bytes > 0 {
        let avg_bps = bytes as f64 / secs_f64;
        Some(format!(
            "Finished in {} · {} average",
            time_str,
            format_speed_1dec(avg_bps)
        ))
    } else {
        Some(format!("Finished in {}", time_str))
    }
}

/// Paints a 1- or 2-line truncated text block next to a `36x36` tile so that:
/// - Both lines start at the exact pixel `x = (tile_rect.right() + 12.0).round()`
/// - The combined height of the text lines is centered vertically on `tile_rect.center().y`
/// Returns `(text_left_x, text_mid_y)`.
pub fn paint_tile_two_line_text(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    tile_rect: Rect,
    row_right: f32,
    line1: &str,
    line1_size: f32,
    line1_color: Color32,
    line2: Option<&str>,
) -> (f32, f32) {
    let text_left_x = (tile_rect.right() + SUMMARY_TILE_TEXT_GAP).round();
    let max_width = (row_right - text_left_x).max(0.0);

    let galley1 = egui::WidgetText::from(
        egui::RichText::new(line1)
            .size(line1_size)
            .strong()
            .color(line1_color),
    )
    .into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        max_width,
        egui::TextStyle::Body,
    );

    if let Some(sub) = line2.filter(|s| !s.trim().is_empty()) {
        let galley2 = egui::WidgetText::from(
            egui::RichText::new(sub)
                .size(12.0)
                .color(pal.muted),
        )
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            max_width,
            egui::TextStyle::Small,
        );

        let line_gap = 2.0_f32;
        let h1 = galley1.size().y;
        let h2 = galley2.size().y;
        let total_h = h1 + line_gap + h2;
        let y1 = (tile_rect.center().y - total_h * 0.5).round();
        let y2 = (y1 + h1 + line_gap).round();
        let bottom_y = y2 + h2;

        ui.painter()
            .galley(Pos2::new(text_left_x, y1), galley1, line1_color);
        ui.painter()
            .galley(Pos2::new(text_left_x, y2), galley2, pal.muted);

        (text_left_x, (y1 + bottom_y) * 0.5)
    } else {
        let h1 = galley1.size().y;
        let y1 = (tile_rect.center().y - h1 * 0.5).round();
        ui.painter()
            .galley(Pos2::new(text_left_x, y1), galley1, line1_color);

        (text_left_x, y1 + h1 * 0.5)
    }
}

/// Renders the shared file summary row:
/// 36px icon tile + 12px gap + name + meta line, 48px high (36px content + 12px bottom pad),
/// with a 1px bottom line (`pal.line`).
/// Returns `(row_rect, icon_box, text_left_x, text_mid_y)`.
pub fn render_file_summary_row(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    state: &DownloadWindowState,
) -> (Rect, Rect, f32, f32) {
    let card_w = ui.available_width();
    let card_rect = ui.allocate_space(Vec2::new(card_w, FILE_SUMMARY_ROW_HEIGHT)).1;

    let icon_box = Rect::from_min_size(
        Pos2::new(card_rect.left(), card_rect.top()),
        Vec2::splat(SUMMARY_TILE_SIZE),
    );
    ui.painter().rect_filled(icon_box, shapes::R_SM, pal.accent_soft);
    let icon_rect = Rect::from_center_size(icon_box.center(), Vec2::splat(18.0));
    icons::draw_category_symbol(ui.painter(), icon_rect, &state.category, pal.accent);

    let display_name = if state.filename.trim().is_empty() {
        "File will be resolved from link"
    } else {
        state.filename.as_str()
    };
    let meta_text = build_file_summary_meta(state);

    let (text_left_x, text_mid_y) = paint_tile_two_line_text(
        ui,
        pal,
        icon_box,
        card_rect.right(),
        display_name,
        13.5,
        pal.text,
        Some(&meta_text),
    );

    let (div_rect, _) = ui.allocate_exact_size(Vec2::new(card_w, 1.0), egui::Sense::hover());
    ui.painter().rect_filled(div_rect, 0.0, pal.line);

    (card_rect, icon_box, text_left_x, text_mid_y)
}

/// Renders a 36px status tile + 12px gap + status text row so the tile size, vertical centering,
/// and text left edge match `render_file_summary_row` identically.
pub fn render_status_tile_row(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    is_error: bool,
    title: &str,
    title_color: Color32,
    subtitle: Option<&str>,
) -> (Rect, f32, f32) {
    let row_w = ui.available_width();
    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(row_w, SUMMARY_TILE_SIZE), egui::Sense::hover());

    let tile_rect = Rect::from_min_size(row_rect.min, Vec2::splat(SUMMARY_TILE_SIZE));
    ui.painter().rect_filled(tile_rect, shapes::R_SM, pal.raise);
    if is_error {
        ui.painter().text(
            tile_rect.center(),
            egui::Align2::CENTER_CENTER,
            "!",
            egui::FontId::proportional(20.0),
            pal.danger,
        );
    } else {
        icons::draw_check(ui.painter(), tile_rect.shrink(9.0), pal.accent);
    }

    let (text_left_x, text_mid_y) = paint_tile_two_line_text(
        ui,
        pal,
        tile_rect,
        row_rect.right(),
        title,
        15.0,
        title_color,
        subtitle,
    );

    (tile_rect, text_left_x, text_mid_y)
}

/// Renders the complete IDM-style download window content (Title Bar + Central Panel + Footer).
pub fn render_download_window_content(
    ctx: &egui::Context,
    pal: &ThemeColors,
    logo_texture: Option<&egui::TextureHandle>,
    state: &mut DownloadWindowState,
) -> DownloadWindowOutcome {
    crate::theme::ensure_fonts_for_text(ctx, &state.filename);
    crate::theme::ensure_fonts_for_text(ctx, &state.url);
    if !state.has_painted {
        #[cfg(windows)]
        {
            let is_screenshot = std::env::args().any(|a| {
                let clean = a.trim_matches('"').trim_matches('\'');
                clean.starts_with("--screenshot") || clean.starts_with("--view")
            });
            if is_screenshot {
                state.has_painted = true;
            } else if ctx.viewport_id() == egui::ViewportId::ROOT {
                let hwnd = crate::platform::windows::get_main_dashboard_window();
                if !hwnd.is_null() {
                    state.has_painted = true;
                    crate::platform::log_daemon(&format!(
                        "STEP: first paint for root popup stage={:?}, url='{}'",
                        state.stage, state.url
                    ));
                    crate::platform::windows::show_root_popup_window();
                } else {
                    ctx.request_repaint();
                }
            } else {
                let hwnd = crate::platform::windows::get_child_dialog_window();
                if !hwnd.is_null() {
                    state.has_painted = true;
                    crate::platform::log_daemon(&format!(
                        "STEP: first paint for child dialog stage={:?}, url='{}'",
                        state.stage, state.url
                    ));
                    crate::platform::windows::focus_child_dialog_window(
                        state.window_pos.map(|p| (p.x, p.y)),
                    );
                } else {
                    ctx.request_repaint();
                }
            }
        }
        #[cfg(not(windows))]
        {
            state.has_painted = true;
        }
    }

    state.poll_info_rx();
    if (state.info_rx.is_some() || state.probe_rx.is_some()) && state.created_at.elapsed() < Duration::from_secs(5) {
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    let mut outcome = DownloadWindowOutcome::None;

    // 1. Top Title Bar (Height: 36px, stays "Download File Info" in every state)
    let title_id = egui::Id::new((ctx.viewport_id(), "dl_wnd_title_bar", &state.dialog_id));
    let title_act = egui::TopBottomPanel::top(title_id)
        .resizable(false)
        .exact_height(36.0)
        .frame(egui::Frame::none().fill(pal.raise).inner_margin(Margin::ZERO))
        .show(ctx, |ui| {
            title_bar::render_title_bar(
                ui,
                ctx,
                pal,
                logo_texture,
                "Download File Info",
            )
        })
        .inner;

    if title_act.minimize {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        outcome = DownloadWindowOutcome::Minimize;
    }

    if title_act.close {
        match state.stage {
            DownloadWindowStage::Info => {
                outcome = DownloadWindowOutcome::Close;
            }
            DownloadWindowStage::Connecting | DownloadWindowStage::Downloading | DownloadWindowStage::Paused | DownloadWindowStage::Processing => {
                // X button during download closes window to background
                outcome = DownloadWindowOutcome::RunInBackground;
            }
            DownloadWindowStage::Complete | DownloadWindowStage::Failed { .. } => {
                outcome = DownloadWindowOutcome::Close;
            }
        }
    }

    // 2. Bottom Footer (Height: 59px = 1px border + 12px padding + 34px buttons + 12px padding)
    let footer_id = egui::Id::new((ctx.viewport_id(), "dl_wnd_footer", &state.dialog_id));
    egui::TopBottomPanel::bottom(footer_id)
        .resizable(false)
        .exact_height(59.0)
        .frame(
            egui::Frame::none()
                .fill(pal.surface)
                .inner_margin(Margin { left: 24.0, right: 24.0, top: 0.0, bottom: 0.0 }),
        )
        .show(ctx, |ui| {
            render_window_footer(ui, pal, state, &mut outcome);
        });

    // 3. Central Panel (Height: 255px = 350 - 36 - 59)
    egui::CentralPanel::default()
        .frame(
            egui::Frame::none()
                .fill(pal.surface)
                .inner_margin(Margin { left: 24.0, right: 24.0, top: 18.0, bottom: 10.0 }),
        )
        .show(ctx, |ui| {
            render_window_body(ui, ctx, pal, state, &mut outcome);
        });

    // Request repaint for active downloads (4 Hz)
    if matches!(state.stage, DownloadWindowStage::Downloading | DownloadWindowStage::Connecting | DownloadWindowStage::Processing) {
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    outcome
}

/// Renders the complete IDM-style download window into a designated rectangle (used for multi-window previews & cascading tests).
pub fn render_download_window_card(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    pal: &ThemeColors,
    logo_texture: Option<&egui::TextureHandle>,
    state: &mut DownloadWindowState,
    pos: Pos2,
) -> DownloadWindowOutcome {
    let mut outcome = DownloadWindowOutcome::None;
    let card_rect = Rect::from_min_size(pos, Vec2::new(DOWNLOAD_WINDOW_WIDTH, DOWNLOAD_WINDOW_HEIGHT));

    // Shadow & window body
    ui.painter().rect_filled(card_rect, shapes::R, pal.surface);
    ui.painter().rect_stroke(card_rect, shapes::R, egui::Stroke::new(1.0_f32, pal.line));

    let bg_resp = ui.interact(card_rect, ui.id().with(("dialog_bg_drag", &state.dialog_id)), egui::Sense::click_and_drag());
    if bg_resp.drag_started() || bg_resp.dragged() {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        #[cfg(windows)]
        crate::platform::drag_window_under_cursor();
    }

    // 1. Title bar
    let title_rect = Rect::from_min_size(pos, Vec2::new(DOWNLOAD_WINDOW_WIDTH, 36.0));
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(title_rect), |ui| {
        let t_act = title_bar::render_title_bar(ui, ctx, pal, logo_texture, "Download File Info");
        if t_act.minimize {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            outcome = DownloadWindowOutcome::Minimize;
        }
        if t_act.close {
            outcome = match state.stage {
                DownloadWindowStage::Info => DownloadWindowOutcome::Close,
                DownloadWindowStage::Connecting | DownloadWindowStage::Downloading | DownloadWindowStage::Paused | DownloadWindowStage::Processing => {
                    DownloadWindowOutcome::RunInBackground
                }
                DownloadWindowStage::Complete | DownloadWindowStage::Failed { .. } => {
                    DownloadWindowOutcome::Close
                }
            };
        }
    });

    // 2. Body
    let body_rect = Rect::from_min_size(
        pos + Vec2::new(24.0, 48.0),
        Vec2::new(DOWNLOAD_WINDOW_WIDTH - 48.0, 235.0),
    );
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(body_rect), |ui| {
        render_window_body(ui, ctx, pal, state, &mut outcome);
    });

    // 3. Footer
    let footer_rect = Rect::from_min_size(
        pos + Vec2::new(24.0, DOWNLOAD_WINDOW_HEIGHT - 52.0),
        Vec2::new(DOWNLOAD_WINDOW_WIDTH - 48.0, 48.0),
    );
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(footer_rect), |ui| {
        render_window_footer(ui, pal, state, &mut outcome);
    });

    outcome
}

/// Renders the complete IDM-style download window into a centered modal inside the main window.
pub fn render_download_window_modal(
    ctx: &egui::Context,
    pal: &ThemeColors,
    logo_texture: Option<&egui::TextureHandle>,
    state: &mut DownloadWindowState,
    cascade_offset: f32,
) -> DownloadWindowOutcome {
    crate::theme::ensure_fonts_for_text(ctx, &state.filename);
    crate::theme::ensure_fonts_for_text(ctx, &state.url);
    if !state.has_painted {
        state.has_painted = true;
        crate::platform::log_daemon(&format!(
            "STEP: first paint for window stage={:?}, url='{}'",
            state.stage, state.url
        ));
    }

    state.poll_info_rx();
    if state.info_rx.is_some() {
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    let mut outcome = DownloadWindowOutcome::None;

    let window_id = egui::Id::new(("dl_modal_window", &state.dialog_id));
    egui::Window::new(format!("Download File Info###{}", state.dialog_id))
        .id(window_id)
        .order(egui::Order::Foreground)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .fixed_size(Vec2::new(DOWNLOAD_WINDOW_WIDTH, DOWNLOAD_WINDOW_HEIGHT))
        .anchor(
            egui::Align2::CENTER_CENTER,
            Vec2::new(cascade_offset, cascade_offset),
        )
        .frame(
            egui::Frame::none()
                .fill(pal.surface)
                .rounding(shapes::R)
                .stroke(Stroke::new(1.0_f32, pal.line))
                .shadow(egui::epaint::Shadow {
                    offset: Vec2::new(0.0, 8.0),
                    blur: 24.0,
                    spread: 0.0,
                    color: Color32::from_black_alpha(120),
                }),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;

            // 1. Title bar (Height: 36px)
            let (title_rect, _) = ui.allocate_exact_size(
                Vec2::new(DOWNLOAD_WINDOW_WIDTH, 36.0),
                egui::Sense::hover(),
            );
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(title_rect), |ui| {
                let t_act = title_bar::render_title_bar(
                    ui,
                    ctx,
                    pal,
                    logo_texture,
                    "Download File Info",
                );
                if t_act.minimize {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    outcome = DownloadWindowOutcome::Minimize;
                }
                if t_act.close {
                    outcome = match state.stage {
                        DownloadWindowStage::Info => DownloadWindowOutcome::Close,
                        DownloadWindowStage::Connecting | DownloadWindowStage::Downloading | DownloadWindowStage::Paused | DownloadWindowStage::Processing => {
                            DownloadWindowOutcome::RunInBackground
                        }
                        DownloadWindowStage::Complete | DownloadWindowStage::Failed { .. } => {
                            DownloadWindowOutcome::Close
                        }
                    };
                }
            });

            // 2. Body (Height: 255px = 350 - 36 - 59)
            let (body_rect, _) = ui.allocate_exact_size(
                Vec2::new(DOWNLOAD_WINDOW_WIDTH, 255.0),
                egui::Sense::hover(),
            );
            ui.allocate_new_ui(
                egui::UiBuilder::new().max_rect(body_rect.shrink2(Vec2::new(24.0, 10.0))),
                |ui| {
                    render_window_body(ui, ctx, pal, state, &mut outcome);
                },
            );

            // 3. Footer (Height: 59px)
            let (footer_rect, _) = ui.allocate_exact_size(
                Vec2::new(DOWNLOAD_WINDOW_WIDTH, 59.0),
                egui::Sense::hover(),
            );
            ui.allocate_new_ui(
                egui::UiBuilder::new().max_rect(footer_rect.shrink2(Vec2::new(24.0, 0.0))),
                |ui| {
                    render_window_footer(ui, pal, state, &mut outcome);
                },
            );
        });

    if state.stage == DownloadWindowStage::Downloading {
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    outcome
}

fn render_window_body(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    pal: &ThemeColors,
    state: &mut DownloadWindowState,
    outcome: &mut DownloadWindowOutcome,
) {
    match &state.stage {
        DownloadWindowStage::Info => {
            let prev_filename = state.filename.clone();
            let is_reading = state.info_status == InfoLookupStatus::ReadingInfo;
            let info_err = match &state.info_status {
                InfoLookupStatus::Failed { error } => Some(error.as_str()),
                _ => None,
            };
            let mut add_state = AddDialogState {
                url: &mut state.url,
                filename: &mut state.filename,
                category: &mut state.category,
                save_dir: &mut state.save_dir,
                connections: &mut state.connections,
                speed_limit_kb: &mut state.speed_limit_kb,
                checksum: &mut state.checksum,
                remember_category: &mut state.remember_category,
                description: &mut state.description,
                file_size: state.file_size,
                quality: state.selected_quality.as_deref(),
                formatted_size: state.formatted_size.as_deref(),
                is_probing: state.is_probing,
                is_reading_info: is_reading,
                info_error: info_err,
                error_message: state.error_message.as_deref(),
                show_notes_expanded: &mut state.show_notes_expanded,
                show_advanced_expanded: &mut state.show_advanced_expanded,
            };
            let mut add_outcome = AddDialogOutcome {
                start_now: false,
                download_later: false,
                cancel: false,
                open_settings: false,
                url_changed: false,
                category_changed: false,
                retry_info: false,
                use_link_as_is: false,
            };
            render_add_download_body(ui, pal, &mut add_state, &mut add_outcome);
            if add_outcome.retry_info {
                state.retry_info_lookup();
            }
            if add_outcome.use_link_as_is {
                state.use_link_as_is();
            }
            if add_outcome.url_changed {
                state.user_edited_filename = false;
                state.user_changed_category = false;
                state.host = extract_host(&state.url);
                state.retry_info_lookup();
                *outcome = DownloadWindowOutcome::UrlChanged;
            } else if state.filename != prev_filename {
                state.user_edited_filename = true;
            }
            if add_outcome.category_changed {
                state.user_changed_category = true;
                *outcome = DownloadWindowOutcome::CategoryChanged;
            }
            if add_outcome.open_settings {
                *outcome = DownloadWindowOutcome::OpenSettings;
            }
        }
        DownloadWindowStage::Connecting
        | DownloadWindowStage::Downloading
        | DownloadWindowStage::Paused
        | DownloadWindowStage::Processing
        | DownloadWindowStage::Complete
        | DownloadWindowStage::Failed { .. } => {
            render_transfer_view_layout(ui, ctx, pal, state);
        }
    }
}

/// Single unified progress snapshot shared across the Download File Info window,
/// the main download list Progress column, and Windows taskbar progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnifiedProgressSnapshot {
    pub done_bytes: u64,
    pub total_bytes: Option<u64>,
    /// `None` when total size is unknown (indeterminate); `0.0..=0.99` while active; `1.0` when complete.
    pub ratio: Option<f64>,
    /// `None` when total size is unknown; `0..=99` while active; `100` when complete.
    pub percent: Option<u32>,
    pub is_processing: bool,
    pub is_indeterminate: bool,
}

pub fn ratio_to_clamped_percent(ratio: f64, completed: bool) -> u32 {
    if completed {
        100
    } else {
        ((ratio.clamp(0.0, 0.99) * 100.0).round() as u32).min(99)
    }
}

pub fn compute_unified_progress(
    status: &str,
    record_done: u64,
    record_total: Option<u64>,
    live_prog: Option<&rustget_core::DownloadProgress>,
) -> UnifiedProgressSnapshot {
    let done_bytes = record_done.max(live_prog.map(|p| p.downloaded_bytes).unwrap_or(0));
    let total_bytes = live_prog
        .and_then(|p| p.total_bytes)
        .or(record_total)
        .map(|t| t.max(done_bytes));

    if status.eq_ignore_ascii_case("completed")
        || live_prog
            .map(|p| p.status == rustget_core::DownloadStatus::Completed)
            .unwrap_or(false)
    {
        return UnifiedProgressSnapshot {
            done_bytes,
            total_bytes,
            ratio: Some(1.0),
            percent: Some(100),
            is_processing: false,
            is_indeterminate: false,
        };
    }

    let is_processing = live_prog
        .map(|p| {
            matches!(
                p.status,
                rustget_core::DownloadStatus::Processing | rustget_core::DownloadStatus::Verifying
            )
        })
        .unwrap_or(false);

    if let Some(tot) = total_bytes.filter(|&t| t > 0) {
        let ratio = live_prog
            .and_then(|p| p.progress_ratio)
            .unwrap_or_else(|| (done_bytes as f64 / tot as f64).clamp(0.0, 0.99))
            .clamp(0.0, 0.99);
        let percent = ratio_to_clamped_percent(ratio, false);
        UnifiedProgressSnapshot {
            done_bytes,
            total_bytes: Some(tot),
            ratio: Some(ratio),
            percent: Some(percent),
            is_processing,
            is_indeterminate: false,
        }
    } else {
        UnifiedProgressSnapshot {
            done_bytes,
            total_bytes: None,
            ratio: None,
            percent: None,
            is_processing,
            is_indeterminate: status.eq_ignore_ascii_case("downloading") || is_processing,
        }
    }
}

pub fn compute_window_progress_snapshot(state: &DownloadWindowState) -> UnifiedProgressSnapshot {
    if state.stage == DownloadWindowStage::Complete {
        let tot = state.disp_total.or(state.total_bytes).or(state.file_size);
        let done = tot.unwrap_or(state.disp_downloaded.max(state.downloaded_bytes));
        return UnifiedProgressSnapshot {
            done_bytes: done,
            total_bytes: tot,
            ratio: Some(1.0),
            percent: Some(100),
            is_processing: false,
            is_indeterminate: false,
        };
    }

    let is_processing = state.stage == DownloadWindowStage::Processing;
    let done = state.disp_downloaded;
    let tot = state.disp_total.or(state.total_bytes);

    if let Some(t) = tot.filter(|&t| t > 0) {
        let ratio = state
            .disp_ratio
            .unwrap_or_else(|| {
                let raw = (done as f64 / t as f64).clamp(0.0, 0.99);
                state.max_progress_ratio.max(raw).clamp(0.0, 0.99)
            })
            .clamp(0.0, 0.99);
        UnifiedProgressSnapshot {
            done_bytes: done.min(t),
            total_bytes: Some(t),
            ratio: Some(ratio),
            percent: Some(ratio_to_clamped_percent(ratio, false)),
            is_processing,
            is_indeterminate: state.stage == DownloadWindowStage::Connecting && ratio == 0.0,
        }
    } else {
        UnifiedProgressSnapshot {
            done_bytes: done,
            total_bytes: None,
            ratio: None,
            percent: None,
            is_processing,
            is_indeterminate: matches!(
                state.stage,
                DownloadWindowStage::Connecting
                    | DownloadWindowStage::Downloading
                    | DownloadWindowStage::Processing
            ),
        }
    }
}

pub fn compute_taskbar_progress_args(
    stage: &DownloadWindowStage,
    disp_ratio: Option<f64>,
) -> (u32, u64, u64) {
    const SCALE: u64 = 10_000;
    match stage {
        DownloadWindowStage::Info | DownloadWindowStage::Complete => {
            (crate::platform::TBPF_NOPROGRESS, 0, 0)
        }
        DownloadWindowStage::Processing => (crate::platform::TBPF_INDETERMINATE, 0, 0),
        DownloadWindowStage::Connecting => {
            if let Some(r) = disp_ratio.filter(|&r| r > 0.0) {
                let num = (r.clamp(0.0, 0.99) * SCALE as f64).round() as u64;
                (crate::platform::TBPF_NORMAL, num, SCALE)
            } else {
                (crate::platform::TBPF_INDETERMINATE, 0, 0)
            }
        }
        DownloadWindowStage::Downloading => {
            if let Some(r) = disp_ratio {
                let num = (r.clamp(0.0, 0.99) * SCALE as f64).round() as u64;
                (crate::platform::TBPF_NORMAL, num, SCALE)
            } else {
                (crate::platform::TBPF_INDETERMINATE, 0, 0)
            }
        }
        DownloadWindowStage::Paused => {
            if let Some(r) = disp_ratio {
                let num = (r.clamp(0.0, 0.99) * SCALE as f64).round() as u64;
                (crate::platform::TBPF_PAUSED, num, SCALE)
            } else {
                (crate::platform::TBPF_PAUSED, 0, SCALE)
            }
        }
        DownloadWindowStage::Failed { .. } => {
            if let Some(r) = disp_ratio {
                let num = (r.clamp(0.0, 0.99) * SCALE as f64).round() as u64;
                (crate::platform::TBPF_ERROR, num.max(1), SCALE)
            } else {
                (crate::platform::TBPF_ERROR, 1, SCALE)
            }
        }
    }
}

pub fn build_transfer_headline(state: &DownloadWindowState) -> String {
    let snap = compute_window_progress_snapshot(state);
    match &state.stage {
        DownloadWindowStage::Connecting => "Connecting…".to_string(),
        DownloadWindowStage::Processing => "Processing…".to_string(),
        DownloadWindowStage::Downloading => match (state.stream_phase, snap.percent) {
            (rustget_core::StreamPhase::Video, Some(pct)) => {
                format!("Downloading video… {}%", pct)
            }
            (rustget_core::StreamPhase::Audio, Some(pct)) => {
                format!("Downloading audio… {}%", pct)
            }
            (rustget_core::StreamPhase::Single, Some(pct)) => format!("Downloading… {}%", pct),
            (rustget_core::StreamPhase::Video, None) => "Downloading video…".to_string(),
            (rustget_core::StreamPhase::Audio, None) => "Downloading audio…".to_string(),
            (rustget_core::StreamPhase::Single, None) => "Downloading…".to_string(),
        },
        DownloadWindowStage::Paused => match snap.percent {
            Some(pct) => format!("Paused · {}%", pct),
            None => "Paused".to_string(),
        },
        DownloadWindowStage::Complete => "Download complete".to_string(),
        DownloadWindowStage::Failed { .. } => "Download failed".to_string(),
        DownloadWindowStage::Info => String::new(),
    }
}

pub fn build_transfer_stats_line(state: &DownloadWindowState) -> (String, Option<String>) {
    let snap = compute_window_progress_snapshot(state);
    let step_label = state
        .stream_step
        .filter(|&(_, total)| total >= 2)
        .map(|(step, total)| format!("Step {} of {}", step, total));

    let text = match &state.stage {
        DownloadWindowStage::Connecting => {
            let is_torrent = rustget_core::torrent::is_torrent_url(&state.url);
            if snap.done_bytes > 0 {
                if let Some(tot) = snap.total_bytes {
                    format!(
                        "{} of {}",
                        format_size_1dec(snap.done_bytes),
                        format_size_1dec(tot)
                    )
                } else {
                    format!("Downloaded {}", format_size_1dec(snap.done_bytes))
                }
            } else if let Some(tot) = snap.total_bytes.or(state.file_size) {
                if is_torrent {
                    format!("Connecting to peers… (0 B of {})", format_size_1dec(tot))
                } else {
                    format!("0 B of {}", format_size_1dec(tot))
                }
            } else if is_torrent {
                "Connecting to peers…".to_string()
            } else {
                "Waiting for server…".to_string()
            }
        }
        DownloadWindowStage::Processing => {
            if let Some(tot) = snap.total_bytes {
                format!(
                    "{} of {} · Merging streams…",
                    format_size_1dec(tot),
                    format_size_1dec(tot)
                )
            } else {
                "Merging streams…".to_string()
            }
        }
        DownloadWindowStage::Downloading => {
            if state.stalled {
                "Waiting for data…".to_string()
            } else if let Some(tot) = snap.total_bytes {
                let eta_str = state
                    .disp_eta_seconds
                    .map(format_time_left)
                    .unwrap_or_else(|| "--".to_string());
                format!(
                    "{} of {} · {} · {} left",
                    format_size_1dec(snap.done_bytes),
                    format_size_1dec(tot),
                    format_speed_1dec(state.disp_speed_bps),
                    eta_str
                )
            } else if state.disp_speed_bps > 0.0 {
                format!(
                    "Downloaded {} · {}",
                    format_size_1dec(snap.done_bytes),
                    format_speed_1dec(state.disp_speed_bps)
                )
            } else {
                format!("Downloaded {}", format_size_1dec(snap.done_bytes))
            }
        }
        DownloadWindowStage::Paused => {
            if let Some(tot) = snap.total_bytes {
                format!(
                    "{} of {}",
                    format_size_1dec(snap.done_bytes),
                    format_size_1dec(tot)
                )
            } else {
                format!("Paused at {}", format_size_1dec(snap.done_bytes))
            }
        }
        _ => String::new(),
    };

    (text, step_label)
}

/// Measures text in the normal proportional UI font (`FontFamily::Proportional`) while giving
/// ASCII digits `'0'..='9'` uniform tabular advance widths (`tnum`), so numeric stats never jitter.
pub fn measure_tabular_proportional_text(
    fonts: &egui::epaint::Fonts,
    text: &str,
    size: f32,
) -> f32 {
    let font_id = egui::FontId::proportional(size);
    let digit_w = ('0'..='9')
        .map(|d| fonts.glyph_width(&font_id, d))
        .fold(0.0_f32, f32::max);

    let mut total_w = 0.0_f32;
    let mut non_digit_run = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            if !non_digit_run.is_empty() {
                total_w += fonts
                    .layout_no_wrap(
                        std::mem::take(&mut non_digit_run),
                        font_id.clone(),
                        Color32::WHITE,
                    )
                    .size()
                    .x;
            }
            total_w += digit_w;
        } else {
            non_digit_run.push(ch);
        }
    }
    if !non_digit_run.is_empty() {
        total_w += fonts
            .layout_no_wrap(non_digit_run, font_id, Color32::WHITE)
            .size()
            .x;
    }
    total_w
}

/// Renders the stats line using the normal proportional UI font (`FontFamily::Proportional`, size 12)
/// with tabular figures for digits `'0'..='9'`, plus optional muted `"Step 1 of 2"` on the right.
pub fn render_tabular_stats_row(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    stats_text: &str,
    step_label: Option<&str>,
) -> Rect {
    let font_id = egui::FontId::proportional(12.0);
    let row_h = ui.fonts(|f| f.row_height(&font_id)).max(15.0);
    let (row_rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), egui::Sense::hover());

    let digit_w = ui.fonts(|f| {
        ('0'..='9')
            .map(|d| f.glyph_width(&font_id, d))
            .fold(0.0_f32, f32::max)
    });

    let mut x = row_rect.left();
    let y = row_rect.top();
    let mut non_digit_run = String::new();

    for ch in stats_text.chars() {
        if ch.is_ascii_digit() {
            if !non_digit_run.is_empty() {
                let galley = ui.fonts(|f| {
                    f.layout_no_wrap(
                        std::mem::take(&mut non_digit_run),
                        font_id.clone(),
                        pal.muted,
                    )
                });
                let gw = galley.size().x;
                ui.painter().galley(Pos2::new(x, y), galley, pal.muted);
                x += gw;
            }
            let d_galley =
                ui.fonts(|f| f.layout_no_wrap(ch.to_string(), font_id.clone(), pal.muted));
            let dw = d_galley.size().x;
            let dx = ((digit_w - dw) * 0.5).max(0.0);
            ui.painter()
                .galley(Pos2::new(x + dx, y), d_galley, pal.muted);
            x += digit_w;
        } else {
            non_digit_run.push(ch);
        }
    }
    if !non_digit_run.is_empty() {
        let galley = ui.fonts(|f| f.layout_no_wrap(non_digit_run, font_id.clone(), pal.muted));
        ui.painter().galley(Pos2::new(x, y), galley, pal.muted);
    }

    if let Some(step_str) = step_label {
        let step_font = egui::FontId::proportional(11.5);
        ui.painter().text(
            Pos2::new(row_rect.right(), row_rect.center().y),
            egui::Align2::RIGHT_CENTER,
            step_str,
            step_font,
            pal.muted,
        );
    }

    row_rect
}

/// Formats a target path when unfocused so that if `full_path` overflows `max_px`,
/// the END of the path (the file name) is always shown, prefixed by `"…"`.
pub fn format_path_tail_for_width(ui: &egui::Ui, full_path: &str, max_px: f32) -> String {
    if full_path.is_empty() || max_px <= 16.0 {
        return full_path.to_string();
    }
    let font_id = egui::TextStyle::Body.resolve(ui.style());
    let measure = |s: &str| -> f32 {
        ui.fonts(|f| {
            f.layout_no_wrap(s.to_string(), font_id.clone(), Color32::WHITE)
                .size()
                .x
        })
    };

    if measure(full_path) <= max_px {
        return full_path.to_string();
    }

    let chars: Vec<char> = full_path.chars().collect();
    let n = chars.len();
    // Binary search the earliest start index `lo` such that `"…" + chars[lo..]` fits `max_px`
    let mut lo = 1usize;
    let mut hi = n;
    let mut best_start = n.saturating_sub(1);
    while lo <= hi {
        let mid = (lo + hi) / 2;
        let tail: String = chars[mid..].iter().collect();
        let candidate = format!("…{}", tail);
        if measure(&candidate) <= max_px {
            best_start = mid;
            if mid == 0 {
                break;
            }
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    let tail: String = chars[best_start..].iter().collect();
    format!("…{}", tail)
}

/// Shared layout metrics returned by `render_transfer_view_layout` so tests can verify
/// that Downloading, Paused, Complete, and Failed views share identical spacing and alignment.
#[derive(Clone, Copy, Debug)]
pub struct TransferLayoutMetrics {
    pub file_row_rect: Rect,
    pub divider_y: f32,
    pub status_top_y: f32,
    pub file_text_left_x: f32,
    pub status_text_left_x: f32,
    pub file_tile_mid_y: f32,
    pub file_text_mid_y: f32,
    pub status_tile_mid_y: f32,
    pub status_text_mid_y: f32,
    pub path_label_top_y: f32,
    pub status_bottom_y: f32,
}

/// Unified layout function shared by the Downloading (Connecting/Downloading/Processing),
/// Paused, Complete, and Failed views so spacing and alignment can never drift.
pub fn render_transfer_view_layout(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    pal: &ThemeColors,
    state: &mut DownloadWindowState,
) -> TransferLayoutMetrics {
    ui.spacing_mut().item_spacing = Vec2::ZERO;

    // 1. File summary row (36px tile + 12px gap + name/meta, 48px high + 1px bottom line)
    let (file_row_rect, file_tile_rect, file_text_left_x, file_text_mid_y) =
        render_file_summary_row(ui, pal, state);
    let file_tile_mid_y = file_tile_rect.center().y;
    let divider_y = file_row_rect.bottom();

    // 16px gap below the 1px divider line
    ui.add_space(SECTION_GAP);

    let status_top_y = ui.cursor().min.y;
    let mut status_text_left_x = ui.cursor().min.x;
    let mut status_tile_mid_y = status_top_y + SUMMARY_TILE_SIZE * 0.5;
    let mut status_text_mid_y = status_tile_mid_y;

    let snap = compute_window_progress_snapshot(state);

    // 2. Stage-specific status section
    match &state.stage {
        DownloadWindowStage::Connecting
        | DownloadWindowStage::Downloading
        | DownloadWindowStage::Processing => {
            let status_text = build_transfer_headline(state);

            let lbl_resp = ui.label(
                egui::RichText::new(status_text)
                    .size(16.0)
                    .strong()
                    .color(pal.text),
            );
            status_text_left_x = lbl_resp.rect.left();

            ui.add_space(8.0);

            let (track_rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), egui::Sense::hover());
            ui.painter().rect_filled(track_rect, 3.0, pal.raise);

            if state.stage == DownloadWindowStage::Processing {
                // Full bar with animated indeterminate shimmer during ffmpeg stream merge
                ui.painter().rect_filled(track_rect, 3.0, pal.accent);
                let time = ctx.input(|i| i.time);
                let cycle = (time * 0.9).fract() as f32;
                let band_w = (track_rect.width() * 0.28).max(24.0);
                let start_x = track_rect.left() + (track_rect.width() + band_w) * cycle - band_w;
                let shimmer_rect = Rect::from_min_size(
                    Pos2::new(
                        start_x.clamp(track_rect.left(), track_rect.right()),
                        track_rect.top(),
                    ),
                    Vec2::new(band_w, 6.0),
                )
                .intersect(track_rect);
                let shimmer_col = Color32::from_rgba_unmultiplied(255, 255, 255, 96);
                ui.painter().rect_filled(shimmer_rect, 3.0, shimmer_col);
                ctx.request_repaint_after(Duration::from_millis(33));
            } else if snap.is_indeterminate || snap.ratio.is_none() {
                let time = ctx.input(|i| i.time);
                let cycle = (time * 0.8).fract() as f32;
                let bar_w = track_rect.width() * 0.3;
                let start_x = track_rect.left() + (track_rect.width() + bar_w) * cycle - bar_w;
                let ind_rect = Rect::from_min_size(
                    Pos2::new(
                        start_x.clamp(track_rect.left(), track_rect.right()),
                        track_rect.top(),
                    ),
                    Vec2::new(bar_w, 6.0),
                )
                .intersect(track_rect);
                ui.painter().rect_filled(ind_rect, 3.0, pal.accent);
                ctx.request_repaint_after(Duration::from_millis(33));
            } else if let Some(r) = snap.ratio {
                let ratio_f32 = r.clamp(0.0, 0.99) as f32;
                let fill_w = (track_rect.width() * ratio_f32)
                    .max(if ratio_f32 > 0.0 { 4.0 } else { 0.0 });
                let fill_rect = Rect::from_min_size(track_rect.min, Vec2::new(fill_w, 6.0));
                ui.painter().rect_filled(fill_rect, 3.0, pal.accent);
            }

            ui.add_space(8.0);

            if state.confirming_cancel {
                ui.label(
                    egui::RichText::new("Cancel this download? The partial file will be deleted.")
                        .size(12.0)
                        .color(pal.danger)
                        .strong(),
                );
            } else {
                let (stats_text, step_label) = build_transfer_stats_line(state);
                render_tabular_stats_row(ui, pal, &stats_text, step_label.as_deref());
            }
        }
        DownloadWindowStage::Paused => {
            let status_text = build_transfer_headline(state);

            let lbl_resp = ui.label(
                egui::RichText::new(status_text)
                    .size(16.0)
                    .strong()
                    .color(pal.text),
            );
            status_text_left_x = lbl_resp.rect.left();

            ui.add_space(8.0);

            let (track_rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), egui::Sense::hover());
            ui.painter().rect_filled(track_rect, 3.0, pal.raise);
            if let Some(r) = snap.ratio {
                let ratio_f32 = r.clamp(0.0, 0.99) as f32;
                let fill_w =
                    (track_rect.width() * ratio_f32).max(if ratio_f32 > 0.0 { 4.0 } else { 0.0 });
                let fill_rect = Rect::from_min_size(track_rect.min, Vec2::new(fill_w, 6.0));
                ui.painter().rect_filled(fill_rect, 3.0, pal.muted);
            }

            ui.add_space(8.0);

            if state.confirming_cancel {
                ui.label(
                    egui::RichText::new("Cancel this download? The partial file will be deleted.")
                        .size(12.0)
                        .color(pal.danger)
                        .strong(),
                );
            } else {
                let (stats_text, step_label) = build_transfer_stats_line(state);
                render_tabular_stats_row(ui, pal, &stats_text, step_label.as_deref());
            }
        }
        DownloadWindowStage::Complete => {
            let subtitle = build_complete_status_subtitle(state);
            let (tile_rect, text_x, text_mid_y) = render_status_tile_row(
                ui,
                pal,
                false,
                "Download complete",
                pal.text,
                subtitle.as_deref(),
            );
            status_text_left_x = text_x;
            status_tile_mid_y = tile_rect.center().y;
            status_text_mid_y = text_mid_y;
        }
        DownloadWindowStage::Failed { reason } => {
            let pct = match snap.percent {
                Some(p) => format!("{}%", p),
                None => format_size_1dec(snap.done_bytes),
            };
            let nice_reason = format_failed_reason(reason);
            let subtext = format!("{} · {} is saved and can be resumed", nice_reason, pct);
            let (tile_rect, text_x, text_mid_y) = render_status_tile_row(
                ui,
                pal,
                true,
                "Download failed",
                pal.danger,
                Some(&subtext),
            );
            status_text_left_x = text_x;
            status_tile_mid_y = tile_rect.center().y;
            status_text_mid_y = text_mid_y;

            ui.add_space(8.0);

            let (track_rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), egui::Sense::hover());
            ui.painter().rect_filled(track_rect, 3.0, pal.raise);
            let ratio_f32 = snap.ratio.unwrap_or(0.0).clamp(0.0, 0.99) as f32;
            let fill_w =
                (track_rect.width() * ratio_f32).max(if ratio_f32 > 0.0 { 4.0 } else { 0.0 });
            let fill_rect = Rect::from_min_size(track_rect.min, Vec2::new(fill_w, 6.0));
            ui.painter().rect_filled(fill_rect, 3.0, pal.danger);
        }
        DownloadWindowStage::Info => {}
    }

    let status_bottom_y = ui.cursor().min.y;

    // 16px uniform gap before path section in all views
    ui.add_space(SECTION_GAP);

    let path_label_top_y = ui.cursor().min.y;

    // 3. Shared target path section ("Saved file" + [Copy path] in Complete, "Saving to" otherwise)
    let full_target = if !state.target_path.is_empty() {
        state.target_path.clone()
    } else {
        let clean_dir = state.save_dir.trim_end_matches(['\\', '/']);
        format!("{}\\{}", clean_dir, state.filename)
    };

    let avail_w = ui.available_width();
    let (hdr_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, 16.0), egui::Sense::hover());
    if state.stage == DownloadWindowStage::Complete {
        let mut clicked_copy = false;
        let mut hdr_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(hdr_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        hdr_ui.spacing_mut().item_spacing = Vec2::ZERO;
        hdr_ui.label(egui::RichText::new("Saved file").size(12.0).color(pal.muted));
        hdr_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let is_copied = state
                .copy_button_copied_at
                .map(|t| t.elapsed() < Duration::from_millis(1500))
                .unwrap_or(false);
            let label = if is_copied { "Copied" } else { "Copy path" };
            let copy_resp = ui.add(
                egui::Label::new(egui::RichText::new(label).size(12.0).color(pal.accent))
                    .sense(egui::Sense::click()),
            );
            if copy_resp
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                ui.output_mut(|o| o.copied_text = full_target.clone());
                clicked_copy = true;
            }
        });
        if clicked_copy {
            state.copy_button_copied_at = Some(Instant::now());
        }
    } else {
        let mut hdr_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(hdr_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        hdr_ui.spacing_mut().item_spacing = Vec2::ZERO;
        hdr_ui.label(egui::RichText::new("Saving to").size(12.0).color(pal.muted));
    }

    ui.add_space(4.0);

    let path_id = ui.make_persistent_id(("saving_to_field", &state.dialog_id));
    let is_focused = ui.memory(|m| m.has_focus(path_id));
    let inner_text_w = (avail_w - 24.0).max(0.0);
    let path_disp_str = if is_focused {
        full_target.clone()
    } else {
        format_path_tail_for_width(ui, &full_target, inner_text_w)
    };
    let mut path_slice: &str = path_disp_str.as_str();
    let text_edit = egui::TextEdit::singleline(&mut path_slice)
        .id(path_id)
        .desired_width(avail_w)
        .margin(Margin::symmetric(10.0, 7.0));
    ui.add(text_edit).on_hover_text(&full_target);

    TransferLayoutMetrics {
        file_row_rect,
        divider_y,
        status_top_y,
        file_text_left_x,
        status_text_left_x,
        file_tile_mid_y,
        file_text_mid_y,
        status_tile_mid_y,
        status_text_mid_y,
        path_label_top_y,
        status_bottom_y,
    }
}

fn render_window_footer(
    ui: &mut egui::Ui,
    pal: &ThemeColors,
    state: &DownloadWindowState,
    outcome: &mut DownloadWindowOutcome,
) {
    ui.spacing_mut().item_spacing.y = 0.0;

    // 1px top border directly above buttons across the footer width
    let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    let left_x = sep_rect.left() - 24.0;
    let right_x = sep_rect.right() + 24.0;
    ui.painter().line_segment(
        [Pos2::new(left_x, sep_rect.top()), Pos2::new(right_x, sep_rect.top())],
        Stroke::new(1.0_f32, pal.line),
    );

    ui.add_space(12.0); // 12px padding directly above the buttons

    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.spacing_mut().item_spacing.y = 0.0;

        if state.confirming_cancel {
            // Cancel confirmation footer: [Cancel download] [Keep downloading] (primary)
            let keep_btn = primary_button(ui, pal, "Keep downloading", 140.0);
            if keep_btn.clicked() {
                *outcome = DownloadWindowOutcome::DismissCancel;
            }

            ui.add_space(shapes::S2);

            let cancel_btn = outline_button(ui, pal, "Cancel download", 130.0);
            if cancel_btn.clicked() {
                *outcome = DownloadWindowOutcome::ConfirmCancel;
            }

            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                *outcome = DownloadWindowOutcome::DismissCancel;
            }
            return;
        }

        match &state.stage {
            DownloadWindowStage::Info => {
                let is_empty_link = state.url.trim().is_empty();

                // Start download (primary) 34 height
                let (btn_rect, btn_resp) = ui.allocate_exact_size(
                    Vec2::new(138.0, shapes::CONTROL_HEIGHT),
                    if is_empty_link { egui::Sense::hover() } else { egui::Sense::click() },
                );
                let bg = if is_empty_link {
                    pal.line
                } else if btn_resp.hovered() {
                    pal.accent.gamma_multiply(1.08)
                } else {
                    pal.accent
                };
                let text_color = if is_empty_link { pal.muted } else { pal.on_accent };
                ui.painter().rect_filled(btn_rect, shapes::R_SM, bg);
                let icon_rect = Rect::from_center_size(Pos2::new(btn_rect.left() + 18.0, btn_rect.center().y), Vec2::splat(14.0));
                icons::draw_download(ui.painter(), icon_rect, text_color);
                ui.painter().text(
                    Pos2::new(btn_rect.left() + 32.0, btn_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    "Start download",
                    egui::FontId::proportional(13.0),
                    text_color,
                );

                if !is_empty_link && btn_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    *outcome = DownloadWindowOutcome::StartDownload;
                }

                ui.add_space(shapes::S2); // 8px gap

                // Cancel (outline) 72px wide, 34px height
                let (cancel_rect, cancel_resp) = ui.allocate_exact_size(
                    Vec2::new(72.0, shapes::CONTROL_HEIGHT),
                    egui::Sense::click(),
                );
                let cancel_resp = cancel_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let cancel_bg = if cancel_resp.hovered() { pal.raise } else { Color32::TRANSPARENT };
                ui.painter().rect(cancel_rect.shrink(0.5), shapes::R_SM, cancel_bg, Stroke::new(1.0_f32, pal.line));
                ui.painter().text(
                    cancel_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Cancel",
                    egui::FontId::proportional(13.0),
                    pal.text,
                );

                if cancel_resp.clicked() {
                    *outcome = DownloadWindowOutcome::Close;
                }

                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    *outcome = DownloadWindowOutcome::Close;
                }
                if !is_empty_link && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    *outcome = DownloadWindowOutcome::StartDownload;
                }
            }
            DownloadWindowStage::Connecting | DownloadWindowStage::Downloading | DownloadWindowStage::Processing => {
                // View A: [Run in background] [Pause] [Cancel], all outline buttons
                // Right-to-left layout: Cancel first, then Pause, then Run in background

                // Cancel
                let cancel_btn = outline_button(ui, pal, "Cancel", 72.0);
                if cancel_btn.clicked() {
                    *outcome = DownloadWindowOutcome::CancelClicked;
                }

                ui.add_space(shapes::S2);

                // Pause
                let pause_btn = outline_button(ui, pal, "Pause", 72.0);
                if pause_btn.clicked() {
                    *outcome = DownloadWindowOutcome::Pause;
                }

                ui.add_space(shapes::S2);

                // Run in background
                let bg_btn = outline_button(ui, pal, "Run in background", 140.0);
                if bg_btn.clicked() {
                    *outcome = DownloadWindowOutcome::RunInBackground;
                }
            }
            DownloadWindowStage::Paused => {
                // View B: [Run in background] [Resume] (primary) [Cancel]

                // Cancel
                let cancel_btn = outline_button(ui, pal, "Cancel", 72.0);
                if cancel_btn.clicked() {
                    *outcome = DownloadWindowOutcome::CancelClicked;
                }

                ui.add_space(shapes::S2);

                // Resume (primary)
                let resume_btn = primary_button(ui, pal, "Resume", 80.0);
                if resume_btn.clicked() {
                    *outcome = DownloadWindowOutcome::Resume;
                }

                ui.add_space(shapes::S2);

                // Run in background
                let bg_btn = outline_button(ui, pal, "Run in background", 140.0);
                if bg_btn.clicked() {
                    *outcome = DownloadWindowOutcome::RunInBackground;
                }
            }
            DownloadWindowStage::Complete => {
                // View C: [Open file] (primary) [Show in folder] [Close]

                // Close (outline)
                let close_btn = outline_button(ui, pal, "Close", 72.0);
                if close_btn.clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    *outcome = DownloadWindowOutcome::Close;
                }

                ui.add_space(shapes::S2);

                // Show in folder (outline)
                let folder_btn = outline_button(ui, pal, "Show in folder", 125.0);
                if folder_btn.clicked() {
                    *outcome = DownloadWindowOutcome::ShowInFolder;
                }

                ui.add_space(shapes::S2);

                // Open file (primary)
                let open_btn = primary_button(ui, pal, "Open file", 96.0);
                if open_btn.clicked() {
                    *outcome = DownloadWindowOutcome::OpenFile;
                }
            }
            DownloadWindowStage::Failed { .. } => {
                // View D: [Retry] (primary) [Close]

                // Close (outline)
                let close_btn = outline_button(ui, pal, "Close", 72.0);
                if close_btn.clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    *outcome = DownloadWindowOutcome::Close;
                }

                ui.add_space(shapes::S2);

                // Retry (primary)
                let retry_btn = primary_button(ui, pal, "Retry", 80.0);
                if retry_btn.clicked() {
                    *outcome = DownloadWindowOutcome::Retry;
                }
            }
        }
    });

    ui.add_space(12.0); // 12px padding below buttons
}

fn outline_button(ui: &mut egui::Ui, pal: &ThemeColors, text: &str, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(width, shapes::CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let bg = if resp.hovered() { pal.raise } else { Color32::TRANSPARENT };
    ui.painter().rect(rect.shrink(0.5), shapes::R_SM, bg, Stroke::new(1.0_f32, pal.line));
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(13.0),
        pal.text,
    );
    resp
}

fn primary_button(ui: &mut egui::Ui, pal: &ThemeColors, text: &str, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(width, shapes::CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let bg = if resp.hovered() { pal.accent.gamma_multiply(1.08) } else { pal.accent };
    ui.painter().rect_filled(rect, shapes::R_SM, bg);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(13.0),
        pal.on_accent,
    );
    resp
}
