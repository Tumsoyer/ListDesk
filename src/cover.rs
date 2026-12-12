//! 桌面覆盖窗口的 Win32 层：定位 CPUI/winit 窗口、固定 z-order、事件驱动校正。
//!
//! CPUI 0.1.4 没有公开窗口句柄或显示器 API，因此这里按进程与标题枚举窗口取得 HWND。
//! 层级不用 `WS_EX_TOPMOST`，而是把窗口钉在 Explorer 桌面宿主之上、普通窗口之下。

#![allow(unsafe_code)]

use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread;
use std::time::Duration;

use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_REORDER, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, GWLP_WNDPROC,
    GWL_EXSTYLE, GW_HWNDNEXT, GW_HWNDPREV, HWND_TOP, MSG, OBJID_WINDOW, PM_REMOVE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_DRAWITEM, WM_MEASUREITEM,
    WM_SETTINGCHANGE, WM_WINDOWPOSCHANGING, WINDOWPOS, WS_EX_TOPMOST,
    CallWindowProcW, DispatchMessageW, EnumWindows, FindWindowExW, FindWindowW, GetClassNameW,
    GetCursorPos, GetSystemMetrics, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsChild, IsWindow, IsWindowVisible, PeekMessageW, SetPropW,
    SetWindowLongPtrW,
    SetWindowPos,
    SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SystemParametersInfoW, TranslateMessage,
    WindowFromPoint,
};

/// 覆盖窗口标题，同时作为窗口枚举的标识。
pub const COVER_TITLE: &str = "ListDesk";

/// 任务栏被降级时排在桌面宿主附近，往上找它的步数上限。
const TRAY_SCAN_LIMIT: usize = 32;

/// 任务栏被压到覆盖层下面时，从覆盖层往下找它的步数上限。
const TRAY_DROP_LIMIT: usize = 12;

/// 找到的覆盖窗口句柄；命中后直接复用，避免每个输入帧都枚举全部顶层窗口。
static COVER_HWND: AtomicIsize = AtomicIsize::new(0);

/// 任务栏句柄；Explorer 重启后失效，靠 `IsWindow` 检出再重新查找。
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);

/// 排查层级时可用 LISTDESK_COVER_LOG=1 打开临时日志；每行带毫秒时间戳便于对齐现象。
fn log(message: &str) {
    use std::io::Write;
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    if std::env::var_os("LISTDESK_COVER_LOG").is_none() {
        return;
    }
    let elapsed = START.get_or_init(Instant::now).elapsed().as_millis();
    let path = std::env::temp_dir().join("listdesk-cover.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "[{elapsed:>7}ms] {message}");
    }
}
/// 重排期间跳过子类中的层级改写，避免递归。
static REPAIRING: AtomicBool = AtomicBool::new(false);
/// 原窗口过程；经典子类必须自己转发。
static ORIGINAL_WNDPROC: AtomicIsize = AtomicIsize::new(0);
/// 事件钩子只置位，真正的 SetWindowPos 在钩子线程里合并后执行。
static NEEDS_REINSERT: AtomicBool = AtomicBool::new(false);
/// 覆盖窗口已找到并完成首次层级校正；桌面列表从此处于可见位置。
static READY: AtomicBool = AtomicBool::new(false);
/// 首次接管确认后置位一次：界面据此重载一次列表，等价于用户手动「刷新」。
static RELOAD: AtomicBool = AtomicBool::new(false);

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// CPUI/winit 的坐标是逻辑像素，系统指标和鼠标位置是物理像素；两者按 DPI 换算。
pub fn dpi_scale() -> f32 {
    // SAFETY: 只读系统 DPI，无参数。
    let dpi = unsafe { GetDpiForSystem() };
    scale_of(dpi)
}

fn window_dpi_scale(hwnd: HWND) -> f32 {
    // SAFETY: hwnd 是本进程窗口；DPI 只读。
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { dpi_scale() } else { scale_of(dpi) }
}

