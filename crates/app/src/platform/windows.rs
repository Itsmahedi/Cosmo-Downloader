#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

pub const CREATE_NO_WINDOW: u32 = 0x08000000;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static SUBCLASS_INSTALLED: AtomicBool = AtomicBool::new(false);
static PREV_WNDPROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static EGUI_CTX_FOR_SHUTDOWN: OnceLock<eframe::egui::Context> = OnceLock::new();

pub const SHUTDOWN_EVENT_NAME: &[u8] = b"Local\\CosmoDownloader_Shutdown_Event\0";

#[repr(C)]
#[allow(non_snake_case)]
pub struct SHELLEXECUTEINFOW {
    pub cbSize: u32,
    pub fMask: u32,
    pub hwnd: *mut std::ffi::c_void,
    pub lpVerb: *const u16,
    pub lpFile: *const u16,
    pub lpParameters: *const u16,
    pub lpDirectory: *const u16,
    pub nShow: i32,
    pub hInstApp: *mut std::ffi::c_void,
    pub lpIDList: *mut std::ffi::c_void,
    pub lpClass: *const u16,
    pub hkeyClass: *mut std::ffi::c_void,
    pub dwHotKey: u32,
    pub hIconOrMonitor: *mut std::ffi::c_void,
    pub hProcess: *mut std::ffi::c_void,
}

#[link(name = "shell32")]
#[link(name = "ole32")]
extern "system" {
    pub fn CoInitializeEx(pvReserved: *mut std::ffi::c_void, dwCoInit: u32) -> i32;
    pub fn CoUninitialize();
    pub fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        lpOperation: *const u16,
        lpFile: *const u16,
        lpParameters: *const u16,
        lpDirectory: *const u16,
        nShowCmd: i32,
    ) -> isize;
    pub fn ShellExecuteExW(pExecInfo: *mut SHELLEXECUTEINFOW) -> i32;
    pub fn ILCreateFromPathW(pszPath: *const u16) -> *mut std::ffi::c_void;
    pub fn ILFree(pidl: *mut std::ffi::c_void);
    pub fn SHOpenFolderAndSelectItems(
        pidlFolder: *const std::ffi::c_void,
        cidl: u32,
        apidl: *const *const std::ffi::c_void,
        dwFlags: u32,
    ) -> i32;
    pub fn CoCreateInstance(
        rclsid: *const WinGuid,
        pUnkOuter: *mut std::ffi::c_void,
        dwClsContext: u32,
        riid: *const WinGuid,
        ppv: *mut *mut std::ffi::c_void,
    ) -> i32;
}

#[repr(C)]
pub struct WinGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

pub const CLSID_TASKBAR_LIST: WinGuid = WinGuid {
    data1: 0x56FDF344,
    data2: 0xFD6D,
    data3: 0x11D0,
    data4: [0x95, 0x8A, 0x00, 0x60, 0x97, 0xC9, 0xA0, 0x90],
};

pub const IID_ITASKBAR_LIST3: WinGuid = WinGuid {
    data1: 0xEA1AFB91,
    data2: 0x9E28,
    data3: 0x4B86,
    data4: [0x90, 0xE9, 0x9E, 0x9F, 0x8A, 0x5E, 0xEF, 0xAF],
};

pub const TBPF_NOPROGRESS: u32 = 0x0;
pub const TBPF_INDETERMINATE: u32 = 0x1;
pub const TBPF_NORMAL: u32 = 0x2;
pub const TBPF_ERROR: u32 = 0x4;
pub const TBPF_PAUSED: u32 = 0x8;

#[repr(C)]
struct ITaskbarList3Vtbl {
    query_interface: usize,
    add_ref: unsafe extern "system" fn(this: *mut std::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(this: *mut std::ffi::c_void) -> u32,
    hr_init: unsafe extern "system" fn(this: *mut std::ffi::c_void) -> i32,
    add_tab: unsafe extern "system" fn(this: *mut std::ffi::c_void, hwnd: *mut std::ffi::c_void) -> i32,
    delete_tab: unsafe extern "system" fn(this: *mut std::ffi::c_void, hwnd: *mut std::ffi::c_void) -> i32,
    activate_tab: usize,
    set_active_alt: usize,
    mark_fullscreen_window: usize,
    set_progress_value: unsafe extern "system" fn(this: *mut std::ffi::c_void, hwnd: *mut std::ffi::c_void, ull_completed: u64, ull_total: u64) -> i32,
    set_progress_state: unsafe extern "system" fn(this: *mut std::ffi::c_void, hwnd: *mut std::ffi::c_void, tbp_flags: u32) -> i32,
}

pub fn remove_window_from_taskbar(hwnd: *mut std::ffi::c_void) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let _ = CoInitializeEx(std::ptr::null_mut(), 2);
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        if CoCreateInstance(&CLSID_TASKBAR_LIST, std::ptr::null_mut(), 1, &IID_ITASKBAR_LIST3, &mut ptr) == 0 && !ptr.is_null() {
            let vtbl = *(ptr as *mut *mut ITaskbarList3Vtbl);
            let _ = ((*vtbl).hr_init)(ptr);
            let _ = ((*vtbl).delete_tab)(ptr, hwnd);
            let _ = ((*vtbl).release)(ptr);
        }
        CoUninitialize();
    }
}

pub fn add_window_to_taskbar(hwnd: *mut std::ffi::c_void) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let _ = CoInitializeEx(std::ptr::null_mut(), 2);
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        if CoCreateInstance(&CLSID_TASKBAR_LIST, std::ptr::null_mut(), 1, &IID_ITASKBAR_LIST3, &mut ptr) == 0 && !ptr.is_null() {
            let vtbl = *(ptr as *mut *mut ITaskbarList3Vtbl);
            let _ = ((*vtbl).hr_init)(ptr);
            let _ = ((*vtbl).add_tab)(ptr, hwnd);
            let _ = ((*vtbl).release)(ptr);
        }
        CoUninitialize();
    }
}

pub fn update_taskbar_progress(hwnd: *mut std::ffi::c_void, flags: u32, completed: u64, total: u64) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let _ = CoInitializeEx(std::ptr::null_mut(), 2);
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // CLSCTX_INPROC_SERVER = 1
        if CoCreateInstance(&CLSID_TASKBAR_LIST, std::ptr::null_mut(), 1, &IID_ITASKBAR_LIST3, &mut ptr) == 0 && !ptr.is_null() {
            let vtbl = *(ptr as *mut *mut ITaskbarList3Vtbl);
            let _ = ((*vtbl).hr_init)(ptr);
            let _ = ((*vtbl).set_progress_state)(ptr, hwnd, flags);
            if total > 0 && flags != TBPF_NOPROGRESS {
                let _ = ((*vtbl).set_progress_value)(ptr, hwnd, completed, total);
            }
            let _ = ((*vtbl).release)(ptr);
        }
        CoUninitialize();
    }
}

