use std::path::{Path, PathBuf};
use directories::UserDirs;
use serde::{Deserialize, Serialize};

/// Resolve Windows' Downloads folder (`FOLDERID_Downloads` via `SHGetKnownFolderPath`),
/// falling back to the user's Downloads directory on non-Windows platforms.
/// Never falls back to the Documents library.
pub fn windows_downloads_dir() -> PathBuf {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        #[repr(C)]
        struct KnownFolderGuid {
            data1: u32,
            data2: u16,
            data3: u16,
            data4: [u8; 8],
        }

        // FOLDERID_Downloads = {374DE290-123F-4565-9164-39C4925E467B}
        const FOLDERID_DOWNLOADS: KnownFolderGuid = KnownFolderGuid {
            data1: 0x374DE290,
            data2: 0x123F,
            data3: 0x4565,
            data4: [0x91, 0x64, 0x39, 0xC4, 0x92, 0x5E, 0x46, 0x7B],
        };

        #[link(name = "shell32")]
        extern "system" {
            fn SHGetKnownFolderPath(
                rfid: *const KnownFolderGuid,
                dwFlags: u32,
                hToken: *mut std::ffi::c_void,
                ppszPath: *mut *mut u16,
            ) -> i32;
        }

        #[link(name = "ole32")]
        extern "system" {
            fn CoTaskMemFree(pv: *mut std::ffi::c_void);
        }

        unsafe {
            let mut pwstr: *mut u16 = std::ptr::null_mut();
            let hr = SHGetKnownFolderPath(
                &FOLDERID_DOWNLOADS,
                0,
                std::ptr::null_mut(),
                &mut pwstr,
            );
            let resolved = if hr == 0 && !pwstr.is_null() {
                let mut len = 0usize;
                while *pwstr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(pwstr, len);
                let os_str = OsString::from_wide(slice);
                if os_str.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(os_str))
                }
            } else {
                None
            };
            if !pwstr.is_null() {
                CoTaskMemFree(pwstr as *mut std::ffi::c_void);
            }
            if let Some(dir) = resolved {
                return dir;
            }
        }
    }

    UserDirs::new()
        .and_then(|u| u.download_dir().map(Path::to_path_buf))
        .unwrap_or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|p| PathBuf::from(p).join("Downloads"))
                .unwrap_or_else(|| PathBuf::from("Downloads"))
        })
}

/// Returns true if the given path string is inside a OneDrive folder.
pub fn is_onedrive_path(path: &str) -> bool {
    path.to_ascii_lowercase().contains("onedrive")
}

/// Categories for downloaded files with predefined extension sets and target directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Video,
    Music,
    Documents,
    Compressed,
    Programs,
    #[serde(alias = "general")]
    Other,
}

impl Category {
    /// Legacy alias for `Category::Other`.
    #[allow(non_upper_case_globals)]
    pub const General: Self = Self::Other;

    /// Detect the category based on the file extension.
    pub fn detect_from_filename(filename: &str) -> Self {
        let path = Path::new(filename);
        let ext = match path.extension().and_then(|e| e.to_str()) {
            Some(e) => e.to_ascii_lowercase(),
            None => return Category::Other,
        };

        match ext.as_str() {
            "mp4" | "mkv" | "avi" | "mov" | "flv" | "wmv" | "webm" | "m4v" | "3gp" | "ts" => {
                Category::Video
            }
            "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "alac" => {
                Category::Music
            }
            // Use "Documents" only for document types (pdf, doc, docx, xls, xlsx, ppt, pptx, txt, epub, odt, csv)
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "epub" | "odt"
            | "csv" => Category::Documents,
            "zip" | "rar" | "7z" | "iso" | "tar" | "gz" | "bz2" | "xz" | "dmg" | "tgz" => {
                Category::Compressed
            }
            "exe" | "msi" | "bat" | "msix" | "cmd" | "appx" => Category::Programs,
            "bin" | "dat" | _ => Category::Other,
        }
    }

    /// Display name of the category.
    pub fn name(&self) -> &'static str {
        match self {
            Category::Video => "Video",
            Category::Music => "Music",
            Category::Documents => "Documents",
            Category::Compressed => "Compressed",
            Category::Programs => "Programs",
            Category::Other => "Other",
        }
    }

    /// Resolve the default download directory for this category from Windows' Downloads folder,
    /// using the category as a subfolder when `folder_per_category` is enabled.
    /// Never uses the Windows Documents library as a download folder.
    pub fn default_dir_for(&self, folder_per_category: bool) -> PathBuf {
        let base_download_dir = windows_downloads_dir();
        if !folder_per_category {
            return base_download_dir;
        }

        match self {
            Category::Video => base_download_dir.join("Video"),
            Category::Music => base_download_dir.join("Music"),
            Category::Documents => base_download_dir.join("Documents"),
            Category::Compressed => base_download_dir.join("Compressed"),
            Category::Programs => base_download_dir.join("Programs"),
            Category::Other => base_download_dir,
        }
    }

    /// Resolve the default download directory for this category (Windows' Downloads folder by default).
    pub fn default_dir(&self) -> PathBuf {
        windows_downloads_dir()
    }

    /// Parse a category name string.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "video" | "videos" => Some(Category::Video),
            "music" | "audio" => Some(Category::Music),
            "documents" | "document" | "docs" => Some(Category::Documents),
            "compressed" | "archives" | "archive" => Some(Category::Compressed),
            "programs" | "program" | "apps" => Some(Category::Programs),
            "other" | "general" => Some(Category::Other),
            _ => None,
        }
    }
}