fn scale_of(dpi: u32) -> f32 {
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

/// 物理像素尺寸换算成 CPUI 的逻辑尺寸；高缩放下窗口才不会超出屏幕。
fn logical_size(physical: (i32, i32), dpi: u32) -> (f32, f32) {
    let scale = scale_of(dpi);
    (physical.0 as f32 / scale, physical.1 as f32 / scale)
}

/// 主屏在物理像素下的尺寸。
///
/// 读到的值不会小于工作区：工作区是屏幕的一部分，比它还小说明拿到的是缩放后的逻辑值，
/// 此时退回工作区尺寸（工作区来自 `SPI_GETWORKAREA`，已是物理像素）。
pub fn screen_size_physical() -> (i32, i32) {
    // SAFETY: 只读系统指标，无参数。
    let width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    // SAFETY: 只读系统指标，无参数。
    let height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let (left, top, right, bottom) = work_area_physical();
    let (work_width, work_height) = (right - left, bottom - top);
    if width < work_width || height < work_height {
        log(&format!(
            "screen_size_physical {width}x{height} below work area {work_width}x{work_height}, using work area"
        ));
        return (work_width.max(1), work_height.max(1));
    }
    (width.max(1), height.max(1))
}

/// 主屏在 CPUI 逻辑像素下的尺寸：壁纸按整屏坐标绘制时用它算绘制尺寸。
pub fn screen_size_logical() -> (f32, f32) {
    // SAFETY: 只读系统 DPI，无参数。
    let dpi = unsafe { GetDpiForSystem() };
    logical_size(screen_size_physical(), dpi)
}

/// 覆盖窗口客户区左上角在屏幕上的物理坐标。
///
/// 窗口铺在工作区上，客户区原点已经不是屏幕原点：壁纸按整屏坐标绘制、列表按工作区排版，
/// 都要先减掉这个原点。取不到窗口时退回屏幕原点。
pub fn client_origin_physical() -> (i32, i32) {
    let Some(hwnd) = find_cover_window() else {
        return (0, 0);
    };
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: hwnd 是本进程有效窗口，point 是本栈变量。
    unsafe {
        if ClientToScreen(hwnd, &mut point) == 0 {
            return (0, 0);
        }
    }
    (point.x, point.y)
}

/// 把窗口客户区的逻辑坐标换算成屏幕物理坐标，用于原生菜单与键盘菜单位置。
pub fn logical_to_screen(hwnd: HWND, x: f32, y: f32) -> (i32, i32) {
    let scale = if hwnd.is_null() {
        dpi_scale()
    } else {
        window_dpi_scale(hwnd)
    };
    let mut point = POINT {
        x: (x * scale).round() as i32,
        y: (y * scale).round() as i32,
    };
    if !hwnd.is_null() {
        // SAFETY: hwnd 有效，point 是本栈变量。
        unsafe {
            let _ = ClientToScreen(hwnd, &mut point);
        }
    }
    (point.x, point.y)
}

/// 取鼠标在覆盖窗口客户区的位置；CPUI 在未跟踪到光标时回退到这里。
/// 返回逻辑坐标，与 `ui.pointer()` 一致。
pub fn cursor_position() -> Option<(f32, f32)> {
    let hwnd = find_cover_window()?;
    let mut point = POINT::default();
    // SAFETY: point 是本栈变量，hwnd 是本进程有效窗口。
    unsafe {
        if GetCursorPos(&mut point) == 0 || ScreenToClient(hwnd, &mut point) == 0 {
            return None;
        }
    }
    let scale = window_dpi_scale(hwnd);
    Some((point.x as f32 / scale, point.y as f32 / scale))
}

/// 光标是否真的落在覆盖层上：别的窗口压在桌面上时，那块区域不算悬停。
///
/// 只管坐标会让「窗口盖着图标的位置」也命中，浮层画在窗口背后看不见，却一直占用重绘。
pub fn cursor_over_cover() -> bool {
    let Some(hwnd) = find_cover_window() else {
        return false;
    };
    let mut point = POINT::default();
    // SAFETY: point 是本栈变量；两个查询都只读窗口状态。
    unsafe {
        if GetCursorPos(&mut point) == 0 {
            return false;
        }
        let top = WindowFromPoint(point);
        !top.is_null() && (top == hwnd || IsChild(hwnd, top) != 0)
    }
}

/// 主屏工作区（物理像素）换算成逻辑左上角与尺寸；任务栏已由系统从工作区里排除。
fn work_area_logical(rect: RECT, dpi: u32) -> Option<(f32, f32, f32, f32)> {
    let scale = scale_of(dpi);
    let width = (rect.right - rect.left) as f32 / scale;
    let height = (rect.bottom - rect.top) as f32 / scale;
    if width < 1.0 || height < 1.0 {
        return None;
    }
    Some((
        rect.left as f32 / scale,
        rect.top as f32 / scale,
        width,
        height,
    ))
}

/// 读取主屏工作区并换算成逻辑像素。
fn work_area(dpi: u32) -> Option<(f32, f32, f32, f32)> {
    let mut rect = RECT::default();
    // SAFETY: rect 是本栈变量；SPI_GETWORKAREA 只把工作区矩形写入其中。
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            &mut rect as *mut _ as *mut std::ffi::c_void,
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    work_area_logical(rect, dpi)
}

/// 主屏工作区在整屏坐标系里的位置（物理像素）：`(left, top, right, bottom)`。
///
/// 覆盖窗口按它定位，列表也按它排版，任务栏不会遮住最后一行。任务栏可能在屏幕任意一边，
/// 这里统一返回工作区的四边，调用方按它算左上偏移与可用尺寸，不必关心任务栏在哪。
/// 读取失败时退回整屏。
pub fn work_area_physical() -> (i32, i32, i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: rect 是本栈变量；SPI_GETWORKAREA 只把工作区矩形写入其中。
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            &mut rect as *mut _ as *mut std::ffi::c_void,
            0,
        )
    };
    if ok == 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        // SAFETY: 只读系统指标，无参数。
        let width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        // SAFETY: 只读系统指标，无参数。
        let height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        return (0, 0, width, height);
    }
    (rect.left, rect.top, rect.right, rect.bottom)
}