pub fn set_taskbar_progress(flags: u32, completed: u64, total: u64) {
    let main_hwnd = get_main_dashboard_window();
    if !main_hwnd.is_null() {
        update_taskbar_progress(main_hwnd, flags, completed, total);
    }
    let dlg_hwnd = get_dialog_window();
    if !dlg_hwnd.is_null() {
        update_taskbar_progress(dlg_hwnd, flags, completed, total);
    }
}

extern "system" {
    pub fn AllowSetForegroundWindow(dwProcessId: u32) -> i32;
    pub fn CreateMutexA(lpMutexAttributes: *mut std::ffi::c_void, bInitialOwner: i32, lpName: *const u8) -> *mut std::ffi::c_void;
    pub fn CreateEventA(lpEventAttributes: *mut std::ffi::c_void, bManualReset: i32, bInitialState: i32, lpName: *const u8) -> *mut std::ffi::c_void;
    pub fn OpenEventA(dwDesiredAccess: u32, bInheritHandle: i32, lpName: *const u8) -> *mut std::ffi::c_void;
    pub fn SetEvent(hEvent: *mut std::ffi::c_void) -> i32;
    pub fn ResetEvent(hEvent: *mut std::ffi::c_void) -> i32;
    pub fn WaitForSingleObject(hHandle: *mut std::ffi::c_void, dwMilliseconds: u32) -> u32;
    pub fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
    pub fn GetLastError() -> u32;
    pub fn GetCurrentProcessId() -> u32;
    pub fn GetWindowThreadProcessId(hWnd: *mut std::ffi::c_void, lpdwProcessId: *mut u32) -> u32;
    pub fn EnumWindows(lpEnumFunc: Option<unsafe extern "system" fn(*mut std::ffi::c_void, isize) -> i32>, lParam: isize) -> i32;
    pub fn GetWindowLongW(hWnd: *mut std::ffi::c_void, nIndex: i32) -> i32;
    pub fn GetWindowTextLengthW(hWnd: *mut std::ffi::c_void) -> i32;
    pub fn FindWindowW(lpClassName: *const u16, lpWindowName: *const u16) -> *mut std::ffi::c_void;
    pub fn ShowWindow(hWnd: *mut std::ffi::c_void, nCmdShow: i32) -> i32;
    pub fn SetForegroundWindow(hWnd: *mut std::ffi::c_void) -> i32;
    pub fn BringWindowToTop(hWnd: *mut std::ffi::c_void) -> i32;
    pub fn keybd_event(bVk: u8, bScan: u8, dwFlags: u32, dwExtraInfo: usize);
    pub fn SetWindowPos(hWnd: *mut std::ffi::c_void, hWndInsertAfter: *mut std::ffi::c_void, X: i32, Y: i32, cx: i32, cy: i32, uFlags: u32) -> i32;
    pub fn GetSystemMetrics(nIndex: i32) -> i32;
    pub fn SetWindowLongPtrW(hWnd: *mut std::ffi::c_void, nIndex: i32, dwNewLong: isize) -> isize;
    pub fn CallWindowProcW(lpPrevWndFunc: isize, hWnd: *mut std::ffi::c_void, Msg: u32, wParam: usize, lParam: isize) -> isize;
    pub fn GetCursorPos(lpPoint: *mut POINT) -> i32;
    pub fn MonitorFromPoint(pt: POINT, dwFlags: u32) -> *mut std::ffi::c_void;
    pub fn GetMonitorInfoW(hMonitor: *mut std::ffi::c_void, lpmi: *mut MONITORINFO) -> i32;
    pub fn GetWindowRect(hWnd: *mut std::ffi::c_void, lpRect: *mut RECT) -> i32;
    pub fn IsWindowVisible(hWnd: *mut std::ffi::c_void) -> i32;
    pub fn IsIconic(hWnd: *mut std::ffi::c_void) -> i32;
    pub fn GetWindowTextW(hWnd: *mut std::ffi::c_void, lpString: *mut u16, nMaxCount: i32) -> i32;
    pub fn IsZoomed(hWnd: *mut std::ffi::c_void) -> i32;
    pub fn GetWindow(hWnd: *mut std::ffi::c_void, uCmd: u32) -> *mut std::ffi::c_void;
    pub fn GetLayeredWindowAttributes(hWnd: *mut std::ffi::c_void, pcrKey: *mut u32, pbAlpha: *mut u8, pdwFlags: *mut u32) -> i32;
    pub fn GetForegroundWindow() -> *mut std::ffi::c_void;
    pub fn GetCurrentThreadId() -> u32;
    pub fn AttachThreadInput(idAttach: u32, idAttachTo: u32, fAttach: i32) -> i32;
    pub fn SetWindowTextW(hWnd: *mut std::ffi::c_void, lpString: *const u16) -> i32;
    pub fn SetFocus(hWnd: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    pub fn FlashWindowEx(pfwi: *const FLASHWINFO) -> i32;
    pub fn SetLayeredWindowAttributes(hWnd: *mut std::ffi::c_void, crKey: u32, bAlpha: u8, dwFlags: u32) -> i32;
    pub fn ReleaseCapture() -> i32;
    pub fn SendMessageW(hWnd: *mut std::ffi::c_void, Msg: u32, wParam: usize, lParam: isize) -> isize;
    pub fn PostMessageW(hWnd: *mut std::ffi::c_void, Msg: u32, wParam: usize, lParam: isize) -> i32;
    pub fn IsWindow(hWnd: *mut std::ffi::c_void) -> i32;
    pub fn InvalidateRect(hWnd: *mut std::ffi::c_void, lpRect: *const std::ffi::c_void, bErase: i32) -> i32;
    pub fn UpdateWindow(hWnd: *mut std::ffi::c_void) -> i32;
    pub fn WindowFromPoint(Point: POINT) -> *mut std::ffi::c_void;
    pub fn GetAncestor(hWnd: *mut std::ffi::c_void, gaFlags: u32) -> *mut std::ffi::c_void;
    pub fn GetAsyncKeyState(vKey: i32) -> i16;
    pub fn GetClassNameW(hWnd: *mut std::ffi::c_void, lpClassName: *mut u16, nMaxCount: i32) -> i32;
    pub fn GetModuleHandleA(lpModuleName: *const u8) -> *mut std::ffi::c_void;
    pub fn GetProcAddress(hModule: *mut std::ffi::c_void, lpProcName: *const u8) -> *mut std::ffi::c_void;
}

pub fn dpi_scale_for_hwnd(hwnd: *mut std::ffi::c_void) -> f32 {
    static GET_DPI_FOR_WINDOW: OnceLock<Option<unsafe extern "system" fn(*mut std::ffi::c_void) -> u32>> = OnceLock::new();
    let func_opt = GET_DPI_FOR_WINDOW.get_or_init(|| unsafe {
        let hmod = GetModuleHandleA(b"user32.dll\0".as_ptr());
        if hmod.is_null() {
            return None;
        }
        let addr = GetProcAddress(hmod, b"GetDpiForWindow\0".as_ptr());
        if addr.is_null() {
            None
        } else {
            Some(std::mem::transmute(addr))
        }
    });
    if let Some(f) = func_opt {
        if !hwnd.is_null() {
            let dpi = unsafe { f(hwnd) };
            if (96..=480).contains(&dpi) {
                return dpi as f32 / 96.0;
            }
        }
    }
    1.0
}

#[repr(C)]
#[allow(non_snake_case)]
pub struct FLASHWINFO {
    pub cbSize: u32,
    pub hwnd: *mut std::ffi::c_void,
    pub dwFlags: u32,
    pub uCount: u32,
    pub dwTimeout: u32,
}

pub const FLASHW_ALL: u32 = 0x00000003;
pub const FLASHW_TIMERNOFG: u32 = 0x0000000C;

pub const SW_SHOWNORMAL: i32 = 1;
pub const SW_SHOW: i32 = 5;
pub const SW_MINIMIZE: i32 = 6;
pub const SW_RESTORE: i32 = 9;

#[repr(C)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[allow(non_snake_case)]
pub struct MONITORINFO {
    pub cbSize: u32,
    pub rcMonitor: RECT,
    pub rcWork: RECT,
    pub dwFlags: u32,
}

unsafe extern "system" fn shutdown_wndproc(
    hwnd: *mut std::ffi::c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    const WM_QUERYENDSESSION: u32 = 0x0011;
    const WM_ENDSESSION: u32 = 0x0016;
    if msg == WM_QUERYENDSESSION {
        SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
        if let Some(ctx) = EGUI_CTX_FOR_SHUTDOWN.get() {
            ctx.request_repaint();
        }
        return 1;
    }
    if msg == WM_ENDSESSION && wparam != 0 {
        SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
        if let Some(ctx) = EGUI_CTX_FOR_SHUTDOWN.get() {
            ctx.request_repaint();
        }
    }
    let prev = PREV_WNDPROC.load(Ordering::SeqCst);
    if prev != 0 {
        CallWindowProcW(prev, hwnd, msg, wparam, lparam)
    } else {
        0
    }
}

/// Subclasses the app's HWND once to intercept Windows RestartManager / session end messages.
pub fn init_shutdown_listener(ctx: &eframe::egui::Context) {
    let _ = EGUI_CTX_FOR_SHUTDOWN.set(ctx.clone());
    if !SUBCLASS_INSTALLED.swap(true, Ordering::SeqCst) {
        // Spawn zero-CPU waiter on named Win32 shutdown event signaled by installer or `--quit`
        std::thread::spawn(|| unsafe {
            let h = CreateEventA(std::ptr::null_mut(), 1, 0, SHUTDOWN_EVENT_NAME.as_ptr());
            if !h.is_null() {
                ResetEvent(h);
                WaitForSingleObject(h, u32::MAX);
                SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
                if let Some(c) = EGUI_CTX_FOR_SHUTDOWN.get() {
                    c.request_repaint();
                }
                CloseHandle(h);
            }
        });
    }

    if PREV_WNDPROC.load(Ordering::SeqCst) == 0 {
        let hwnd = get_process_window();
        if !hwnd.is_null() {
            set_main_dashboard_window(hwnd);
            unsafe {
                let prev = SetWindowLongPtrW(hwnd, -4, shutdown_wndproc as *const () as isize);
                if prev != 0 {
                    PREV_WNDPROC.store(prev, Ordering::SeqCst);
                }
            }
        }
    }
}

/// Returns true if OS RestartManager, Windows logoff/shutdown, or `--quit`/installer requested exit.
pub fn is_external_shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}

