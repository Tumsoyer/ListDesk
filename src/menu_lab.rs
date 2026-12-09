//! 调试用菜单实验台：在与产品相近的宿主窗口上弹出一个自绘菜单。
//!
//! 只在调试构建里编译（发布版不包含）。用途是在真机上抓菜单首帧像素与关节消息，
//! 定位“首次弹出没有文字”这类绘制时序问题。宿主形态由 `LAB_MODE` 选择：
//! - `plain`（默认）：隐藏的普通窗口作宿主，等同最初的最小复现；
//! - `cover`：置顶、铺满屏幕并自行填充背景的窗口，模拟桌面覆盖层；
//! - `cover-fg`：在 `cover` 基础上先 `SetForegroundWindow`，与右键菜单流程一致。

#![allow(unsafe_code)]

use std::ptr;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, FillRect, EndPaint, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW, GetMessageW,
    KillTimer, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow, SetTimer,
    ShowWindow, TrackPopupMenu, TranslateMessage, MSG, SW_SHOWNOACTIVATE, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM, WM_ERASEBKGND, WM_MEASUREITEM, WM_PAINT, WM_TIMER,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

/// 菜单左上角的屏幕坐标；抓帧脚本按这个位置裁剪。
pub const MENU_X: i32 = 420;
pub const MENU_Y: i32 = 300;

const CMD_OPEN: usize = 0x9001;
/// 托盘形态实验台用的私有消息：在窗口过程里弹出菜单。
const LAB_TRAY_MENU: u32 = 0x8000 + 0x2A;
/// 宿主窗口尺寸：只铺一块区域，减少调试时对屏幕的干扰。
const COVER_WIDTH: i32 = 1000;
const COVER_HEIGHT: i32 = 700;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn mode() -> String {
    std::env::var("LAB_MODE").unwrap_or_else(|_| "plain".to_owned())
}