/// 覆盖窗口的 CPUI 选项：铺满工作区，任务栏所在的一侧由系统从工作区里排除。
///
/// 窗口不再盖住任务栏，任务栏即使在结构上也不可能被覆盖层挡住，不必再靠看门狗抢一帧。
/// 自动隐藏打开时工作区就是整屏，窗口随之变回整屏，那种情形仍由任务栏让位看门狗兜住。
/// 壁纸按整屏坐标绘制、由窗口裁剪（见 `DesktopApp` 的绘制处），所以任务栏一侧只是少画一截，
/// 画面不会跟着窗口位移。
/// CPUI 的尺寸与位置都是逻辑像素，系统指标是物理像素，必须先按 DPI 换算。
pub fn options() -> cpui::Options {
    // SAFETY: 只读系统 DPI，无参数。
    let dpi = unsafe { GetDpiForSystem() };
    let (x, y, width, height) = work_area(dpi).unwrap_or_else(|| {
        // 读不到工作区时退回整屏，至少不会出现 0 尺寸窗口。
        let (screen_width, screen_height) = screen_size_physical();
        let (width, height) = logical_size((screen_width.max(1), screen_height.max(1)), dpi);
        (0.0, 0.0, width, height)
    });
    cpui::Options::new(COVER_TITLE)
        // 尺寸向上取整、位置向下取整：宁可在任务栏一侧多铺不到 1 逻辑像素，也不留缝。
        .size(width.ceil(), height.ceil())
        .position(x.floor(), y.floor())
        .resizable(false)
        .decorations(false)
        .transparent(false)
        .focused(false)
        .skip_taskbar(true)
        .click_through(false)
}

struct FindWindowCtx {
    pid: u32,
    title: String,
    found: HWND,
}

/// 在当前进程里按标题找 CPUI 创建的顶层窗口；找到后缓存，窗口失效再枚举。
pub fn find_cover_window() -> Option<HWND> {
    let cached = COVER_HWND.load(Ordering::Acquire);
    if cached != 0 {
        let hwnd = cached as HWND;
        // SAFETY: 只查询句柄是否仍有效。
        if unsafe { IsWindow(hwnd) } != 0 {
            return Some(hwnd);
        }
        COVER_HWND.store(0, Ordering::Release);
    }
    let mut ctx = FindWindowCtx {
        // SAFETY: 只读当前进程 ID。
        pid: unsafe { GetCurrentProcessId() },
        title: COVER_TITLE.to_owned(),
        found: ptr::null_mut(),
    };
    // SAFETY: 回调只在本次调用期间借用 ctx，窗口句柄由系统保证有效。
    unsafe {
        EnumWindows(
            Some(enum_find_cover),
            &mut ctx as *mut FindWindowCtx as LPARAM,
        );
    }
    if ctx.found.is_null() {
        return None;
    }
    COVER_HWND.store(ctx.found as isize, Ordering::Release);
    Some(ctx.found)
}

unsafe extern "system" fn enum_find_cover(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lParam 是调用方在栈上传入的上下文指针，回调期间有效。
    let ctx = unsafe { &mut *(lparam as *mut FindWindowCtx) };
    // SAFETY: hwnd 来自 EnumWindows，回调期间有效。
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1;
    }
    let mut pid = 0u32;
    // SAFETY: hwnd 有效，pid 是本栈上的变量。
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != ctx.pid {
        return 1;
    }
    let mut units = [0u16; 256];
    // SAFETY: hwnd 有效，缓冲区容量与传入长度一致。
    let len = unsafe { GetWindowTextW(hwnd, units.as_mut_ptr(), units.len() as i32) } as usize;
    if len == 0 || len >= units.len() {
        return 1;
    }
    if String::from_utf16_lossy(&units[..len]) == ctx.title {
        ctx.found = hwnd;
        return 0;
    }
    1
}

struct FindWorkerCtx {
    found: HWND,
}

/// Explorer 桌面图标宿主：SHELLDLL_DefView 实际所在的窗口。
/// Windows 10 壁纸轮播或 Explorer 重启后，图标视图会挂到 Progman 上方的 WorkerW 里；
/// 只固定用 Progman 会把覆盖层插到图标窗口下面，出现「已提示启动、看到的仍是原生桌面」。
fn desktop_host() -> HWND {
    let progman_class = "Progman\0".encode_utf16().collect::<Vec<_>>();
    let view_class = "SHELLDLL_DefView\0".encode_utf16().collect::<Vec<_>>();
    // SAFETY: 类名以 NUL 结尾，FindWindowW 只在调用期间读取。
    let progman = unsafe { FindWindowW(progman_class.as_ptr(), ptr::null()) };
    if !progman.is_null() {
        // SAFETY: 类名以 NUL 结尾，FindWindowExW 只在调用期间读取。
        let view =
            unsafe { FindWindowExW(progman, ptr::null_mut(), view_class.as_ptr(), ptr::null()) };
        if !view.is_null() {
            return progman;
        }
    }
    let mut ctx = FindWorkerCtx {
        found: ptr::null_mut(),
    };
    // SAFETY: 回调只在本次调用期间借用 ctx。
    unsafe {
        EnumWindows(
            Some(enum_find_worker),
            &mut ctx as *mut FindWorkerCtx as LPARAM,
        );
    }
    if !ctx.found.is_null() {
        return ctx.found;
    }
    // 没有找到图标视图时退回 Progman，保证覆盖层仍在桌面区域而不是压到普通窗口上面。
    progman
}