/// Signals an already-running instance to gracefully save and exit. Returns true if event existed.
pub fn signal_existing_instance_shutdown() -> bool {
    unsafe {
        // EVENT_MODIFY_STATE = 0x0002
        let h = OpenEventA(0x0002, 0, SHUTDOWN_EVENT_NAME.as_ptr());
        if !h.is_null() {
            let ok = SetEvent(h);
            CloseHandle(h);
            return ok != 0;
        }
        false
    }
}

pub const HWND_TOPMOST: *mut std::ffi::c_void = (-1isize) as *mut std::ffi::c_void;
pub const HWND_NOTOPMOST: *mut std::ffi::c_void = (-2isize) as *mut std::ffi::c_void;

pub fn get_process_window() -> *mut std::ffi::c_void {
    unsafe {
        let current_pid = GetCurrentProcessId();
        struct EnumData {
            pid: u32,
            hwnd: *mut std::ffi::c_void,
        }
        let mut data = EnumData {
            pid: current_pid,
            hwnd: std::ptr::null_mut(),
        };

        unsafe extern "system" fn enum_proc(hwnd: *mut std::ffi::c_void, lparam: isize) -> i32 {
            let data = &mut *(lparam as *mut EnumData);
            let mut wnd_pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut wnd_pid);
            if wnd_pid == data.pid {
                let style = GetWindowLongW(hwnd, -16) as u32;
                if (style & 0x40000000) == 0 {
                    let text_len = GetWindowTextLengthW(hwnd);
                    if text_len > 0 {
                        data.hwnd = hwnd;
                        return 0;
                    } else if data.hwnd.is_null() {
                        data.hwnd = hwnd;
                    }
                }
            }
            1
        }

        EnumWindows(Some(enum_proc), &mut data as *mut _ as isize);
        if !data.hwnd.is_null() {
            return data.hwnd;
        }

        std::ptr::null_mut()
    }
}

static MAIN_WINDOW_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn set_main_dashboard_window(hwnd: *mut std::ffi::c_void) {
    if !hwnd.is_null() {
        MAIN_WINDOW_HWND.store(hwnd as isize, Ordering::SeqCst);
    }
}

