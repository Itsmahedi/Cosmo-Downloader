use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDate, NaiveTime, TimeZone, Timelike, Utc};
use reqwest::header::HeaderMap;
use tokio::sync::{mpsc, Mutex};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::category::Category;
use crate::db::{Database, DownloadRecord, FileSchedule, ScheduleRepeat};
use crate::downloader::{DownloadOptions, DownloadProgress, Downloader};
use crate::error::{DownloadError, Result};
use crate::probe::{extract_filename, sanitize_filename, validate_http_url};
use crate::rate_limiter::TokenBucketRateLimiter;

/// Daily download scheduler configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerConfig {
    pub enabled: bool,
    pub start_hour: u8,
    pub start_minute: u8,
    pub stop_enabled: bool,
    pub stop_hour: u8,
    pub stop_minute: u8,
    /// Action when all queued/active downloads finish: `"none"`, `"exit"`, or `"shutdown"`.
    pub on_complete_action: String,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            start_hour: 0,
            start_minute: 0,
            stop_enabled: false,
            stop_hour: 6,
            stop_minute: 0,
            on_complete_action: "none".to_string(),
        }
    }
}

impl SchedulerConfig {
    /// Returns true if `now_mins` (minutes since midnight, 0..1440) is inside the active window.
    pub fn is_within_schedule(&self, now_mins: u16) -> bool {
        if !self.enabled {
            return true;
        }
        let start = (self.start_hour.min(23) as u16) * 60 + (self.start_minute.min(59) as u16);
        if !self.stop_enabled {
            return now_mins >= start;
        }
        let stop = (self.stop_hour.min(23) as u16) * 60 + (self.stop_minute.min(59) as u16);
        if start == stop {
            return true;
        }
        if start < stop {
            now_mins >= start && now_mins < stop
        } else {
            // Overnight window, e.g. 23:00 -> 06:00
            now_mins >= start || now_mins < stop
        }
    }

    pub fn is_now_within_schedule(&self) -> bool {
        let now = Local::now();
        let mins = (now.hour() as u16) * 60 + (now.minute() as u16);
        self.is_within_schedule(mins)
    }
}

/// Parameters submitted from the UI to create or edit a per-file schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileScheduleParams {
    pub start_hour: u8,
    pub start_minute: u8,
    pub repeat: ScheduleRepeat,
    pub stop_enabled: bool,
    pub stop_hour: u8,
    pub stop_minute: u8,
    pub on_complete_action: String,
}

impl Default for FileScheduleParams {
    fn default() -> Self {
        Self {
            start_hour: 2,
            start_minute: 0,
            repeat: ScheduleRepeat::Once,
            stop_enabled: true,
            stop_hour: 6,
            stop_minute: 0,
            on_complete_action: "none".to_string(),
        }
    }
}

fn make_local_dt(date: NaiveDate, time: NaiveTime) -> DateTime<Local> {
    let ndt = date.and_time(time);
    Local
        .from_local_datetime(&ndt)
        .earliest()
        .unwrap_or_else(|| Local.from_utc_datetime(&ndt))
}

/// Compute the next local `DateTime<Local>` strictly after `now` for `hour:minute:00`.
/// If `hour:minute` has already passed today (`<= now`), schedules it for tomorrow.
pub fn compute_next_occurrence_after(now: DateTime<Local>, hour: u8, minute: u8) -> DateTime<Local> {
    let h = hour.min(23) as u32;
    let m = minute.min(59) as u32;
    let target_time = NaiveTime::from_hms_opt(h, m, 0).unwrap_or(NaiveTime::MIN);
    let today = now.date_naive();
    let today_dt = make_local_dt(today, target_time);
    if today_dt > now {
        today_dt
    } else {
        let tomorrow = today.succ_opt().unwrap_or(today);
        make_local_dt(tomorrow, target_time)
    }
}

/// Events broadcast by the queue manager.
#[derive(Debug, Clone)]
pub enum QueueEvent {
    TaskAdded(String),
    StatusChanged { id: String, status: String },
    ScheduleUpdated { id: String },
    Progress { id: String, progress: DownloadProgress },
    TaskCompleted(String),
    TaskFailed { id: String, error: String },
    QueueFinished { action: String },
}

/// Download Queue Manager coordinating concurrency, rate-limits, and retries.
pub struct QueueManager {
    db: Database,
    active_tasks: Arc<Mutex<HashMap<String, CancellationToken>>>,
    global_limiter: TokenBucketRateLimiter,
    max_concurrent: Arc<Mutex<usize>>,
    scheduler: Arc<Mutex<SchedulerConfig>>,
    file_schedules: Arc<Mutex<HashMap<String, FileSchedule>>>,
    pending_file_post_action: Arc<Mutex<Option<String>>>,
    proxy_url: Arc<Mutex<Option<String>>>,
    shutting_down: Arc<AtomicBool>,
    event_tx: mpsc::Sender<QueueEvent>,
    /// Ids whose `process_download` future is still alive (including while it is winding down
    /// after a pause). A task is never restarted until its previous run has fully exited, so two
    /// runs can never write the same `.part` file or clobber each other's status.
    running: Arc<Mutex<HashSet<String>>>,
    /// Serialises user pause/resume requests so they are applied in click order.
    control_lock: Arc<Mutex<()>>,
    control_seq: AtomicU64,
    /// Latest control request sequence number per task id ("last click wins").
    latest_control: Arc<std::sync::Mutex<HashMap<String, u64>>>,
}