unsafe extern "system" fn enum_find_worker(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lParam 是调用方在栈上传入的上下文指针，回调期间有效。
    let ctx = unsafe { &mut *(lparam as *mut FindWorkerCtx) };
    let mut units = [0u16; 64];
    // SAFETY: hwnd 有效，缓冲区容量与传入长度一致。
    let len = unsafe { GetClassNameW(hwnd, units.as_mut_ptr(), units.len() as i32) } as usize;
    if len == 0 || len >= units.len() || !eq_ascii(&units[..len], "WorkerW") {
        return 1;
    }
    let class = "SHELLDLL_DefView\0".encode_utf16().collect::<Vec<_>>();
    // SAFETY: 类名以 NUL 结尾，FindWindowExW 只在调用期间读取。
    let view = unsafe { FindWindowExW(hwnd, ptr::null_mut(), class.as_ptr(), ptr::null()) };
    if !view.is_null() {
        ctx.found = hwnd;
        return 0;
    }
    1
}

fn eq_ascii(units: &[u16], text: &str) -> bool {
    units.len() == text.len() && units.iter().zip(text.encode_utf16()).all(|(a, b)| *a == b)
}

/// 覆盖窗口是否已就位；启动提示据此判断桌面是否已切换为列表视图。
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// 首次接管是否刚刚确认；返回 true 时界面应重载一次列表。
pub fn take_reload() -> bool {
    RELOAD.swap(false, Ordering::AcqRel)
}

struct AboveCtx {
    target: HWND,
    host: HWND,
    reached: bool,
}

/// 桌面是否真正被接管：覆盖窗口在 z-order 里排在图标宿主之上。
/// 仅看 `IsWindowVisible` 会把「窗口可见但被原生桌面挡住」误判为接管成功。
fn desktop_takeover(hwnd: HWND) -> bool {
    let host = desktop_host();
    if host.is_null() {
        // 找不到桌面宿主时退化为可见性判断。
        // SAFETY: hwnd 是本进程有效窗口，只查询可见状态。
        return unsafe { IsWindowVisible(hwnd) } != 0;
    }
    above_in_zorder(hwnd, host)
}

/// EnumWindows 按 z-order 从上到下遍历顶层窗口；先遇到 target 说明它在 host 之上。
fn above_in_zorder(target: HWND, host: HWND) -> bool {
    let mut ctx = AboveCtx {
        target,
        host,
        reached: false,
    };
    // SAFETY: 回调只在本次调用期间借用 ctx。
    unsafe {
        EnumWindows(
            Some(enum_check_above),
            &mut ctx as *mut AboveCtx as LPARAM,
        );
    }
    ctx.reached
}

unsafe extern "system" fn enum_check_above(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lParam 是调用方在栈上传入的上下文指针，回调期间有效。
    let ctx = unsafe { &mut *(lparam as *mut AboveCtx) };
    if hwnd == ctx.target {
        ctx.reached = true;
        return 0;
    }
    if hwnd == ctx.host {
        return 0;
    }
    1
}

/// 桌面宿主上方紧邻的窗口。把覆盖窗口插到它后面，结果就是「桌面之上、普通窗口之下」；
/// 直接插在宿主后面会落到宿主下方，被原生桌面挡住。
fn window_above_host(host: HWND) -> HWND {
    // SAFETY: host 为有效顶层窗口时，GW_HWNDPREV 返回其上方相邻窗口或空。
    unsafe { GetWindow(host, GW_HWNDPREV) }
}

/// 任务栏窗口；Explorer 出现「全屏应用」时会把它降级：摘掉 `WS_EX_TOPMOST` 并排到下层。
/// 句柄缓存下来，任务栏降级检查每隔几毫秒就要问一次，不能每次都去枚举窗口。
fn taskbar_window() -> HWND {
    let cached = TRAY_HWND.load(Ordering::Acquire);
    if cached != 0 {
        let hwnd = cached as HWND;
        // SAFETY: 只查询句柄是否仍有效。
        if unsafe { IsWindow(hwnd) } != 0 {
            return hwnd;
        }
        TRAY_HWND.store(0, Ordering::Release);
    }
    let class = "Shell_TrayWnd\0".encode_utf16().collect::<Vec<_>>();
    // SAFETY: 类名以 NUL 结尾，FindWindowW 只在调用期间读取。
    let hwnd = unsafe { FindWindowW(class.as_ptr(), ptr::null()) };
    if !hwnd.is_null() {
        TRAY_HWND.store(hwnd as isize, Ordering::Release);
    }
    hwnd
}

fn is_topmost(hwnd: HWND) -> bool {
    // SAFETY: hwnd 只读扩展样式。
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0 }
}

/// 自 `start` 往上（z-order 更高）数，`target` 是否出现在 `limit` 步以内。
///
/// 任务栏被降级时排在桌面宿主附近，几步就能遇到；超过上限说明它在很靠上的位置，
/// 那里已由别的全屏窗口占着，覆盖层不该跟过去。
fn find_within<F>(start: HWND, target: HWND, limit: usize, next: F) -> bool
where
    F: Fn(HWND) -> HWND,
{
    let mut current = start;
    for _ in 0..limit {
        if current.is_null() {
            return false;
        }
        if current == target {
            return true;
        }
        current = next(current);
    }
    false
}