pub fn get_main_dashboard_window() -> *mut std::ffi::c_void {
    let cached = MAIN_WINDOW_HWND.load(Ordering::SeqCst);
    if cached != 0 && unsafe { IsWindow(cached as *mut std::ffi::c_void) != 0 } {
        return cached as *mut std::ffi::c_void;
    }

    unsafe {
        let current_pid = GetCurrentProcessId();
        struct EnumData {
            pid: u32,
            hwnd: *mut std::ffi::c_void,
        }
        let mut data = EnumData {
            pid: current_pid,
            hwnd: std::ptr::null_mut(),
        };

        unsafe extern "system" fn enum_proc(hwnd: *mut std::ffi::c_void, lparam: isize) -> i32 {
            let data = &mut *(lparam as *mut EnumData);
            let mut wnd_pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut wnd_pid);
            if wnd_pid == data.pid {
                let style = GetWindowLongW(hwnd, -16) as u32;
                if (style & 0x40000000) == 0 { // not WS_CHILD
                    let mut buf = [0u16; 256];
                    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256);
                    if len > 0 {
                        let title = String::from_utf16_lossy(&buf[..len as usize]);
                        if (title.contains("Cosmo Downloader") || title.contains("CosmoDownloader"))
                            && !title.contains("Downloading -")
                            && !title.contains("Download File Info")
                            && !title.contains("Host")
                            && !title.contains("Service")
                        {
                            data.hwnd = hwnd;
                            return 0; // stop
                        }
                    }
                }
            }
            1
        }

        EnumWindows(Some(enum_proc), &mut data as *mut _ as isize);
        if !data.hwnd.is_null() {
            MAIN_WINDOW_HWND.store(data.hwnd as isize, Ordering::SeqCst);
            return data.hwnd;
        }

        let proc_wnd = get_process_window();
        if !proc_wnd.is_null() {
            MAIN_WINDOW_HWND.store(proc_wnd as isize, Ordering::SeqCst);
            return proc_wnd;
        }

        std::ptr::null_mut()
    }
}

pub fn get_dialog_center_pos(main_window_visible: bool, width: f32, height: f32) -> (f32, f32) {
    unsafe {
        if main_window_visible {
            let hwnd = get_main_dashboard_window();
            if !hwnd.is_null() && IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 {
                let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                if GetWindowRect(hwnd, &mut rc) != 0 {
                    let w = rc.right - rc.left;
                    let h = rc.bottom - rc.top;
                    if rc.left > -10000 && rc.top > -10000 && w >= 400 && h >= 300 {
                        let cx = rc.left + w / 2;
                        let cy = rc.top + h / 2;
                        let x = cx - (width as i32 / 2);
                        let y = cy - (height as i32 / 2);
                        return (x as f32, y as f32);
                    }
                }
            }
        }

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        const MONITOR_DEFAULTTONEAREST: u32 = 2;
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !hmon.is_null() {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                rcMonitor: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                rcWork: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                dwFlags: 0,
            };
            if GetMonitorInfoW(hmon, &mut mi) != 0 {
                let cx = mi.rcWork.left + (mi.rcWork.right - mi.rcWork.left) / 2;
                let cy = mi.rcWork.top + (mi.rcWork.bottom - mi.rcWork.top) / 2;
                let x = cx - (width as i32 / 2);
                let y = cy - (height as i32 / 2);
                return (x as f32, y as f32);
            }
        }

        (100.0, 100.0)
    }
}

pub fn get_child_dialog_window() -> *mut std::ffi::c_void {
    unsafe {
        let current_pid = GetCurrentProcessId();
        let main_hwnd = MAIN_WINDOW_HWND.load(Ordering::SeqCst) as *mut std::ffi::c_void;
        struct EnumData {
            pid: u32,
            main_hwnd: *mut std::ffi::c_void,
            hwnd: *mut std::ffi::c_void,
        }
        let mut data = EnumData {
            pid: current_pid,
            main_hwnd,
            hwnd: std::ptr::null_mut(),
        };

        unsafe extern "system" fn enum_proc(hwnd: *mut std::ffi::c_void, lparam: isize) -> i32 {
            let data = &mut *(lparam as *mut EnumData);
            if !data.main_hwnd.is_null() && hwnd == data.main_hwnd {
                return 1;
            }
            let mut wnd_pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut wnd_pid);
            if wnd_pid == data.pid {
                let style = GetWindowLongW(hwnd, -16) as u32;
                if (style & 0x40000000) == 0 {
                    let mut buf = [0u16; 256];
                    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256);
                    if len > 0 {
                        let title = String::from_utf16_lossy(&buf[..len as usize]);
                        if title.contains("Download File Info") || title.contains("New download") {
                            data.hwnd = hwnd;
                            return 0;
                        }
                    }
                }
            }
            1
        }

        EnumWindows(Some(enum_proc), &mut data as *mut _ as isize);
        data.hwnd
    }
}

pub fn get_dialog_window() -> *mut std::ffi::c_void {
    let child = get_child_dialog_window();
    if !child.is_null() {
        return child;
    }
    unsafe {
        let current_pid = GetCurrentProcessId();
        struct EnumData {
            pid: u32,
            hwnd: *mut std::ffi::c_void,
        }
        let mut data = EnumData {
            pid: current_pid,
            hwnd: std::ptr::null_mut(),
        };

        unsafe extern "system" fn enum_proc(hwnd: *mut std::ffi::c_void, lparam: isize) -> i32 {
            let data = &mut *(lparam as *mut EnumData);
            let mut wnd_pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut wnd_pid);
            if wnd_pid == data.pid {
                let style = GetWindowLongW(hwnd, -16) as u32;
                if (style & 0x40000000) == 0 {
                    let mut buf = [0u16; 256];
                    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256);
                    if len > 0 {
                        let title = String::from_utf16_lossy(&buf[..len as usize]);
                        if title.contains("Download File Info") || title.contains("New download") {
                            data.hwnd = hwnd;
                            return 0;
                        }
                    }
                }
            }
            1
        }

        EnumWindows(Some(enum_proc), &mut data as *mut _ as isize);
        data.hwnd
    }
}

pub fn drag_window_by_title(title: &str) {
    unsafe {
        // Only initiate dragging if the left mouse button is actively held down
        if (GetAsyncKeyState(0x01 /* VK_LBUTTON */) as u16 & 0x8000) == 0 {
            return;
        }

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mut target = std::ptr::null_mut();

        let wnd = WindowFromPoint(pt);
        if !wnd.is_null() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(wnd, &mut pid);
            if pid == GetCurrentProcessId() {
                let style = GetWindowLongW(wnd, -16) as u32;
                if (style & 0x40000000) != 0 {
                    let parent = GetAncestor(wnd, 1 /* GA_PARENT */);
                    target = if !parent.is_null() { parent } else { wnd };
                } else {
                    target = wnd;
                }
            }
        }

        if target.is_null() {
            if title.contains("Download") || title.contains("Info") {
                target = get_dialog_window();
            } else if title.contains("Cosmo Downloader") {
                target = get_main_dashboard_window();
            }
        }

        if target.is_null() {
            target = get_process_window();
        }

        if !target.is_null() {
            ReleaseCapture();
            // Use WM_NCLBUTTONDOWN with HTCAPTION so Windows cleanly tracks the drag
            // only while the button remains pressed, avoiding sticky modal mouse tracking.
            SendMessageW(target, 0x00A1 /* WM_NCLBUTTONDOWN */, 2 /* HTCAPTION */, 0);
        }
    }
}

