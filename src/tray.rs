//! 系统托盘：CPUI 0.1 没有托盘能力，这里用 Win32 Shell_NotifyIcon 自建。
//!
//! 托盘菜单只做桌面进程自己的动作：允许修改、显示隐藏文件、修复层级与退出；不注册全局热键。

#![allow(unsafe_code)]

use std::ptr;
use std::sync::{Arc, Mutex};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::thread;

use cpui::Waker;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreateRoundRectRgn, CreateSolidBrush,
    DEFAULT_CHARSET, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW,
    EndPaint, FW_NORMAL, FW_SEMIBOLD, FillRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows_sys::Win32::UI::Shell::{
    NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
    NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowW, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetMessageW, HICON, HTTRANSPARENT,
    IDC_ARROW, IDI_APPLICATION, IMAGE_ICON, KillTimer, LR_DEFAULTCOLOR, LR_SHARED, LoadCursorW,
    LoadImageW, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SPI_GETWORKAREA,
    SW_SHOWNOACTIVATE,
    SetForegroundWindow, SetTimer, ShowWindow, SystemParametersInfoW, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
    WM_ERASEBKGND, WM_DRAWITEM, WM_MEASUREITEM, WM_NCHITTEST, WM_NULL, WM_PAINT,
    WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// 排查托盘时可用 CPUIDESKTOP_TRAY_LOG=1 打开临时日志。
fn log(message: &str) {
    use std::io::Write;
    if std::env::var_os("CPUIDESKTOP_TRAY_LOG").is_none() {
        return;
    }
    let path = std::env::temp_dir().join("cpui-desktop-tray.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{message}");
    }
}

const TRAY_CALLBACK: u32 = WM_APP + 1;
/// 弹菜单的私有消息：菜单不能在托盘回调里直接弹出。
const SHOW_MENU: u32 = WM_APP + 2;
const CMD_REPAIR: usize = 1;
const CMD_QUIT: usize = 2;
const CMD_WRITE: usize = 3;
const CMD_HIDDEN: usize = 4;
const CMD_AUTOSTART: usize = 5;
const TRAY_ID: u32 = 1;
/// 嵌入 exe 的图标资源 ID，与 `assets/icon/listdesk.rc` 保持一致。
const ICON_ID: u16 = 1;
/// 添加失败后的重试间隔与上限；登录早期 Explorer 可能还没准备好托盘。
const TRAY_RETRY_TIMER: usize = 1;
const TRAY_RETRY_MS: u32 = 2000;
const TRAY_RETRY_MAX: u32 = 15;
/// 键盘选中托盘图标时的通知，与 `NIN_SELECT` 相邻；windows-sys 0.61 未导出。
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

static WAKER: OnceLock<Waker> = OnceLock::new();
static QUIT: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static REPAIR: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static WRITE: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static HIDDEN: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
/// 托盘线程持有的图标句柄，重试与 Explorer 重启后重新添加时使用。
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
/// 图标句柄是否来自系统的共享图标；共享图标不能销毁。
static TRAY_ICON_SHARED: AtomicBool = AtomicBool::new(false);
/// 当前这一轮重试已经尝试过的次数。
static TRAY_RETRY: AtomicU32 = AtomicU32::new(0);
/// 第二个副本通知运行实例用的跨进程消息号。
static RUNNING_MESSAGE: OnceLock<u32> = OnceLock::new();
/// Explorer 重启后广播的消息号；收到后必须重新添加图标。
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

/// 启动托盘线程。只允许启动一次；重复调用直接返回。
pub fn start(
    waker: Waker,
    quit: Arc<AtomicBool>,
    repair: Arc<AtomicBool>,
    write: Arc<AtomicBool>,
    hidden: Arc<AtomicBool>,
) {
    if WAKER.set(waker).is_err() {
        return;
    }
    let _ = QUIT.set(quit);
    let _ = REPAIR.set(repair);
    let _ = WRITE.set(write);
    let _ = HIDDEN.set(hidden);
    thread::spawn(run);
}

/// 结束托盘线程并移除图标；只在本次进程退出时调用。
pub fn shutdown() {
    let hwnd = TRAY_HWND.swap(0, Ordering::AcqRel);
    if hwnd == 0 {
        return;
    }
    // 进程退出时线程可能来不及清理，这里先用固定身份同步移除图标，避免托盘残留。
    let data = tray_identity(hwnd as HWND);
    // SAFETY: 图标身份固定，移除只读取 data。
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &data);
        PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0);
    }
}