/// Canonical unified categorization function based on filename and optional MIME type.
pub fn categorize(filename: Option<&str>, mime: Option<&str>) -> Category {
    // 1. Try filename extension first
    if let Some(f) = filename {
        let cat = Category::detect_from_filename(f);
        if cat != Category::Other {
            return cat;
        }
        // If filename explicitly has an extension (such as .bin, .dat, or unknown .xyz),
        // keep it in Other rather than letting generic MIME headers misclassify it.
        if Path::new(f).extension().and_then(|e| e.to_str()).map(|e| !e.is_empty()).unwrap_or(false) {
            return Category::Other;
        }
    }

    // 2. Try MIME type only when filename has no extension
    if let Some(m) = mime {
        let m_lower = m.trim().to_ascii_lowercase();
        if m_lower.starts_with("video/") {
            return Category::Video;
        } else if m_lower.starts_with("audio/") {
            return Category::Music;
        } else if m_lower == "application/pdf"
            || m_lower == "application/msword"
            || m_lower == "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            || m_lower == "application/vnd.ms-excel"
            || m_lower == "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            || m_lower == "application/vnd.ms-powerpoint"
            || m_lower == "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            || m_lower == "application/epub+zip"
            || m_lower == "application/vnd.oasis.opendocument.text"
            || m_lower.starts_with("text/plain")
            || m_lower.starts_with("text/csv")
        {
            return Category::Documents;
        } else if m_lower.contains("zip")
            || m_lower.contains("tar")
            || m_lower.contains("compressed")
            || m_lower.contains("gzip")
            || m_lower.contains("7z")
            || m_lower.contains("rar")
            || m_lower.contains("iso9660")
        {
            return Category::Compressed;
        } else if m_lower.contains("application/x-msdownload")
            || m_lower.contains("application/x-executable")
            || m_lower.contains("application/vnd.microsoft.portable-executable")
            || m_lower.contains("application/x-msdos-program")
            || m_lower.contains("application/x-msi")
            || m_lower.contains("application/msix")
        {
            return Category::Programs;
        }
    }

    Category::Other
}

/// Category filter enum for UI navigation and querying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CategoryFilter {
    All,
    Video,
    Music,
    Documents,
    Compressed,
    Programs,
    Other,
}

