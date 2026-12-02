use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::downloader::{DownloadProgress, DownloadStatus, StreamPhase};
use crate::error::{DownloadError, Result};
use crate::probe::redact_url_for_log;

/// Known social media and video streaming domains handled via yt-dlp.
const STREAMING_SITE_DOMAINS: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "facebook.com",
    "fb.watch",
    "fb.com",
    "instagram.com",
    "threads.net",
    "threads.com",
    "tiktok.com",
    "twitter.com",
    "x.com",
    "vimeo.com",
    "reddit.com",
    "v.redd.it",
    "dailymotion.com",
    "dai.ly",
    "twitch.tv",
    "bilibili.com",
    "b23.tv",
    "pinterest.com",
    "pin.it",
    "linkedin.com",
    "snapchat.com",
    "rumble.com",
    "kick.com",
    "soundcloud.com",
    "vk.com",
    "vkvideo.ru",
    "ok.ru",
    "streamable.com",
    "loom.com",
    "ted.com",
];

/// Detect whether a URL is from a known video streaming platform (YouTube, Facebook, Vimeo, TikTok, etc.)
/// or points to a streaming manifest / segment (.m3u8, .mpd, blob).
pub fn is_streaming_site(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.contains("manifest.webmanifest") {
        return false;
    }
    if let Ok(parsed) = url::Url::parse(url.trim()) {
        if let Some(host) = parsed.host_str() {
            let host_low = host.to_ascii_lowercase();
            if STREAMING_SITE_DOMAINS
                .iter()
                .any(|d| host_low == *d || host_low.ends_with(&format!(".{}", d)))
            {
                return true;
            }
        }
    }
    lower.contains(".m3u8")
        || lower.contains(".mpd")
        || lower.contains("/manifest")
        || lower.contains("/hls/")
        || lower.contains("/dash/")
}

/// Detect whether a URL is specifically a YouTube video.
pub fn is_youtube_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.contains("manifest.webmanifest") {
        return false;
    }
    lower.contains("youtube.com/") || lower.contains("youtu.be/")
}

/// Normalizes streaming URLs: if the URL has a "v" query parameter, keeps only the single
/// video by dropping playlist parameters (list, start_radio, index).
/// Real playlist URLs (e.g. /playlist?list=...) without a "v" parameter are kept intact.
pub fn normalize_streaming_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        let has_v = parsed.query_pairs().any(|(k, _)| k == "v");
        if has_v {
            let filtered: Vec<(String, String)> = parsed
                .query_pairs()
                .filter(|(k, _)| k != "list" && k != "start_radio" && k != "index")
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            parsed.set_query(None);
            if !filtered.is_empty() {
                let mut query = String::new();
                for (i, (k, v)) in filtered.iter().enumerate() {
                    if i > 0 {
                        query.push('&');
                    }
                    query.push_str(k);
                    query.push('=');
                    query.push_str(v);
                }
                parsed.set_query(Some(&query));
            }
            return parsed.to_string();
        }
    }
    trimmed.to_string()
}

/// Normalizes a URL into a deduplication key.
/// - For YouTube: extracts video ID (from "v" query param, youtu.be path, /shorts/, /embed/)
///   and ignores list, start_radio, index, t, si, feature, and any other tracking parameters.
///   Returns e.g. "youtube:<video_id>".
/// - For other sites: lowercases host/scheme, removes fragment (#...), and strips
///   known tracking query parameters (utm_*, fbclid, gclid, msclkid, si, ref, feature, etc.).
/// - If invalid or empty: returns trimmed string.
pub fn normalize_url_key(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();

        // 1. YouTube normalization
        if host == "youtube.com" || host.ends_with(".youtube.com") || host == "youtu.be" {
            // Check for ?v=...
            if let Some((_, vid)) = parsed.query_pairs().find(|(k, _)| k == "v") {
                if !vid.trim().is_empty() {
                    return format!("youtube:{}", vid.trim());
                }
            }

            // Check for youtu.be/<video_id>
            if host == "youtu.be" {
                let path = parsed.path().trim_start_matches('/');
                let vid = path.split('/').next().unwrap_or("");
                if !vid.is_empty() {
                    return format!("youtube:{}", vid);
                }
            }

            // Check for /shorts/<video_id>, /embed/<video_id>, /v/<video_id>, /live/<video_id>
            let path = parsed.path();
            for prefix in &["/shorts/", "/embed/", "/v/", "/live/"] {
                if path.starts_with(prefix) {
                    let vid = path.trim_start_matches(prefix).split('/').next().unwrap_or("");
                    if !vid.is_empty() {
                        return format!("youtube:{}", vid);
                    }
                }
            }
        }

        // 2. Other sites normalization
        parsed.set_fragment(None);

        let tracking_params = [
            "utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "utm_id",
            "fbclid", "gclid", "msclkid", "mc_cid", "mc_eid", "_ga", "_gl", "si", "ref", "source", "feature"
        ];

        let filtered_pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| !tracking_params.contains(&k.to_ascii_lowercase().as_str()))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();

        parsed.set_query(None);
        if !filtered_pairs.is_empty() {
            let mut q = String::new();
            for (i, (k, v)) in filtered_pairs.iter().enumerate() {
                if i > 0 {
                    q.push('&');
                }
                q.push_str(k);
                q.push('=');
                q.push_str(v);
            }
            parsed.set_query(Some(&q));
        }

        let mut res = parsed.to_string();
        if res.ends_with('/') && parsed.path() != "/" && parsed.query().is_none() {
            res.pop();
        }
        return res;
    }

    trimmed.to_string()
}

/// Locate yt-dlp binary on the system.
pub fn find_ytdlp_binary() -> Option<PathBuf> {
    let binary_name = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };

    // 1. In bin/ subfolder next to current executable, or directly next to executable
    if let Ok(mut exe) = std::env::current_exe() {
        exe.pop();
        for candidate in [exe.join("bin").join(binary_name), exe.join(binary_name)] {
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    // 2. In Program Files or %LOCALAPPDATA%\Programs\Cosmo Downloader\bin\yt-dlp.exe (or root)
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let base = PathBuf::from(pf).join("Cosmo Downloader");
        for candidate in [base.join("bin").join(binary_name), base.join(binary_name)] {
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data).join("Programs");
        let cosmo_bin = base.join("Cosmo Downloader").join("bin").join(binary_name);
        if cosmo_bin.exists() {
            return Some(cosmo_bin);
        }
        let cosmo_spaced = base.join("Cosmo Downloader").join(binary_name);
        if cosmo_spaced.exists() {
            return Some(cosmo_spaced);
        }
        let cosmo = base.join("CosmoDownloader").join(binary_name);
        if cosmo.exists() {
            return Some(cosmo);
        }
        let legacy = base.join("RustGet").join(binary_name);
        if legacy.exists() {
            return Some(legacy);
        }
    }

    // 3. Search in PATH directories
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(binary_name);
            if candidate.exists() {
                return Some(candidate);
            }
            if cfg!(windows) {
                let candidate_bare = dir.join("yt-dlp");
                if candidate_bare.exists() {
                    return Some(candidate_bare);
                }
            }
        }
    }

    // 4. Current working directory and parent directories (workspace roots) - canonicalized
    let candidates = [
        PathBuf::from(binary_name),
        PathBuf::from(format!("../{}", binary_name)),
        PathBuf::from(format!("../../{}", binary_name)),
    ];
    for c in &candidates {
        if c.exists() {
            if let Ok(abs) = std::fs::canonicalize(c) {
                return Some(abs);
            }
            return Some(c.clone());
        }
    }

    None
}