/// 托盘图标的最小身份数据；添加与移除必须使用同一个 GUID。
fn tray_identity(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_GUID,
        guidItem: tray_guid(),
        ..NOTIFYICONDATAW::default()
    }
}

/// 托盘图标的身份 GUID 由 exe 完整路径派生。
///
/// Windows 把 GUID 与首次注册时的二进制路径绑定：改名、换目录或便携运行时，原 GUID
/// 再次 `NIM_ADD` 会失败或图标不可见。按路径派生后，同一路径每次启动身份稳定，
/// 用户在系统设置里的显示开关得以保留；换路径则得到一条新的有效身份，而不是
/// 一个永远加不上的旧身份。
fn tray_guid() -> GUID {
    GUID::from_u128(tray_guid_bits(
        &std::env::current_exe().unwrap_or_default(),
    ))
}

fn tray_guid_bits(path: &std::path::Path) -> u128 {
    // FNV-1a 128 位折叠小写路径的 UTF-16，再标成 RFC 4122 的 v5 变体。
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for unit in path.to_string_lossy().to_lowercase().encode_utf16() {
        for byte in unit.to_le_bytes() {
            hash ^= byte as u128;
            hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
        }
    }
    hash = (hash & !(0xfu128 << 76)) | (5u128 << 76);
    (hash & !(0b11u128 << 62)) | (0b10u128 << 62)
}

/// 添加图标并切换到 v4 回调。失败时先清一次残留身份再重加。
fn add_icon(data: &NOTIFYICONDATAW) -> bool {
    // SAFETY: data 已填好，句柄与图标都由调用方保证有效。
    let mut added = unsafe { Shell_NotifyIconW(NIM_ADD, data) } != 0;
    if !added {
        // 上一次进程被强杀时 Explorer 可能还挂着同一身份，先删掉再重加。
        // SAFETY: 同一份身份数据，删除只读取它。
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, data);
        }
        // SAFETY: 同上。
        added = unsafe { Shell_NotifyIconW(NIM_ADD, data) } != 0;
    }
    if !added {
        return false;
    }
    // SAFETY: 图标刚添加成功；v4 只在身份数据上改 uVersion。
    unsafe {
        Shell_NotifyIconW(NIM_SETVERSION, data);
    }
    true
}

/// 按当前图标句柄尝试添加托盘图标；成功后停掉重试。
fn try_add_icon(hwnd: HWND) -> bool {
    let icon = TRAY_ICON.load(Ordering::Acquire) as HICON;
    if icon.is_null() {
        return false;
    }
    let data = tray_data(hwnd, icon);
    if !add_icon(&data) {
        return false;
    }
    TRAY_RETRY.store(0, Ordering::Release);
    // SAFETY: hwnd 是托盘消息窗口，定时器由本线程设置。
    unsafe {
        KillTimer(hwnd, TRAY_RETRY_TIMER);
    }
    true
}

/// 托盘图标的完整数据：身份 + 图标 + 回调 + 提示文字，v4 版本号一并带上。
fn tray_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut data = tray_identity(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_GUID | NIF_SHOWTIP;
    data.uCallbackMessage = TRAY_CALLBACK;
    data.hIcon = icon;
    // uVersion 与已弃用的 uTimeout 是同一个联合体字段，这里只写版本号。
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    let tip = wide("列桌 ListDesk");
    for (slot, unit) in data.szTip.iter_mut().zip(tip.iter()) {
        *slot = *unit;
    }
    data
}

/// 通过托盘弹出气泡提示。气泡是自绘窗口，不依赖托盘图标是否添加成功：
/// 图标加载失败时也要能提示，否则用户既看不到图标也收不到任何反馈。
pub fn notify(title: &str, text: &str) {
    show_toast(title, text);
}