fn window_above_within(start: HWND, target: HWND) -> bool {
    find_within(start, target, TRAY_SCAN_LIMIT, |hwnd| {
        // SAFETY: hwnd 是 z-order 链上的有效窗口，GW_HWNDPREV 取它上方相邻窗口。
        unsafe { GetWindow(hwnd, GW_HWNDPREV) }
    })
}

/// 任务栏被压到覆盖层下面时返回 true；此时不透明的覆盖层会把它整条挡住。
///
/// 降级的一瞬间 Explorer 把任务栏插在桌面宿主正上方，正好落在覆盖层正下方，
/// 从覆盖层向下走几步就能遇到它。上限之外的窗口本来就被别的窗口挡着，不必再追。
fn tray_hidden_behind(hwnd: HWND) -> bool {
    let tray = taskbar_window();
    if tray.is_null() || tray == hwnd || is_topmost(tray) {
        return false;
    }
    find_within(hwnd, tray, TRAY_DROP_LIMIT, |h| {
        // SAFETY: h 是 z-order 链上的有效窗口，GW_HWNDNEXT 取它下方相邻窗口。
        unsafe { GetWindow(h, GW_HWNDNEXT) }
    })
}

/// 覆盖层与任务栏矩形是否相交；不相交时看门狗整段跳过。
///
/// 只在 `attach_and_watch` 的每秒自检里算一次：任务栏挪边、自动隐藏开关都由它反映，
/// 看门狗线程本身每 2ms 只读这个标志，不做窗口矩形查询。
static TRAY_OVERLAP: AtomicBool = AtomicBool::new(false);