impl QueueManager {
    pub fn new(
        db: Database,
        max_concurrent: usize,
        global_speed_bps: u64,
        event_tx: mpsc::Sender<QueueEvent>,
    ) -> Self {
        Self {
            db,
            active_tasks: Arc::new(Mutex::new(HashMap::new())),
            global_limiter: TokenBucketRateLimiter::new(global_speed_bps),
            max_concurrent: Arc::new(Mutex::new(max_concurrent.clamp(1, 10))),
            scheduler: Arc::new(Mutex::new(SchedulerConfig::default())),
            file_schedules: Arc::new(Mutex::new(HashMap::new())),
            pending_file_post_action: Arc::new(Mutex::new(None)),
            proxy_url: Arc::new(Mutex::new(None)),
            shutting_down: Arc::new(AtomicBool::new(false)),
            event_tx,
            running: Arc::new(Mutex::new(HashSet::new())),
            control_lock: Arc::new(Mutex::new(())),
            control_seq: AtomicU64::new(0),
            latest_control: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    /// Access the SQLite database.
    pub fn db(&self) -> &Database {
        &self.db
    }

    /// Access the event sender.
    pub fn event_sender(&self) -> &mpsc::Sender<QueueEvent> {
        &self.event_tx
    }

    /// Update maximum concurrent downloads.
    pub async fn set_max_concurrent(&self, max: usize) {
        let mut m = self.max_concurrent.lock().await;
        *m = max.clamp(1, 10);
    }

    /// Update the download scheduler configuration.
    pub async fn set_scheduler_config(&self, cfg: SchedulerConfig) {
        let mut s = self.scheduler.lock().await;
        *s = cfg;
    }

    /// Read the current download scheduler configuration.
    pub async fn scheduler_config(&self) -> SchedulerConfig {
        self.scheduler.lock().await.clone()
    }

    /// Return a snapshot of all active per-file schedules.
    pub async fn file_schedules(&self) -> HashMap<String, FileSchedule> {
        self.file_schedules.lock().await.clone()
    }

    /// Return a single file's schedule if present.
    pub async fn get_file_schedule(&self, id: &str) -> Option<FileSchedule> {
        self.file_schedules.lock().await.get(id).cloned()
    }

    /// Create or update a per-file schedule using the current local clock.
    pub async fn schedule_download(&self, id: &str, params: FileScheduleParams) -> Result<FileSchedule> {
        self.schedule_download_at(id, params, Local::now()).await
    }

    /// Create or update a per-file schedule relative to `now`.
    /// Pauses the file immediately and schedules `next_start_at` for today (or tomorrow if already passed).
    pub async fn schedule_download_at(
        &self,
        id: &str,
        params: FileScheduleParams,
        now: DateTime<Local>,
    ) -> Result<FileSchedule> {
        let rec = self
            .db
            .get_download(id)
            .await?
            .ok_or_else(|| DownloadError::StateCorrupted(format!("Download {} not found", id)))?;
        if rec.status == "completed" {
            return Err(DownloadError::StateCorrupted(
                "Completed downloads cannot be scheduled".to_string(),
            ));
        }

        // Cancel active transfer if running and keep the file paused until start time.
        {
            let mut tasks = self.active_tasks.lock().await;
            if let Some(cancel) = tasks.remove(id) {
                cancel.cancel();
            }
        }
        if rec.status == "failed" {
            let _ = self.db.reset_retry_count(id).await;
        }
        if rec.status != "paused" {
            self.db.update_status(id, "paused", None).await?;
        }

        let start_h = params.start_hour.min(23);
        let start_m = params.start_minute.min(59);
        let stop_h = params.stop_hour.min(23);
        let stop_m = params.stop_minute.min(59);
        let next_start = compute_next_occurrence_after(now, start_h, start_m);

        let action = match params.on_complete_action.trim() {
            "exit" => "exit".to_string(),
            "shutdown" => "shutdown".to_string(),
            _ => "none".to_string(),
        };

        let sched = FileSchedule {
            download_id: id.to_string(),
            start_hour: start_h,
            start_minute: start_m,
            repeat: params.repeat,
            stop_enabled: params.stop_enabled,
            stop_hour: stop_h,
            stop_minute: stop_m,
            on_complete_action: action,
            next_start_at: Some(next_start.with_timezone(&Utc).to_rfc3339()),
            active_stop_at: None,
            is_active_window: false,
        };

        self.db.upsert_file_schedule(&sched).await?;
        self.file_schedules
            .lock()
            .await
            .insert(id.to_string(), sched.clone());

        let _ = self
            .event_tx
            .send(QueueEvent::ScheduleUpdated { id: id.to_string() })
            .await;
        let _ = self
            .event_tx
            .send(QueueEvent::StatusChanged {
                id: id.to_string(),
                status: "paused".to_string(),
            })
            .await;

        info!(
            "Scheduled download {} for {:02}:{:02} ({})",
            id,
            start_h,
            start_m,
            sched.repeat.as_str()
        );
        Ok(sched)
    }

    /// Cancel a file's schedule and return it to normal Paused status.
    pub async fn cancel_schedule(&self, id: &str) -> Result<()> {
        self.file_schedules.lock().await.remove(id);
        self.db.delete_file_schedule(id).await?;

        {
            let mut tasks = self.active_tasks.lock().await;
            if let Some(cancel) = tasks.remove(id) {
                cancel.cancel();
            }
        }

        if let Some(rec) = self.db.get_download(id).await? {
            if rec.status != "completed" {
                self.db.update_status(id, "paused", None).await?;
                let _ = self
                    .event_tx
                    .send(QueueEvent::StatusChanged {
                        id: id.to_string(),
                        status: "paused".to_string(),
                    })
                    .await;
            }
        }

        let _ = self
            .event_tx
            .send(QueueEvent::ScheduleUpdated { id: id.to_string() })
            .await;
        info!("Cancelled schedule for download {}", id);
        Ok(())
    }

    /// Request scheduling one or more files from the UI thread without blocking.
    pub fn request_schedule(self: &Arc<Self>, ids: Vec<String>, params: FileScheduleParams) {
        if ids.is_empty() {
            return;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let _guard = this.control_lock.lock().await;
            let now = Local::now();
            for id in ids {
                if !id.is_empty() {
                    let _ = this.schedule_download_at(&id, params.clone(), now).await;
                }
            }
        });
    }

    /// Request cancelling schedules for one or more files from the UI thread without blocking.
    pub fn request_cancel_schedule(self: &Arc<Self>, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let _guard = this.control_lock.lock().await;
            for id in ids {
                if !id.is_empty() {
                    let _ = this.cancel_schedule(&id).await;
                }
            }
        });
    }

    /// Reconcile persisted per-file schedules when the application opens.
    /// - Once: if the start time passed while the app was closed, run the file now.
    /// - Daily: if the start time passed while the app was closed, schedule for the next occurrence.
    pub async fn reconcile_schedules_on_startup_at(&self, now: DateTime<Local>) {
        let Ok(persisted) = self.db.list_file_schedules().await else {
            return;
        };
        let now_utc = now.with_timezone(&Utc);
        let mut new_map = HashMap::new();

        for mut sched in persisted {
            let id = sched.download_id.clone();
            let rec = match self.db.get_download(&id).await {
                Ok(Some(r)) if r.status != "completed" => r,
                _ => {
                    let _ = self.db.delete_file_schedule(&id).await;
                    continue;
                }
            };

            if !sched.is_active_window {
                let missed_start = sched
                    .next_start_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc) <= now_utc)
                    .unwrap_or(true);

                if missed_start {
                    match sched.repeat {
                        ScheduleRepeat::Once => {
                            sched.is_active_window = true;
                            sched.next_start_at = None;
                            sched.active_stop_at = if sched.stop_enabled {
                                Some(
                                    compute_next_occurrence_after(now, sched.stop_hour, sched.stop_minute)
                                        .with_timezone(&Utc)
                                        .to_rfc3339(),
                                )
                            } else {
                                None
                            };
                            let _ = self.db.upsert_file_schedule(&sched).await;
                            let _ = self.db.reset_retry_count(&id).await;
                            let _ = self.db.update_status(&id, "queued", None).await;
                            new_map.insert(id.clone(), sched);
                            let _ = self.event_tx.send(QueueEvent::ScheduleUpdated { id: id.clone() }).await;
                            let _ = self.event_tx.send(QueueEvent::StatusChanged {
                                id,
                                status: "queued".to_string(),
                            }).await;
                        }
                        ScheduleRepeat::Daily => {
                            let next_dt = compute_next_occurrence_after(now, sched.start_hour, sched.start_minute);
                            sched.next_start_at = Some(next_dt.with_timezone(&Utc).to_rfc3339());
                            sched.active_stop_at = None;
                            sched.is_active_window = false;
                            let _ = self.db.upsert_file_schedule(&sched).await;
                            if rec.status != "paused" {
                                let _ = self.db.update_status(&id, "paused", None).await;
                            }
                            new_map.insert(id.clone(), sched);
                            let _ = self.event_tx.send(QueueEvent::ScheduleUpdated { id: id.clone() }).await;
                            let _ = self.event_tx.send(QueueEvent::StatusChanged {
                                id,
                                status: "paused".to_string(),
                            }).await;
                        }
                    }
                } else {
                    if rec.status != "paused" {
                        let _ = self.db.update_status(&id, "paused", None).await;
                        let _ = self.event_tx.send(QueueEvent::StatusChanged {
                            id: id.clone(),
                            status: "paused".to_string(),
                        }).await;
                    }
                    new_map.insert(id, sched);
                }
            } else {
                let stop_passed = sched.stop_enabled
                    && sched
                        .active_stop_at
                        .as_deref()
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.with_timezone(&Utc) <= now_utc)
                        .unwrap_or(false);

                if stop_passed {
                    let _ = self.db.update_status(&id, "paused", None).await;
                    match sched.repeat {
                        ScheduleRepeat::Once => {
                            let _ = self.db.delete_file_schedule(&id).await;
                        }
                        ScheduleRepeat::Daily => {
                            sched.is_active_window = false;
                            sched.active_stop_at = None;
                            sched.next_start_at = Some(
                                compute_next_occurrence_after(now, sched.start_hour, sched.start_minute)
                                    .with_timezone(&Utc)
                                    .to_rfc3339(),
                            );
                            let _ = self.db.upsert_file_schedule(&sched).await;
                            new_map.insert(id.clone(), sched);
                        }
                    }
                    let _ = self.event_tx.send(QueueEvent::ScheduleUpdated { id: id.clone() }).await;
                    let _ = self.event_tx.send(QueueEvent::StatusChanged {
                        id,
                        status: "paused".to_string(),
                    }).await;
                } else {
                    if rec.status == "paused" {
                        let _ = self.db.update_status(&id, "queued", None).await;
                        let _ = self.event_tx.send(QueueEvent::StatusChanged {
                            id: id.clone(),
                            status: "queued".to_string(),
                        }).await;
                    }
                    new_map.insert(id, sched);
                }
            }
        }

        *self.file_schedules.lock().await = new_map;
    }

    /// Evaluate per-file start and stop transitions at `now`.
    pub async fn tick_file_schedules_at(&self, now: DateTime<Local>) {
        let now_utc = now.with_timezone(&Utc);
        let snapshot: Vec<(String, FileSchedule)> = self
            .file_schedules
            .lock()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        for (id, mut sched) in snapshot {
            if !sched.is_active_window {
                let due = sched
                    .next_start_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc) <= now_utc)
                    .unwrap_or(false);
                if !due {
                    continue;
                }

                match self.db.get_download(&id).await {
                    Ok(Some(r)) if r.status != "completed" => {}
                    _ => {
                        self.file_schedules.lock().await.remove(&id);
                        let _ = self.db.delete_file_schedule(&id).await;
                        let _ = self.event_tx.send(QueueEvent::ScheduleUpdated { id }).await;
                        continue;
                    }
                }

                sched.is_active_window = true;
                sched.next_start_at = None;
                sched.active_stop_at = if sched.stop_enabled {
                    Some(
                        compute_next_occurrence_after(now, sched.stop_hour, sched.stop_minute)
                            .with_timezone(&Utc)
                            .to_rfc3339(),
                    )
                } else {
                    None
                };
                let _ = self.db.upsert_file_schedule(&sched).await;
                self.file_schedules.lock().await.insert(id.clone(), sched);

                let _ = self.db.reset_retry_count(&id).await;
                let _ = self.db.update_status(&id, "queued", None).await;
                let _ = self.event_tx.send(QueueEvent::ScheduleUpdated { id: id.clone() }).await;
                let _ = self.event_tx.send(QueueEvent::StatusChanged {
                    id: id.clone(),
                    status: "queued".to_string(),
                }).await;
                info!("Per-file schedule started download {}", id);
            } else if sched.stop_enabled {
                let stop_due = sched
                    .active_stop_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc) <= now_utc)
                    .unwrap_or(false);
                if !stop_due {
                    continue;
                }

                {
                    let mut tasks = self.active_tasks.lock().await;
                    if let Some(cancel) = tasks.remove(&id) {
                        cancel.cancel();
                    }
                }

                if let Ok(Some(r)) = self.db.get_download(&id).await {
                    if r.status != "completed" {
                        let _ = self.db.update_status(&id, "paused", None).await;
                    }
                }

                match sched.repeat {
                    ScheduleRepeat::Once => {
                        self.file_schedules.lock().await.remove(&id);
                        let _ = self.db.delete_file_schedule(&id).await;
                    }
                    ScheduleRepeat::Daily => {
                        sched.is_active_window = false;
                        sched.active_stop_at = None;
                        sched.next_start_at = Some(
                            compute_next_occurrence_after(now, sched.start_hour, sched.start_minute)
                                .with_timezone(&Utc)
                                .to_rfc3339(),
                        );
                        let _ = self.db.upsert_file_schedule(&sched).await;
                        self.file_schedules.lock().await.insert(id.clone(), sched);
                    }
                }

                let _ = self.event_tx.send(QueueEvent::ScheduleUpdated { id: id.clone() }).await;
                let _ = self.event_tx.send(QueueEvent::StatusChanged {
                    id: id.clone(),
                    status: "paused".to_string(),
                }).await;
                info!("Per-file schedule paused download {} at stop time", id);
            }
        }
    }

    /// Start processing the queue by moving unscheduled paused tasks into the `"queued"` state.
    pub async fn start_queue(&self) -> Result<usize> {
        let paused = self.db.list_downloads(Some("paused")).await?;
        let mut count = 0usize;
        for rec in paused {
            let waiting_on_file_sched = self
                .file_schedules
                .lock()
                .await
                .get(&rec.id)
                .map(|fs| !fs.is_active_window)
                .unwrap_or(false);
            if waiting_on_file_sched {
                continue;
            }
            if self.resume(&rec.id).await.is_ok() {
                count += 1;
            }
        }
        info!("Queue started: moved {} paused download(s) to queued", count);
        Ok(count)
    }

    /// Stop processing the queue by pausing all downloading and queued tasks.
    pub async fn stop_queue(&self) -> Result<usize> {
        let all = self.db.list_downloads(None).await?;
        let mut count = 0usize;
        for rec in all {
            if rec.status == "downloading" || rec.status == "queued" {
                if self.pause(&rec.id).await.is_ok() {
                    count += 1;
                }
            }
        }
        info!("Queue stopped: paused {} active/queued download(s)", count);
        Ok(count)
    }

    /// Update global download speed limit in bytes/sec (0 = unlimited).
    pub async fn set_global_speed_limit(&self, bps: u64) {
        self.global_limiter.set_rate(bps).await;
    }

    /// Update the proxy URL used for future downloads (`None` or empty clears it).
    pub async fn set_proxy(&self, proxy: Option<String>) {
        let mut guard = self.proxy_url.lock().await;
        *guard = proxy.and_then(|s| {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() { None } else { Some(trimmed) }
        });
    }

    /// Recover any tasks left in `'downloading'` state after an unexpected crash or upgrade.
    pub async fn recover_interrupted_downloads(&self) -> Result<usize> {
        let count = self.db.recover_interrupted_downloads().await?;
        if count > 0 {
            info!("Recovered {} interrupted download(s) back to queued state", count);
        }
        Ok(count)
    }

    /// Gracefully cancel active downloads (preserving them as `'queued'` for auto-resume on next launch)
    /// and checkpoint SQLite WAL before process exit.
    pub async fn shutdown_and_save(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let tokens: Vec<CancellationToken> = {
            let tasks = self.active_tasks.lock().await;
            tasks.values().cloned().collect()
        };
        for tok in tokens {
            tok.cancel();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if self.active_tasks.lock().await.is_empty() {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        let _ = self.db.recover_interrupted_downloads().await;
        let _ = self.db.flush_wal().await;
    }

    /// Build a new DownloadRecord from options.
    fn build_record(
        &self,
        options: &DownloadOptions,
        category: Option<Category>,
        max_speed_bps: u64,
        status: &str,
    ) -> Result<DownloadRecord> {
        let is_torrent = crate::torrent::is_torrent_url(&options.url);

        let (mut filename, target_path) = if is_torrent {
            let t_name = crate::torrent::extract_torrent_name(&options.url);
            match &options.output_path {
                Some(p) if !p.is_dir() && p.file_name().is_some() => {
                    let fname = p.file_name().unwrap().to_string_lossy().to_string();
                    let f = if !fname.trim().is_empty() {
                        sanitize_filename(&fname)
                    } else {
                        t_name
                    };
                    let sanitized_path = p.parent().unwrap_or(Path::new(".")).join(&f);
                    (f, sanitized_path)
                }
                Some(p) => {
                    let full = p.join(&t_name);
                    (t_name, full)
                }
                None => {
                    let cat = category.unwrap_or_else(|| Category::detect_from_filename(&t_name));
                    let full = cat.default_dir().join(&t_name);
                    (t_name, full)
                }
            }
        } else {
            let parsed_url = validate_http_url(&options.url)?;
            match &options.output_path {
                Some(p) if !p.is_dir() && p.file_name().is_some() => {
                    let fname = p.file_name().unwrap().to_string_lossy().to_string();
                    let f = if !fname.trim().is_empty() {
                        sanitize_filename(&fname)
                    } else {
                        extract_filename(&options.headers, &parsed_url)
                    };
                    let sanitized_path = p.parent().unwrap_or(Path::new(".")).join(&f);
                    (f, sanitized_path)
                }
                Some(p) => {
                    let f = extract_filename(&options.headers, &parsed_url);
                    let full = p.join(&f);
                    (f, full)
                }
                None => {
                    let f = extract_filename(&options.headers, &parsed_url);
                    let cat = category.unwrap_or_else(|| Category::detect_from_filename(&f));
                    let full = cat.default_dir().join(&f);
                    (f, full)
                }
            }
        };

        if crate::youtube::is_streaming_site(&options.url)
            && (filename == "watch" || !filename.contains('.'))
        {
            if let Ok(parsed_url) = validate_http_url(&options.url) {
                filename = crate::probe::resolve_filename_with_title(&options.headers, &parsed_url, None);
            } else {
                filename = "download.mp4".to_string();
            }
        }

        let cat = category.unwrap_or_else(|| Category::detect_from_filename(&filename));
        let final_target_path = if target_path.file_name().map(|n| n.to_string_lossy()) == Some(filename.as_str().into()) {
            target_path
        } else {
            target_path.parent().unwrap_or(Path::new(".")).join(&filename)
        };

        let mut part_os = final_target_path.as_os_str().to_os_string();
        part_os.push(".cosmo.part");
        let part_path = PathBuf::from(part_os);

        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();

        Ok(DownloadRecord {
            id,
            url: options.url.clone(),
            filename,
            target_path: final_target_path.to_string_lossy().to_string(),
            part_path: part_path.to_string_lossy().to_string(),
            category: cat.name().to_string(),
            total_size: None,
            downloaded_bytes: 0,
            status: status.to_string(),
            num_segments: options.num_segments,
            expected_sha256: options.expected_sha256.clone(),
            custom_headers: options.custom_headers.clone(),
            user_agent: options.user_agent.clone(),
            referer: options.referer.clone(),
            cookie: options.cookie.clone(),
            max_speed_bps,
            retry_count: 0,
            max_retries: 5,
            error_message: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    /// Add a new download task to the queue.
    pub async fn add_download(
        &self,
        options: DownloadOptions,
        category: Option<Category>,
        max_speed_bps: u64,
    ) -> Result<String> {
        let record = self.build_record(&options, category, max_speed_bps, "queued")?;
        let id = record.id.clone();
        self.db.insert_download(&record).await?;
        let _ = self.event_tx.send(QueueEvent::TaskAdded(id.clone())).await;

        info!("Added download task {} [{}] to queue", id, record.filename);
        Ok(id)
    }

    /// Start a download immediately if a concurrency slot is available (and within schedule),
    /// otherwise enqueue it in `"queued"` state so the worker starts it as soon as a slot opens.
    pub async fn start_download_immediately(
        self: &Arc<Self>,
        options: DownloadOptions,
        category: Option<Category>,
        max_speed_bps: u64,
    ) -> Result<String> {
        let max_c = *self.max_concurrent.lock().await;
        let within_sched = self.scheduler.lock().await.is_now_within_schedule();
        let task_cancel = CancellationToken::new();

        let (record, started_now) = {
            let mut tasks = self.active_tasks.lock().await;
            let can_start_now = within_sched && tasks.len() < max_c;
            let initial_status = if can_start_now { "downloading" } else { "queued" };
            let record = self.build_record(&options, category, max_speed_bps, initial_status)?;
            self.db.insert_download(&record).await?;
            if can_start_now {
                tasks.insert(record.id.clone(), task_cancel.clone());
                self.running.lock().await.insert(record.id.clone());
            }
            (record, can_start_now)
        };

        let id = record.id.clone();
        let fname = record.filename.clone();
        if started_now {
            let _ = self.event_tx.send(QueueEvent::StatusChanged {
                id: id.clone(),
                status: "downloading".to_string(),
            }).await;
            crate::log_event(&format!("QUEUE: task {} [{}] start_download_immediately url='{}'", id, fname, crate::probe::redact_url_for_log(&record.url)));
            let self_clone = Arc::clone(self);
            tokio::spawn(async move {
                self_clone.process_download(record, task_cancel).await;
            });
            info!("Started download task {} [{}] immediately", id, fname);
        } else {
            let _ = self.event_tx.send(QueueEvent::TaskAdded(id.clone())).await;
            let _ = self.event_tx.send(QueueEvent::StatusChanged {
                id: id.clone(),
                status: "queued".to_string(),
            }).await;
            crate::log_event(&format!("QUEUE: task {} [{}] queued (slots full or outside schedule)", id, fname));
            info!("Queued download task {} [{}] (max_concurrent={} or scheduler)", id, fname, max_c);
        }
        Ok(id)
    }

    /// Pause an active or queued download.
    pub async fn pause(&self, id: &str) -> Result<()> {
        let mut tasks = self.active_tasks.lock().await;
        if let Some(cancel) = tasks.remove(id) {
            cancel.cancel();
        }
        drop(tasks);

        // If a scheduled file was in its active window and manually paused, end this run's window.
        let mut sched_changed = false;
        {
            let mut fs_map = self.file_schedules.lock().await;
            if let Some(sched) = fs_map.get_mut(id) {
                if sched.is_active_window {
                    sched_changed = true;
                    match sched.repeat {
                        ScheduleRepeat::Once => {
                            fs_map.remove(id);
                            let _ = self.db.delete_file_schedule(id).await;
                        }
                        ScheduleRepeat::Daily => {
                            let now = Local::now();
                            sched.is_active_window = false;
                            sched.active_stop_at = None;
                            sched.next_start_at = Some(
                                compute_next_occurrence_after(now, sched.start_hour, sched.start_minute)
                                    .with_timezone(&Utc)
                                    .to_rfc3339(),
                            );
                            let _ = self.db.upsert_file_schedule(sched).await;
                        }
                    }
                }
            }
        }
        if sched_changed {
            let _ = self
                .event_tx
                .send(QueueEvent::ScheduleUpdated { id: id.to_string() })
                .await;
        }

        if let Ok(Some(rec)) = self.db.get_download(id).await {
            if rec.status == "completed" || rec.status == "paused" {
                return Ok(());
            }
        }
        self.db.update_status(id, "paused", None).await?;
        let _ = self.event_tx.send(QueueEvent::StatusChanged {
            id: id.to_string(),
            status: "paused".to_string(),
        }).await;
        info!("Paused download task {}", id);
        crate::log_event(&format!("QUEUE: task {} paused", id));
        Ok(())
    }

    /// Resume a paused or failed download.
    pub async fn resume(&self, id: &str) -> Result<()> {
        // Hold the task map lock so this is serialised with `pause()` and the queue worker.
        let tasks = self.active_tasks.lock().await;
        if tasks.contains_key(id) {
            // Already actively downloading (not paused) - nothing to do.
            return Ok(());
        }
        if let Ok(Some(rec)) = self.db.get_download(id).await {
            if rec.status == "completed" || rec.status == "queued" || rec.status == "downloading" {
                return Ok(());
            }
        }
        self.db.reset_retry_count(id).await?;
        self.db.update_status(id, "queued", None).await?;
        drop(tasks);

        // If the file had a pending schedule, mark its window active so manual Resume runs immediately
        // even if the global scheduler is outside hours.
        let mut sched_changed = false;
        {
            let mut fs_map = self.file_schedules.lock().await;
            if let Some(sched) = fs_map.get_mut(id) {
                if !sched.is_active_window {
                    let now = Local::now();
                    sched.is_active_window = true;
                    sched.next_start_at = None;
                    sched.active_stop_at = if sched.stop_enabled {
                        Some(
                            compute_next_occurrence_after(now, sched.stop_hour, sched.stop_minute)
                                .with_timezone(&Utc)
                                .to_rfc3339(),
                        )
                    } else {
                        None
                    };
                    let _ = self.db.upsert_file_schedule(sched).await;
                    sched_changed = true;
                }
            }
        }
        if sched_changed {
            let _ = self
                .event_tx
                .send(QueueEvent::ScheduleUpdated { id: id.to_string() })
                .await;
        }

        let _ = self.event_tx.send(QueueEvent::StatusChanged {
            id: id.to_string(),
            status: "queued".to_string(),
        }).await;
        info!("Resumed download task {}", id);
        crate::log_event(&format!("QUEUE: task {} resumed", id));
        Ok(())
    }

    /// Request a pause from the UI. Returns immediately; requests for the same task are applied
    /// strictly in call order and a newer request supersedes any older one still pending, so rapid
    /// Pause/Resume clicks always end in the state of the last click.
    pub fn request_pause(self: &Arc<Self>, id: &str) {
        self.request_control(id, true);
    }

    /// Request a resume from the UI. See [`QueueManager::request_pause`].
    pub fn request_resume(self: &Arc<Self>, id: &str) {
        self.request_control(id, false);
    }

    fn request_control(self: &Arc<Self>, id: &str, pause: bool) {
        if id.is_empty() {
            return;
        }
        let seq = self.control_seq.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut m) = self.latest_control.lock() {
            m.insert(id.to_string(), seq);
        }
        let this = Arc::clone(self);
        let id = id.to_string();
        tokio::spawn(async move {
            let _guard = this.control_lock.lock().await;
            let is_latest = this
                .latest_control
                .lock()
                .map(|m| m.get(&id).copied() == Some(seq))
                .unwrap_or(true);
            if !is_latest {
                return; // superseded by a newer click
            }
            let _ = if pause { this.pause(&id).await } else { this.resume(&id).await };
            if let Ok(mut m) = this.latest_control.lock() {
                if m.get(&id).copied() == Some(seq) {
                    m.remove(&id);
                }
            }
        });
    }

    /// Cancel and delete a download task.
    pub async fn remove(&self, id: &str, delete_files: bool) -> Result<()> {
        let _ = self.pause(id).await;

        // Wait briefly for an active download task to exit and release Windows file handles
        // before attempting to delete `.part` or target files from disk.
        if delete_files {
            let deadline = std::time::Instant::now() + Duration::from_millis(1500);
            while std::time::Instant::now() < deadline {
                if !self.running.lock().await.contains(id) {
                    break;
                }
                sleep(Duration::from_millis(30)).await;
            }
        }

        if let Some(rec) = self.db.get_download(id).await? {
            if delete_files {
                let part = PathBuf::from(&rec.part_path);
                let target = PathBuf::from(&rec.target_path);
                let state_file = crate::state::DownloadState::state_file_path(&part);

                if part.exists() {
                    let _ = tokio::fs::remove_file(part).await;
                }
                if state_file.exists() {
                    let _ = tokio::fs::remove_file(state_file).await;
                }
                if target.exists() {
                    let _ = tokio::fs::remove_file(target).await;
                }
            }
        }

        self.file_schedules.lock().await.remove(id);
        self.db.delete_download(id).await?;
        let _ = self.event_tx.send(QueueEvent::ScheduleUpdated {
            id: id.to_string(),
        }).await;
        let _ = self.event_tx.send(QueueEvent::StatusChanged {
            id: id.to_string(),
            status: "deleted".to_string(),
        }).await;
        info!("Deleted download task {}", id);
        Ok(())
    }

    /// Run the queue processing loop in the background.
    pub async fn run_queue_worker(self: Arc<Self>, cancel_token: CancellationToken) {
        info!("Download queue worker started");
        let _ = self.recover_interrupted_downloads().await;
        self.reconcile_schedules_on_startup_at(Local::now()).await;
        let mut had_unscheduled_work = false;

        while !cancel_token.is_cancelled() && !self.shutting_down.load(Ordering::SeqCst) {
            self.tick_file_schedules_at(Local::now()).await;

            let sched = self.scheduler.lock().await.clone();
            let within_sched = sched.is_now_within_schedule();

            if sched.enabled && !within_sched && sched.stop_enabled {
                // Outside global scheduled window: pause unscheduled active downloads back into "queued".
                // Files with a per-file schedule are governed by their own schedule ("per-file schedule wins").
                let to_pause: Vec<(String, CancellationToken)> = {
                    let fs_map = self.file_schedules.lock().await;
                    let mut tasks = self.active_tasks.lock().await;
                    let unsched_ids: Vec<String> = tasks
                        .keys()
                        .filter(|id| !fs_map.contains_key(*id))
                        .cloned()
                        .collect();
                    let mut out = Vec::with_capacity(unsched_ids.len());
                    for id in unsched_ids {
                        if let Some(tok) = tasks.remove(&id) {
                            out.push((id, tok));
                        }
                    }
                    out
                };
                for (id, tok) in to_pause {
                    tok.cancel();
                    let _ = self.db.update_status(&id, "queued", None).await;
                    let _ = self.event_tx.send(QueueEvent::StatusChanged {
                        id,
                        status: "queued".to_string(),
                    }).await;
                }
            }

            let max_c = *self.max_concurrent.lock().await;
            let current_active = self.active_tasks.lock().await.len();

            if current_active < max_c {
                let available_slots = max_c - current_active;
                if let Ok(queued) = self.db.list_downloads(Some("queued")).await {
                    let mut started = 0usize;
                    for record in queued.into_iter() {
                        if started >= available_slots {
                            break;
                        }
                        let file_sched_active = self
                            .file_schedules
                            .lock()
                            .await
                            .get(&record.id)
                            .map(|fs| fs.is_active_window);
                        let can_run = match file_sched_active {
                            Some(active_win) => active_win,
                            None => !sched.enabled || within_sched,
                        };
                        if !can_run {
                            continue;
                        }

                        let self_clone = Arc::clone(&self);
                        let record_id = record.id.clone();
                        let task_cancel = CancellationToken::new();

                        {
                            let mut tasks = self_clone.active_tasks.lock().await;
                            let mut running = self_clone.running.lock().await;
                            // Previous run (e.g. just paused) still shutting down: wait for it.
                            if running.contains(&record_id) || tasks.contains_key(&record_id) {
                                continue;
                            }
                            // Re-check under the lock: the user may have paused it meanwhile.
                            match self_clone.db.get_download(&record_id).await {
                                Ok(Some(r)) if r.status == "queued" => {}
                                _ => continue,
                            }
                            tasks.insert(record_id.clone(), task_cancel.clone());
                            running.insert(record_id.clone());
                            let _ = self_clone.db.update_status(&record_id, "downloading", None).await;
                        }
                        started += 1;

                        let _ = self_clone.event_tx.send(QueueEvent::StatusChanged {
                            id: record_id.clone(),
                            status: "downloading".to_string(),
                        }).await;

                        tokio::spawn(async move {
                            self_clone.process_download(record, task_cancel).await;
                        });
                    }
                }
            }

            // Detect completion for per-file and global post-queue actions (exit / shutdown)
            let (active_now, any_unscheduled_active) = {
                let tasks = self.active_tasks.lock().await;
                let fs_map = self.file_schedules.lock().await;
                let any_unsched = tasks.keys().any(|id| !fs_map.contains_key(id));
                (!tasks.is_empty(), any_unsched)
            };
            if any_unscheduled_active {
                had_unscheduled_work = true;
            }

            let queued_records = self
                .db
                .list_downloads(Some("queued"))
                .await
                .unwrap_or_default();
            let (runnable_queued_now, unscheduled_queued_now) = {
                let fs_map = self.file_schedules.lock().await;
                let mut runnable = false;
                let mut unsched = false;
                for r in &queued_records {
                    match fs_map.get(&r.id) {
                        Some(fs) => {
                            if fs.is_active_window {
                                runnable = true;
                            }
                        }
                        None => {
                            unsched = true;
                            if !sched.enabled || within_sched {
                                runnable = true;
                            }
                        }
                    }
                }
                (runnable, unsched)
            };

            if !active_now && !runnable_queued_now {
                if let Some(file_action) = self.pending_file_post_action.lock().await.take() {
                    had_unscheduled_work = false;
                    if !file_action.is_empty() && file_action != "none" {
                        let _ = self
                            .event_tx
                            .send(QueueEvent::QueueFinished { action: file_action })
                            .await;
                    }
                } else if had_unscheduled_work && !unscheduled_queued_now {
                    had_unscheduled_work = false;
                    let action = sched.on_complete_action.trim().to_string();
                    if !action.is_empty() && action != "none" {
                        let _ = self.event_tx.send(QueueEvent::QueueFinished { action }).await;
                    }
                }
            }

            sleep(Duration::from_millis(500)).await;
        }

        info!("Download queue worker stopped");
    }

    /// Execute a single download with retries and rate limiting.
    async fn process_download(self: Arc<Self>, record: DownloadRecord, cancel_token: CancellationToken) {
        let task_id = record.id.clone();
        Arc::clone(&self).process_download_inner(record, cancel_token).await;
        self.running.lock().await.remove(&task_id);
    }

    async fn process_download_inner(self: Arc<Self>, record: DownloadRecord, cancel_token: CancellationToken) {
        let task_id = record.id.clone();
        let options = DownloadOptions {
            url: record.url.clone(),
            output_path: Some(PathBuf::from(&record.target_path)),
            num_segments: record.num_segments,
            headers: HeaderMap::new(),
            user_agent: record.user_agent.clone(),
            referer: record.referer.clone(),
            cookie: record.cookie.clone(),
            expected_sha256: record.expected_sha256.clone(),
            custom_headers: record.custom_headers.clone(),
            resume: true,
        };

        let limiter = self.global_limiter.clone();
        let per_task_limiter = if record.max_speed_bps > 0 {
            Some(TokenBucketRateLimiter::new(record.max_speed_bps))
        } else {
            None
        };
        let proxy_url = self.proxy_url.lock().await.clone();

        let (prog_tx, mut prog_rx) = mpsc::channel::<DownloadProgress>(64);
        let id_for_prog = task_id.clone();
        let event_tx = self.event_tx.clone();
        let db = self.db.clone();

        // Forward progress updates
        let prog_handle = tokio::spawn(async move {
            let mut last_save = std::time::Instant::now();
            let mut last_prog: Option<DownloadProgress> = None;
            let mut saved_bytes: u64 = 0;
            while let Some(prog) = prog_rx.recv().await {
                if last_save.elapsed() >= Duration::from_millis(1000) {
                    let _ = db.update_progress(&id_for_prog, prog.downloaded_bytes, prog.total_bytes).await;
                    saved_bytes = prog.downloaded_bytes;
                    last_save = std::time::Instant::now();
                }
                last_prog = Some(prog.clone());

                let _ = event_tx.send(QueueEvent::Progress {
                    id: id_for_prog.clone(),
                    progress: prog,
                }).await;
            }
            // Flush final progress snapshot so fast or paused downloads persist their latest bytes
            if let Some(prog) = last_prog {
                if prog.downloaded_bytes != saved_bytes || prog.total_bytes.is_some() {
                    let _ = db.update_progress(&id_for_prog, prog.downloaded_bytes, prog.total_bytes).await;
                }
            }
        });

        let is_torrent = crate::torrent::is_torrent_url(&record.url);
        let is_stream = !is_torrent && (
            crate::youtube::is_streaming_site(&record.url)
            || record.custom_headers.as_ref().map(|s| {
                let low = s.trim().to_ascii_lowercase();
                low == "best"
                    || low == "audio"
                    || low.starts_with("audio:")
                    || low.ends_with('p')
                    || low.contains('|')
            }).unwrap_or(false)
        );
        let ytdlp_bin = if is_stream { crate::youtube::find_ytdlp_binary() } else { None };

        let result = if is_torrent {
            crate::torrent::download_torrent(
                &record.url,
                Path::new(&record.target_path),
                prog_tx,
                cancel_token.clone(),
            )
            .await
            .map(|_| PathBuf::from(&record.target_path))
        } else if let Some(bin) = ytdlp_bin {
            let format_selector = record.custom_headers.as_deref();
            crate::youtube::download_streaming_video_with_options(
                &bin,
                &record.url,
                Path::new(&record.target_path),
                cancel_token.clone(),
                prog_tx,
                format_selector,
                record.cookie.as_deref(),
                record.referer.as_deref(),
                record.user_agent.as_deref(),
                record.downloaded_bytes,
                record.total_size,
                crate::youtube::StallConfig::default(),
            ).await
        } else {
            let mut downloader = Downloader::new(options, cancel_token.clone())
                .with_rate_limiter(limiter);
            if let Some(tl) = per_task_limiter {
                downloader = downloader.with_task_rate_limiter(tl);
            }
            match downloader.with_proxy(proxy_url.as_deref()) {
                Ok(configured) => configured.start(prog_tx).await,
                Err(e) => Err(e),
            }
        };

        let _ = prog_handle.await;

        // Any error that surfaces after the user paused is just a side-effect of the cancel.
        let result = match result {
            Err(e) if cancel_token.is_cancelled() && !matches!(e, DownloadError::Cancelled) => {
                Err(DownloadError::Cancelled)
            }
            r => r,
        };

        // Remove from active tasks
        {
            let mut tasks = self.active_tasks.lock().await;
            tasks.remove(&task_id);
        }

        match result {
            Ok(actual_path) => {
                let actual_path_str = actual_path.to_string_lossy().to_string();
                if !actual_path_str.is_empty() && actual_path_str != record.target_path {
                    let _ = self.db.update_target_path(&task_id, &actual_path_str).await;
                }
                if let Ok(meta) = tokio::fs::metadata(&actual_path).await {
                    let final_len = meta.len();
                    let _ = self.db.update_progress(&task_id, final_len, Some(final_len)).await;
                }
                let _ = self.db.update_status(&task_id, "completed", None).await;

                // Remove any per-file schedule upon completion and record its post-finish action.
                let finished_sched = self.file_schedules.lock().await.remove(&task_id);
                let _ = self.db.delete_file_schedule(&task_id).await;
                if let Some(fs) = finished_sched {
                    let act = fs.on_complete_action.trim().to_string();
                    if act == "exit" || act == "shutdown" {
                        let mut pending = self.pending_file_post_action.lock().await;
                        if pending.as_deref() != Some("shutdown") {
                            *pending = Some(act);
                        }
                    }
                    let _ = self
                        .event_tx
                        .send(QueueEvent::ScheduleUpdated { id: task_id.clone() })
                        .await;
                }

                let _ = self.event_tx.send(QueueEvent::TaskCompleted(task_id.clone())).await;
                info!("Queue download {} completed successfully", task_id);
                crate::log_event(&format!("QUEUE: task {} completed successfully: target='{}'", task_id, actual_path_str));
            }
            Err(DownloadError::Cancelled) => {
                let next_status = if self.shutting_down.load(Ordering::SeqCst) {
                    "queued"
                } else {
                    // `pause()` already persisted "paused". If the user resumed in the meantime the
                    // status is now "queued" and must not be clobbered back to "paused".
                    let cur = self.db.get_download(&task_id).await.ok().flatten().map(|r| r.status);
                    if cur.as_deref() != Some("downloading") {
                        info!("Queue download {} run stopped (status now {:?})", task_id, cur);
                        return;
                    }
                    "paused"
                };
                let _ = self.db.update_status(&task_id, next_status, None).await;
                let _ = self.event_tx.send(QueueEvent::StatusChanged {
                    id: task_id.clone(),
                    status: next_status.to_string(),
                }).await;
                info!("Queue download {} {}", task_id, next_status);
                crate::log_event(&format!("QUEUE: task {} status changed to {}", task_id, next_status));
            }
            Err(e) => {
                if self.shutting_down.load(Ordering::SeqCst) {
                    let _ = self.db.update_status(&task_id, "queued", None).await;
                    return;
                }
                let err_msg = e.to_string();
                warn!("Queue download {} encountered error: {}", task_id, err_msg);
                crate::log_event(&format!("QUEUE: task {} error: {}", task_id, err_msg));

                let non_retryable = matches!(
                    &e,
                    DownloadError::InvalidUrl(_)
                        | DownloadError::ChecksumMismatch { .. }
                        | DownloadError::ServerFailed { status: 400 | 401 | 403 | 404 | 410 | 451, .. }
                ) || err_msg.contains("Insufficient disk space")
                    || is_stream
                    || err_msg.contains("403")
                    || err_msg.contains("Forbidden");

                // Exponential backoff retry logic for transient errors
                if !non_retryable && record.retry_count < record.max_retries {
                    let next_retry = self.db.increment_retry(&task_id, &err_msg).await.unwrap_or(record.retry_count + 1);
                    let backoff_secs = (2u64.pow(next_retry.min(5))).min(30);
                    info!(
                        "Scheduling retry {}/{} for task {} in {} seconds",
                        next_retry, record.max_retries, task_id, backoff_secs
                    );

                    let self_clone = Arc::clone(&self);
                    let retry_id = task_id.clone();
                    tokio::spawn(async move {
                        sleep(Duration::from_secs(backoff_secs)).await;
                        let still_active = matches!(
                            self_clone.db.get_download(&retry_id).await,
                            Ok(Some(ref r)) if r.status == "downloading"
                        );
                        if still_active && !self_clone.shutting_down.load(Ordering::SeqCst) {
                            let _ = self_clone.db.update_status(&retry_id, "queued", None).await;
                            let _ = self_clone.event_tx.send(QueueEvent::StatusChanged {
                                id: retry_id,
                                status: "queued".to_string(),
                            }).await;
                        }
                    });
                } else {
                    let _ = self.db.update_status(&task_id, "failed", Some(&err_msg)).await;
                    let mut sched_changed = false;
                    {
                        let mut fs_map = self.file_schedules.lock().await;
                        if let Some(sched) = fs_map.get_mut(&task_id) {
                            if sched.is_active_window {
                                sched_changed = true;
                                match sched.repeat {
                                    ScheduleRepeat::Once => {
                                        fs_map.remove(&task_id);
                                        let _ = self.db.delete_file_schedule(&task_id).await;
                                    }
                                    ScheduleRepeat::Daily => {
                                        let now = Local::now();
                                        sched.is_active_window = false;
                                        sched.active_stop_at = None;
                                        sched.next_start_at = Some(
                                            compute_next_occurrence_after(
                                                now,
                                                sched.start_hour,
                                                sched.start_minute,
                                            )
                                            .with_timezone(&Utc)
                                            .to_rfc3339(),
                                        );
                                        let _ = self.db.upsert_file_schedule(sched).await;
                                    }
                                }
                            }
                        }
                    }
                    if sched_changed {
                        let _ = self
                            .event_tx
                            .send(QueueEvent::ScheduleUpdated { id: task_id.clone() })
                            .await;
                    }
                    let _ = self.event_tx.send(QueueEvent::TaskFailed {
                        id: task_id.clone(),
                        error: err_msg,
                    }).await;
                    error!("Download {} failed: retries={}/{}", task_id, record.retry_count, record.max_retries);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_queue_add_and_pause() {
        let db = Database::open_in_memory().unwrap();
        let (tx, mut rx) = mpsc::channel(32);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });

        let queue = Arc::new(QueueManager::new(db, 2, 0, tx));

        let opt = DownloadOptions {
            url: "https://example.com/song.mp3".to_string(),
            ..Default::default()
        };

        let id = queue.add_download(opt, None, 0).await.unwrap();
        let rec = queue.db().get_download(&id).await.unwrap().unwrap();
        assert_eq!(rec.status, "queued");
        assert_eq!(rec.category, "Music");

        queue.pause(&id).await.unwrap();
        let paused_rec = queue.db().get_download(&id).await.unwrap().unwrap();
        assert_eq!(paused_rec.status, "paused");

        queue.resume(&id).await.unwrap();
        let resumed_rec = queue.db().get_download(&id).await.unwrap().unwrap();
        assert_eq!(resumed_rec.status, "queued");
    }

    #[tokio::test]
    async fn test_queue_add_magnet() {
        let db = Database::open_in_memory().unwrap();
        let (tx, mut rx) = mpsc::channel(32);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });

        let queue = Arc::new(QueueManager::new(db, 2, 0, tx));

        let opt = DownloadOptions {
            url: "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335380dc1f74c26&dn=ArchLinux_2026.iso".to_string(),
            ..Default::default()
        };

        let id = queue.add_download(opt, None, 0).await.unwrap();
        let rec = queue.db().get_download(&id).await.unwrap().unwrap();
        assert_eq!(rec.status, "queued");
        assert_eq!(rec.filename, "ArchLinux_2026.iso");
        assert_eq!(rec.category, "Compressed");
    }
}
