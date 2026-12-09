//! 系统托盘：CPUI 0.1 没有托盘能力，这里用 Win32 Shell_NotifyIcon 自建。
//!
//! 托盘菜单只做桌面进程自己的动作：允许修改、显示隐藏文件、修复层级与退出；不注册全局热键。

#![allow(unsafe_code)]

use std::ptr;
use std::sync::{Arc, Mutex};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread;

use cpui::Waker;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreateRoundRectRgn, CreateSolidBrush,
    DEFAULT_CHARSET, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW,
    EndPaint, FW_NORMAL, FW_SEMIBOLD, FillRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowExW, GetClientRect, GetCursorPos, GetMessageW, HTTRANSPARENT,
    HWND_MESSAGE, IDC_ARROW, IDI_APPLICATION, LoadCursorW, LoadIconW, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SPI_GETWORKAREA, SW_SHOWNOACTIVATE, SetForegroundWindow, SetTimer, ShowWindow,
    SystemParametersInfoW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    TranslateMessage, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONUP,
    WM_NCHITTEST, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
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
const CMD_REPAIR: usize = 1;
const CMD_QUIT: usize = 2;
const CMD_WRITE: usize = 3;
const CMD_HIDDEN: usize = 4;
const TRAY_ID: u32 = 1;

static WAKER: OnceLock<Waker> = OnceLock::new();
static QUIT: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static REPAIR: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static WRITE: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static HIDDEN: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
/// 托盘图标是否已经添加到任务栏；气泡通知依赖它。
static ICON_READY: AtomicBool = AtomicBool::new(false);
/// 图标就绪前收到的气泡通知，添加成功后补发。
static PENDING_NOTIFY: Mutex<Option<(String, String)>> = Mutex::new(None);
/// 第二个副本通知运行实例用的跨进程消息号。
static RUNNING_MESSAGE: OnceLock<u32> = OnceLock::new();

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
    if hwnd != 0 {
        // SAFETY: hwnd 是本进程的托盘消息窗口；只投递关闭消息，不等待。
        unsafe {
            PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0);
        }
    }
}

/// 通过托盘图标弹出气泡提示；图标尚未就绪时先缓存，添加后补发。
/// 系统通知被关闭时 Shell_NotifyIcon 的气泡会被静默丢弃，这里改为自绘提示。
pub fn notify(title: &str, text: &str) {
    if !ICON_READY.load(Ordering::Acquire) {
        if let Ok(mut pending) = PENDING_NOTIFY.lock() {
            *pending = Some((title.to_owned(), text.to_owned()));
        }
        return;
    }
    show_toast(title, text);
}

/// 通知已经在运行的实例弹托盘气泡；找不到托盘窗口时返回 false。
pub fn notify_running_instance() -> bool {
    let class = wide("cpui-desktop-tray");
    for _ in 0..10 {
        // SAFETY: 类名以 NUL 结尾；托盘窗口是消息窗口，只能从 HWND_MESSAGE 下查找。
        let hwnd =
            unsafe { FindWindowExW(HWND_MESSAGE, ptr::null_mut(), class.as_ptr(), ptr::null()) };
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
        let window_title = wide("cpui-desktop");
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

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn run() {
    let class_name = wide("cpui-desktop-tray");
    let title = wide("cpui-desktop");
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
    // SAFETY: 类名与窗口名都以 NUL 结尾；消息窗口无父窗口、无菜单。
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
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
    // SAFETY: IDI_APPLICATION 是系统自带图标；空实例表示共享资源。
    let icon = unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION) };
    let tip = wide("cpui-desktop 桌面");
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: TRAY_CALLBACK,
        hIcon: icon,
        ..NOTIFYICONDATAW::default()
    };
    for (slot, unit) in data.szTip.iter_mut().zip(tip.iter()) {
        *slot = *unit;
    }
    // SAFETY: data 已填好，HICON 与 hWnd 都有效。
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
    log(&format!("add icon={added} icon={icon:?}"));
    if !added {
        // SAFETY: 窗口由本线程创建，尚未进入消息循环。
        unsafe {
            DestroyWindow(hwnd);
        }
        return;
    }
    ICON_READY.store(true, Ordering::Release);
    if let Ok(mut pending) = PENDING_NOTIFY.lock() {
        if let Some((title, text)) = pending.take() {
            show_toast(&title, &text);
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
    // SAFETY: 图标由本线程添加，移除只读取 data。
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &data);
    }
    ICON_READY.store(false, Ordering::Release);
    TRAY_HWND.store(0, Ordering::Release);
}

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 另一个副本启动时通过这个跨进程消息请求提示。
    if umsg == running_message() {
        show_toast("cpui-desktop", "已在运行，桌面由已启动的实例接管。");
        return 0;
    }
    match umsg {
        TRAY_CALLBACK => {
            let event = (lparam as u32) & 0xffff;
            if matches!(event, WM_RBUTTONUP | WM_LBUTTONUP | WM_CONTEXTMENU) {
                show_menu(hwnd);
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
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return;
    }
    let repair = wide("修复桌面层级");
    let quit = wide("退出");
    let write = wide("允许修改桌面项");
    let hidden = wide("显示隐藏文件");
    let writable = WRITE
        .get()
        .is_some_and(|flag| flag.load(Ordering::Acquire));
    let showing_hidden = HIDDEN
        .get()
        .is_some_and(|flag| flag.load(Ordering::Acquire));
    // SAFETY: 菜单句柄有效，文案以 NUL 结尾。
    unsafe {
        let flags = if writable {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(menu, flags, CMD_WRITE, write.as_ptr());
        let flags = if showing_hidden {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(menu, flags, CMD_HIDDEN, hidden.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        AppendMenuW(menu, MF_STRING, CMD_REPAIR, repair.as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_QUIT, quit.as_ptr());
    }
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
    // SAFETY: menu 由本函数创建，使用完毕销毁。
    unsafe {
        DestroyMenu(menu);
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
        CMD_QUIT => {
            if let Some(quit) = QUIT.get() {
                quit.store(true, Ordering::Release);
            }
            wake();
        }
        _ => {}
    }
}

fn wake() {
    if let Some(waker) = WAKER.get() {
        waker.wake();
    }
}