pub fn drag_window_under_cursor() {
    drag_window_by_title("Download File Info");
}

pub fn show_root_popup_window() {
    let mut hwnd = get_main_dashboard_window();
    if hwnd.is_null() {
        hwnd = get_process_window();
    }
    if !hwnd.is_null() {
        show_download_window_hwnd_at(hwnd, None);
    }
}

pub fn focus_child_dialog_window(pos: Option<(f32, f32)>) {
    let hwnd = get_child_dialog_window();
    if !hwnd.is_null() {
        show_download_window_hwnd_at(hwnd, pos);
    }
}

pub fn show_download_popup_window() {
    let child = get_child_dialog_window();
    if !child.is_null() {
        show_download_window_hwnd_at(child, None);
        return;
    }
    show_root_popup_window();
}

pub fn show_download_window_hwnd(hwnd: *mut std::ffi::c_void) {
    show_download_window_hwnd_at(hwnd, None);
}

pub fn show_download_window_hwnd_at(hwnd: *mut std::ffi::c_void, explicit_pos: Option<(f32, f32)>) {
    if hwnd.is_null() {
        return;
    }
    // IMPORTANT: Never overwrite MAIN_WINDOW_HWND here — doing so corrupts the main dashboard
    // handle whenever a child dialog viewport is styled.
    unsafe {
        let title: Vec<u16> = "Download File Info\0".encode_utf16().collect();
        SetWindowTextW(hwnd, title.as_ptr());

        // CRITICAL: Sever window ownership link so this dialog is a completely independent,
        // separate top-level window. This guarantees the main dashboard is NOT forced to the
        // front, linked, or unminimized when this dialog opens.
        SetWindowLongPtrW(hwnd, -8 /* GWLP_HWNDPARENT */, 0);

        // 1. Remove WS_EX_TOOLWINDOW & WS_EX_LAYERED, restore WS_EX_APPWINDOW
        let ex_style = GetWindowLongW(hwnd, -20);
        SetWindowLongPtrW(
            hwnd,
            -20,
            ((ex_style & !(0x00000080 | 0x00080000)) | 0x00040000) as isize,
        );
        SetLayeredWindowAttributes(hwnd, 0, 255, 2);

        // 2. Position popup window with DPI-aware 560x350 logical dimensions
        let scale = dpi_scale_for_hwnd(hwnd);
        let phys_w = (560.0 * scale).round() as i32;
        let phys_h = (350.0 * scale).round() as i32;
        let (cx, cy) = match explicit_pos {
            Some((px, py)) => (px, py),
            None => get_dialog_center_pos(false, phys_w as f32, phys_h as f32),
        };
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            cx as i32,
            cy as i32,
            phys_w,
            phys_h,
            0x0020 | 0x0040, // SWP_FRAMECHANGED | SWP_SHOWWINDOW
        );

        // 3. Show dialog normal / restore
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        ShowWindow(hwnd, SW_SHOWNORMAL);
        ShowWindow(hwnd, SW_SHOW);

        // 4. Break Windows foreground lock via keyboard event pulse (VK_MENU)
        keybd_event(0x12, 0, 0, 0); // VK_MENU down
        keybd_event(0x12, 0, 0x0002, 0); // VK_MENU up

        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);

        // AttachThreadInput fallback if foreground activation is constrained by OS
        let fg_wnd = GetForegroundWindow();
        if !fg_wnd.is_null() && fg_wnd != hwnd {
            let mut fg_pid = 0u32;
            let fg_thread = GetWindowThreadProcessId(fg_wnd, &mut fg_pid);
            let cur_thread = GetCurrentThreadId();
            if fg_thread != 0 && fg_thread != cur_thread {
                AttachThreadInput(cur_thread, fg_thread, 1);
                BringWindowToTop(hwnd);
                SetForegroundWindow(hwnd);
                SetFocus(hwnd);
                AttachThreadInput(cur_thread, fg_thread, 0);
            }
        }

        let fwi = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 4,
            dwTimeout: 0,
        };
        FlashWindowEx(&fwi);
        add_window_to_taskbar(hwnd);
        PostMessageW(hwnd, 0 /* WM_NULL */, 0, 0);
    }
}