/// 弹出菜单并阻塞到用户关闭它；返回后退出进程。
pub fn run() {
    // 产品窗口由 winit 设为每显示器 V2 感知；实验台必须在建窗口之前做同样设置，
    // 否则菜单会按 96 DPI 的虚拟坐标绘制，无法复现高缩放下真正的问题。
    // SAFETY: 只改变本进程的 DPI 感知方式，且在任何窗口创建之前调用。
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mode = mode();
    eprintln!("menu lab: mode={mode}");
    // SAFETY: 类名与窗口名都以 NUL 结尾；只读取当前模块句柄。
    let class_name = wide("listdesk-menu-lab");
    let title = wide("ListDesk menu lab");
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    let class = WNDCLASSW {
        lpfnWndProc: Some(lab_wndproc),
        hInstance: instance,
        lpszClassName: class_name.as_ptr(),
        ..WNDCLASSW::default()
    };
    // SAFETY: 注册只读取 class。
    unsafe {
        RegisterClassW(&class);
    }
    let cover = mode.starts_with("cover");
    let (ex_style, style, width, height) = if cover {
        (
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            WS_POPUP | WS_VISIBLE,
            COVER_WIDTH,
            COVER_HEIGHT,
        )
    } else {
        (0, 0, 0, 0)
    };
    // SAFETY: 窗口只作菜单宿主；cover 模式下额外可见并置顶。
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            0,
            0,
            width,
            height,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        eprintln!("menu lab: 创建宿主窗口失败");
        return;
    }
    if cover {
        // SAFETY: hwnd 由本线程创建。
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
    if mode.starts_with("tray") {
        // 与托盘一致：隐藏的零尺寸宿主，先抢前台，再在窗口过程里弹出菜单（托盘回调就是
        // 这样触发的），用来验证“点击菜单项还能不能拿回命令号”。
        // SAFETY: hwnd 由本线程创建；消息只投递到本线程。
        unsafe {
            SetForegroundWindow(hwnd);
            PostMessageW(hwnd, LAB_TRAY_MENU, 0, 0);
        }
    }
    // 给外部脚本留出启动时间，再弹出菜单。
    // SAFETY: hwnd 由本线程创建，定时器回调只会投递到本线程。
    if !mode.starts_with("tray") {
        unsafe {
            SetTimer(hwnd, 1, 1200, None);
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
        if msg.message == WM_TIMER && msg.hwnd == hwnd {
            // SAFETY: 一次性定时器。
            unsafe {
                KillTimer(hwnd, 1);
            }
            if mode == "cover-fg" {
                // SAFETY: 与右键菜单一致，弹出前先把宿主设为前台。
                unsafe {
                    SetForegroundWindow(hwnd);
                }
            }
            show_menu(hwnd);
            // SAFETY: 让消息循环退出。
            unsafe {
                PostQuitMessage(0);
            }
            continue;
        }
        // SAFETY: msg 已由 GetMessageW 填充。
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// 与桌面空白菜单同构：含分隔线与子菜单，便于对比首帧与悬停后的像素。
fn show_menu(hwnd: HWND) {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return;
    }
    let raw = menu as isize;
    crate::menu_owner::begin(hwnd as isize);
    crate::menu_owner::add_item(raw, CMD_OPEN, "打开", false, false);
    crate::menu_owner::add_item(raw, CMD_OPEN, "打开文件所在位置", false, false);
    crate::menu_owner::add_item(raw, CMD_OPEN, "复制路径", false, false);
    crate::menu_owner::add_separator(raw);
    crate::menu_owner::add_item(raw, CMD_OPEN, "剪切", false, false);
    crate::menu_owner::add_item(raw, CMD_OPEN, "复制", false, false);
    // 子菜单：真实桌面空白菜单带「新建 / 排序方式 / 图标大小」三个子菜单。
    // SAFETY: 子菜单句柄有效；父菜单销毁时一并销毁。
    let sub = unsafe { CreatePopupMenu() };
    if !sub.is_null() {
        let sub_raw = sub as isize;
        crate::menu_owner::add_item(sub_raw, CMD_OPEN, "名称", false, false);
        crate::menu_owner::add_item(sub_raw, CMD_OPEN, "大小", false, false);
        crate::menu_owner::add_item(sub_raw, CMD_OPEN, "类型", false, false);
        crate::menu_owner::add_popup(raw, sub_raw, "排序方式");
    }
    crate::menu_owner::add_item(raw, CMD_OPEN, "属性", false, false);
    // SAFETY: menu 有效；TPM_RETURNCMD 让返回值直接是命令号。
    let command = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            MENU_X,
            MENU_Y,
            0,
            hwnd,
            ptr::null(),
        )
    };
    eprintln!("menu lab: command={command:#x}");
    // SAFETY: menu 由本函数创建，使用完毕销毁。
    unsafe {
        DestroyMenu(menu);
    }
    crate::menu_owner::finish();
}

unsafe extern "system" fn lab_wndproc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if umsg == LAB_TRAY_MENU {
        show_menu(hwnd);
        // SAFETY: 让消息循环退出。
        unsafe {
            PostQuitMessage(0);
        }
        return 0;
    }
    if umsg == WM_MEASUREITEM || umsg == WM_DRAWITEM {
        if let Some(result) = crate::menu_owner::handle_message(umsg, lparam) {
            return result;
        }
    }
    if umsg == WM_PAINT {
        // SAFETY: hdc 由 BeginPaint 提供；画刷用完即删。
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut area = RECT::default();
            windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut area);
            let brush = CreateSolidBrush(0x00A87C5A);
            FillRect(dc, &area, brush);
            DeleteObject(brush as *mut _);
            EndPaint(hwnd, &ps);
        }
        return 0;
    }
    if umsg == WM_ERASEBKGND {
        return 1;
    }
    // SAFETY: 未处理的消息原样交给系统默认过程。
    unsafe { DefWindowProcW(hwnd, umsg, wparam, lparam) }
}