impl CategoryFilter {
    /// Human-friendly display name of the category filter.
    pub fn name(&self) -> &'static str {
        match self {
            Self::All => "All Categories",
            Self::Video => "Video",
            Self::Music => "Music",
            Self::Documents => "Documents",
            Self::Compressed => "Compressed",
            Self::Programs => "Programs",
            Self::Other => "Other",
        }
    }

    /// Check whether a category string (e.g. from DownloadRecord) matches this filter.
    pub fn matches(&self, category_str: &str) -> bool {
        match self {
            Self::All => true,
            Self::Video => category_str.eq_ignore_ascii_case("Video"),
            Self::Music => category_str.eq_ignore_ascii_case("Music"),
            Self::Documents => category_str.eq_ignore_ascii_case("Documents"),
            Self::Compressed => category_str.eq_ignore_ascii_case("Compressed"),
            Self::Programs => category_str.eq_ignore_ascii_case("Programs"),
            Self::Other => {
                let s = category_str.trim().to_ascii_lowercase();
                s == "general" || s == "other" || (!["video", "music", "documents", "compressed", "programs"].contains(&s.as_str()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_category_detection() {
        assert_eq!(Category::detect_from_filename("movie.mp4"), Category::Video);
        assert_eq!(Category::detect_from_filename("TRACK.FLAC"), Category::Music);
        assert_eq!(Category::detect_from_filename("report.final.pdf"), Category::Documents);
        assert_eq!(Category::detect_from_filename("sheet.xlsx"), Category::Documents);
        assert_eq!(Category::detect_from_filename("slides.pptx"), Category::Documents);
        assert_eq!(Category::detect_from_filename("book.epub"), Category::Documents);
        assert_eq!(Category::detect_from_filename("notes.odt"), Category::Documents);
        assert_eq!(Category::detect_from_filename("table.csv"), Category::Documents);
        assert_eq!(Category::detect_from_filename("readme.md"), Category::Other);
        assert_eq!(Category::detect_from_filename("100MB.bin"), Category::Other);
        assert_eq!(Category::detect_from_filename("payload.dat"), Category::Other);
        assert_eq!(Category::detect_from_filename("backup.tar.gz"), Category::Compressed);
        assert_eq!(Category::detect_from_filename("ubuntu.iso"), Category::Compressed);
        assert_eq!(Category::detect_from_filename("archive.7z"), Category::Compressed);
        assert_eq!(Category::detect_from_filename("archive.rar"), Category::Compressed);
        assert_eq!(Category::detect_from_filename("bundle.tar"), Category::Compressed);
        assert_eq!(Category::detect_from_filename("installer.exe"), Category::Programs);
        assert_eq!(Category::detect_from_filename("setup.msi"), Category::Programs);
        assert_eq!(Category::detect_from_filename("script.bat"), Category::Programs);
        assert_eq!(Category::detect_from_filename("package.msix"), Category::Programs);
        assert_eq!(Category::detect_from_filename("unknown.xyz"), Category::Other);
        assert_eq!(Category::detect_from_filename("no_extension"), Category::Other);
    }

    #[test]
    fn test_categorize_unified_function() {
        // Filename priority
        assert_eq!(categorize(Some("test.mp4"), Some("audio/mpeg")), Category::Video);
        assert_eq!(categorize(Some("song.mp3"), None), Category::Music);
        assert_eq!(categorize(Some("archive.zip"), None), Category::Compressed);
        assert_eq!(categorize(Some("setup.msi"), None), Category::Programs);
        assert_eq!(categorize(Some("document.docx"), None), Category::Documents);
        assert_eq!(categorize(Some("100MB.bin"), Some("text/plain")), Category::Other);
        assert_eq!(categorize(Some("data.dat"), Some("application/octet-stream")), Category::Other);

        // MIME fallback when filename lacks known extension
        assert_eq!(categorize(Some("download"), Some("video/mp4")), Category::Video);
        assert_eq!(categorize(Some("stream"), Some("audio/ogg")), Category::Music);
        assert_eq!(categorize(None, Some("application/pdf")), Category::Documents);
        assert_eq!(categorize(None, Some("application/zip")), Category::Compressed);
        assert_eq!(categorize(Some("binary"), Some("application/x-msdownload")), Category::Programs);

        // Unknown / HTML not classified as Documents
        assert_eq!(categorize(Some("file.xyz"), Some("application/octet-stream")), Category::Other);
        assert_eq!(categorize(None, Some("text/html")), Category::Other);
        assert_eq!(categorize(None, None), Category::Other);
    }

    #[test]
    fn test_category_directories() {
        let base = windows_downloads_dir();
        assert!(!base.as_os_str().is_empty());
        // Default folder (folder_per_category = false) is Windows Downloads, never Documents library
        for cat in [
            Category::Video,
            Category::Music,
            Category::Documents,
            Category::Compressed,
            Category::Programs,
            Category::Other,
        ] {
            let dir_off = cat.default_dir_for(false);
            assert_eq!(dir_off, base);
            let dir_on = cat.default_dir_for(true);
            assert!(dir_on.starts_with(&base));
        }
        assert_eq!(Category::Documents.default_dir_for(true), base.join("Documents"));
        assert_eq!(Category::Other.default_dir_for(true), base);
    }

    #[test]
    fn test_category_filter_matches() {
        assert!(CategoryFilter::All.matches("Video"));
        assert!(CategoryFilter::All.matches("Anything"));

        assert!(CategoryFilter::Video.matches("Video"));
        assert!(CategoryFilter::Video.matches("video"));
        assert!(!CategoryFilter::Video.matches("Music"));

        assert!(CategoryFilter::Music.matches("Music"));
        assert!(CategoryFilter::Music.matches("music"));
        assert!(!CategoryFilter::Music.matches("Video"));

        assert!(CategoryFilter::Documents.matches("Documents"));
        assert!(CategoryFilter::Documents.matches("documents"));

        assert!(CategoryFilter::Compressed.matches("Compressed"));
        assert!(CategoryFilter::Compressed.matches("compressed"));

        assert!(CategoryFilter::Programs.matches("Programs"));
        assert!(CategoryFilter::Programs.matches("programs"));

        assert!(CategoryFilter::Other.matches("General"));
        assert!(CategoryFilter::Other.matches("Other"));
        assert!(CategoryFilter::Other.matches("other"));
        assert!(CategoryFilter::Other.matches("Unknown"));
        assert!(!CategoryFilter::Other.matches("Video"));
    }
}