pub fn minimize_root_popup_window() {
    let hwnd = get_main_dashboard_window();
    if !hwnd.is_null() {
        unsafe {
            ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}

pub fn minimize_child_dialog_window() {
    let hwnd = get_child_dialog_window();
    if !hwnd.is_null() {
        unsafe {
            ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}

pub fn minimize_dialog_window() {
    let child = get_child_dialog_window();
    if !child.is_null() {
        unsafe {
            ShowWindow(child, SW_MINIMIZE);
        }
        return;
    }
    let hwnd = get_dialog_window();
    if !hwnd.is_null() {
        unsafe {
            ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}

pub const ASFW_ANY: u32 = 0xFFFFFFFF;

pub fn grant_foreground_permission() {
    unsafe {
        AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Ensures winit's event loop can pump `App::update()` when minimized to tray without
/// making any window visible on screen or altering popup/dashboard state.
pub fn wake_hidden_event_loop() {
    let hwnd = get_main_dashboard_window();
    if !hwnd.is_null() {
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                make_window_invisible_toolwindow("Cosmo Downloader");
            }
            PostMessageW(hwnd, 0 /* WM_NULL */, 0, 0);
        }
    }
}

/// Self-healing guard: if the app is in tray mode (`!is_main_window_open && !is_popup_mode`),
/// ensures the root window is never visible on screen at popup or dashboard dimensions.
pub fn ensure_hidden_in_tray() {
    let hwnd = get_main_dashboard_window();
    if !hwnd.is_null() {
        unsafe {
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if GetWindowRect(hwnd, &mut rc) != 0 {
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                if rc.left > -10000 || rc.top > -10000 || w > 10 || h > 10 {
                    make_window_invisible_toolwindow("Cosmo Downloader");
                }
            }
        }
    }
}

/// Self-healing guard: if the Main Dashboard is open (`is_main_window_open && !is_popup_mode`),
/// ensures the root window is never stuck at the 560x350 popup size or "Download File Info" title.
pub fn ensure_main_dashboard_bounds() {
    let hwnd = get_main_dashboard_window();
    if hwnd.is_null() {
        return;
    }
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return;
        }
        let scale = dpi_scale_for_hwnd(hwnd);
        let min_w = (750.0 * scale).round() as i32;
        let min_h = (470.0 * scale).round() as i32;
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let rect_ok = GetWindowRect(hwnd, &mut rc) != 0;
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;

        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 128);
        let title_str = if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        let wrong_title = title_str.contains("Download File Info");
        let shrunk_or_offscreen = rect_ok && (w < min_w || h < min_h || rc.left <= -10000 || rc.top <= -10000);

        if wrong_title || shrunk_or_offscreen {
            let title: Vec<u16> = "Cosmo Downloader\0".encode_utf16().collect();
            SetWindowTextW(hwnd, title.as_ptr());
            let ex_style = GetWindowLongW(hwnd, -20);
            SetWindowLongPtrW(hwnd, -20, ((ex_style & !(0x00000080 | 0x00080000)) | 0x00040000) as isize);
            SetLayeredWindowAttributes(hwnd, 0, 255, 2);
            if shrunk_or_offscreen {
                let def_w = (1000.0 * scale).round() as i32;
                let def_h = (640.0 * scale).round() as i32;
                let (cx, cy) = get_dialog_center_pos(false, def_w as f32, def_h as f32);
                SetWindowPos(hwnd, HWND_NOTOPMOST, cx as i32, cy as i32, def_w, def_h, 0x0020 | 0x0040);
            } else {
                SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0020 | 0x0040);
            }
            add_window_to_taskbar(hwnd);
        }
    }
}

pub fn show_main_window() {
    let mut hwnd = get_main_dashboard_window();
    if hwnd.is_null() {
        hwnd = get_process_window();
    }
    if !hwnd.is_null() {
        MAIN_WINDOW_HWND.store(hwnd as isize, Ordering::SeqCst);
        unsafe {
            let title: Vec<u16> = "Cosmo Downloader\0".encode_utf16().collect();
            SetWindowTextW(hwnd, title.as_ptr());

            let ex_style = GetWindowLongW(hwnd, -20);
            SetWindowLongPtrW(hwnd, -20, ((ex_style & !(0x00000080 | 0x00080000)) | 0x00040000) as isize);
            SetLayeredWindowAttributes(hwnd, 0, 255, 2);

            let scale = dpi_scale_for_hwnd(hwnd);
            let min_w = (760.0 * scale).round() as i32;
            let min_h = (480.0 * scale).round() as i32;
            let def_w = (1000.0 * scale).round() as i32;
            let def_h = (640.0 * scale).round() as i32;

            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            GetWindowRect(hwnd, &mut rc);
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w < min_w || h < min_h || rc.left <= -10000 || rc.top <= -10000 {
                let (cx, cy) = get_dialog_center_pos(false, def_w as f32, def_h as f32);
                SetWindowPos(hwnd, HWND_NOTOPMOST, cx as i32, cy as i32, def_w, def_h, 0x0020 | 0x0040);
            } else {
                SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0020 | 0x0040);
            }
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, 9); // SW_RESTORE
            }
            ShowWindow(hwnd, 5); // SW_SHOW
            ShowWindow(hwnd, 9); // SW_RESTORE
            keybd_event(0x12, 0, 0, 0); // VK_MENU down
            keybd_event(0x12, 0, 0x0002, 0); // VK_MENU up
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
            add_window_to_taskbar(hwnd);
            InvalidateRect(hwnd, std::ptr::null(), 1);
            UpdateWindow(hwnd);
            PostMessageW(hwnd, 0 /* WM_NULL */, 0, 0);
        }
    }
}

pub fn make_popup_topmost() {
    let mut hwnd = get_dialog_window();
    if hwnd.is_null() {
        hwnd = get_main_dashboard_window();
    }
    if hwnd.is_null() {
        hwnd = get_process_window();
    }
    if !hwnd.is_null() {
        unsafe {
            // Do NOT set GWLP_HWNDPARENT to main window — it forces the main window visible.
            ShowWindow(hwnd, 9);
            ShowWindow(hwnd, 5);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0020 | 0x0040);
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            add_window_to_taskbar(hwnd);
        }
    }
}

pub fn remove_popup_topmost() {
    let mut hwnd = get_main_dashboard_window();
    if hwnd.is_null() {
        hwnd = get_process_window();
    }
    if !hwnd.is_null() {
        unsafe {
            SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0020 | 0x0040);
        }
    }
}

pub fn hide_main_window() {
    make_window_invisible_toolwindow("Cosmo Downloader");
    trim_working_set();
}

pub fn trim_working_set() {
    #[link(name = "psapi")]
    extern "system" {
        fn EmptyWorkingSet(hProcess: *mut std::ffi::c_void) -> i32;
    }
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn SetProcessWorkingSetSize(
            hProcess: *mut std::ffi::c_void,
            dwMinimumWorkingSetSize: usize,
            dwMaximumWorkingSetSize: usize,
        ) -> i32;
    }
    unsafe {
        let handle = GetCurrentProcess();
        let _ = EmptyWorkingSet(handle);
        let _ = SetProcessWorkingSetSize(handle, usize::MAX, usize::MAX);
    }
}

pub fn make_window_invisible_toolwindow(_title: &str) {
    let mut hwnd = get_main_dashboard_window();
    if hwnd.is_null() {
        hwnd = get_process_window();
    }
    if !hwnd.is_null() {
        unsafe {
            let main_title: Vec<u16> = "Cosmo Downloader\0".encode_utf16().collect();
            SetWindowTextW(hwnd, main_title.as_ptr());
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, 4 /* SW_SHOWNOACTIVATE */);
            }
            let ex_style = GetWindowLongW(hwnd, -20);
            SetWindowLongPtrW(hwnd, -20, ((ex_style & !0x00040000) | 0x00000080 | 0x00080000) as isize);
            SetLayeredWindowAttributes(hwnd, 0, 0, 2);
            SetWindowPos(hwnd, HWND_NOTOPMOST, -32000, -32000, 1, 1, 0x0010 | 0x0020);
            ShowWindow(hwnd, 4 /* SW_SHOWNOACTIVATE */);
            remove_window_from_taskbar(hwnd);
        }
    }
}