/// 两个矩形是否有公共像素；只是相邻（底边相接）不算相交。
fn rects_overlap(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// 覆盖层是否与任务栏有像素重叠。
///
/// 覆盖层铺满工作区、任务栏占着工作区之外的那一条，两者只是相邻，这时覆盖层不可能挡住
/// 任务栏，看门狗可以整段跳过。自动隐藏打开时工作区等于整屏，两者必然重叠，看门狗照常工作。
/// 读不到矩形时按「重叠」处理，宁可多看几眼也不要漏掉遮挡。
fn cover_overlaps_tray(hwnd: HWND) -> bool {
    let tray = taskbar_window();
    if tray.is_null() || tray == hwnd {
        return false;
    }
    let mut cover = RECT::default();
    let mut bar = RECT::default();
    // SAFETY: 两个矩形都是本栈变量；句柄分别是本进程窗口与任务栏。
    unsafe {
        if GetWindowRect(hwnd, &mut cover) == 0 || GetWindowRect(tray, &mut bar) == 0 {
            return true;
        }
    }
    rects_overlap(cover, bar)
}

/// 任务栏让位看门狗。
///
/// Explorer 会临时把任务栏降级并插到桌面宿主正上方，那里正是覆盖层所在的槽位：
/// 不透明的覆盖层于是把任务栏整条挡住，用户看到任务栏「闪」一下。
/// 事件钩子和主循环共用同一个消息泵，重排期间会被拖住几十毫秒，轮询会漏掉这段窗口；
/// 这里用独立线程每 2ms 比对一次 z-order，赶在下一帧合成前把覆盖层让到任务栏下方。
///
/// 覆盖层与任务栏不相交时（窗口只铺工作区、任务栏在它外面）本来就不可能挡住任务栏，
/// 线程降到 20ms 只做存在性检查，省下每秒几百次 z-order 遍历。
fn spawn_tray_watchdog(stop: Arc<AtomicBool>, hwnd: HWND) {
    // HWND 是指针，不能直接跨线程移动；按句柄数值传过去，线程内再还原。
    let raw = hwnd as isize;
    thread::spawn(move || {
        let hwnd = raw as HWND;
        while !stop.load(Ordering::Acquire) {
            let needed = TRAY_OVERLAP.load(Ordering::Acquire);
            if needed && tray_hidden_behind(hwnd) {
                log("tray watchdog reinsert");
                // SAFETY: hwnd 是本进程有效窗口；只改 z-order，不激活、不移动、不缩放。
                unsafe {
                    SetWindowPos(
                        hwnd,
                        taskbar_window(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                    );
                }
            }
            thread::sleep(Duration::from_millis(if needed { 2 } else { 20 }));
        }
    });
}

/// 覆盖层该插到哪个窗口下方。
///
/// 默认紧贴桌面宿主上方；任务栏被 Explorer 降级（不再是置顶窗口）并落在宿主附近时，
/// 改插到任务栏下方：覆盖层不透明，排在任务栏之上就会把任务栏整条挡住。
fn insert_after(hwnd: HWND) -> HWND {
    let host = desktop_host();
    if host.is_null() {
        return HWND_TOP;
    }
    let after = window_above_host(host);
    let tray = taskbar_window();
    if !tray.is_null() && tray != hwnd && !is_topmost(tray) && window_above_within(after, tray) {
        return tray;
    }
    after
}

/// Explorer 判定「全屏应用」时读的窗口属性名。
///
/// 自动隐藏时覆盖层铺满整屏，若不声明，Shell 会在它被激活时按全屏应用处理：撤掉任务栏的
/// `WS_EX_TOPMOST` 并把任务栏排到覆盖层下方，任务栏被覆盖层挡住，几百毫秒后才恢复。
/// `NonRudeHWND` 让 Shell 跳过该窗口的全屏自动判定，任务栏因此不会被降级。
const NON_RUDE_PROP: &str = "NonRudeHWND";

fn non_rude_prop_name() -> Vec<u16> {
    NON_RUDE_PROP
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

/// 声明覆盖层不是全屏应用。属性挂在 HWND 上，窗口销毁即失效；窗口显示后设置同样生效，
/// 不必隐藏再显示，也不必每次激活重设。
fn mark_non_rude(hwnd: HWND) {
    let name = non_rude_prop_name();
    // SAFETY: 属性名以 NUL 结尾，值是非零句柄；只影响 Shell 对该窗口的全屏判定。
    let ok = unsafe { SetPropW(hwnd, name.as_ptr(), 1 as HANDLE) };
    log(&format!("mark_non_rude hwnd={hwnd:?} ok={ok}"));
}

/// 把覆盖窗口的外框精确校正到工作区矩形。
///
/// CPUI 用 `request_inner_size` 设的是客户区，无边框窗口在 192 DPI 下外框仍带约 13px 的
/// 不可见边框，窗口会落到工作区之外：壁纸边缘被裁掉、任务栏一侧还会露出缝隙。
/// 这里按物理像素重设外框，保证客户区正好等于工作区，壁纸才能完整覆盖、四边不外扩。
/// 外框已经正好贴合时直接返回：校正会随事件反复调用，不能每次都整窗重排。
fn fit_to_work_area(hwnd: HWND) {
    let (left, top, right, bottom) = work_area_physical();
    let (width, height) = (right - left, bottom - top);
    if width <= 0 || height <= 0 {
        return;
    }
    let mut current = RECT::default();
    // SAFETY: current 是本栈变量，GetWindowRect 只写回外框。
    let ok = unsafe { GetWindowRect(hwnd, &mut current) };
    if ok != 0
        && current.left == left
        && current.top == top
        && current.right == right
        && current.bottom == bottom
    {
        return;
    }
    // SAFETY: hwnd 来自当前进程的有效窗口；按物理像素指定位置与大小。
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            left,
            top,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
        );
    }
    log(&format!(
        "fit_to_work_area from=({},{},{},{}) to=({left},{top},{right},{bottom})",
        current.left, current.top, current.right, current.bottom
    ));
}

/// 把覆盖窗口重新插到应处的位置。由事件钩子和手动「修复桌面层级」调用。
///
/// 外框已经正确时 `fit_to_work_area` 不动窗口，这里只做一次 z-order 调整，可以随事件反复调用。
pub fn reinsert(hwnd: HWND) {
    if REPAIRING.swap(true, Ordering::AcqRel) {
        return;
    }
    // 先校正外框：CPUI 建窗后外框可能比工作区大，壁纸边缘会被裁掉。
    fit_to_work_area(hwnd);
    let tray = taskbar_window();
    let after = insert_after(hwnd);
    // 已经在目标位置时不要再动：覆盖层每做一次 z-order 变更都会让桌面整体重新合成。
    // 判定按「目标位置」算，不用 `GetWindow(after, GW_HWNDNEXT)`：目标可能是置顶窗口，
    // 那时覆盖层只能落到非置顶层顶端，和它的直接下方不是同一个位置，会变成每秒重排一次。
    let placed = if after == hwnd {
        true
    } else if !tray.is_null() && after == tray {
        // SAFETY: after 是任务栏，GW_HWNDNEXT 取它下方相邻窗口。
        (unsafe { GetWindow(after, GW_HWNDNEXT) }) == hwnd
    } else {
        let host = desktop_host();
        !host.is_null() && window_above_host(host) == hwnd
    };
    log(&format!("reinsert after={after:?} placed={placed}"));
    if !placed {
        // SAFETY: hwnd 来自当前进程的有效窗口；只改 z-order，不激活、不移动、不缩放。
        unsafe {
            SetWindowPos(
                hwnd,
                after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
    }
    REPAIRING.store(false, Ordering::Release);
}

unsafe extern "system" fn cover_wndproc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 右键菜单项是自绘的，测量与绘制消息由菜单模块处理，不再转给 winit。
    if umsg == WM_MEASUREITEM || umsg == WM_DRAWITEM {
        if let Some(result) = crate::menu_owner::handle_message(umsg, lparam) {
            return result;
        }
    }
    if umsg == WM_WINDOWPOSCHANGING && !REPAIRING.load(Ordering::Acquire) {
        // SAFETY: WM_WINDOWPOSCHANGING 的 lParam 按 Win32 约定指向 WINDOWPOS。
        let pos = unsafe { &mut *(lparam as *mut WINDOWPOS) };
        if pos.flags & SWP_NOZORDER == 0 {
            let after = insert_after(hwnd);
            if after == hwnd {
                // 已经紧贴目标位置，保持原位。
                pos.flags |= SWP_NOZORDER;
            } else if pos.hwndInsertAfter != after {
                pos.hwndInsertAfter = after;
            }
        }
    }
    // 任务栏挪边、改高度、开关自动隐藏都会广播 WM_SETTINGCHANGE：工作区随之变化，
    // 外框要立刻跟过去，不必等到下一秒的自检。
    if umsg == WM_SETTINGCHANGE {
        NEEDS_REINSERT.store(true, Ordering::Release);
    }
    let original = ORIGINAL_WNDPROC.load(Ordering::Acquire);
    // SAFETY: original 来自安装时的 GetWindowLongPtrW，参数原样来自系统回调。
    let original = unsafe { std::mem::transmute::<isize, WndProc>(original) };
    unsafe { CallWindowProcW(Some(original), hwnd, umsg, wparam, lparam) }
}

unsafe extern "system" fn winevent_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    NEEDS_REINSERT.store(true, Ordering::Release);
}

/// 窗口 z-order 变化：Win+D 会把桌面宿主提到前面而不发前台事件，靠这里补一次校正。
unsafe extern "system" fn reorder_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if !hwnd.is_null() && object == OBJID_WINDOW && child == 0 {
        NEEDS_REINSERT.store(true, Ordering::Release);
    }
}

