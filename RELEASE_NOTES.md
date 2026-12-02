# Cosmo Downloader v1.2.9

A fast, reliable multi-segment download manager for **Windows 10 and Windows 11**, paired with redesigned browser extensions for Google Chrome, Microsoft Edge, Brave, Opera, and Mozilla Firefox.

---

## What's New in v1.2.9

### 🗓️ Per-File Download Scheduler
- **Dedicated Right-Click Scheduling**: Added **Schedule download...** (and **Edit schedule...** / **Cancel schedule** when scheduled) to the downloads table context menu, supporting both individual files and multi-file selections while hiding scheduling on completed items.
- **12h & 24h Schedule Dialog**: Clean modal **Schedule download** window with a file summary card, persistent **12h | 24h** time format switch (with automatic live conversion), **Start at** and **Stop at** inputs (with inline toggle and overnight rollover support), **Once | Daily** repeat modes, and **When finished** post-completion actions (`Do nothing`, `Exit Cosmo Downloader`, `Shut down computer`).
- **Persistent Queue Integration**: Per-file schedules save to SQLite (`file_schedules`), display an amber clock badge (`Starts 02:00` / `Starts 02:00 AM`) in the Status column, resume and pause automatically at scheduled windows, catch up missed `Once` schedules on next launch (or advance `Daily` schedules to their next occurrence), and replace the legacy global Options > Scheduler tab.

### ⚡ Continuous Progress, Pause/Resume Reliability & Installer Layout
- **Monotonic Multi-Phase Progress & Controls**: Unified progress bar, percentage, taskbar indicator, and speed smoothing across multi-segment HTTP, `yt-dlp` / `ffmpeg` streaming phases, and serialized Pause/Resume/Cancel controls (`request_pause` / `request_resume`).
- **Page Title Forwarding & Filename Resolution**: Browser extensions, native messaging host, and HTTP bridge now forward page titles for cleaner streaming video filenames.
- **Structured Windows Installation Layout**: Organized helper binaries (`bin\`), icons (`resources\`), and browser native messaging manifests (`extensions\manifests\`) cleanly in the Inno Setup installer.

---

## Release Assets

| File | Description |
| :--- | :--- |
| `CosmoDownloader-Setup-v1.2.9.exe` | **Windows Installer (Recommended)** — Installs Cosmo Downloader (`v1.2.9`), desktop/start shortcuts, `yt-dlp` / `ffmpeg`, and registers browser native messaging hosts. Seamlessly upgrades existing installations. |
| `CosmoDownloader.exe` | Standalone Windows desktop application binary (`v1.2.9`). |
| `CosmoDownloader-v1.2.9-windows-x64.zip` | Standalone Portable Windows package (`v1.2.9`) containing all executables, helper tools, and browser extensions. |
| `CosmoDownloader-Chrome-Edge-Brave-Opera-Extension-v1.2.9.zip` | **All-in-One** unified browser extension package for Google Chrome, Microsoft Edge, Brave, and Opera (`v1.2.9`). |

---

## Quick Install (Windows)

1. Download and run **`CosmoDownloader-Setup-v1.2.9.exe`** (or use the standalone `CosmoDownloader.exe`).
2. **Chrome / Microsoft Edge / Brave / Opera:**
   - Extract **`CosmoDownloader-Chrome-Edge-Brave-Opera-Extension-v1.2.9.zip`**.
   - Open your browser's extensions management page (`chrome://extensions`, `edge://extensions`, `brave://extensions`, `opera://extensions`).
   - Enable **Developer mode** (top-right toggle).
   - Click **Load unpacked** and select the extracted extension folder.
3. Videos played on YouTube, Facebook, or any streaming website will now show the Cosmo download button and download smoothly with full multi-segment acceleration.