pub fn restore_window_normal(_title: &str) {
    let mut hwnd = get_main_dashboard_window();
    if hwnd.is_null() {
        hwnd = get_process_window();
    }
    if !hwnd.is_null() {
        MAIN_WINDOW_HWND.store(hwnd as isize, Ordering::SeqCst);
        unsafe {
            let ex_style = GetWindowLongW(hwnd, -20);
            SetWindowLongPtrW(hwnd, -20, ((ex_style & !(0x00000080 | 0x00080000)) | 0x00040000) as isize);
            SetLayeredWindowAttributes(hwnd, 0, 255, 2);
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            GetWindowRect(hwnd, &mut rc);
            if (rc.right - rc.left) <= 50 || (rc.bottom - rc.top) <= 50 || rc.left <= -10000 || rc.top <= -10000 {
                SetWindowPos(hwnd, HWND_NOTOPMOST, 100, 100, 1000, 640, 0x0020 | 0x0040);
            } else {
                SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0020 | 0x0040);
            }
            ShowWindow(hwnd, 9);
            ShowWindow(hwnd, 5);
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            add_window_to_taskbar(hwnd);
            PostMessageW(hwnd, 0 /* WM_NULL */, 0, 0);
        }
    }
}

pub fn flash_window_hwnd(hwnd: *mut std::ffi::c_void) {
    if !hwnd.is_null() {
        unsafe {
            let fwi = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
                uCount: 3,
                dwTimeout: 0,
            };
            FlashWindowEx(&fwi);
        }
    }
}

pub fn flash_dialog_window() {
    let mut hwnd = get_dialog_window();
    if hwnd.is_null() {
        hwnd = get_main_dashboard_window();
    }
    if hwnd.is_null() {
        hwnd = get_process_window();
    }
    if !hwnd.is_null() {
        flash_window_hwnd(hwnd);
    }
}