/// 通知已经在运行的实例弹托盘气泡；找不到托盘窗口时返回 false。
pub fn notify_running_instance() -> bool {
    let class = wide("cpui-desktop-tray");
    for _ in 0..10 {
        // SAFETY: 类名以 NUL 结尾；托盘窗口是隐藏的顶层窗口。
        let hwnd = unsafe { FindWindowW(class.as_ptr(), ptr::null()) };
        if !hwnd.is_null() {
            // SAFETY: hwnd 是运行中实例的托盘窗口，只投递自定义消息。
            unsafe {
                PostMessageW(hwnd, running_message(), 0, 0);
            }
            return true;
        }
        thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// 当前气泡文案，供窗口过程在 WM_PAINT 时读取。
static TOAST: Mutex<Option<(String, String)>> = Mutex::new(None);

fn show_toast(title: &str, text: &str) {
    if let Ok(mut slot) = TOAST.lock() {
        *slot = Some((title.to_owned(), text.to_owned()));
    }
    thread::spawn(show_toast_window);
}

/// 在独立线程里创建气泡窗口并跑消息循环；窗口销毁后线程自然退出。
fn show_toast_window() {
    // SAFETY: 窗口、GDI 对象与区域都在本线程创建和销毁。
    unsafe {
        let class_name = wide("cpui-desktop-toast");
        let window_title = wide("ListDesk");
        let instance = GetModuleHandleW(ptr::null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(toast_wndproc),
            hInstance: instance,
            // 显式给出箭头光标，避免沿用启动程序时残留的“工作中”光标。
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            lpszClassName: class_name.as_ptr(),
            ..WNDCLASSW::default()
        };
        RegisterClassW(&class);
        let scale = GetDpiForSystem() as f32 / 96.0;
        let width = (330.0 * scale) as i32;
        let height = (86.0 * scale) as i32;
        let margin = (12.0 * scale) as i32;
        let mut work = RECT::default();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut _, 0);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            window_title.as_ptr(),
            WS_POPUP,
            work.right - width - margin,
            work.bottom - height - margin,
            width,
            height,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        let radius = (10.0 * scale) as i32;
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
        SetWindowRgn(hwnd, region, 1);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        // 4 秒后关闭；窗口销毁会结束消息循环。
        SetTimer(hwnd, 1, 4000, None);
        let mut msg: MSG = std::mem::zeroed();
        loop {
            let result = GetMessageW(&mut msg, ptr::null_mut(), 0, 0);
            if result <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// 气泡窗口：深色圆角底，两行文字（标题 + 正文）。
unsafe extern "system" fn toast_wndproc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match umsg {
        WM_PAINT => {
            // SAFETY: 只在 WM_PAINT 内使用设备上下文。
            unsafe {
                paint_toast(hwnd);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_TIMER => {
            // SAFETY: hwnd 是本线程的气泡窗口。
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            // SAFETY: 让消息循环退出。
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => {
            // SAFETY: 未处理的消息原样交给系统默认过程。
            unsafe { DefWindowProcW(hwnd, umsg, wparam, lparam) }
        }
    }
}

unsafe fn paint_toast(hwnd: HWND) {
    // SAFETY: hdc 由 BeginPaint 提供，GDI 对象用完即删并恢复旧对象。
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        let background = CreateSolidBrush(0x00242424);
        FillRect(hdc, &rect, background);
        DeleteObject(background as *mut _);
        SetBkMode(hdc, TRANSPARENT as i32);
        let scale = GetDpiForSystem() as f32 / 96.0;
        let padding = (14.0 * scale) as i32;
        let face = wide("Segoe UI");
        let title_font = CreateFontW(
            -((15.0 * scale) as i32),
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            face.as_ptr(),
        );
        let message_font = CreateFontW(
            -((13.0 * scale) as i32),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            face.as_ptr(),
        );
        let (title_text, info_text) = TOAST
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .unwrap_or_default();
        let old_font = SelectObject(hdc, title_font);
        SetTextColor(hdc, 0x00FFFFFF);
        let title = wide(&title_text);
        let mut title_rect = RECT {
            left: padding,
            top: (12.0 * scale) as i32,
            right: rect.right - padding,
            bottom: (34.0 * scale) as i32,
        };
        DrawTextW(
            hdc,
            title.as_ptr(),
            -1,
            &mut title_rect,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER,
        );
        if !info_text.is_empty() {
            let info = wide(&info_text);
            SelectObject(hdc, message_font);
            SetTextColor(hdc, 0x00E6E6E6);
            let mut info_rect = RECT {
                left: padding,
                top: (36.0 * scale) as i32,
                right: rect.right - padding,
                bottom: rect.bottom - padding,
            };
            DrawTextW(hdc, info.as_ptr(), -1, &mut info_rect, DT_LEFT | DT_WORDBREAK);
        }
        SelectObject(hdc, old_font);
        DeleteObject(title_font as *mut _);
        DeleteObject(message_font as *mut _);
        EndPaint(hwnd, &ps);
    }
}

fn running_message() -> u32 {
    *RUNNING_MESSAGE.get_or_init(|| {
        let name = wide("cpui-desktop-notify-running");
        // SAFETY: 名字以 NUL 结尾；只读取系统分配的消息号。
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

/// Explorer 重建任务栏时广播的消息号。
fn taskbar_created() -> u32 {
    *TASKBAR_CREATED.get_or_init(|| {
        let name = wide("TaskbarCreated");
        // SAFETY: 名字以 NUL 结尾；只读取系统分配的消息号。
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// 托盘图标按系统小图标尺寸加载。
///
/// `LoadIconW` 只会挑 ICO 里最接近的一帧（通常是 32px），交给托盘后再由 Explorer
/// 缩到 16px，小尺寸下笔画糊成一团、图形也显得更小。按 `SM_CXSMICON` 精确取帧，
/// 显示的就是为这个像素尺寸绘制的那一帧。返回图标与「是否系统共享」标记：
/// 共享图标由系统管理，不能销毁。加载失败退回共享的系统图标。
fn load_tray_icon(instance: windows_sys::Win32::Foundation::HINSTANCE) -> (HICON, bool) {
    // SAFETY: 只读系统指标；`GetSystemMetricsForDpi` 在 Win10 1607 起可用。
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
    let size = if size > 0 { size } else { 16 };
    // SAFETY: 资源 ID 以整数形式作名字传入；返回的图标由本函数负责销毁。
    let icon = unsafe {
        LoadImageW(
            instance,
            ICON_ID as *const u16,
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )
    };
    if !icon.is_null() {
        return (icon as HICON, false);
    }
    // SAFETY: IDI_APPLICATION 是系统共享图标，不需要也不允许销毁。
    let fallback = unsafe {
        LoadImageW(ptr::null_mut(), IDI_APPLICATION, IMAGE_ICON, size, size, LR_SHARED)
    };
    (fallback as HICON, true)
}

/// 释放 [`load_tray_icon`] 加载的图标；系统共享图标由系统管理，不能销毁。
fn release_tray_icon(icon: HICON) {
    if icon.is_null() || TRAY_ICON_SHARED.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: 图标由 LoadImageW 创建，本进程只在退出时销毁一次。
    unsafe {
        DestroyIcon(icon);
    }
}

fn run() {
    let class_name = wide("cpui-desktop-tray");
    let title = wide("ListDesk");
    // SAFETY: 空模块句柄表示当前进程；只读取，不转移所有权。
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    let class = WNDCLASSW {
        lpfnWndProc: Some(tray_wndproc),
        hInstance: instance,
        lpszClassName: class_name.as_ptr(),
        ..WNDCLASSW::default()
    };
    // SAFETY: class 的名字以 NUL 结尾，注册只在本次调用期间读取。
    let atom = unsafe { RegisterClassW(&class) };
    log(&format!("register atom={atom}"));
    // SAFETY: 类名与窗口名都以 NUL 结尾；顶层但不显示的窗口，无父窗口、无菜单。
    // 必须是顶层窗口：`TaskbarCreated` 是广播消息，消息窗口（HWND_MESSAGE）收不到。
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    log(&format!("window hwnd={hwnd:?}"));
    if hwnd.is_null() {
        return;
    }
    TRAY_HWND.store(hwnd as isize, Ordering::Release);
    let icon = load_tray_icon(instance);
    TRAY_ICON.store(icon.0 as isize, Ordering::Release);
    TRAY_ICON_SHARED.store(icon.1, Ordering::Release);
    let added = try_add_icon(hwnd);
    log(&format!("add icon={added} icon={:?}", icon.0));
    if !added {
        // 登录早期 Explorer 可能还没建好托盘：保留消息循环，按节拍重试，
        // 同时等 `TaskbarCreated` 广播，不再像以前那样直接销毁窗口。
        TRAY_RETRY.store(0, Ordering::Release);
        // SAFETY: hwnd 是本线程的消息窗口。
        unsafe {
            SetTimer(hwnd, TRAY_RETRY_TIMER, TRAY_RETRY_MS, None);
        }
    }
    // SAFETY: MSG 由系统填充；循环只处理本线程消息。
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: msg 是有效栈变量，过滤范围 0..0 表示全部消息。
        let result = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        // SAFETY: msg 已由 GetMessageW 填充。
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // SAFETY: 图标由本线程添加，移除只读取身份数据。
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &tray_identity(hwnd));
    }
    let icon = TRAY_ICON.swap(0, Ordering::AcqRel) as HICON;
    release_tray_icon(icon);
    TRAY_HWND.store(0, Ordering::Release);
}

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 托盘菜单项是自绘的，测量与绘制消息由菜单模块处理，不再交给默认过程。
    if umsg == WM_MEASUREITEM || umsg == WM_DRAWITEM {
        if let Some(result) = crate::menu_owner::handle_message(umsg, lparam) {
            return result;
        }
    }
    // Explorer 重启后托盘被清空，必须重新添加；否则任务栏里再也看不到图标。
    if umsg == taskbar_created() {
        if !try_add_icon(hwnd) {
            TRAY_RETRY.store(0, Ordering::Release);
            // SAFETY: hwnd 是本线程的消息窗口，定时器只投递给本线程。
            unsafe {
                SetTimer(hwnd, TRAY_RETRY_TIMER, TRAY_RETRY_MS, None);
            }
        }
        return 0;
    }
    // 另一个副本启动时通过这个跨进程消息请求提示，并顺手修复一次桌面层级。
    if umsg == running_message() {
        if let Some(flag) = REPAIR.get() {
            flag.store(true, Ordering::Release);
        }
        if let Some(waker) = WAKER.get() {
            waker.wake();
        }
        show_toast("列桌 ListDesk", "已在运行，桌面由正在运行的实例接管。");
        return 0;
    }
    match umsg {
        TRAY_CALLBACK => {
            // v4 回调：lParam 低位是事件，左键换成 NIN_SELECT / NIN_KEYSELECT。
            let event = (lparam as u32) & 0xffff;
            log(&format!("callback event={event:#06x}"));
            // 一次右键会同时收到原始鼠标事件（WM_RBUTTONUP）与 v4 的 WM_CONTEXTMENU
            // （左键同理：WM_LBUTTONUP 与 NIN_SELECT）。只认 v4 的通知，否则一次右键
            // 会连弹两个菜单：第二个嵌在第一个 TrackPopupMenu 的模态循环里，点击项只是
            // 关掉其中一个、拿不到命令号，表现为“菜单怎么点都没反应”。
            if matches!(event, WM_CONTEXTMENU | NIN_SELECT | NIN_KEYSELECT) {
                // 菜单不在回调里直接弹：回调是 Explorer 的托盘线程送来的，那一刻菜单
                // 窗口收不到鼠标点击，表现为菜单弹得出来、点哪一项都没反应（连“退出”
                // 也不生效）。改成投递私有消息，等回调返回、输入状态归位再弹就正常了。
                // SAFETY: hwnd 是本线程的消息窗口，投递的私有消息由本过程处理。
                unsafe {
                    PostMessageW(hwnd, SHOW_MENU, 0, 0);
                }
            }
            0
        }
        SHOW_MENU => {
            let (capture, foreground) = unsafe { (GetCapture(), GetForegroundWindow()) };
            log(&format!(
                "show menu capture={:#x} foreground={:#x}",
                capture as isize, foreground as isize
            ));
            show_menu(hwnd);
            0
        }
        WM_TIMER if wparam == TRAY_RETRY_TIMER => {
            // 重复尝试有上限：真失败时不再空转，Explorer 重启仍会由 TaskbarCreated 触发。
            let attempts = TRAY_RETRY.load(Ordering::Acquire).wrapping_add(1);
            TRAY_RETRY.store(attempts, Ordering::Release);
            if try_add_icon(hwnd) || attempts >= TRAY_RETRY_MAX {
                // SAFETY: hwnd 是本线程的消息窗口，定时器由本线程设置。
                unsafe {
                    KillTimer(hwnd, TRAY_RETRY_TIMER);
                }
            }
            0
        }
        WM_CLOSE => {
            // SAFETY: hwnd 是托盘消息窗口。
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            // SAFETY: 让消息循环退出。
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => {
            // SAFETY: 未处理的消息原样交给系统默认过程。
            unsafe { DefWindowProcW(hwnd, umsg, wparam, lparam) }
        }
    }
}

fn show_menu(hwnd: HWND) {
    // TrackPopupMenu 的模态循环里还会派发托盘回调（重复通知、用户再次右键图标），
    // 已经弹着菜单时不再嵌套弹第二个。
    if MENU_OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    show_menu_inner(hwnd);
    MENU_OPEN.store(false, Ordering::Release);
}

/// 菜单是否正在本线程弹出；防止回调重入。
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

fn show_menu_inner(hwnd: HWND) {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return;
    }
    let writable = WRITE
        .get()
        .is_some_and(|flag| flag.load(Ordering::Acquire));
    let showing_hidden = HIDDEN
        .get()
        .is_some_and(|flag| flag.load(Ordering::Acquire));
    // 菜单仍是原生弹出菜单，项改为自绘只为把每行调高 6px。
    let raw = menu as isize;
    crate::menu_owner::begin(hwnd as isize);
    crate::menu_owner::add_item(raw, CMD_WRITE, "允许修改桌面项", writable, false);
    crate::menu_owner::add_item(raw, CMD_HIDDEN, "显示隐藏文件", showing_hidden, false);
    crate::menu_owner::add_item(raw, CMD_AUTOSTART, "开机启动", autostart_enabled(), false);
    crate::menu_owner::add_separator(raw);
    crate::menu_owner::add_item(raw, CMD_REPAIR, "修复桌面层级", false, false);
    crate::menu_owner::add_item(raw, CMD_QUIT, "退出", false, false);
    let mut point = POINT::default();
    // SAFETY: point 是本栈变量。
    unsafe {
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
    }
    // SAFETY: menu 有效；TPM_RETURNCMD 让返回值直接是命令号。
    let command = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            0,
            hwnd,
            ptr::null(),
        )
    };
    log(&format!(
        "menu command={command:#x} at {},{}",
        point.x, point.y
    ));
    // SAFETY: menu 由本函数创建，使用完毕销毁。
    unsafe {
        DestroyMenu(menu);
        crate::menu_owner::finish();
        PostMessageW(hwnd, WM_NULL, 0, 0);
    }
    match command as usize {
        CMD_WRITE => {
            if let Some(write) = WRITE.get() {
                write.fetch_xor(true, Ordering::AcqRel);
            }
            wake();
        }
        CMD_HIDDEN => {
            if let Some(hidden) = HIDDEN.get() {
                hidden.fetch_xor(true, Ordering::AcqRel);
            }
            wake();
        }
        CMD_REPAIR => {
            if let Some(repair) = REPAIR.get() {
                repair.store(true, Ordering::Release);
            }
            wake();
        }
        CMD_AUTOSTART => {
            let was = crate::autostart::is_enabled();
            if crate::autostart::set_enabled(!was) {
                let (title, text) = if was {
                    ("列桌 ListDesk", "已取消开机启动")
                } else {
                    ("列桌 ListDesk", "已设置开机启动，下次登录时自动运行")
                };
                notify(title, text);
            } else {
                notify("列桌 ListDesk", "设置开机启动失败，请检查注册表权限");
            }
        }
        CMD_QUIT => {
            if let Some(quit) = QUIT.get() {
                quit.store(true, Ordering::Release);
            }
            wake();
        }
        _ => {}
    }
}

/// 每次弹菜单都重新读注册表，保证系统设置里改过的状态也能反映出来。
fn autostart_enabled() -> bool {
    crate::autostart::is_enabled()
}

fn wake() {
    if let Some(waker) = WAKER.get() {
        waker.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_identity_follows_the_executable_path() {
        let same = tray_guid_bits(std::path::Path::new(r"C:\Tools\ListDesk\ListDesk.exe"));
        let case = tray_guid_bits(std::path::Path::new(r"c:\tools\listdesk\listdesk.exe"));
        let moved = tray_guid_bits(std::path::Path::new(r"D:\ListDesk\ListDesk.exe"));
        // 同一路径大小写不同仍是同一个条目，用户设置的显示开关不会丢。
        assert_eq!(same, case);
        // 换目录必须得到新身份：旧 GUID 与旧路径绑定，再用它加图标会失败。
        assert_ne!(same, moved);
        // 标成 RFC 4122 v5 变体，避免与系统生成的 GUID 空间撞车。
        assert_eq!((same >> 76) & 0xf, 5);
        assert_eq!((same >> 62) & 0b11, 0b10);
    }
}