/// Locate ffmpeg binary on the system.
pub fn find_ffmpeg_binary() -> Option<PathBuf> {
    let binary_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

    // 1. In bin/ subfolder next to current executable, or directly next to executable
    if let Ok(mut exe) = std::env::current_exe() {
        exe.pop();
        for candidate in [exe.join("bin").join(binary_name), exe.join(binary_name)] {
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    // 2. Next to yt-dlp binary if found
    if let Some(ytdlp) = find_ytdlp_binary() {
        if let Some(parent) = ytdlp.parent() {
            let candidate = parent.join(binary_name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    // 3. In Program Files or %LOCALAPPDATA%\Programs\Cosmo Downloader\bin\ffmpeg.exe (or root)
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let base = PathBuf::from(pf).join("Cosmo Downloader");
        for candidate in [base.join("bin").join(binary_name), base.join(binary_name)] {
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data).join("Programs");
        for app_folder in ["Cosmo Downloader", "CosmoDownloader", "RustGet"] {
            for candidate in [
                base.join(app_folder).join("bin").join(binary_name),
                base.join(app_folder).join(binary_name),
            ] {
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }

    // 4. In common external locations (e.g. ShareX)
    let sharex_candidate = PathBuf::from("C:\\Program Files\\ShareX\\ffmpeg.exe");
    if sharex_candidate.exists() {
        return Some(sharex_candidate);
    }

    // 5. Search in PATH directories
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(binary_name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    // 6. Current working directory and parent directories (workspace roots) - canonicalized
    let sharex_x86_candidate = PathBuf::from("C:\\Program Files (x86)\\ShareX\\ffmpeg.exe");
    if sharex_x86_candidate.exists() {
        return Some(sharex_x86_candidate);
    }

    // 5. Search in PATH directories
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(binary_name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    // 6. Current working directory and parent directories (workspace roots) - canonicalized
    let candidates = [
        PathBuf::from(binary_name),
        PathBuf::from(format!("../{}", binary_name)),
        PathBuf::from(format!("../../{}", binary_name)),
    ];
    for c in &candidates {
        if c.exists() {
            if let Ok(abs) = std::fs::canonicalize(c) {
                return Some(abs);
            }
            return Some(c.clone());
        }
    }

    None
}

/// Query video title asynchronously using yt-dlp.
pub async fn fetch_video_title(bin: &Path, url: &str) -> Option<String> {
    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let mut cmd = Command::new(bin);
    cmd.kill_on_drop(true);
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("PYTHONUTF8", "1");
    cmd.args(["--encoding", "utf-8", "--dump-single-json", "--no-playlist", "--no-warnings", url]);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd.output().await.ok()?;
    if output.status.success() {
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
            if let Some(title) = json.get("title").and_then(|v| v.as_str()) {
                let trimmed = title.trim();
                if trimmed.contains('\u{FFFD}') {
                    tracing::warn!("fetch_video_title: decoded JSON title contains U+FFFD: '{}'", trimmed);
                }
                let codepoints: Vec<String> = trimmed.chars().map(|c| format!("U+{:04X}", c as u32)).collect();
                info!("yt-dlp JSON title '{}' code points: {}", trimmed, codepoints.join(" "));
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }

        let text = String::from_utf8(output.stdout.clone())
            .unwrap_or_else(|_| String::from_utf8_lossy(&output.stdout).to_string());
        let trimmed = text.lines().next()?.trim().to_string();
        let codepoints: Vec<String> = trimmed.chars().map(|c| format!("U+{:04X}", c as u32)).collect();
        info!("yt-dlp title '{}' code points: {}", trimmed, codepoints.join(" "));
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    None
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoQualityOption {
    pub label: String,
    pub format: String,
    pub height: Option<u32>,
    pub format_id: String,
    pub size: Option<u64>,
    pub size_formatted: String,
    pub is_approx: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompactVideoFormats {
    pub video_id: String,
    pub title: String,
    pub duration: u64,
    pub is_live: bool,
    pub audio: Option<VideoQualityOption>,
    pub best: Option<VideoQualityOption>,
    pub qualities: Vec<VideoQualityOption>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamingVideoInfo {
    pub title: String,
    pub filename: String,
    pub filesize_approx: Option<u64>,
}

/// Format size according to specification:
/// KB/MB/GB, 1 decimal below 10 (9.4 MB), no decimals from 10 to 999 MB, GB with 2 decimals (1.24 GB).
/// Estimates marked with "~" (e.g. "~150 MB"). If unknown or zero, show "—".
pub fn format_quality_size(bytes: Option<u64>, is_approx: bool) -> String {
    let bytes_val = match bytes {
        Some(b) if b > 0 => b,
        _ => return "—".to_string(),
    };

    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;

    let prefix = if is_approx { "~" } else { "" };

    if bytes_val >= GB {
        let val = bytes_val as f64 / GB as f64;
        format!("{}{:.2} GB", prefix, val)
    } else if bytes_val >= MB {
        let val = bytes_val as f64 / MB as f64;
        if val < 10.0 {
            format!("{}{:.1} MB", prefix, val)
        } else {
            format!("{}{:.0} MB", prefix, val.round())
        }
    } else if bytes_val >= KB {
        let val = bytes_val as f64 / KB as f64;
        if val < 10.0 {
            format!("{}{:.1} KB", prefix, val)
        } else {
            format!("{}{:.0} KB", prefix, val.round())
        }
    } else {
        format!("{}{} B", prefix, bytes_val)
    }
}

pub fn clean_video_title(raw_title: &str) -> String {
    if raw_title.is_empty() {
        return "YouTube_Video".to_string();
    }
    let mut t = raw_title.trim();
    if t.starts_with('(') {
        if let Some(close_idx) = t.find(')') {
            let inside = &t[1..close_idx];
            if !inside.is_empty() && inside.chars().all(|c| c.is_ascii_digit()) {
                t = t[close_idx + 1..].trim_start();
            }
        }
    }
    for suffix in &[" - YouTube", " | YouTube", " - youtube", " | youtube"] {
        if let Some(idx) = t.rfind(suffix) {
            if idx + suffix.len() == t.len() {
                t = &t[..idx];
                break;
            }
        }
    }
    let cleaned = t.trim();
    if cleaned.is_empty() {
        "YouTube_Video".to_string()
    } else {
        cleaned.to_string()
    }
}

fn extract_stream_size(f: &serde_json::Value, duration: f64) -> (Option<u64>, bool) {
    if let Some(fs) = f.get("filesize").and_then(|v| v.as_u64()) {
        if fs > 0 {
            return (Some(fs), false);
        }
    }
    if let Some(fsa) = f.get("filesize_approx").and_then(|v| v.as_u64()) {
        if fsa > 0 {
            return (Some(fsa), true);
        }
    }
    let br = f.get("tbr").and_then(|v| v.as_f64())
        .or_else(|| f.get("vbr").and_then(|v| v.as_f64()))
        .or_else(|| f.get("abr").and_then(|v| v.as_f64()));
    if let Some(br_val) = br {
        if br_val > 0.0 && duration > 0.0 {
            let est = (br_val * 1000.0 * duration / 8.0).round() as u64;
            if est > 0 {
                return (Some(est), true);
            }
        }
    }
    (None, false)
}

/// Parse compact list of video formats from yt-dlp JSON dump.
pub fn parse_compact_video_formats(json: &serde_json::Value, fallback_url: &str) -> CompactVideoFormats {
    let raw_title = json.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
    let title = clean_video_title(raw_title);

    let duration_secs = json.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let duration = duration_secs as u64;

    let is_live = json.get("is_live").and_then(|v| v.as_bool()).unwrap_or(false)
        || json.get("live_status").and_then(|v| v.as_str()).map(|s| s == "is_live" || s == "is_upcoming").unwrap_or(false);

    let video_id = json.get("id").and_then(|v| v.as_str()).map(String::from).unwrap_or_else(|| {
        let key = normalize_url_key(fallback_url);
        if let Some(stripped) = key.strip_prefix("youtube:") {
            stripped.to_string()
        } else {
            key
        }
    });

    let empty_formats = Vec::new();
    let formats = json.get("formats").and_then(|v| v.as_array()).unwrap_or(&empty_formats);

    // 1. Audio stream
    let mut audio_row: Option<VideoQualityOption> = None;
    let mut best_audio_size: Option<u64> = None;
    let mut best_audio_is_est = false;
    let mut best_audio_fid = String::new();

    if !formats.is_empty() {
        let audio_candidates: Vec<&serde_json::Value> = formats
            .iter()
            .filter(|f| {
                let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
                let acodec = f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");
                let ext = f.get("ext").and_then(|v| v.as_str()).unwrap_or("");
                vcodec == "none" && acodec != "none" && ext != "mhtml"
            })
            .collect();

        let best_a = audio_candidates
            .iter()
            .filter(|f| {
                let proto = f.get("protocol").and_then(|v| v.as_str()).unwrap_or("https");
                proto.starts_with("http")
            })
            .next_back()
            .copied()
            .or_else(|| audio_candidates.last().copied());

        if let Some(best_a) = best_a {
            best_audio_fid = best_a.get("format_id").and_then(|v| v.as_str()).unwrap_or("bestaudio").to_string();
            if !is_live {
                let (sz, is_est) = extract_stream_size(best_a, duration_secs);
                best_audio_size = sz;
                best_audio_is_est = is_est;
            }
            let sz_fmt = if is_live {
                "—".to_string()
            } else {
                format_quality_size(best_audio_size, best_audio_is_est)
            };
            audio_row = Some(VideoQualityOption {
                label: "Audio only".to_string(),
                format: "audio".to_string(),
                height: None,
                format_id: best_audio_fid.clone(),
                size: best_audio_size,
                size_formatted: sz_fmt,
                is_approx: best_audio_is_est,
            });
        }
    }

    // 2. Video resolutions: 2160p, 1440p, 1080p, 720p, 480p, 360p, 240p, 144p
    const STANDARD_RESOLUTIONS: [u32; 8] = [2160, 1440, 1080, 720, 480, 360, 240, 144];
    let mut qualities: Vec<VideoQualityOption> = Vec::new();

    for &res in &STANDARD_RESOLUTIONS {
        let matching: Vec<&serde_json::Value> = formats
            .iter()
            .filter(|f| {
                let h = f.get("height").and_then(|v| v.as_u64()).map(|v| v as u32);
                let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
                let ext = f.get("ext").and_then(|v| v.as_str()).unwrap_or("");
                h == Some(res) && vcodec != "none" && ext != "mhtml"
            })
            .collect();

        if matching.is_empty() {
            continue;
        }

        let best_v = matching
            .iter()
            .filter(|f| {
                let proto = f.get("protocol").and_then(|v| v.as_str()).unwrap_or("https");
                proto.starts_with("http")
            })
            .next_back()
            .copied()
            .or_else(|| matching.last().copied());

        if let Some(best_v) = best_v {
            let v_id = best_v.get("format_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let is_combined = best_v.get("acodec").and_then(|v| v.as_str()).map(|a| a != "none").unwrap_or(false);

            let (total_size, is_approx, fid) = if is_live {
                let fid = if is_combined || best_audio_fid.is_empty() {
                    v_id
                } else {
                    format!("{}+{}", v_id, best_audio_fid)
                };
                (None, false, fid)
            } else if is_combined {
                let (v_size, v_est) = extract_stream_size(best_v, duration_secs);
                (v_size, v_est, v_id)
            } else {
                let (v_size, v_est) = extract_stream_size(best_v, duration_secs);
                let combined_size = match (v_size, best_audio_size) {
                    (Some(v), Some(a)) => Some(v + a),
                    (Some(v), None) => Some(v),
                    (None, Some(a)) => Some(a),
                    (None, None) => None,
                };
                let fid = if best_audio_fid.is_empty() {
                    v_id
                } else {
                    format!("{}+{}", v_id, best_audio_fid)
                };
                let combined_est = v_est || best_audio_is_est;
                (combined_size, combined_est, fid)
            };

            let sz_fmt = if is_live {
                "—".to_string()
            } else {
                format_quality_size(total_size, is_approx)
            };

            qualities.push(VideoQualityOption {
                label: format!("{}p", res),
                format: format!("{}p", res),
                height: Some(res),
                format_id: fid,
                size: total_size,
                size_formatted: sz_fmt,
                is_approx,
            });
        }
    }

    // If standard resolutions were not matched (e.g. Facebook videos, vertical reels, custom HLS), collect available video formats
    if qualities.is_empty() && !formats.is_empty() {
        let mut candidates: Vec<(u32, &serde_json::Value)> = formats
            .iter()
            .filter_map(|f| {
                let h = f.get("height").and_then(|v| v.as_u64()).map(|v| v as u32).unwrap_or(0);
                let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
                let ext = f.get("ext").and_then(|v| v.as_str()).unwrap_or("");
                if (h > 0 || vcodec != "none") && ext != "mhtml" {
                    Some((h, f))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0));

        let mut seen = std::collections::HashSet::new();
        for (h, f) in candidates {
            let label = if h > 0 {
                format!("{}p", h)
            } else {
                f.get("format_note").and_then(|v| v.as_str()).unwrap_or("HD").to_string()
            };
            if seen.insert(label.clone()) {
                let (sz, is_est) = extract_stream_size(f, duration_secs);
                let fid = f.get("format_id").and_then(|v| v.as_str()).unwrap_or("best").to_string();
                let sz_fmt = format_quality_size(sz, is_est);
                qualities.push(VideoQualityOption {
                    label: label.clone(),
                    format: label,
                    height: if h > 0 { Some(h) } else { None },
                    format_id: fid,
                    size: sz,
                    size_formatted: sz_fmt,
                    is_approx: is_est,
                });
                if qualities.len() >= 6 {
                    break;
                }
            }
        }
    }

    if qualities.is_empty() {
        qualities.push(VideoQualityOption {
            label: "Best Quality".to_string(),
            format: "best".to_string(),
            height: None,
            format_id: "best".to_string(),
            size: None,
            size_formatted: "Auto".to_string(),
            is_approx: false,
        });
    }

    // 3. Best available / Auto
    let best = qualities.first().map(|top| {
        let meta = if is_live {
            format!("Auto · {}", top.label)
        } else if top.size.is_some() {
            format!("Auto · {} · {}", top.label, top.size_formatted)
        } else {
            format!("Auto · {}", top.label)
        };
        VideoQualityOption {
            label: "Best available".to_string(),
            format: "best".to_string(),
            height: top.height,
            format_id: top.format_id.clone(),
            size: top.size,
            size_formatted: meta,
            is_approx: top.is_approx,
        }
    }).or_else(|| {
        Some(VideoQualityOption {
            label: "Best available".to_string(),
            format: "best".to_string(),
            height: None,
            format_id: "best".to_string(),
            size: None,
            size_formatted: "Auto".to_string(),
            is_approx: false,
        })
    });

    CompactVideoFormats {
        video_id,
        title,
        duration,
        is_live,
        audio: audio_row,
        best,
        qualities,
    }
}

#[derive(Clone)]
struct CacheItem {
    info: CompactVideoFormats,
    raw_json: Option<Arc<serde_json::Value>>,
    cached_at: Instant,
}

static FORMATS_CACHE: OnceLock<Mutex<HashMap<String, CacheItem>>> = OnceLock::new();
static IN_FLIGHT: OnceLock<tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::broadcast::Sender<std::result::Result<CompactVideoFormats, String>>>>>> = OnceLock::new();

fn get_formats_cache() -> &'static Mutex<HashMap<String, CacheItem>> {
    FORMATS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_in_flight() -> &'static tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::broadcast::Sender<std::result::Result<CompactVideoFormats, String>>>>> {
    IN_FLIGHT.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

/// Seed the 10-minute video formats and raw `-J` JSON cache for `url` (used by pre-probed flows and tests).
pub fn cache_video_json_for_url(url: &str, json: serde_json::Value) {
    let key = normalize_url_key(url);
    if key.is_empty() {
        return;
    }
    let parsed = parse_compact_video_formats(&json, url);
    if let Ok(mut map) = get_formats_cache().lock() {
        map.insert(
            key,
            CacheItem {
                info: parsed,
                raw_json: Some(Arc::new(json)),
                cached_at: Instant::now(),
            },
        );
    }
}

/// Look up cached video formats by URL/video ID (10-minute cache).
pub fn get_cached_video_formats(url: &str) -> Option<CompactVideoFormats> {
    let key = normalize_url_key(url);
    if key.is_empty() {
        return None;
    }
    if let Ok(mut cache) = get_formats_cache().lock() {
        cache.retain(|_, item| item.cached_at.elapsed() < Duration::from_secs(600));
        if let Some(item) = cache.get(&key) {
            return Some(item.info.clone());
        }
    }
    None
}

/// Look up cached raw `-J` JSON by URL/video ID (10-minute cache).
pub fn get_cached_raw_video_json(url: &str) -> Option<Arc<serde_json::Value>> {
    let key = normalize_url_key(url);
    if key.is_empty() {
        return None;
    }
    if let Ok(mut cache) = get_formats_cache().lock() {
        cache.retain(|_, item| item.cached_at.elapsed() < Duration::from_secs(600));
        if let Some(item) = cache.get(&key) {
            return item.raw_json.clone();
        }
    }
    None
}

/// Query compact video formats using yt-dlp, shared with Download File Info dialog and cached for 10 minutes.
pub async fn query_video_formats(url: &str) -> std::result::Result<CompactVideoFormats, String> {
    query_video_formats_with_headers(url, None, None, None).await
}

/// Query compact video formats with optional session cookies, referer, and user-agent.
pub async fn query_video_formats_with_headers(
    url: &str,
    cookie: Option<&str>,
    referer: Option<&str>,
    user_agent: Option<&str>,
) -> std::result::Result<CompactVideoFormats, String> {
    let key = normalize_url_key(url);
    if key.is_empty() {
        return Err("Empty URL".to_string());
    }

    // 1. Check in-memory 10-minute cache
    if let Some(info) = get_cached_video_formats(url) {
        return Ok(info);
    }

    // 2. In-flight deduplication: shared lookup, not two
    let rx_opt = {
        let mut in_flight = get_in_flight().lock().await;
        if let Some(tx) = in_flight.get(&key) {
            Some(tx.subscribe())
        } else {
            let (tx, _) = tokio::sync::broadcast::channel(1);
            in_flight.insert(key.clone(), Arc::new(tx));
            None
        }
    };

    if let Some(mut rx) = rx_opt {
        return match rx.recv().await {
            Ok(res) => res,
            Err(_) => Err("In-flight video lookup cancelled".to_string()),
        };
    }

    // Leader: execute yt-dlp
    let result = execute_query_video_formats(url, cookie, referer, user_agent).await;
    let cache_result = result.as_ref().map(|(info, _)| info.clone()).map_err(|e| e.clone());

    // Save to cache on success
    if let Ok((ref info, ref raw_json)) = result {
        if let Ok(mut cache) = get_formats_cache().lock() {
            cache.insert(key.clone(), CacheItem {
                info: info.clone(),
                raw_json: raw_json.clone(),
                cached_at: Instant::now(),
            });
        }
    }

    // Notify all waiters
    let tx = {
        let mut in_flight = get_in_flight().lock().await;
        in_flight.remove(&key)
    };
    if let Some(tx) = tx {
        let _ = tx.send(cache_result.clone());
    }

    cache_result
}

async fn execute_query_video_formats(
    url: &str,
    cookie: Option<&str>,
    referer: Option<&str>,
    user_agent: Option<&str>,
) -> std::result::Result<(CompactVideoFormats, Option<Arc<serde_json::Value>>), String> {
    let actual_url = if url.contains("manifest.webmanifest") {
        if let Some(r) = referer {
            if is_youtube_url(r) {
                r
            } else {
                url
            }
        } else {
            url
        }
    } else {
        url
    };

    let ytdlp = find_ytdlp_binary().ok_or_else(|| "yt-dlp binary not found".to_string())?;

    let temp_dir = std::env::temp_dir().join(format!(
        "cosmo_probe_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let _ = tokio::fs::create_dir_all(&temp_dir).await;

    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let mut cmd = Command::new(&ytdlp);
    cmd.kill_on_drop(true);
    cmd.current_dir(&temp_dir);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("PYTHONUTF8", "1");
    cmd.args([
        "--encoding", "utf-8",
        "--dump-single-json",
        "--no-playlist",
        "--no-warnings",
    ]);

    if is_youtube_url(actual_url) {
        cmd.args(["--extractor-args", "youtube:player_client=android,web,default"]);
    } else {
        if let Some(c) = cookie {
            if !c.trim().is_empty() {
                cmd.args(["--add-header", &format!("Cookie: {}", c.trim())]);
            }
        }
        if let Some(r) = referer {
            if !r.trim().is_empty() {
                cmd.args(["--referer", r.trim()]);
            }
        }
        if let Some(ua) = user_agent {
            if !ua.trim().is_empty() {
                cmd.args(["--user-agent", ua.trim()]);
            }
        }
    }

    cmd.arg(actual_url);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let start_probe = Instant::now();
    let redacted_url = redact_url_for_log(actual_url);
    crate::log_event(&format!("YTDLP: start probe formats for url='{}'", redacted_url));

    let output_res = tokio::time::timeout(Duration::from_secs(8), cmd.output()).await;
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;

    match output_res {
        Ok(Ok(output)) => {
            crate::log_event(&format!(
                "YTDLP: probe formats exited in {:.2}s for url='{}' exit_code={:?}",
                start_probe.elapsed().as_secs_f64(),
                redacted_url,
                output.status.code()
            ));
            if output.status.success() {
                if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                    let compact = parse_compact_video_formats(&json, actual_url);
                    return Ok((compact, Some(Arc::new(json))));
                }
                Err("Failed to parse yt-dlp JSON".to_string())
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let err_msg = if !stderr.trim().is_empty() {
                    stderr.trim().to_string()
                } else {
                    "Failed to extract video info".to_string()
                };

                // Fallback for media streams or streaming URLs (e.g. HLS, DASH, direct streams)
                if is_streaming_site(actual_url) || actual_url.contains(".m3u8") || actual_url.contains(".mpd") {
                    let fallback_title = if is_youtube_url(actual_url) {
                        "YouTube Video"
                    } else if actual_url.contains("facebook.com") || actual_url.contains("fb.watch") {
                        "Facebook Video"
                    } else {
                        "Web Video Stream"
                    };
                    return Ok((CompactVideoFormats {
                        video_id: normalize_url_key(actual_url),
                        title: fallback_title.to_string(),
                        duration: 0,
                        is_live: false,
                        qualities: vec![
                            VideoQualityOption {
                                label: "Best Video".to_string(),
                                format: "best".to_string(),
                                height: None,
                                format_id: "best".to_string(),
                                size: None,
                                size_formatted: "Auto".to_string(),
                                is_approx: false,
                            }
                        ],
                        audio: Some(VideoQualityOption {
                            label: "Audio only".to_string(),
                            format: "audio".to_string(),
                            height: None,
                            format_id: "bestaudio".to_string(),
                            size: None,
                            size_formatted: "Auto".to_string(),
                            is_approx: false,
                        }),
                        best: Some(VideoQualityOption {
                            label: "Best available".to_string(),
                            format: "best".to_string(),
                            height: None,
                            format_id: "best".to_string(),
                            size: None,
                            size_formatted: "Auto".to_string(),
                            is_approx: false,
                        }),
                    }, None));
                }

                Err(err_msg)
            }
        }
        Ok(Err(e)) => Err(format!("Process error: {}", e)),
        Err(_) => {
            // If probe timed out but URL is a known streaming / media site, return graceful stream option
            if is_streaming_site(actual_url) || actual_url.contains(".m3u8") || actual_url.contains(".mpd") {
                return Ok((CompactVideoFormats {
                    video_id: normalize_url_key(actual_url),
                    title: "Web Video Stream".to_string(),
                    duration: 0,
                    is_live: false,
                    qualities: vec![
                        VideoQualityOption {
                            label: "Best Video".to_string(),
                            format: "best".to_string(),
                            height: None,
                            format_id: "best".to_string(),
                            size: None,
                            size_formatted: "Auto".to_string(),
                            is_approx: false,
                        }
                    ],
                    audio: Some(VideoQualityOption {
                        label: "Audio only".to_string(),
                        format: "audio".to_string(),
                        height: None,
                        format_id: "bestaudio".to_string(),
                        size: None,
                        size_formatted: "Auto".to_string(),
                        is_approx: false,
                    }),
                    best: Some(VideoQualityOption {
                        label: "Best available".to_string(),
                        format: "best".to_string(),
                        height: None,
                        format_id: "best".to_string(),
                        size: None,
                        size_formatted: "Auto".to_string(),
                        is_approx: false,
                    }),
                }, None));
            }
            Err("Video info lookup timed out after 8s".to_string())
        }
    }
}

/// Query video title and approximate size asynchronously using shared yt-dlp lookup.
pub async fn query_streaming_video_info(url: &str) -> std::result::Result<StreamingVideoInfo, String> {
    let formats = query_video_formats(url).await?;
    let sanitized = crate::probe::sanitize_filename(&formats.title);
    let filename = if sanitized.contains('.') {
        sanitized
    } else {
        format!("{}.mp4", sanitized)
    };
    let filesize_approx = formats.best.as_ref().and_then(|b| b.size);
    Ok(StreamingVideoInfo {
        title: formats.title,
        filename,
        filesize_approx,
    })
}

/// Combine an optional yt-dlp `format_id` and user-requested `quality` label into a single
/// persisted selector string (`"audio"`, `"audio:<fid>"`, `"<fid>|<H>p"`, `"<H>p"`, `"<fid>"`, or `"best"`).
pub fn combine_format_selector(format_id: Option<&str>, quality: Option<&str>) -> Option<String> {
    let q_trim = quality.map(str::trim).filter(|s| !s.is_empty());
    let norm_q = q_trim.and_then(|q| {
        let low = q.to_ascii_lowercase();
        if low == "audio" || low == "audio only" {
            Some("audio".to_string())
        } else if low == "best"
            || low == "best available"
            || low == "best quality"
            || low == "stream"
            || low.starts_with("auto")
            || low.starts_with("best (")
        {
            Some("best".to_string())
        } else if low.ends_with('p')
            && low.len() > 1
            && low[..low.len() - 1].chars().all(|c| c.is_ascii_digit())
        {
            Some(low)
        } else if !q.chars().any(char::is_whitespace) {
            Some(q.to_string())
        } else {
            None
        }
    });

    let concrete_fid = format_id.map(str::trim).filter(|fid| {
        if fid.is_empty() || fid.chars().any(char::is_whitespace) {
            return false;
        }
        let low = fid.to_ascii_lowercase();
        low != "best" && low != "audio" && low != "bestaudio"
    });

    match norm_q.as_deref() {
        Some("audio") => Some(match concrete_fid {
            Some(fid) => format!("audio:{}", fid),
            None => "audio".to_string(),
        }),
        Some(q)
            if q.ends_with('p')
                && q.len() > 1
                && q[..q.len() - 1].chars().all(|c| c.is_ascii_digit()) =>
        {
            Some(match concrete_fid {
                Some(fid) => format!("{}|{}", fid, q),
                None => q.to_string(),
            })
        }
        Some("best") => Some(match concrete_fid {
            Some(fid) => fid.to_string(),
            None => "best".to_string(),
        }),
        Some(other) => Some(match concrete_fid {
            Some(fid) => fid.to_string(),
            None => other.to_string(),
        }),
        None => concrete_fid.map(str::to_string),
    }
}

/// Build the `-f` / `-x` / `--merge-output-format` arguments for `yt-dlp`, returning `(args, extract_mp3)`.
pub fn build_ytdlp_format_args(
    format_selector: Option<&str>,
    is_audio_ext: bool,
    has_ffmpeg: bool,
) -> (Vec<String>, bool) {
    let clean_fs = format_selector.map(str::trim).filter(|s| !s.is_empty());
    let fs_lower = clean_fs.map(|s| s.to_ascii_lowercase());
    let is_audio = is_audio_ext
        || fs_lower
            .as_deref()
            .map(|s| {
                s == "audio"
                    || s == "audio only"
                    || s == "bestaudio"
                    || s.starts_with("audio:")
            })
            .unwrap_or(false);

    let mut args = Vec::new();
    let mut extract_mp3 = false;

    if is_audio {
        if let Some(fs) = clean_fs {
            if let Some((_, fid)) = fs.split_once(':') {
                let fid = fid.trim();
                if !fid.is_empty() && !fid.chars().any(char::is_whitespace) {
                    args.push("-f".to_string());
                    args.push(format!("{fid}/bestaudio/best"));
                } else {
                    args.push("-f".to_string());
                    args.push("bestaudio/best".to_string());
                }
            } else {
                let low = fs.to_ascii_lowercase();
                if low != "audio"
                    && low != "audio only"
                    && low != "best"
                    && low != "bestaudio"
                    && !fs.chars().any(char::is_whitespace)
                {
                    args.push("-f".to_string());
                    args.push(format!("{fs}/bestaudio/best"));
                } else {
                    args.push("-f".to_string());
                    args.push("bestaudio/best".to_string());
                }
            }
        } else {
            args.push("-f".to_string());
            args.push("bestaudio/best".to_string());
        }

        if has_ffmpeg {
            args.push("-x".to_string());
            args.push("--audio-format".to_string());
            args.push("mp3".to_string());
            extract_mp3 = true;
        }
        return (args, extract_mp3);
    }

    if let Some(fs) = clean_fs {
        let low = fs.to_ascii_lowercase();
        if let Some((fid, res_part)) = fs.split_once('|') {
            let fid = fid.trim();
            let res_low = res_part.trim().to_ascii_lowercase();
            let height_opt = res_low
                .strip_suffix('p')
                .filter(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_digit()));
            if !fid.is_empty() && !fid.chars().any(char::is_whitespace) {
                if let Some(h) = height_opt {
                    if has_ffmpeg {
                        args.push("-f".to_string());
                        args.push(format!(
                            "{fid}/bestvideo[height<={h}][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<={h}]+bestaudio/best[height<={h}]/best"
                        ));
                        args.push("--merge-output-format".to_string());
                        args.push("mp4".to_string());
                    } else {
                        args.push("-f".to_string());
                        args.push(format!("{fid}/best[height<={h}][ext=mp4]/best[height<={h}]/best"));
                    }
                    return (args, false);
                }
            }
        }

        if low.ends_with('p')
            && low.len() > 1
            && low[..low.len() - 1].chars().all(|c| c.is_ascii_digit())
        {
            let h = &low[..low.len() - 1];
            if has_ffmpeg {
                args.push("-f".to_string());
                args.push(format!(
                    "bestvideo[height<={h}][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<={h}]+bestaudio/best[height<={h}]/best"
                ));
                args.push("--merge-output-format".to_string());
                args.push("mp4".to_string());
            } else {
                args.push("-f".to_string());
                args.push(format!("best[height<={h}][ext=mp4]/best[height<={h}]/best"));
            }
        } else if low == "best"
            || low == "best available"
            || low == "best quality"
            || low == "stream"
            || low.starts_with("auto")
            || low.starts_with("best (")
            || fs.chars().any(char::is_whitespace)
        {
            if has_ffmpeg {
                args.push("-f".to_string());
                args.push("bestvideo[ext=mp4]+bestaudio[ext=m4a]/bestvideo+bestaudio/best[ext=mp4]/best".to_string());
                args.push("--merge-output-format".to_string());
                args.push("mp4".to_string());
            } else {
                args.push("-f".to_string());
                args.push("best[ext=mp4]/best".to_string());
            }
        } else {
            args.push("-f".to_string());
            if has_ffmpeg {
                args.push(format!("{fs}/bestvideo+bestaudio/best"));
                args.push("--merge-output-format".to_string());
                args.push("mp4".to_string());
            } else {
                args.push(format!("{fs}/best"));
            }
        }
    } else if has_ffmpeg {
        args.push("-f".to_string());
        args.push("bestvideo[ext=mp4]+bestaudio[ext=m4a]/bestvideo+bestaudio/best[ext=mp4]/best".to_string());
        args.push("--merge-output-format".to_string());
        args.push("mp4".to_string());
    } else {
        args.push("-f".to_string());
        args.push("best[ext=mp4]/best".to_string());
    }

    (args, false)
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlannedStream {
    pub format_id: String,
    pub ext: String,
    pub phase: StreamPhase,
    pub planned_size: Option<u64>,
    pub is_approx: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlannedJobInfo {
    pub streams: Vec<PlannedStream>,
    pub total_job: Option<u64>,
    pub is_live: bool,
}

fn stream_phase_from_format_obj(f: &serde_json::Value) -> StreamPhase {
    let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
    let acodec = f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");
    if vcodec != "none" && acodec == "none" {
        StreamPhase::Video
    } else if vcodec == "none" && acodec != "none" {
        StreamPhase::Audio
    } else {
        StreamPhase::Single
    }
}

fn planned_stream_from_format_obj(f: &serde_json::Value, duration_secs: f64, is_live: bool) -> PlannedStream {
    let format_id = f.get("format_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let ext = f.get("ext").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let phase = stream_phase_from_format_obj(f);
    let (planned_size, is_approx) = if is_live {
        (None, false)
    } else {
        extract_stream_size(f, duration_secs)
    };
    PlannedStream {
        format_id,
        ext,
        phase,
        planned_size,
        is_approx,
    }
}

/// Extract planned streams and `total_job` from a `yt-dlp -J` JSON payload:
/// `requested_formats[*]` with `filesize`, else `filesize_approx`, else `tbr * duration / 8`
/// (with fallback to `formats` matching `format_selector`, or single top-level format).
pub fn extract_planned_job_from_json(
    json: &serde_json::Value,
    format_selector: Option<&str>,
) -> PlannedJobInfo {
    let duration_secs = json.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let is_live = json.get("is_live").and_then(|v| v.as_bool()).unwrap_or(false)
        || json
            .get("live_status")
            .and_then(|v| v.as_str())
            .map(|s| s == "is_live" || s == "is_upcoming")
            .unwrap_or(false);

    // 1. Primary path: `requested_formats` array returned by `yt-dlp -J`
    if let Some(req_fmts) = json.get("requested_formats").and_then(|v| v.as_array()) {
        if !req_fmts.is_empty() {
            let mut streams: Vec<PlannedStream> = req_fmts
                .iter()
                .map(|f| planned_stream_from_format_obj(f, duration_secs, is_live))
                .collect();
            if streams.len() == 1 {
                streams[0].phase = StreamPhase::Single;
            }
            let total_job = if !is_live && streams.iter().all(|s| s.planned_size.is_some()) {
                Some(streams.iter().filter_map(|s| s.planned_size).sum())
            } else {
                None
            };
            return PlannedJobInfo {
                streams,
                total_job,
                is_live,
            };
        }
    }

    // 2. Cached `-J` JSON with `formats` array + `format_selector`
    if let Some(formats) = json.get("formats").and_then(|v| v.as_array()) {
        if !formats.is_empty() {
            let clean_sel = format_selector.map(str::trim).filter(|s| !s.is_empty());
            let head_fid = clean_sel.map(|s| s.split('|').next().unwrap_or(s).trim());

            // Audio-only selector: "audio" or "audio:<fid>"
            if let Some(sel) = clean_sel {
                let low = sel.to_ascii_lowercase();
                if low == "audio" || low == "audio only" || low == "bestaudio" || low.starts_with("audio:") {
                    let target_fid = sel.split_once(':').map(|(_, f)| f.trim());
                    let chosen = target_fid
                        .and_then(|fid| {
                            formats
                                .iter()
                                .find(|f| f.get("format_id").and_then(|v| v.as_str()) == Some(fid))
                        })
                        .or_else(|| {
                            formats
                                .iter()
                                .rev()
                                .find(|f| stream_phase_from_format_obj(f) == StreamPhase::Audio)
                        });
                    if let Some(f) = chosen {
                        let mut ps = planned_stream_from_format_obj(f, duration_secs, is_live);
                        ps.phase = StreamPhase::Single;
                        let total_job = ps.planned_size;
                        return PlannedJobInfo {
                            streams: vec![ps],
                            total_job,
                            is_live,
                        };
                    }
                }
            }

            // Explicit `<video_fid>+<audio_fid>` selector (e.g. "313+140|2160p" or "137+140")
            if let Some(fids) = head_fid {
                if fids.contains('+') {
                    let parts: Vec<&str> = fids.split('+').map(str::trim).filter(|s| !s.is_empty()).collect();
                    let mut matched_streams = Vec::new();
                    for pid in &parts {
                        if let Some(f) = formats
                            .iter()
                            .find(|f| f.get("format_id").and_then(|v| v.as_str()) == Some(*pid))
                        {
                            matched_streams.push(planned_stream_from_format_obj(f, duration_secs, is_live));
                        }
                    }
                    if matched_streams.len() == parts.len() && !matched_streams.is_empty() {
                        if matched_streams.len() == 1 {
                            matched_streams[0].phase = StreamPhase::Single;
                        }
                        let total_job = if !is_live && matched_streams.iter().all(|s| s.planned_size.is_some()) {
                            Some(matched_streams.iter().filter_map(|s| s.planned_size).sum())
                        } else {
                            None
                        };
                        return PlannedJobInfo {
                            streams: matched_streams,
                            total_job,
                            is_live,
                        };
                    }
                } else if !fids.eq_ignore_ascii_case("best") && !fids.ends_with('p') {
                    if let Some(f) = formats
                        .iter()
                        .find(|f| f.get("format_id").and_then(|v| v.as_str()) == Some(fids))
                    {
                        let mut ps = planned_stream_from_format_obj(f, duration_secs, is_live);
                        ps.phase = StreamPhase::Single;
                        let total_job = ps.planned_size;
                        return PlannedJobInfo {
                            streams: vec![ps],
                            total_job,
                            is_live,
                        };
                    }
                }
            }

            // Resolution cap or "best": match via CompactVideoFormats logic
            let compact = parse_compact_video_formats(json, "");
            let target_opt = clean_sel
                .and_then(|sel| {
                    let res_part = sel.rsplit('|').next().unwrap_or(sel).trim();
                    compact
                        .qualities
                        .iter()
                        .find(|q| q.label.eq_ignore_ascii_case(res_part))
                })
                .or(compact.best.as_ref());
            if let Some(opt) = target_opt {
                if opt.format_id.contains('+') {
                    return extract_planned_job_from_json(json, Some(&opt.format_id));
                } else if opt.format_id != "best" {
                    return extract_planned_job_from_json(json, Some(&opt.format_id));
                }
            }
        }
    }

    // 3. Single combined file at top-level JSON
    let (single_size, is_approx) = if is_live {
        (None, false)
    } else {
        extract_stream_size(json, duration_secs)
    };
    let fid = json.get("format_id").and_then(|v| v.as_str()).unwrap_or("single").to_string();
    let ext = json.get("ext").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let streams = if single_size.is_some() || json.get("url").is_some() {
        vec![PlannedStream {
            format_id: fid,
            ext,
            phase: StreamPhase::Single,
            planned_size: single_size,
            is_approx,
        }]
    } else {
        Vec::new()
    };
    PlannedJobInfo {
        streams,
        total_job: single_size,
        is_live,
    }
}

async fn query_planned_job_info(
    bin: &Path,
    actual_url: &str,
    format_selector: Option<&str>,
    format_args: &[String],
    cookie: Option<&str>,
    referer: Option<&str>,
    user_agent: Option<&str>,
) -> PlannedJobInfo {
    if let Some(cached_json) = get_cached_raw_video_json(actual_url) {
        let planned = extract_planned_job_from_json(&cached_json, format_selector);
        if planned.total_job.is_some() || planned.is_live || !planned.streams.is_empty() {
            crate::log_event(&format!(
                "YTDLP_PLAN: resolved planned job from cached -J JSON: streams={} total_job={:?} is_live={}",
                planned.streams.len(),
                planned.total_job,
                planned.is_live
            ));
            return planned;
        }
    }

    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let mut cmd = Command::new(bin);
    cmd.kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("PYTHONUTF8", "1");
    cmd.args([
        "--encoding", "utf-8",
        "-J",
        "--no-playlist",
        "--no-warnings",
    ]);
    if is_youtube_url(actual_url) {
        cmd.args(["--extractor-args", "youtube:player_client=android,web,default"]);
    } else {
        if let Some(c) = cookie.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["--add-header", &format!("Cookie: {}", c)]);
        }
        if let Some(r) = referer.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["--referer", r]);
        }
        if let Some(ua) = user_agent.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["--user-agent", ua]);
        }
    }
    // Pass only `-f <selector>` from format_args for `-J` planning
    let mut it = format_args.iter();
    while let Some(arg) = it.next() {
        if arg == "-f" {
            if let Some(sel) = it.next() {
                cmd.arg("-f").arg(sel);
            }
        }
    }
    cmd.arg(actual_url);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(8), cmd.output()).await {
        if out.status.success() {
            if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                let planned = extract_planned_job_from_json(&json, format_selector);
                crate::log_event(&format!(
                    "YTDLP_PLAN: queried -J planned job: streams={} total_job={:?} is_live={}",
                    planned.streams.len(),
                    planned.total_job,
                    planned.is_live
                ));
                return planned;
            }
        }
    }
    PlannedJobInfo::default()
}

/// Normalize a stream filename reported by `yt-dlp` (stripping `.part` and `.part-Frag*` suffixes)
/// so partial, fragmented, and completed reports for the same stream map to one canonical key.
pub fn normalize_stream_key(raw_filename: &str) -> String {
    let trimmed = raw_filename.trim();
    if trimmed.is_empty() || trimmed == "NA" || trimmed == "None" {
        return "stream_0".to_string();
    }
    let normalized_sep = trimmed.replace('\\', "/");
    let base = if let Some(idx) = normalized_sep.find(".part-Frag") {
        &normalized_sep[..idx]
    } else if let Some(stripped) = normalized_sep.strip_suffix(".part") {
        stripped
    } else {
        normalized_sep.as_str()
    };
    base.to_string()
}

fn infer_stream_phase_from_key(key: &str, idx: usize, total_steps: usize) -> StreamPhase {
    if total_steps <= 1 {
        return StreamPhase::Single;
    }
    let lower = key.to_ascii_lowercase();
    if lower.ends_with(".m4a")
        || lower.ends_with(".opus")
        || lower.ends_with(".ogg")
        || lower.ends_with(".mp3")
        || lower.ends_with(".aac")
        || lower.ends_with(".flac")
        || lower.ends_with(".wav")
        || lower.contains(".f140.")
        || lower.contains(".f251.")
        || lower.contains(".f250.")
        || lower.contains(".f249.")
    {
        return StreamPhase::Audio;
    }
    if idx == 0 {
        StreamPhase::Video
    } else {
        StreamPhase::Audio
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum YtdlpLineEvent {
    Progress {
        downloaded_bytes: Option<u64>,
        total_bytes: Option<u64>,
        total_bytes_estimate: Option<u64>,
        speed_bps: Option<f64>,
        filename: String,
    },
    PostProcess,
}

fn parse_opt_u64(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.is_empty() || t == "NA" || t == "None" || t == "null" {
        return None;
    }
    t.parse::<u64>()
        .ok()
        .or_else(|| t.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).map(|v| v.round() as u64))
}

fn parse_opt_f64(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || t == "NA" || t == "None" || t == "null" {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

/// Machine-readable `yt-dlp` line parser.
/// Never reads `_percent_str` or `fragment_index / fragment_count`.
pub fn parse_ytdlp_line(line: &str) -> Option<YtdlpLineEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("postprocess:")
        || trimmed.contains("[Merger]")
        || trimmed.contains("Merging formats")
        || trimmed.contains("[ExtractAudio]")
        || trimmed.contains("[FixupM3u8]")
        || trimmed.contains("[FixupMp4]")
    {
        return Some(YtdlpLineEvent::PostProcess);
    }

    let payload = trimmed.strip_prefix("download:").unwrap_or(trimmed);
    let mut parts = payload.splitn(5, '|');
    let dl_s = parts.next()?;
    let tot_s = parts.next()?;
    let est_s = parts.next()?;
    let spd_s = parts.next()?;
    let fname = parts.next()?;

    let dl = parse_opt_u64(dl_s);
    let tot = parse_opt_u64(tot_s);
    let est = parse_opt_u64(est_s);
    let spd = parse_opt_f64(spd_s);

    if dl.is_none() && tot.is_none() && est.is_none() {
        return None;
    }

    Some(YtdlpLineEvent::Progress {
        downloaded_bytes: dl,
        total_bytes: tot,
        total_bytes_estimate: est,
        speed_bps: spd,
        filename: fname.trim().to_string(),
    })
}

#[derive(Clone, Debug)]
pub struct TrackedStreamState {
    pub key: String,
    pub phase: StreamPhase,
    pub downloaded_bytes: u64,
    pub planned_bytes: Option<u64>,
    pub reported_total_bytes: Option<u64>,
    pub finished: bool,
}

/// Sum the bytes of any partial (`.part`, `.cosmo.part`) and finished unmerged stream files
/// on disk belonging to `target_path` before starting or resuming a download.
pub fn compute_existing_disk_bytes(target_path: &Path) -> u64 {
    let mut tracker = StreamProgressTracker::new(PlannedJobInfo::default());
    tracker.seed_from_disk(target_path, 0, None);
    tracker.high_water_done_bytes
}

impl TrackedStreamState {
    pub fn final_size(&self) -> u64 {
        self.downloaded_bytes
            .max(self.reported_total_bytes.unwrap_or(0))
    }
}

/// Continuous multi-stream byte progress state machine.
/// Guarantees monotonic progress (`0.0..=0.99` until `Completed`) across separate video + audio
/// streams, HLS/DASH fragments, mid-download size revisions, Pause/Resume, and app restarts.
#[derive(Clone, Debug)]
pub struct StreamProgressTracker {
    pub planned: PlannedJobInfo,
    pub streams: Vec<TrackedStreamState>,
    pub active_stream_idx: Option<usize>,
    pub high_water_done_bytes: u64,
    pub high_water_ratio: f64,
    pub displayed_total_bytes: Option<u64>,
    pub last_speed_bps: f64,
    pub is_processing: bool,
}

impl StreamProgressTracker {
    pub fn new(planned: PlannedJobInfo) -> Self {
        let displayed_total_bytes = if planned.is_live {
            None
        } else {
            planned.total_job
        };
        Self {
            planned,
            streams: Vec::new(),
            active_stream_idx: None,
            high_water_done_bytes: 0,
            high_water_ratio: 0.0,
            displayed_total_bytes,
            last_speed_bps: 0.0,
            is_processing: false,
        }
    }

    /// Pre-seed progress from existing `.part` files and finished unmerged stream files on disk
    /// (plus any persisted DB byte floor) so resuming after Pause, Retry, or an app restart
    /// continues from the exact saved point and never restarts from 0.
    pub fn seed_from_disk(
        &mut self,
        target_path: &Path,
        persisted_floor_bytes: u64,
        persisted_total_bytes: Option<u64>,
    ) {
        if !self.planned.is_live && self.displayed_total_bytes.is_none() {
            self.displayed_total_bytes = persisted_total_bytes.filter(|&b| b > 0);
        }

        if let (Some(parent), Some(stem)) = (
            target_path.parent(),
            target_path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()),
        ) {
            if let Ok(entries) = std::fs::read_dir(parent) {
                let mut found_files: Vec<(PathBuf, String, u64)> = Vec::new();
                for entry in entries.flatten() {
                    let p = entry.path();
                    if !p.is_file() || p == target_path {
                        continue;
                    }
                    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if !name.starts_with(stem)
                        || name.ends_with(".ytdl")
                        || name.ends_with(".json")
                    {
                        continue;
                    }
                    // Exclude unrelated files whose stem merely shares a prefix (require '.' or '-' right after stem)
                    let after = &name[stem.len()..];
                    if !after.starts_with('.') && !after.starts_with('-') {
                        continue;
                    }
                    if name.contains(".part-Frag") {
                        // Individual unmerged fragment temp file; main `.part` already holds merged bytes
                        continue;
                    }
                    let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    if len > 0 {
                        found_files.push((p.clone(), name.to_string(), len));
                    }
                }
                found_files.sort_by(|a, b| a.1.cmp(&b.1));

                let expected_steps = self.planned.streams.len().max(found_files.len()).max(1);
                for (p, name, len) in found_files {
                    let is_part = name.ends_with(".part") || name.ends_with(".cosmo.part");
                    let clean_str = if let Some(s) = p.to_string_lossy().strip_suffix(".cosmo.part") {
                        s.to_string()
                    } else {
                        normalize_stream_key(&p.to_string_lossy())
                    };
                    if let Some(existing) = self.streams.iter_mut().find(|s| s.key == clean_str) {
                        existing.downloaded_bytes = existing.downloaded_bytes.max(len);
                        if !is_part {
                            existing.finished = true;
                            existing.reported_total_bytes = Some(existing.final_size());
                        }
                    } else {
                        let idx = self.streams.len();
                        let planned_for_idx = self.planned.streams.get(idx);
                        let phase = planned_for_idx
                            .map(|ps| ps.phase)
                            .unwrap_or_else(|| infer_stream_phase_from_key(&clean_str, idx, expected_steps));
                        self.streams.push(TrackedStreamState {
                            key: clean_str,
                            phase,
                            downloaded_bytes: len,
                            planned_bytes: planned_for_idx.and_then(|ps| ps.planned_size),
                            reported_total_bytes: if !is_part { Some(len) } else { None },
                            finished: !is_part,
                        });
                    }
                }
            }
        }

        let disk_sum: u64 = self
            .streams
            .iter()
            .map(|s| if s.finished { s.final_size() } else { s.downloaded_bytes })
            .sum();
        self.high_water_done_bytes = self.high_water_done_bytes.max(disk_sum).max(persisted_floor_bytes);

        if let Some(tot) = self.compute_total_job(self.high_water_done_bytes) {
            self.displayed_total_bytes = Some(tot);
            if tot > 0 {
                let r = ((self.high_water_done_bytes as f64) / (tot as f64)).clamp(0.0, 0.99);
                self.high_water_ratio = self.high_water_ratio.max(r);
            }
        }
    }

    fn compute_total_job(&self, done_job: u64) -> Option<u64> {
        if self.planned.is_live {
            return None;
        }
        let n = self.planned.streams.len().max(self.streams.len());
        if n == 0 {
            return self.displayed_total_bytes.map(|t| t.max(done_job));
        }

        let mut sum = 0u64;
        let mut all_known = true;
        for i in 0..n {
            let slot_sz = if let Some(s) = self.streams.get(i) {
                if s.finished {
                    Some(s.final_size())
                } else {
                    s.reported_total_bytes
                        .or(s.planned_bytes)
                        .or_else(|| self.planned.streams.get(i).and_then(|p| p.planned_size))
                        .map(|sz| sz.max(s.downloaded_bytes))
                }
            } else {
                self.planned.streams.get(i).and_then(|p| p.planned_size)
            };
            match slot_sz {
                Some(sz) if sz > 0 => sum = sum.saturating_add(sz),
                _ => {
                    all_known = false;
                    break;
                }
            }
        }

        if all_known && sum > 0 {
            Some(sum.max(done_job))
        } else if n == 1 {
            self.streams
                .first()
                .and_then(|s| s.reported_total_bytes)
                .or(self.planned.total_job)
                .or(self.displayed_total_bytes)
                .filter(|&t| t > 0)
                .map(|t| t.max(done_job))
        } else {
            self.planned
                .total_job
                .or(self.displayed_total_bytes)
                .filter(|&t| t > 0)
                .map(|t| t.max(done_job))
        }
    }

    pub fn current_snapshot(&self, status: DownloadStatus, target_path: &Path, stalled: bool) -> DownloadProgress {
        let done_job = self.high_water_done_bytes;
        let total_bytes = self.displayed_total_bytes;
        let progress_ratio = if matches!(status, DownloadStatus::Completed) {
            Some(1.0)
        } else if self.planned.is_live || total_bytes.is_none() {
            None
        } else {
            Some(self.high_water_ratio.clamp(0.0, 0.99))
        };

        let total_steps = self.planned.streams.len().max(self.streams.len());
        let (stream_phase, stream_step) = if total_steps >= 2 {
            let idx = self.active_stream_idx.unwrap_or(0).min(total_steps - 1);
            let phase = self
                .streams
                .get(idx)
                .map(|s| s.phase)
                .or_else(|| self.planned.streams.get(idx).map(|p| p.phase))
                .unwrap_or(if idx == 0 { StreamPhase::Video } else { StreamPhase::Audio });
            let norm_phase = match phase {
                StreamPhase::Audio => StreamPhase::Audio,
                _ => if idx == 0 { StreamPhase::Video } else { StreamPhase::Audio },
            };
            (norm_phase, Some(((idx + 1) as u8, total_steps as u8)))
        } else {
            (StreamPhase::Single, None)
        };

        let effective_speed = if stalled || matches!(status, DownloadStatus::Processing | DownloadStatus::Probing | DownloadStatus::Completed) {
            0.0
        } else {
            self.last_speed_bps
        };

        let eta_seconds = match (total_bytes, effective_speed > 1.0) {
            (Some(tot), true) if !matches!(status, DownloadStatus::Processing | DownloadStatus::Completed) => {
                let remaining = tot.saturating_sub(done_job);
                Some((remaining as f64 / effective_speed).ceil() as u64)
            }
            _ if matches!(status, DownloadStatus::Completed) => Some(0),
            _ => None,
        };

        DownloadProgress {
            status,
            total_bytes,
            downloaded_bytes: done_job,
            progress_ratio,
            speed_bps: effective_speed,
            eta_seconds,
            segments: Vec::new(),
            file_path: target_path.to_path_buf(),
            stream_phase,
            stream_step,
            stalled,
        }
    }

    pub fn feed_line(&mut self, line: &str, target_path: &Path) -> Option<DownloadProgress> {
        let ev = parse_ytdlp_line(line)?;
        match ev {
            YtdlpLineEvent::PostProcess => {
                self.is_processing = true;
                for s in &mut self.streams {
                    s.finished = true;
                }
                if let Some(tot) = self.displayed_total_bytes {
                    self.high_water_done_bytes = self.high_water_done_bytes.max(tot);
                    self.high_water_ratio = 0.99;
                }
                let snap = self.current_snapshot(DownloadStatus::Processing, target_path, false);
                crate::log_event(&format!(
                    "YTDLP_PROGRESS: phase=Processing done={} total={:?} ratio={:?}",
                    snap.downloaded_bytes, snap.total_bytes, snap.progress_ratio
                ));
                Some(snap)
            }
            YtdlpLineEvent::Progress {
                downloaded_bytes,
                total_bytes,
                total_bytes_estimate,
                speed_bps,
                filename,
            } => {
                let key = normalize_stream_key(&filename);
                let expected_steps = self.planned.streams.len().max(self.streams.len() + 1);

                let cur_idx = if let Some(pos) = self.streams.iter().position(|s| s.key == key) {
                    pos
                } else {
                    let idx = self.streams.len();
                    let planned_for_idx = self.planned.streams.get(idx);
                    let total_steps = self.planned.streams.len().max(expected_steps);
                    let phase = planned_for_idx
                        .map(|ps| ps.phase)
                        .unwrap_or_else(|| infer_stream_phase_from_key(&key, idx, total_steps));
                    self.streams.push(TrackedStreamState {
                        key: key.clone(),
                        phase,
                        downloaded_bytes: 0,
                        planned_bytes: planned_for_idx.and_then(|ps| ps.planned_size),
                        reported_total_bytes: None,
                        finished: false,
                    });
                    idx
                };

                // When filename switches to a new stream, mark the previous stream finished with its final size
                if let Some(prev_idx) = self.active_stream_idx {
                    if prev_idx != cur_idx && prev_idx < self.streams.len() {
                        self.streams[prev_idx].finished = true;
                        let fin = self.streams[prev_idx].final_size();
                        self.streams[prev_idx].downloaded_bytes = fin;
                        self.streams[prev_idx].reported_total_bytes = Some(fin);
                    }
                }
                self.active_stream_idx = Some(cur_idx);

                let s = &mut self.streams[cur_idx];
                if let Some(dl) = downloaded_bytes {
                    s.downloaded_bytes = s.downloaded_bytes.max(dl);
                }
                if let Some(exact) = total_bytes.filter(|&b| b > 0) {
                    s.reported_total_bytes = Some(exact.max(s.downloaded_bytes));
                } else if let Some(est) = total_bytes_estimate.filter(|&b| b > 0) {
                    // HLS/DASH: fragment-based estimates jitter at fragment boundaries.
                    // Smooth them (EMA) so total_job is corrected gradually, never in jumps.
                    let smoothed = match s.reported_total_bytes {
                        Some(prev) if prev > 0 => {
                            ((prev as f64) * 0.85 + (est as f64) * 0.15).round() as u64
                        }
                        _ => est,
                    };
                    s.reported_total_bytes = Some(smoothed.max(s.downloaded_bytes));
                }
                if let Some(spd) = speed_bps {
                    self.last_speed_bps = spd;
                }

                let raw_done: u64 = self
                    .streams
                    .iter()
                    .map(|st| if st.finished { st.final_size() } else { st.downloaded_bytes })
                    .sum();
                let done_job = raw_done.max(self.high_water_done_bytes);
                self.high_water_done_bytes = done_job;

                if let Some(tot) = self.compute_total_job(done_job) {
                    self.displayed_total_bytes = Some(tot);
                    if tot > 0 {
                        let raw_ratio = ((done_job as f64) / (tot as f64)).clamp(0.0, 0.99);
                        // Monotonic clamp: displayed = max(displayed, progress), always!
                        self.high_water_ratio = self.high_water_ratio.max(raw_ratio).clamp(0.0, 0.99);
                        // Keep displayed done_job aligned with held ratio if total was revised upward
                        let implied_done = ((self.high_water_ratio * (tot as f64)).round() as u64).min(tot);
                        self.high_water_done_bytes = self.high_water_done_bytes.max(implied_done);
                    }
                } else if self.planned.is_live {
                    self.displayed_total_bytes = None;
                }

                let status = if self.is_processing {
                    DownloadStatus::Processing
                } else {
                    DownloadStatus::Downloading
                };
                let snap = self.current_snapshot(status, target_path, false);
                crate::log_event(&format!(
                    "YTDLP_PROGRESS: step={:?} phase={:?} done={} total={:?} pct={}",
                    snap.stream_step,
                    snap.stream_phase,
                    snap.downloaded_bytes,
                    snap.total_bytes,
                    snap.progress_ratio
                        .map(|r| format!("{:.1}%", r * 100.0))
                        .unwrap_or_else(|| "unknown".to_string())
                ));
                Some(snap)
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StallConfig {
    pub stall_after: Duration,
    pub reconnect_after: Duration,
}

impl Default for StallConfig {
    fn default() -> Self {
        Self {
            stall_after: Duration::from_secs(10),
            reconnect_after: Duration::from_secs(30),
        }
    }
}

/// Remove any remaining temporary stream / fragment / `.ytdl` files after merge, and verify none remain.
pub fn cleanup_and_verify_temp_stream_files(final_saved_path: &Path) -> bool {
    let (Some(parent), Some(stem)) = (
        final_saved_path.parent(),
        final_saved_path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()),
    ) else {
        return true;
    };

    let mut remaining_temp = false;
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() || p == final_saved_path {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with(stem) {
                continue;
            }
            let after = &name[stem.len()..];
            let is_temp = name.ends_with(".part")
                || name.ends_with(".ytdl")
                || name.contains(".part-Frag")
                || name.contains(".temp.")
                || (after.starts_with(".f") && after[2..].contains('.'));
            if is_temp {
                if std::fs::remove_file(&p).is_err() && p.exists() {
                    remaining_temp = true;
                }
            }
        }
    }
    !remaining_temp
}

/// Download a streaming video (YouTube, Facebook, Vimeo, HLS, etc.) with progress tracking and cancellation.
pub async fn download_streaming_video(
    bin: &Path,
    url: &str,
    output_path: &Path,
    cancel: CancellationToken,
    progress_tx: mpsc::Sender<DownloadProgress>,
    format_selector: Option<&str>,
    cookie: Option<&str>,
    referer: Option<&str>,
    user_agent: Option<&str>,
) -> Result<PathBuf> {
    download_streaming_video_with_options(
        bin,
        url,
        output_path,
        cancel,
        progress_tx,
        format_selector,
        cookie,
        referer,
        user_agent,
        0,
        None,
        StallConfig::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn download_streaming_video_with_options(
    bin: &Path,
    url: &str,
    output_path: &Path,
    cancel: CancellationToken,
    progress_tx: mpsc::Sender<DownloadProgress>,
    format_selector: Option<&str>,
    cookie: Option<&str>,
    referer: Option<&str>,
    user_agent: Option<&str>,
    persisted_floor_bytes: u64,
    persisted_total_bytes: Option<u64>,
    stall_config: StallConfig,
) -> Result<PathBuf> {
    let actual_url = if url.contains("manifest.webmanifest") {
        if let Some(r) = referer {
            if is_youtube_url(r) {
                r
            } else {
                url
            }
        } else {
            url
        }
    } else {
        url
    };

    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    if let Some(parent) = output_path.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }

    let ffmpeg_bin = find_ffmpeg_binary();
    let target_ext = output_path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let is_audio = target_ext.eq_ignore_ascii_case("mp3");
    let (format_args, extract_mp3) = build_ytdlp_format_args(format_selector, is_audio, ffmpeg_bin.is_some());

    let mut final_path = output_path.to_path_buf();
    let fname = final_path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
    if fname.eq_ignore_ascii_case("watch") || fname.is_empty() {
        let parent = final_path.parent().unwrap_or(Path::new("."));
        let default_name = if is_audio || extract_mp3 { "Video_Audio.mp3" } else { "Video_Download.mp4" };
        final_path = parent.join(default_name);
    } else if !fname.contains('.') {
        final_path.set_extension(if is_audio || extract_mp3 { "mp3" } else { "mp4" });
    } else if extract_mp3 {
        final_path.set_extension("mp3");
    }

    // 1. Plan streams & total_job before download starts (`-J` requested_formats / cached JSON)
    let planned = query_planned_job_info(
        bin,
        actual_url,
        format_selector,
        &format_args,
        cookie,
        referer,
        user_agent,
    )
    .await;

    let mut tracker = StreamProgressTracker::new(planned);
    tracker.seed_from_disk(&final_path, persisted_floor_bytes, persisted_total_bytes);

    // Emit initial Connecting (or resumed position) snapshot before first yt-dlp bytes arrive
    let initial_status = if tracker.high_water_done_bytes > 0 {
        DownloadStatus::Downloading
    } else {
        DownloadStatus::Probing
    };
    let _ = progress_tx
        .send(tracker.current_snapshot(initial_status, &final_path, false))
        .await;

    let out_template = if extract_mp3 {
        let parent = final_path.parent().unwrap_or(Path::new("."));
        let stem = final_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Video_Audio");
        parent.join(format!("{}.%(ext)s", stem)).to_string_lossy().to_string()
    } else {
        final_path.to_string_lossy().to_string()
    };

    let mut args = vec![
        "--continue".to_string(),
        "-N".to_string(),
        "8".to_string(),
        "--newline".to_string(),
        "--progress-template".to_string(),
        "download:download:%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.filename)s".to_string(),
        "--progress-template".to_string(),
        "postprocess:postprocess:%(progress.status)s|%(progress.postprocessor)s".to_string(),
    ];

    if is_youtube_url(actual_url) {
        args.push("--extractor-args".to_string());
        args.push("youtube:player_client=android,web,default".to_string());
    } else {
        if let Some(c) = cookie {
            if !c.trim().is_empty() {
                args.push("--add-header".to_string());
                args.push(format!("Cookie: {}", c.trim()));
            }
        }
        if let Some(r) = referer {
            if !r.trim().is_empty() {
                args.push("--referer".to_string());
                args.push(r.trim().to_string());
            }
        }
        if let Some(ua) = user_agent {
            if !ua.trim().is_empty() {
                args.push("--user-agent".to_string());
                args.push(ua.trim().to_string());
            }
        }
    }

    if let Some(ref ffmpeg_path) = ffmpeg_bin {
        args.push("--ffmpeg-location".to_string());
        args.push(ffmpeg_path.to_string_lossy().to_string());
    }

    args.extend(format_args);
    args.push("-o".to_string());
    args.push(out_template);
    args.push(actual_url.to_string());

    let ytdlp_start = Instant::now();
    let redacted_url = redact_url_for_log(actual_url);
    let mut reconnected_once = false;

    let status = loop {
        let mut cmd = Command::new(bin);
        cmd.kill_on_drop(true);
        cmd.env("PYTHONIOENCODING", "utf-8");
        cmd.env("PYTHONUTF8", "1");
        cmd.args(&args);
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        crate::log_event(&format!(
            "YTDLP: start download (reconnect={}) binary='{}' url='{}'",
            reconnected_once,
            bin.display(),
            redacted_url
        ));

        let mut child = cmd.spawn().map_err(|e| {
            crate::log_event(&format!("YTDLP: failed to spawn yt-dlp: {}", e));
            DownloadError::Io(std::io::Error::other(format!("Failed to spawn yt-dlp: {}", e)))
        })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            DownloadError::Io(std::io::Error::other("Failed to capture yt-dlp stdout"))
        })?;

        let stderr = child.stderr.take();
        let last_stderr_lines = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::<String>::with_capacity(30),
        ));
        let stderr_holder = std::sync::Arc::clone(&last_stderr_lines);
        if let Some(err_stream) = stderr {
            tokio::spawn(async move {
                let mut lines = BufReader::new(err_stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        tracing::debug!("[yt-dlp stderr] {}", trimmed);
                        if let Ok(mut holder) = stderr_holder.lock() {
                            if holder.len() >= 30 {
                                holder.pop_front();
                            }
                            holder.push_back(trimmed.to_string());
                        }
                    }
                }
            });
        }

        let mut reader = BufReader::new(stdout).lines();
        let mut last_progress_send = Instant::now() - Duration::from_millis(100);
        let mut last_sent_phase: Option<StreamPhase> = None;
        let mut last_sent_step: Option<(u8, u8)> = None;
        let mut last_byte_advance_at = Instant::now();
        let mut prev_raw_bytes = tracker.high_water_done_bytes;
        let mut stall_reported = false;
        let mut should_reconnect = false;
        let tick_interval = (stall_config.stall_after / 4)
            .max(Duration::from_millis(20))
            .min(Duration::from_millis(250));
        let mut stall_ticker = tokio::time::interval(tick_interval);
        stall_ticker.tick().await;

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(DownloadError::Cancelled);
                }
                _ = stall_ticker.tick() => {
                    if tracker.is_processing {
                        continue;
                    }
                    let idle = last_byte_advance_at.elapsed();
                    if idle >= stall_config.reconnect_after && !reconnected_once {
                        reconnected_once = true;
                        should_reconnect = true;
                        let msg = format!(
                            "STALL_RECONNECT: No data received for {:.1}s on url='{}'; reconnecting once from {} bytes",
                            idle.as_secs_f64(),
                            redacted_url,
                            tracker.high_water_done_bytes
                        );
                        warn!("{}", msg);
                        crate::log_event(&msg);
                        let _ = child.kill().await;
                        break;
                    } else if idle >= stall_config.stall_after && !stall_reported {
                        stall_reported = true;
                        let cur_status = if tracker.high_water_done_bytes > 0 {
                            DownloadStatus::Downloading
                        } else {
                            DownloadStatus::Probing
                        };
                        let snap = tracker.current_snapshot(cur_status, &final_path, true);
                        let _ = progress_tx.send(snap).await;
                    }
                }
                line_res = reader.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            if let Some(snap) = tracker.feed_line(&line, &final_path) {
                                if snap.downloaded_bytes > prev_raw_bytes
                                    || matches!(snap.status, DownloadStatus::Processing)
                                {
                                    prev_raw_bytes = snap.downloaded_bytes;
                                    last_byte_advance_at = Instant::now();
                                    stall_reported = false;
                                }
                                let is_milestone = matches!(snap.status, DownloadStatus::Processing)
                                    || last_sent_phase != Some(snap.stream_phase)
                                    || last_sent_step != snap.stream_step;
                                if is_milestone || last_progress_send.elapsed() >= Duration::from_millis(50) {
                                    last_sent_phase = Some(snap.stream_phase);
                                    last_sent_step = snap.stream_step;
                                    let _ = progress_tx.send(snap).await;
                                    last_progress_send = Instant::now();
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            warn!("Error reading yt-dlp output line: {}", e);
                            break;
                        }
                    }
                }
            }
        }

        if should_reconnect {
            let _ = child.wait().await;
            tracker.seed_from_disk(&final_path, tracker.high_water_done_bytes, tracker.displayed_total_bytes);
            continue;
        }

        let exit_status = child.wait().await.map_err(DownloadError::Io)?;
        if !exit_status.success() {
            let ytdlp_duration = ytdlp_start.elapsed();
            let err_summary = {
                if let Ok(holder) = last_stderr_lines.lock() {
                    let relevant: Vec<String> = holder
                        .iter()
                        .filter(|l| {
                            l.contains("ERROR")
                                || l.contains("Error")
                                || l.contains("Forbidden")
                                || l.contains("HTTP")
                                || l.contains("failed")
                        })
                        .cloned()
                        .collect();
                    if !relevant.is_empty() {
                        relevant.join(" | ")
                    } else if !holder.is_empty() {
                        holder.iter().cloned().collect::<Vec<_>>().join(" | ")
                    } else {
                        format!("yt-dlp exited with status code: {:?}", exit_status.code())
                    }
                } else {
                    format!("yt-dlp exited with status code: {:?}", exit_status.code())
                }
            };
            crate::log_event(&format!(
                "YTDLP: download error summary after {:.2}s for url='{}': {}",
                ytdlp_duration.as_secs_f64(),
                redacted_url,
                err_summary
            ));
            return Err(DownloadError::Io(std::io::Error::other(err_summary)));
        }
        break exit_status;
    };

    let ytdlp_duration = ytdlp_start.elapsed();
    crate::log_event(&format!(
        "YTDLP: download exited in {:.2}s for url='{}' exit_code={:?}",
        ytdlp_duration.as_secs_f64(),
        redacted_url,
        status.code()
    ));

    // Determine actual saved file on disk (yt-dlp may merge or append extension)
    let actual_saved_path = if final_path.exists() {
        final_path
    } else {
        let mut resolved = output_path.to_path_buf();
        if let Some(parent) = final_path.parent() {
            if let Some(stem) = final_path.file_stem().and_then(|s| s.to_str()) {
                if let Ok(entries) = std::fs::read_dir(parent) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.is_file() {
                            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                                let after = name.strip_prefix(stem).unwrap_or("");
                                let is_temp = name.ends_with(".part")
                                    || name.ends_with(".ytdl")
                                    || name.contains(".part-Frag")
                                    || (after.starts_with(".f") && after[2..].contains('.'));
                                if name.starts_with(stem) && !is_temp {
                                    resolved = p;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        resolved
    };

    let actual_size = std::fs::metadata(&actual_saved_path).map(|m| m.len()).unwrap_or(0);
    let temps_removed = cleanup_and_verify_temp_stream_files(&actual_saved_path);
    if !actual_saved_path.exists() || actual_size == 0 || !temps_removed {
        return Err(DownloadError::Io(std::io::Error::other(format!(
            "Streaming video file '{:?}' verification failed (exists={}, size={}, temps_removed={})",
            actual_saved_path,
            actual_saved_path.exists(),
            actual_size,
            temps_removed
        ))));
    }

    // Final 100% progress event ONLY after merged file exists, size > 0, and temp stream files are removed
    let final_reported_bytes = actual_size.max(tracker.high_water_done_bytes);
    let final_prog = DownloadProgress {
        status: DownloadStatus::Completed,
        downloaded_bytes: final_reported_bytes,
        total_bytes: Some(final_reported_bytes),
        progress_ratio: Some(1.0),
        speed_bps: 0.0,
        eta_seconds: Some(0),
        segments: Vec::new(),
        file_path: actual_saved_path.clone(),
        stream_phase: tracker
            .current_snapshot(DownloadStatus::Completed, &actual_saved_path, false)
            .stream_phase,
        stream_step: None,
        stalled: false,
    };
    crate::log_event(&format!(
        "YTDLP_PROGRESS: phase=Completed done={} total={:?} pct=100.0%",
        final_prog.downloaded_bytes, final_prog.total_bytes
    ));
    let _ = progress_tx.send(final_prog).await;

    info!("Streaming video download completed: {:?}", actual_saved_path);
    Ok(actual_saved_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_streaming_site() {
        assert!(is_streaming_site("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(is_streaming_site("https://youtu.be/dQw4w9WgXcQ"));
        assert!(is_streaming_site("https://vimeo.com/12345678"));
        assert!(is_streaming_site("https://www.tiktok.com/@user/video/123"));
        assert!(is_streaming_site("https://www.facebook.com/reel/123456789"));
        assert!(is_streaming_site("https://fb.watch/abcd1234/"));
        assert!(is_streaming_site("https://www.instagram.com/reel/abc123/"));
        assert!(is_streaming_site("https://x.com/user/status/123456"));
        assert!(is_streaming_site("https://www.threads.net/@user/post/123"));
        assert!(is_streaming_site("https://rumble.com/v12345-test.html"));
        assert!(is_streaming_site("https://kick.com/channel"));
        assert!(is_streaming_site("https://streamable.com/abcdef"));
        assert!(is_streaming_site("https://example.com/live/playlist.m3u8"));
        assert!(is_streaming_site("https://stream.local.net/video/dash.mpd"));
        assert!(!is_streaming_site("https://example.com/files/archive.zip"));
        assert!(!is_streaming_site("https://filecr.com/file-download/?id=123"));
        assert!(!is_streaming_site("https://www.dropbox.com/s/abc/file.mp4"));
    }

    #[test]
    fn test_find_ytdlp_binary() {
        let bin = find_ytdlp_binary();
        assert!(bin.is_some());
    }

    #[test]
    fn test_find_ffmpeg_binary() {
        let bin = find_ffmpeg_binary();
        assert!(bin.is_some());
    }

    #[test]
    fn test_normalize_streaming_url() {
        let url_with_list = "https://www.youtube.com/watch?v=qpS7tc1KVwI&list=RDqpS7tc1KVwI&start_radio=1";
        assert_eq!(
            normalize_streaming_url(url_with_list),
            "https://www.youtube.com/watch?v=qpS7tc1KVwI"
        );
        let playlist_only = "https://www.youtube.com/playlist?list=PL123456789";
        assert_eq!(
            normalize_streaming_url(playlist_only),
            "https://www.youtube.com/playlist?list=PL123456789"
        );
    }

    #[test]
    fn test_normalize_url_key() {
        // YouTube variants
        assert_eq!(
            normalize_url_key("https://www.youtube.com/watch?v=B402rKl4bUg"),
            "youtube:B402rKl4bUg"
        );
        assert_eq!(
            normalize_url_key("https://www.youtube.com/watch?v=B402rKl4bUg&list=RD123&index=2&t=45s&si=abc"),
            "youtube:B402rKl4bUg"
        );
        assert_eq!(
            normalize_url_key("https://youtu.be/B402rKl4bUg?si=xyz&feature=share"),
            "youtube:B402rKl4bUg"
        );
        assert_eq!(
            normalize_url_key("https://www.youtube.com/shorts/B402rKl4bUg?feature=share"),
            "youtube:B402rKl4bUg"
        );
        assert_eq!(
            normalize_url_key("https://www.youtube.com/embed/B402rKl4bUg"),
            "youtube:B402rKl4bUg"
        );
        assert_eq!(
            normalize_url_key("https://music.youtube.com/watch?v=B402rKl4bUg"),
            "youtube:B402rKl4bUg"
        );
        assert_eq!(
            normalize_url_key("https://m.youtube.com/watch?v=B402rKl4bUg"),
            "youtube:B402rKl4bUg"
        );
        assert_eq!(
            normalize_url_key("https://www.youtube.com/live/B402rKl4bUg"),
            "youtube:B402rKl4bUg"
        );

        // Non-YouTube sites
        assert_eq!(
            normalize_url_key("https://Example.COM/file.iso#part1"),
            "https://example.com/file.iso"
        );
        assert_eq!(
            normalize_url_key("https://EXAMPLE.COM/files/file.iso?utm_source=twitter&utm_medium=social&si=123&token=abc"),
            "https://example.com/files/file.iso?token=abc"
        );
        assert_eq!(normalize_url_key(""), "");
    }

    #[test]
    fn test_format_quality_size_rules() {
        // Unknown or 0 -> "—"
        assert_eq!(format_quality_size(None, false), "—");
        assert_eq!(format_quality_size(Some(0), false), "—");
        assert_eq!(format_quality_size(None, true), "—");

        // Below 10 MB: 1 decimal, e.g. 7.5 MB
        let bytes_7_5_mb = (7.5f64 * 1024.0 * 1024.0).round() as u64;
        assert_eq!(format_quality_size(Some(bytes_7_5_mb), false), "7.5 MB");
        assert_eq!(format_quality_size(Some(bytes_7_5_mb), true), "~7.5 MB");

        // 10 to 999 MB: no decimals, e.g. 150 MB, 85 MB, 55 MB, 25 MB
        let bytes_150_mb = 150 * 1024 * 1024;
        assert_eq!(format_quality_size(Some(bytes_150_mb), false), "150 MB");
        assert_eq!(format_quality_size(Some(bytes_150_mb), true), "~150 MB");

        let bytes_85_mb = 85 * 1024 * 1024;
        assert_eq!(format_quality_size(Some(bytes_85_mb), false), "85 MB");

        let bytes_55_mb = 55 * 1024 * 1024;
        assert_eq!(format_quality_size(Some(bytes_55_mb), false), "55 MB");

        let bytes_25_mb = 25 * 1024 * 1024;
        assert_eq!(format_quality_size(Some(bytes_25_mb), false), "25 MB");

        // GB: 2 decimals, e.g. 1.24 GB
        let bytes_1_24_gb = (1.24f64 * 1024.0 * 1024.0 * 1024.0).round() as u64;
        assert_eq!(format_quality_size(Some(bytes_1_24_gb), false), "1.24 GB");
        assert_eq!(format_quality_size(Some(bytes_1_24_gb), true), "~1.24 GB");
    }

    #[test]
    fn test_parse_compact_formats_max_720p() {
        let json = serde_json::json!({
            "id": "test_720p",
            "title": "Short 720p Video - YouTube",
            "duration": 30,
            "is_live": false,
            "formats": [
                {
                    "format_id": "140",
                    "ext": "m4a",
                    "vcodec": "none",
                    "acodec": "mp4a.40.2",
                    "abr": 128.0,
                    "filesize": 480_000
                },
                {
                    "format_id": "136",
                    "ext": "mp4",
                    "height": 720,
                    "vcodec": "avc1.4D401F",
                    "acodec": "none",
                    "tbr": 1200.0,
                    "filesize": 4_500_000
                },
                {
                    "format_id": "134",
                    "ext": "mp4",
                    "height": 360,
                    "vcodec": "avc1.4D401E",
                    "acodec": "none",
                    "tbr": 400.0,
                    "filesize": 1_500_000
                }
            ]
        });

        let compact = parse_compact_video_formats(&json, "https://youtube.com/watch?v=test_720p");
        assert_eq!(compact.title, "Short 720p Video");
        assert_eq!(compact.is_live, false);

        // Max resolution is 720p -> must NOT have 1080p, 1440p, or 2160p row
        let labels: Vec<&str> = compact.qualities.iter().map(|q| q.label.as_str()).collect();
        assert_eq!(labels, vec!["720p", "360p"]);
        assert!(!labels.contains(&"1080p"), "Video topping out at 720p must not have 1080p row");

        // Row sizes: 720p is 4_500_000 + 480_000 = 4_980_000 = 4.7 MB (under 10MB -> 1 dec)
        let row_720 = &compact.qualities[0];
        assert_eq!(row_720.format_id, "136+140");
        assert_eq!(row_720.size, Some(4_980_000));
        assert_eq!(row_720.size_formatted, "4.7 MB");

        // Best available row
        assert!(compact.best.is_some());
        let best = compact.best.unwrap();
        assert_eq!(best.label, "Best available");
        assert_eq!(best.height, Some(720));
        assert_eq!(best.size_formatted, "Auto · 720p · 4.7 MB");

        // Audio row
        assert!(compact.audio.is_some());
        let audio = compact.audio.unwrap();
        assert_eq!(audio.label, "Audio only");
        assert_eq!(audio.size, Some(480_000));
    }

    #[test]
    fn test_parse_compact_formats_live_stream() {
        let json = serde_json::json!({
            "id": "live_video",
            "title": "Breaking News Live - YouTube",
            "duration": null,
            "is_live": true,
            "live_status": "is_live",
            "formats": [
                {
                    "format_id": "95",
                    "ext": "mp4",
                    "height": 1080,
                    "vcodec": "avc1.640028",
                    "acodec": "mp4a.40.2"
                },
                {
                    "format_id": "94",
                    "ext": "mp4",
                    "height": 720,
                    "vcodec": "avc1.4D401F",
                    "acodec": "mp4a.40.2"
                }
            ]
        });

        let compact = parse_compact_video_formats(&json, "https://youtube.com/watch?v=live_video");
        assert_eq!(compact.is_live, true);

        // Live stream: no sizes!
        for q in &compact.qualities {
            assert!(q.size.is_none(), "Live stream must have no size number");
            assert_eq!(q.size_formatted, "—", "Live stream size must be —");
        }
        let best = compact.best.unwrap();
        assert_eq!(best.size_formatted, "Auto · 1080p", "Best available on live stream must show no size number");
    }

    #[test]
    fn test_combine_format_selector_and_ytdlp_args() {
        // Explicit height with format_id
        let sel_720 = combine_format_selector(Some("136+140"), Some("720p"));
        assert_eq!(sel_720.as_deref(), Some("136+140|720p"));
        let (args_720, is_mp3_720) = build_ytdlp_format_args(sel_720.as_deref(), false, true);
        assert!(!is_mp3_720);
        assert_eq!(args_720[0], "-f");
        assert!(args_720[1].starts_with("136+140/bestvideo[height<=720]"), "got {}", args_720[1]);

        // Height fallback without format_id (DEFAULT_QUALITIES)
        let sel_480 = combine_format_selector(None, Some("480p"));
        assert_eq!(sel_480.as_deref(), Some("480p"));
        let (args_480, _) = build_ytdlp_format_args(sel_480.as_deref(), false, true);
        assert!(args_480[1].starts_with("bestvideo[height<=480]"), "got {}", args_480[1]);

        let sel_360 = combine_format_selector(Some("best"), Some("360p"));
        assert_eq!(sel_360.as_deref(), Some("360p"));
        let (args_360, _) = build_ytdlp_format_args(sel_360.as_deref(), false, false);
        assert!(args_360[1].starts_with("best[height<=360]"), "got {}", args_360[1]);

        // Audio with concrete format_id still passes -x --audio-format mp3 when ffmpeg is present
        let sel_aud_fid = combine_format_selector(Some("140"), Some("Audio only"));
        assert_eq!(sel_aud_fid.as_deref(), Some("audio:140"));
        let (args_aud_fid, is_mp3_fid) = build_ytdlp_format_args(sel_aud_fid.as_deref(), true, true);
        assert!(is_mp3_fid);
        assert_eq!(
            args_aud_fid,
            vec!["-f", "140/bestaudio/best", "-x", "--audio-format", "mp3"]
        );

        // Audio without format_id
        let sel_aud = combine_format_selector(None, Some("audio"));
        assert_eq!(sel_aud.as_deref(), Some("audio"));
        let (args_aud, is_mp3) = build_ytdlp_format_args(sel_aud.as_deref(), true, true);
        assert!(is_mp3);
        assert_eq!(
            args_aud,
            vec!["-f", "bestaudio/best", "-x", "--audio-format", "mp3"]
        );

        // Best available / stream fallbacks
        let sel_best = combine_format_selector(None, Some("Best available"));
        assert_eq!(sel_best.as_deref(), Some("best"));
        let (args_best, _) = build_ytdlp_format_args(sel_best.as_deref(), false, true);
        assert!(args_best[1].starts_with("bestvideo[ext=mp4]+bestaudio[ext=m4a]"), "got {}", args_best[1]);

        let sel_stream = combine_format_selector(None, Some("stream"));
        assert_eq!(sel_stream.as_deref(), Some("best"));
    }
}
