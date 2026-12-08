//! 系统托盘：CPUI 0.1 没有托盘能力，这里用 Win32 Shell_NotifyIcon 自建。
//!
//! 托盘菜单只做桌面进程自己的动作：允许修改、修复层级与退出；不注册全局热键。

#![allow(unsafe_code)]

use std::ptr;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread;

use cpui::Waker;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, HWND_MESSAGE, IDI_APPLICATION, LoadIconW, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE,
    WM_CONTEXTMENU, WM_DESTROY, WM_DRAWITEM, WM_LBUTTONUP, WM_MEASUREITEM, WM_NULL, WM_RBUTTONUP,
    WNDCLASSW,
};

use crate::ctxmenu;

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
    TRAY_HWND.store(0, Ordering::Release);
}

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 托盘菜单也是自绘的，测量与绘制消息交给 ctxmenu 处理。
    if umsg == WM_MEASUREITEM || umsg == WM_DRAWITEM {
        if let Some(result) = ctxmenu::handle_owner_draw(umsg, wparam, lparam) {
            return result;
        }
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
    let writable = WRITE
        .get()
        .is_some_and(|flag| flag.load(Ordering::Acquire));
    let showing_hidden = HIDDEN
        .get()
        .is_some_and(|flag| flag.load(Ordering::Acquire));
    // 用与桌面右键相同的自绘项，勾选状态由前缀表达；行高比原生菜单略高。
    let font = ctxmenu::begin_menu();
    let owner_menu = windows::Win32::UI::WindowsAndMessaging::HMENU(menu);
    ctxmenu::append_item(
        owner_menu,
        CMD_WRITE,
        &ctxmenu::checked_label(writable, "允许修改桌面项"),
    );
    ctxmenu::append_item(
        owner_menu,
        CMD_HIDDEN,
        &ctxmenu::checked_label(showing_hidden, "显示隐藏文件"),
    );
    ctxmenu::append_separator(owner_menu);
    ctxmenu::append_item(owner_menu, CMD_REPAIR, "修复桌面层级");
    ctxmenu::append_item(owner_menu, CMD_QUIT, "退出");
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
    ctxmenu::finish_menu(font);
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