pub fn shell_open_file(path: &str) {
    let target = path.to_string();
    std::thread::spawn(move || {
        let p = Path::new(&target);
        let actual_target = if !p.exists() {
            let mut resolved = target.clone();
            if let Some(parent) = p.parent() {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(entries) = std::fs::read_dir(parent) {
                        for entry in entries.flatten() {
                            let ep = entry.path();
                            if ep.is_file() {
                                if let Some(name) = ep.file_name().and_then(|n| n.to_str()) {
                                    if name.starts_with(stem) && !name.ends_with(".part") && !name.ends_with(".ytdl") {
                                        resolved = ep.to_string_lossy().to_string();
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            resolved
        } else {
            target
        };

        let wide: Vec<u16> = actual_target.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let res = ShellExecuteW(
                std::ptr::null_mut(),
                std::ptr::null(),
                wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            );
            if (res as isize) <= 32 {
                let _ = std::process::Command::new("cmd")
                    .args(["/C", "start", "", &actual_target])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
            }
        }
    });
}

pub fn shell_open_with(path: &str) {
    let target = path.to_string();
    std::thread::spawn(move || {
        let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
        let openas_verb: Vec<u16> = "openas\0".encode_utf16().collect();
        unsafe {
            let _ = CoInitializeEx(std::ptr::null_mut(), 2);
            let mut exec_info: SHELLEXECUTEINFOW = std::mem::zeroed();
            exec_info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            exec_info.fMask = 0x0000000C;
            exec_info.hwnd = get_process_window();
            exec_info.lpVerb = openas_verb.as_ptr();
            exec_info.lpFile = wide.as_ptr();
            exec_info.nShow = 1;

            let success = ShellExecuteExW(&mut exec_info);
            if success == 0 {
                let _ = std::process::Command::new("rundll32.exe")
                    .arg("shell32.dll,OpenAs_RunDLL")
                    .arg(&target)
                    .spawn();
            }
            CoUninitialize();
        }
    });
}

static LAST_FOLDER_OPEN: std::sync::Mutex<Option<(String, std::time::Instant)>> = std::sync::Mutex::new(None);

pub fn shell_open_folder_and_select(path: &str) {
    let target = path.trim().to_string();
    if target.is_empty() {
        return;
    }

    // Debounce rapid extra clicks (e.g. 3rd click right after double-click)
    let norm_key = target.replace('/', "\\").to_ascii_lowercase();
    if let Ok(mut guard) = LAST_FOLDER_OPEN.lock() {
        let now = std::time::Instant::now();
        if let Some((ref prev_key, prev_time)) = *guard {
            if *prev_key == norm_key && now.duration_since(prev_time) < std::time::Duration::from_millis(750) {
                return;
            }
        }
        *guard = Some((norm_key, now));
    }

    std::thread::spawn(move || {
        unsafe {
            let _ = AllowSetForegroundWindow(u32::MAX);
        }

        let p = Path::new(&target);
        if p.is_dir() {
            let dir_win = target.replace('/', "\\");
            let wide: Vec<u16> = dir_win.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let res = ShellExecuteW(
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    wide.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                );
                if (res as isize) > 32 {
                    return;
                }
            }
            let _ = std::process::Command::new("explorer").arg(&dir_win).spawn();
            return;
        }

        // Resolve actual existing file (exact path, .cosmo.part, .part, or merged stem file)
        let mut resolved_file: Option<std::path::PathBuf> = None;
        if p.is_file() {
            resolved_file = Some(p.to_path_buf());
        } else {
            let cosmo_part = std::path::PathBuf::from(format!("{}.cosmo.part", target));
            let plain_part = std::path::PathBuf::from(format!("{}.part", target));
            if cosmo_part.is_file() {
                resolved_file = Some(cosmo_part);
            } else if plain_part.is_file() {
                resolved_file = Some(plain_part);
            } else if let (Some(parent), Some(stem)) = (p.parent(), p.file_stem().and_then(|s| s.to_str())) {
                if !stem.is_empty() {
                    if let Ok(entries) = std::fs::read_dir(parent) {
                        for entry in entries.flatten() {
                            let ep = entry.path();
                            if ep.is_file() {
                                if let Some(name) = ep.file_name().and_then(|n| n.to_str()) {
                                    if name == stem || name.starts_with(&format!("{}.", stem)) {
                                        resolved_file = Some(ep);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(file_path) = resolved_file {
            let win_path = std::fs::canonicalize(&file_path)
                .map(|canon| {
                    let s = canon.to_string_lossy().to_string();
                    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
                })
                .unwrap_or_else(|_| file_path.to_string_lossy().replace('/', "\\"));

            // Use native Win32 SHOpenFolderAndSelectItems so Windows reuses & focuses
            // an already-open Explorer window for that folder instead of spawning duplicates.
            let wide: Vec<u16> = win_path.encode_utf16().chain(std::iter::once(0)).collect();
            let opened_via_shell = unsafe {
                let co_hr = CoInitializeEx(std::ptr::null_mut(), 2);
                let pidl = ILCreateFromPathW(wide.as_ptr());
                let ok = if !pidl.is_null() {
                    let hr = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
                    ILFree(pidl);
                    hr >= 0
                } else {
                    false
                };
                if co_hr >= 0 {
                    CoUninitialize();
                }
                ok
            };
            if opened_via_shell {
                return;
            }

            let mut cmd = std::process::Command::new("explorer");
            cmd.raw_arg(format!(r#"/select,"{}""#, win_path));
            if cmd.spawn().is_ok() {
                return;
            }
        }

        for ancestor in p.ancestors().skip(1) {
            if ancestor.exists() && ancestor.is_dir() {
                let dir_str = ancestor.to_string_lossy().replace('/', "\\");
                let wide: Vec<u16> = dir_str.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    let res = ShellExecuteW(
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        wide.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1,
                    );
                    if (res as isize) > 32 {
                        return;
                    }
                }
                let _ = std::process::Command::new("explorer").arg(&dir_str).spawn();
                return;
            }
        }
    });
}

pub struct RawHwnd(pub *mut std::ffi::c_void);
unsafe impl Send for RawHwnd {}
unsafe impl Sync for RawHwnd {}

impl raw_window_handle::HasWindowHandle for RawHwnd {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let hwnd = self.0 as isize;
        let non_zero = std::num::NonZeroIsize::new(hwnd).ok_or(raw_window_handle::HandleError::Unavailable)?;
        let handle = raw_window_handle::Win32WindowHandle::new(non_zero);
        unsafe { Ok(raw_window_handle::WindowHandle::borrow_raw(raw_window_handle::RawWindowHandle::Win32(handle))) }
    }
}

impl raw_window_handle::HasDisplayHandle for RawHwnd {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        let handle = raw_window_handle::WindowsDisplayHandle::new();
        unsafe { Ok(raw_window_handle::DisplayHandle::borrow_raw(raw_window_handle::RawDisplayHandle::Windows(handle))) }
    }
}

pub fn get_active_or_dialog_window() -> *mut std::ffi::c_void {
    let mut hwnd = get_dialog_window();
    if hwnd.is_null() {
        unsafe {
            let fg = GetForegroundWindow();
            if !fg.is_null() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(fg, &mut pid);
                if pid == GetCurrentProcessId() {
                    hwnd = fg;
                }
            }
        }
    }
    if hwnd.is_null() {
        hwnd = get_main_dashboard_window();
    }
    hwnd
}

pub fn pick_save_file_dialog(
    title: &str,
    start_dir: &Path,
    file_name: &str,
) -> Option<std::path::PathBuf> {
    let hwnd = get_active_or_dialog_window();

    // Temporarily demote the parent dialog from HWND_TOPMOST so the OS file dialog is in front
    if !hwnd.is_null() {
        unsafe {
            SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010 | 0x0020);
        }
    }

    let current_pid = unsafe { GetCurrentProcessId() };

    // Watcher thread: explicitly forces the newly spawned modal dialog (#32770) into the foreground
    let watcher = std::thread::spawn(move || {
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(30));
            struct DlgData {
                pid: u32,
                dlg_hwnd: *mut std::ffi::c_void,
            }
            let mut data = DlgData {
                pid: current_pid,
                dlg_hwnd: std::ptr::null_mut(),
            };
            unsafe extern "system" fn enum_dlg(wnd: *mut std::ffi::c_void, lparam: isize) -> i32 {
                let d = &mut *(lparam as *mut DlgData);
                let mut p = 0u32;
                GetWindowThreadProcessId(wnd, &mut p);
                if p == d.pid {
                    let mut buf = [0u16; 64];
                    let len = GetClassNameW(wnd, buf.as_mut_ptr(), 64);
                    if len > 0 {
                        let cls = String::from_utf16_lossy(&buf[..len as usize]);
                        if cls == "#32770" {
                            d.dlg_hwnd = wnd;
                            return 0;
                        }
                    }
                }
                1
            }
            unsafe {
                EnumWindows(Some(enum_dlg), &mut data as *mut _ as isize);
                if !data.dlg_hwnd.is_null() {
                    SetWindowPos(data.dlg_hwnd, HWND_TOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0040);
                    BringWindowToTop(data.dlg_hwnd);
                    SetForegroundWindow(data.dlg_hwnd);
                    break;
                }
            }
        }
    });

    let mut dialog = rfd::FileDialog::new()
        .set_title(title)
        .set_directory(start_dir)
        .set_file_name(file_name);

    let raw_holder = if !hwnd.is_null() {
        Some(RawHwnd(hwnd))
    } else {
        None
    };

    if let Some(ref parent) = raw_holder {
        dialog = dialog.set_parent(parent);
    }

    let result = dialog.save_file();
    let _ = watcher.join();

    // Restore parent dialog to HWND_TOPMOST and restore focus
    if !hwnd.is_null() {
        unsafe {
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0020 | 0x0040);
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
        }
    }

    result
}

pub fn pick_folder_dialog(
    title: &str,
    start_dir: Option<&Path>,
) -> Option<std::path::PathBuf> {
    let hwnd = get_active_or_dialog_window();

    if !hwnd.is_null() {
        unsafe {
            SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010 | 0x0020);
        }
    }

    let current_pid = unsafe { GetCurrentProcessId() };

    let watcher = std::thread::spawn(move || {
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(30));
            struct DlgData {
                pid: u32,
                dlg_hwnd: *mut std::ffi::c_void,
            }
            let mut data = DlgData {
                pid: current_pid,
                dlg_hwnd: std::ptr::null_mut(),
            };
            unsafe extern "system" fn enum_dlg(wnd: *mut std::ffi::c_void, lparam: isize) -> i32 {
                let d = &mut *(lparam as *mut DlgData);
                let mut p = 0u32;
                GetWindowThreadProcessId(wnd, &mut p);
                if p == d.pid {
                    let mut buf = [0u16; 64];
                    let len = GetClassNameW(wnd, buf.as_mut_ptr(), 64);
                    if len > 0 {
                        let cls = String::from_utf16_lossy(&buf[..len as usize]);
                        if cls == "#32770" {
                            d.dlg_hwnd = wnd;
                            return 0;
                        }
                    }
                }
                1
            }
            unsafe {
                EnumWindows(Some(enum_dlg), &mut data as *mut _ as isize);
                if !data.dlg_hwnd.is_null() {
                    SetWindowPos(data.dlg_hwnd, HWND_TOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0040);
                    BringWindowToTop(data.dlg_hwnd);
                    SetForegroundWindow(data.dlg_hwnd);
                    break;
                }
            }
        }
    });

    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some(dir) = start_dir {
        dialog = dialog.set_directory(dir);
    }

    let raw_holder = if !hwnd.is_null() {
        Some(RawHwnd(hwnd))
    } else {
        None
    };

    if let Some(ref parent) = raw_holder {
        dialog = dialog.set_parent(parent);
    }

    let result = dialog.pick_folder();
    let _ = watcher.join();

    if !hwnd.is_null() {
        unsafe {
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0020 | 0x0040);
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
        }
    }

    result
}