/// 按真实 z-order 更新接管状态；首次接管成功时唤醒 CPUI 重绘。
///
/// Win10 上首帧可能发生在窗口被移到桌面宿主之上以前，之后没有新的绘制请求，
/// 桌面图标会空白到用户手动刷新；这里唤醒一帧、置一次重载请求，并由调用方稍后再补一次。
fn refresh_ready(
    hwnd: HWND,
    waker: &cpui::Waker,
    ready: &mut bool,
    confirm: &mut Option<std::time::Instant>,
) {
    let now = desktop_takeover(hwnd);
    READY.store(now, Ordering::Release);
    if now && !*ready {
        *ready = true;
        // 接管确认的这一刻，桌面命名空间一定可用：让界面重载一次列表并重绘，
        // 用户就不必再手动「刷新」一次。
        RELOAD.store(true, Ordering::Release);
        waker.wake();
        *confirm = Some(std::time::Instant::now());
    } else if !now {
        *ready = false;
    }
}

/// 后台等待窗口出现、安装子类，并监听前台/最小化事件做层级校正。
pub fn attach_and_watch(stop: Arc<AtomicBool>, waker: cpui::Waker) {
    let hwnd = loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        if let Some(hwnd) = find_cover_window() {
            break hwnd;
        }
        thread::sleep(Duration::from_millis(50));
    };

    // SAFETY: hwnd 是本进程有效窗口；替换前保存原过程，之后所有消息都转发给它。
    let original = unsafe { GetWindowLongPtrW(hwnd, GWLP_WNDPROC) };
    if original == 0 {
        log(&format!("attach hwnd={hwnd:?} no original wndproc"));
        return;
    }
    ORIGINAL_WNDPROC.store(original, Ordering::Release);
    // SAFETY: 新过程是非捕获函数指针，原过程已保存；只改写 z-order 并转发。
    let previous = unsafe {
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, cover_wndproc as *const () as isize)
    };
    log(&format!("attach hwnd={hwnd:?} original={original} previous={previous}"));
    if previous == 0 {
        return;
    }
    // 先声明「不是全屏应用」再进入日常使用：之后任何一次激活都不会让 Explorer 降级任务栏。
    mark_non_rude(hwnd);
    reinsert(hwnd);
    // 用真实 z-order 判定接管结果，避免「窗口可见但被原生桌面挡住」时误报就绪。
    let mut ready = false;
    let mut confirm: Option<std::time::Instant> = None;
    refresh_ready(hwnd, &waker, &mut ready, &mut confirm);

    // SAFETY: 回调无捕获、只置原子位；OUTOFCONTEXT 回调发生在注册线程的消息队列。
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_MINIMIZEEND,
            ptr::null_mut(),
            Some(winevent_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    // SAFETY: 回调无捕获、只置原子位；只关心顶层窗口的 z-order 变化。
    let reorder = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_REORDER,
            EVENT_OBJECT_REORDER,
            ptr::null_mut(),
            Some(reorder_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    // 合并窗口事件，避免频繁 SetWindowPos。
    let debounce = Duration::from_millis(40);
    let mut pending = false;
    let mut since = std::time::Instant::now();
    // 每秒健康检查：Explorer 重启或层级被其他程序打乱后重新插入并刷新就绪状态。
    let mut checked = std::time::Instant::now();
    // Explorer 调整任务栏 z-order 不会给本进程发事件，交给独立的看门狗线程盯着，
    // 不能放在这个循环里：重排期间本线程会被消息泵拖住，正好漏掉任务栏被挡住的那几十毫秒。
    // 覆盖层只铺工作区时它与任务栏不相交，看门狗可以按 20ms 待命；标志由下面的每秒自检刷新。
    TRAY_OVERLAP.store(cover_overlaps_tray(hwnd), Ordering::Release);
    spawn_tray_watchdog(Arc::clone(&stop), hwnd);
    while !stop.load(Ordering::Acquire) {
        // 合并窗口从第一个事件起算，之后连续到来的事件不再顺延：任务栏隐藏/恢复这类
        // 动画会连发几十毫秒的 z-order 事件，顺延式合并会把校正一直往后推。
        if NEEDS_REINSERT.swap(false, Ordering::AcqRel) && !pending {
            pending = true;
            since = std::time::Instant::now();
        }
        if pending && since.elapsed() >= debounce {
            reinsert(hwnd);
            refresh_ready(hwnd, &waker, &mut ready, &mut confirm);
            pending = false;
        }
        if checked.elapsed() >= Duration::from_secs(1) {
            reinsert(hwnd);
            refresh_ready(hwnd, &waker, &mut ready, &mut confirm);
            // 外框刚校正过，这时算「与任务栏是否相交」最准。
            TRAY_OVERLAP.store(cover_overlaps_tray(hwnd), Ordering::Release);
            checked = std::time::Instant::now();
        }
        // 接管成功后稍后再唤醒一次，覆盖 Win10 上首帧呈现与层级校正的时序差异。
        if confirm.is_some_and(|at| at.elapsed() >= Duration::from_millis(150)) {
            waker.wake();
            confirm = None;
        }
        // SAFETY: MSG 由系统填充，DispatchMessage 用同一条消息。
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: 本线程队列由本循环独占处理。
        while unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            // SAFETY: msg 已由 PeekMessageW 填充。
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    if !hook.is_null() {
        // SAFETY: hook 由本线程注册且尚未解绑。
        unsafe {
            UnhookWinEvent(hook);
        }
    }
    if !reorder.is_null() {
        // SAFETY: hook 由本线程注册且尚未解绑。
        unsafe {
            UnhookWinEvent(reorder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_rude_prop_name_is_the_documented_shell_property() {
        // Shell 只认这个字面量；拼错会静默退回全屏自动判定，任务栏又开始闪。
        assert_eq!(NON_RUDE_PROP, "NonRudeHWND");
        let wide = non_rude_prop_name();
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(wide.len(), NON_RUDE_PROP.len() + 1);
        assert_eq!(String::from_utf16(&wide[..wide.len() - 1]).unwrap(), NON_RUDE_PROP);
    }

    #[test]
    fn find_within_honours_the_scan_limit() {
        // z-order 链：1 在最上，依次往下到 4，4 之上没有窗口。
        let chain = [1 as HWND, 2 as HWND, 3 as HWND, 4 as HWND];
        let next = |h: HWND| {
            let idx = chain.iter().position(|&w| w == h).unwrap();
            if idx + 1 < chain.len() { chain[idx + 1] } else { ptr::null_mut() }
        };
        assert!(find_within(chain[0], chain[2], 3, next));
        // 步数不够时不跟过去：任务栏离得太远说明它上面还压着别的窗口。
        assert!(!find_within(chain[0], chain[2], 2, next));
        assert!(find_within(chain[2], chain[2], 1, next));
        assert!(!find_within(chain[0], 9 as HWND, 4, next));
        // 链到顶还没命中就停下，不会越界。
        assert!(!find_within(chain[3], 9 as HWND, 8, next));
    }

    #[test]
    fn physical_screen_converts_to_logical_size() {
        assert_eq!(logical_size((3840, 2160), 192), (1920.0, 1080.0));
        assert_eq!(logical_size((2560, 1440), 96), (2560.0, 1440.0));
        assert_eq!(logical_size((1920, 1080), 192), (960.0, 540.0));
        let (w, h) = logical_size((2560, 1440), 144);
        assert!((w - 1706.6667).abs() < 0.01);
        assert!((h - 960.0).abs() < 0.01);
    }

    #[test]
    fn cover_and_tray_rects_only_touch_at_the_taskbar_edge() {
        let bottom = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2080,
        };
        // 任务栏在底部：底边相接，没有公共像素，看门狗可以待命。
        let tray_bottom = RECT {
            left: 0,
            top: 2080,
            right: 3840,
            bottom: 2160,
        };
        assert!(!rects_overlap(bottom, tray_bottom));
        // 自动隐藏：工作区等于整屏，任务栏那条压在覆盖层上，必须盯着。
        let full = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let tray_hidden = RECT {
            left: 0,
            top: 2158,
            right: 3840,
            bottom: 2256,
        };
        assert!(rects_overlap(full, tray_hidden));
        // 任务栏在左侧，覆盖层从 80 起：同样只是相邻。
        let left = RECT {
            left: 80,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let tray_left = RECT {
            left: 0,
            top: 0,
            right: 80,
            bottom: 2160,
        };
        assert!(!rects_overlap(left, tray_left));
        let tray_left_in = RECT {
            left: 0,
            top: 0,
            right: 96,
            bottom: 2160,
        };
        assert!(rects_overlap(left, tray_left_in));
    }

    #[test]
    fn work_area_excludes_taskbar_at_high_dpi() {
        // 4K 200%：底部任务栏高 96px 物理像素，工作区高 2064px。
        let bottom_taskbar = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2064,
        };
        assert_eq!(
            work_area_logical(bottom_taskbar, 192),
            Some((0.0, 0.0, 1920.0, 1032.0))
        );
        // 左侧任务栏同样按 DPI 换算工作区左上角。
        let left_taskbar = RECT {
            left: 96,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        assert_eq!(
            work_area_logical(left_taskbar, 192),
            Some((48.0, 0.0, 1872.0, 1080.0))
        );
        // 空矩形视为读取失败，由调用方回退整屏尺寸。
        assert_eq!(work_area_logical(RECT::default(), 96), None);
    }
}
