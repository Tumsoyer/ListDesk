//! 原生弹出菜单的 MF_OWNERDRAW 支持：行高比原生增加 6px，其余按系统主题复刻。
//!
//! Win11 上一旦菜单包含 owner-draw 项，系统就不再给菜单窗口启用视觉样式，外壳退化为
//! 经典菜单（方角、COLOR_MENU 背景、3D 分隔线）。因此这里仍保留原生 `CreatePopupMenu`
//! 窗口与 `TrackPopupMenu` 行为，但由本模块以 UxTheme 部件重绘菜单外壳与全部项：
//! 背景/边框、分隔线、悬停、勾选栏、子菜单箭头、文字都使用系统主题与系统度量，
//! 并给菜单窗口申请 DWM 小圆角。字体只读自 `SPI_GETNONCLIENTMETRICS`，不改任何全局设置。

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Once, OnceLock};

use windows::Win32::Graphics::GdiPlus::{
    GdipAddPathArc, GdipAddPathLine, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath,
    GdipDeletePen, GdipDrawPath, GdipFillPath, GdipSetPenLineJoin, GdipSetPixelOffsetMode,
    GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath, GpPen,
    GpSolidFill, FillModeAlternate, LineJoinRound, PixelOffsetModeHalf, SmoothingModeAntiAlias,
    Status, UnitPixel,
};
use windows::Win32::Graphics::Gdi::HDC as GdiHdc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWM_WINDOW_CORNER_PREFERENCE,
};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontIndirectW, CreateRectRgn,
    CreateRoundRectRgn, DeleteDC, DeleteObject, GdiFlush, GetClipBox, GetDC, GetDCEx, GetPixel,
    GetRgnBox, GetSysColor, GetTextExtentPoint32W, GetWindowRgn, PtInRegion,
    ReleaseDC, SelectObject, SetWindowRgn, WindowFromDC, COLOR_MENU, COLOR_MENUTEXT, DCX_CACHE,
    DCX_WINDOW, DT_LEFT, DT_SINGLELINE, DT_VCENTER, HGDIOBJ, HFONT, SRCCOPY,
};
use windows_sys::Win32::UI::Controls::{
    CloseThemeData, DrawThemeBackground, DrawThemeText, GetThemePartSize, OpenThemeData, HTHEME,
    MC_CHECKMARKDISABLED, MC_CHECKMARKNORMAL, MENU_POPUPBACKGROUND, MENU_POPUPCHECK, MENU_POPUPITEM,
    MENU_POPUPSEPARATOR, MPI_DISABLED, MPI_NORMAL, ODA_SELECT, ODS_SELECTED, ODT_MENU, TS_TRUE,
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SystemParametersInfoForDpi,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, EnumThreadWindows, GetClassNameW, GetMenuItemCount,
    GetWindowRect, InsertMenuItemW, SetWindowLongPtrW, SystemParametersInfoW, GWLP_WNDPROC, HMENU,
    MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFS_GRAYED, MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_DATA,
    MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_SUBMENU, NONCLIENTMETRICSW, PostMessageW,
    SPI_GETNONCLIENTMETRICS, WNDPROC,
};

/// 原生菜单项高度（100% DPI 实测）。
const NATIVE_ITEM_HEIGHT: f32 = 22.0;
/// 本次只在原生行高上增加的高度。
const EXTRA_ITEM_HEIGHT: f32 = 6.0;
/// 原生菜单窗口宽度 = 最长文字宽度 + 该常量（100% DPI 实测）。
const NATIVE_WIDTH_EXTRA: f32 = 98.0;
/// 经典菜单会给 owner-draw 项额外附加的宽度，需要从测量值里扣掉才能让窗口与原生等宽。
/// 含原生分隔线的菜单额外宽度为 44px，不含分隔线的子菜单为 20px（均在 100% DPI 实测）。
const CLASSIC_WIDTH_EXTRA_SEPARATOR: f32 = 44.0;
const CLASSIC_WIDTH_EXTRA_PLAIN: f32 = 20.0;
/// 原生菜单 1px 边框颜色（#e5e5e5）。
const NATIVE_BORDER_COLOR: u32 = 0x00E5_E5E5;
/// 原生菜单行高（仅分隔线，100% DPI 实测）。
const SEPARATOR_HEIGHT: f32 = 9.0;
/// 分隔线左右留白（相对菜单项矩形）。
const SEPARATOR_MARGIN: f32 = 8.0;
/// 菜单项矩形左边缘（窗口坐标）。
const ITEM_LEFT: f32 = 1.0;
/// 第一项的上边缘（窗口坐标，含边框留白）。
const ITEM_TOP: f32 = 3.0;
/// 文字左边缘相对菜单项矩形左边缘的距离。
const TEXT_LEFT_OFFSET: f32 = 37.0;
/// 勾选标记中心相对菜单项矩形左边缘的距离。
const CHECK_CENTER: f32 = 15.5;
/// 原生悬停泡泡相对菜单项矩形的左右内缩（100% DPI 实测）。
const HOVER_INSET: f32 = 5.0;
/// 原生悬停泡泡的圆角半径（100% DPI 实测）。
const HOVER_RADIUS: f32 = 4.0;
/// 菜单窗口圆角半径。Win11 由 DWM 的小圆角属性负责；Win10 没有该属性，
/// 退回窗口区域裁切，区域在 100% 下弯得比 DWM 更“钝”，取 6 才与 Win11 的小圆角视觉接近。
const WINDOW_RADIUS: f32 = 6.0;
/// 系统经典子菜单箭头的右边缘与行右边缘的距离（100% DPI 实测）。
const ARROW_RIGHT_GAP: f32 = 9.0;
/// 线条式子菜单箭头的水平宽度、垂直高度与线宽（100% DPI）。
const ARROW_LINE_WIDTH: f32 = 4.0;
const ARROW_LINE_HEIGHT: f32 = 8.0;
const ARROW_STROKE: f32 = 1.0;
/// 菜单内容区上下边缘的目标留白（100% DPI），与悬停泡泡左右内缩加边框后一致。
const EDGE_INSET: f32 = 6.0;
/// 桌面空白右键菜单的宽度放大比例；文字左侧偏移保持不变。
const WIDE_MENU_RATIO: f32 = 1.15;

const MENU_CLASS: [u16; 5] = [b'M' as u16, b'e' as u16, b'n' as u16, b'u' as u16, 0];
const DWMWCP_ROUNDSMALL_VALUE: DWM_WINDOW_CORNER_PREFERENCE = 3;
/// 菜单窗口的私有消息：在 `WM_DRAWITEM` 之外做一次整窗合图。
///
/// 菜单窗口的绘制由 user32 在菜单消息循环内直接完成，不会给窗口过程派发
/// `WM_PAINT`/`WM_MOUSEMOVE`（Win11 实测），因此只能在 `WM_DRAWITEM` 里投递该消息，
/// 等系统画完（可能已用高亮色画了箭头）再整窗覆盖成菜单主题色与文字。
const WM_MENU_REPAINT_ARROW: u32 = 0x8000 + 0x51;
/// 延迟合图用的定时器 ID（取一个不太可能与 user32 内部定时器撞车的值）。
const COMPOSE_TIMER: usize = 0x4C44;
/// 延迟合图的间隔与最多重排轮数：窗口首次定尺寸、系统首帧绘制都可能晚于
/// 本次 `WM_DRAWITEM`，用几轮幂等整窗合图把最终画面补上（内容相同，重复绘制不可见）。
const COMPOSE_DELAY_MS: u32 = 20;
const COMPOSE_MAX_ROUNDS: u32 = 8;
/// 窗口尚未显示时允许的重排次数。这类失败不占用 `COMPOSE_MAX_ROUNDS`
/// （见 `schedule_compose`），总数上仍然封顶，避免窗口始终不显示时无限重排。
const COMPOSE_MAX_MISSES: u32 = 100;

/// 菜单窗口的窗口类名。菜单只有 HMENU，没有公开的窗口句柄，只能按类名在本次线程里认领。
const MENU_WINDOW_CLASS: [u16; 7] = [
    b'#' as u16,
    b'3' as u16,
    b'2' as u16,
    b'7' as u16,
    b'6' as u16,
    b'8' as u16,
    0,
];

/// 当前线程正在显示的菜单里的一项。
struct Entry {
    text: Vec<u16>,
    checked: bool,
    disabled: bool,
    separator: bool,
    /// 该项是否带子菜单（需要绘制右侧箭头）。
    submenu: bool,
    menu: isize,
    /// 该行的绘制高度（像素，已按 DPI 缩放）。
    height: i32,
}

/// 一个弹出菜单的布局与交互状态。
struct MenuLayout {
    menu: isize,
    items: Vec<usize>,
    /// 绑定的菜单窗口句柄，用于整窗重绘。
    window: Option<isize>,
    /// 当前热项。
    hot: Option<usize>,
    /// 是否在原生宽度基础上加宽（桌面空白右键菜单）。
    wide: bool,
    /// 是否已申请 DWM 圆角。
    rounded: bool,
    /// 上次绘制时看到的窗口尺寸；变化时说明首帧绘制发生在窗口定尺寸之前。
    size: Option<(i32, i32)>,
    /// 已经排过的延迟整窗合图轮数（窗口可见后才计数）。
    compose_rounds: u32,
    /// 窗口还没显示时失败的重排次数，只用于封顶，不计入 `compose_rounds`。
    compose_misses: u32,
    /// 是否已成功合图一次；用于窗口刚显示时补投合图，且不会与重设区域互相触发。
    composed: bool,
    /// 菜单窗口的原子类过程；用于把系统消息原样转发。
    original: isize,
}

/// 当前线程的菜单会话。
struct Session {
    dpi: u32,
    theme: HTHEME,
    font: HFONT,
    entries: Vec<Entry>,
    menus: Vec<MenuLayout>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn scale(dpi: u32) -> f32 {
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

fn px(scale: f32, value: f32) -> i32 {
    (value * scale).round() as i32
}

/// 原生菜单项高度：100% DPI 实测 22px，其余缩放按同一比例换算。
fn native_item_height(dpi: u32) -> i32 {
    px(scale(dpi), NATIVE_ITEM_HEIGHT)
}

/// 自绘行高：原生项高 + 6px（其余 DPI 同比缩放）。
fn item_row_height(dpi: u32) -> i32 {
    native_item_height(dpi) + px(scale(dpi), EXTRA_ITEM_HEIGHT)
}

static GDIPLUS: Once = Once::new();

/// 排查菜单首帧绘制时可用 LISTDESK_MENU_LOG=1 打开临时日志。
fn tracing() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("LISTDESK_MENU_LOG").is_some())
}

/// 把一行诊断信息追加到临时日志；未开启跟踪时立即返回。
fn log(message: &str) {
    use std::io::Write;
    if !tracing() {
        return;
    }
    let path = std::env::temp_dir().join("listdesk-menu.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{message}");
    }
}

/// 菜单窗口收到的、与首帧绘制有关的关键消息名。
fn message_name(msg: u32) -> Option<&'static str> {
    let cases = [
        (0x000F, "WM_PAINT"),
        (0x0014, "WM_ERASEBKGND"),
        (0x0018, "WM_SHOWWINDOW"),
        (0x0047, "WM_WINDOWPOSCHANGED"),
        (0x0085, "WM_NCPAINT"),
        (0x0113, "WM_TIMER"),
        (0x0200, "WM_MOUSEMOVE"),
        (0x0318, "WM_PRINTCLIENT"),
    ];
    cases
        .iter()
        .find(|(id, _)| *id == msg)
        .map(|(_, name)| *name)
}

/// GDI+ 只需在进程内启动一次；仅用于绘制带抗锯齿圆角的悬停泡泡。
fn ensure_gdiplus() {
    GDIPLUS.call_once(|| {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let mut token = 0usize;
        // SAFETY: 启动参数为只读输入，token 不需要在进程内再使用。
        unsafe {
            let _ = GdiplusStartup(&mut token, &input, std::ptr::null_mut());
        }
    });
}

/// 悬停泡泡的颜色：优先用系统菜单色；若它与菜单背景几乎同色（Win10 常见），
/// 则把背景压暗一档，避免浅色高亮在 Win10 上完全看不见。
fn hover_color(background: u32, menu: u32) -> u32 {
    let diff = [0u32, 8, 16]
        .iter()
        .map(|shift| {
            let a = (background >> shift) & 0xFF;
            let b = (menu >> shift) & 0xFF;
            a.abs_diff(b)
        })
        .max()
        .unwrap_or(0);
    if diff >= 8 {
        menu
    } else {
        darken(background, 11)
    }
}

/// 逐通道压暗，返回 COLORREF（0x00BBGGRR）。
fn darken(color: u32, amount: u32) -> u32 {
    let mut result = 0;
    for shift in [0u32, 8, 16] {
        let channel = ((color >> shift) & 0xFF).saturating_sub(amount);
        result |= channel << shift;
    }
    result
}

/// 用系统菜单背景色绘制原生样式的圆角悬停泡泡。
///
/// Win11 的弹出菜单在 owner-draw 模式下不再使用 MENU_POPUPITEM 的热态主题画刷
/// （系统主题给出的是强调色），原生菜单实际是浅色圆角矩形，因此这里按实测几何用
/// GDI+ 抗锯齿复刻；颜色优先读取系统 COLOR_MENU，颜色与背景太接近时由调用方传入
/// 压暗后的颜色。
fn fill_hover(dc: *mut c_void, row: &RECT, scale: f32, color: u32) {
    ensure_gdiplus();
    let radius = HOVER_RADIUS * scale;
    let left = row.left as f32 + HOVER_INSET * scale;
    let right = row.right as f32 - HOVER_INSET * scale;
    let top = row.top as f32;
    let bottom = row.bottom as f32;
    if right - left <= radius * 2.0 || bottom - top <= radius * 2.0 {
        return;
    }
    // SAFETY: dc 来自本次菜单绘制；GDI+ 对象都在本函数内创建并释放。
    unsafe {
        let mut graphics: *mut GpGraphics = std::ptr::null_mut();
        if GdipCreateFromHDC(GdiHdc(dc), &mut graphics) != Status(0) {
            return;
        }
        let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
        let _ = GdipSetPixelOffsetMode(graphics, PixelOffsetModeHalf);
        let mut path: *mut GpPath = std::ptr::null_mut();
        if GdipCreatePath(FillModeAlternate, &mut path) == Status(0) {
            let diameter = radius * 2.0;
            let _ = GdipAddPathArc(path, left, top, diameter, diameter, 180.0, 90.0);
            let _ = GdipAddPathArc(path, right - diameter, top, diameter, diameter, 270.0, 90.0);
            let _ = GdipAddPathArc(
                path,
                right - diameter,
                bottom - diameter,
                diameter,
                diameter,
                0.0,
                90.0,
            );
            let _ = GdipAddPathArc(
                path,
                left,
                bottom - diameter,
                diameter,
                diameter,
                90.0,
                90.0,
            );
            let _ = GdipClosePathFigure(path);
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(0xFF00_0000 | color, &mut brush) == Status(0) {
                let _ = GdipFillPath(graphics, brush as *mut GpBrush, path);
                let _ = GdipDeleteBrush(brush as *mut GpBrush);
            }
            let _ = GdipDeletePath(path);
        }
        let _ = GdipDeleteGraphics(graphics);
    }
}

/// 读取已绘制行的背景色，用来判断悬停泡泡是否需要压暗。
fn row_background(dc: *mut c_void, row: &RECT, scale: f32) -> Option<u32> {
    let x = row.left + px(scale, HOVER_INSET + 2.0);
    let y = row.top + (row.bottom - row.top) / 2;
    if x >= row.right || y >= row.bottom {
        return None;
    }
    // SAFETY: dc 属于本次绘制，坐标落在行矩形内。
    let color = unsafe { GetPixel(dc, x, y) };
    if color == 0xFFFF_FFFF {
        None
    } else {
        Some(color)
    }
}

/// 开始一次菜单会话；桌面菜单在覆盖窗口上调用，托盘菜单在托盘窗口上调用。
pub fn begin(owner: isize) {
    finish();
    let owner = owner as HWND;
    let dpi = if owner.is_null() {
        // SAFETY: 只读系统 DPI。
        unsafe { GetDpiForSystem() }
    } else {
        // SAFETY: owner 是本进程窗口，DPI 只读。
        let dpi = unsafe { GetDpiForWindow(owner) };
        if dpi == 0 {
            // SAFETY: 只读系统 DPI。
            unsafe { GetDpiForSystem() }
        } else {
            dpi
        }
    };
    let mut metrics = NONCLIENTMETRICSW::default();
    metrics.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
    // 菜单字体必须按窗口所在显示器的 DPI 取；混合 DPI 多屏时系统 DPI 的字体尺寸会不对。
    // SAFETY: metrics 已填好 cbSize，函数只读取字体写入该结构。
    let mut ok = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            &mut metrics as *mut _ as *mut c_void,
            0,
            dpi,
        )
    };
    if ok == 0 {
        // SAFETY: 同上，回退到系统 DPI 的度量。
        ok = unsafe {
            SystemParametersInfoW(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                &mut metrics as *mut _ as *mut c_void,
                0,
            )
        };
    }
    let font = if ok != 0 {
        // SAFETY: metrics 只在本调用内使用，返回的字体句柄由会话释放。
        unsafe { CreateFontIndirectW(&metrics.lfMenuFont) }
    } else {
        std::ptr::null_mut()
    };
    let theme = if owner.is_null() {
        0
    } else {
        // SAFETY: 类名以 NUL 结尾；主题句柄只在本菜单会话内使用。
        unsafe { OpenThemeData(owner, MENU_CLASS.as_ptr()) }
    };
    // 原生弹窗项高不能用 SM_CYMENU（100% 下为 20，实际为 22），统一按实测值同比缩放。
    log(&format!(
        "begin dpi={dpi} theme={theme:#x} font={:#x}",
        font as isize
    ));
    SESSION.with(|slot| {
        *slot.borrow_mut() = Some(Session {
            dpi,
            theme,
            font,
            entries: Vec::new(),
            menus: Vec::new(),
        })
    });
}

/// 结束菜单会话，释放主题与字体句柄。
pub fn finish() {
    SESSION.with(|slot| {
        if let Some(session) = slot.borrow_mut().take() {
            for layout in &session.menus {
                if let Some(window) = layout.window {
                    // SAFETY: 定时器由本模块在同一窗口上设置；窗口句柄来自本次会话。
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(
                            window as HWND,
                            COMPOSE_TIMER,
                        );
                    }
                }
            }
            if session.theme != 0 {
                // SAFETY: 主题句柄由本会话打开且尚未关闭。
                unsafe { CloseThemeData(session.theme) };
            }
            if !session.font.is_null() {
                // SAFETY: 字体句柄由本会话创建且尚未删除。
                unsafe { DeleteObject(session.font as HGDIOBJ) };
            }
        }
    });
}

fn menu_layout<'a>(session: &'a mut Session, menu: isize) -> &'a mut MenuLayout {
    if let Some(index) = session.menus.iter().position(|layout| layout.menu == menu) {
        return &mut session.menus[index];
    }
    session.menus.push(MenuLayout {
        menu,
        items: Vec::new(),
        window: None,
        hot: None,
        wide: false,
        rounded: false,
        size: None,
        compose_rounds: 0,
        compose_misses: 0,
        composed: false,
        original: 0,
    });
    session.menus.last_mut().unwrap()
}

fn push_entry(
    session: &mut Session,
    menu: isize,
    text: &str,
    checked: bool,
    disabled: bool,
    submenu: bool,
    separator: bool,
) -> usize {
    let scale = scale(session.dpi);
    let height = if separator {
        px(scale, SEPARATOR_HEIGHT)
    } else {
        item_row_height(session.dpi)
    };
    session.entries.push(Entry {
        text: text.encode_utf16().collect(),
        checked,
        disabled,
        separator,
        submenu,
        menu,
        height,
    });
    let id = session.entries.len();
    menu_layout(session, menu).items.push(id);
    id
}

fn insert(menu: isize, id: usize, command: usize, checked: bool, disabled: bool, sub: Option<isize>) {
    // 禁用项必须同时带 MF_GRAYED，键盘导航才会像原生一样跳过它。
    let state = if checked { MFS_CHECKED } else { 0 }
        | if disabled { MFS_DISABLED | MFS_GRAYED } else { 0 };
    let mut info = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_DATA,
        fType: MFT_OWNERDRAW,
        fState: state,
        wID: command as u32,
        dwItemData: id,
        ..Default::default()
    };
    if let Some(sub) = sub {
        info.fMask |= MIIM_SUBMENU;
        info.hSubMenu = sub as HMENU;
    }
    // SAFETY: menu 是调用方创建的有效菜单；info 是本次调用期间有效的栈变量。
    unsafe {
        let position = GetMenuItemCount(menu as HMENU).max(0) as u32;
        let _ = InsertMenuItemW(menu as HMENU, position, 1, &info);
    }
}

/// 追加一个普通自绘菜单项。
pub fn add_item(menu: isize, command: usize, text: &str, checked: bool, disabled: bool) {
    let id = SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let session = slot.as_mut().expect("菜单会话未开始");
        push_entry(session, menu, text, checked, disabled, false, false)
    });
    insert(menu, id, command, checked, disabled, None);
}

/// 追加一个带子菜单的自绘菜单项；子菜单句柄交由其父菜单管理生命周期。
pub fn add_popup(menu: isize, sub: isize, text: &str) {
    let id = SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let session = slot.as_mut().expect("菜单会话未开始");
        push_entry(session, menu, text, false, false, true, false)
    });
    insert(menu, id, 0, false, false, Some(sub));
}

/// 追加一条分隔线。
///
/// 分隔线仍用系统原生 MFT_SEPARATOR，这样键盘导航会像原生一样跳过它；
/// 外壳与分隔线外观由整窗重绘覆盖，不会残留经典菜单的 3D 线。
pub fn add_separator(menu: isize) {
    SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let session = slot.as_mut().expect("菜单会话未开始");
        push_entry(session, menu, "", false, true, false, true);
    });
    let info = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_FTYPE,
        fType: MFT_SEPARATOR,
        ..Default::default()
    };
    // SAFETY: menu 是调用方创建的有效菜单；info 在本次调用期间有效。
    unsafe {
        let position = GetMenuItemCount(menu as HMENU).max(0) as u32;
        let _ = InsertMenuItemW(menu as HMENU, position, 1, &info);
    }
}

/// 把指定菜单标记为加宽菜单：只放大窗口宽度，文字左侧偏移保持不变。
pub fn set_wide(menu: isize) {
    SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(session) = slot.as_mut() else {
            return;
        };
        menu_layout(session, menu).wide = true;
    });
}

/// 处理菜单宿主的 WM_MEASUREITEM / WM_DRAWITEM；返回 Some 表示消息已被本模块处理。
pub fn handle_message(msg: u32, lparam: isize) -> Option<isize> {
    if lparam == 0 {
        return None;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_MEASUREITEM {
        // SAFETY: WM_MEASUREITEM 的 lParam 按 Win32 约定指向 MEASUREITEMSTRUCT。
        let item = unsafe { &mut *(lparam as *mut MEASUREITEMSTRUCT) };
        if item.CtlType != ODT_MENU {
            return None;
        }
        measure(item);
        return Some(1);
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_DRAWITEM {
        // SAFETY: WM_DRAWITEM 的 lParam 按 Win32 约定指向 DRAWITEMSTRUCT。
        let item = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
        if item.CtlType != ODT_MENU {
            return None;
        }
        draw(item);
        return Some(1);
    }
    None
}

/// 首项上边缘与末项下边缘在系统行矩形内额外内缩的像素，让内容区四边留白一致。
fn edge_inset(session: &Session, layout: &MenuLayout, id: usize, entry: &Entry) -> (i32, i32) {
    if entry.separator {
        return (0, 0);
    }
    // 原生上下留白各 3px，比内容区左右（边框 1 + 悬停内缩 5）窄，头尾看起来贴边。
    let extra = px(scale(session.dpi), (EDGE_INSET - ITEM_TOP).max(0.0));
    let lead = if layout.items.first() == Some(&id) {
        extra
    } else {
        0
    };
    let trail = if layout.items.last() == Some(&id) {
        extra
    } else {
        0
    };
    (lead, trail)
}

/// 行的实际高度：首项加下移量、末项加上收量，与 `measure` 交给系统的高度一致。
///
/// 绘制侧必须用同一个高度推进行位置，否则多出来的高度会全部堆到窗口底部，
/// 表现为末项下方留白明显大于顶部。
fn row_height(session: &Session, layout: &MenuLayout, id: usize, entry: &Entry) -> i32 {
    let (lead, trail) = edge_inset(session, layout, id, entry);
    entry.height + lead + trail
}

/// 行的内容区：首项下移、末项上收各 `extra` 像素，用于悬停泡泡、文字、勾选与箭头。
fn content_rect(
    session: &Session,
    layout: &MenuLayout,
    id: usize,
    entry: &Entry,
    row: &RECT,
) -> RECT {
    let (lead, trail) = edge_inset(session, layout, id, entry);
    RECT {
        left: row.left,
        top: row.top + lead,
        right: row.right,
        bottom: row.bottom - trail,
    }
}

/// 加宽后的菜单项测量宽度：按最终窗口宽度放大 15%，再扣回经典菜单的附加宽度。
fn widened_item_width(width: i32, classic: i32) -> i32 {
    (((width + classic) as f32) * WIDE_MENU_RATIO).round() as i32 - classic
}

/// `EnumThreadWindows` 的回调：收集本线程里还没被任何菜单认领的 `#32768` 窗口。
///
/// SAFETY: lparam 由 `claim_window` 传入，指向调用栈上有效的 (已绑定句柄, 候选句柄)。
unsafe extern "system" fn collect_menu_windows(window: HWND, lparam: LPARAM) -> i32 {
    // SAFETY: 见函数文档。
    let ctx = unsafe { &mut *(lparam as *mut (Vec<isize>, Vec<isize>)) };
    let handle = window as isize;
    if ctx.0.contains(&handle) {
        return 1;
    }
    let mut class = [0u16; 16];
    // SAFETY: window 由系统在枚举时提供；缓冲区在本栈上。
    let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    let expected = MENU_WINDOW_CLASS.len() - 1;
    if len > 0 && len as usize == expected && class[..expected] == MENU_WINDOW_CLASS[..expected] {
        ctx.1.push(handle);
    }
    1
}

/// 把尚未认领的菜单窗口分配给指定菜单；已经认领过就直接返回。
///
/// Win10 上 `WM_DRAWITEM` 的绘制 DC 是宿主自己的缓冲 DC，`WindowFromDC` 必然返回 NULL，
/// 不能等到绘制时再绑定。`WM_MEASUREITEM` 发生时菜单窗口已经创建、首帧还没画，
/// 此刻按类名认领，就能在首帧之前装上子类过程，让圆角、主题外壳与文字一次到位。
fn claim_window(session: &mut Session, menu: isize) -> Option<isize> {
    if let Some(window) = session
        .menus
        .iter()
        .find(|layout| layout.menu == menu)
        .and_then(|layout| layout.window)
    {
        return Some(window);
    }
    let bound: Vec<isize> = session
        .menus
        .iter()
        .filter_map(|layout| layout.window)
        .collect();
    let mut ctx: (Vec<isize>, Vec<isize>) = (bound, Vec::new());
    // SAFETY: 只枚举本线程顶层窗口；回调只读句柄与类名，结果写回 ctx。
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(collect_menu_windows),
            &mut ctx as *mut _ as LPARAM,
        );
    }
    // 同时存在多个未认领的菜单窗口时无法判断哪个对应当前菜单（例如子菜单窗口可能已经
    // 提前创建），宁可留给绘制阶段按项编号确认，也不要把 A 菜单的内容画进 B 菜单。
    if ctx.1.len() != 1 {
        log(&format!(
            "claim menu={menu:#x} candidates={} (skip)",
            ctx.1.len()
        ));
        return None;
    }
    let window = ctx.1[0];
    let layout = menu_layout(session, menu);
    layout.window = Some(window);
    layout.rounded = false;
    layout.size = None;
    layout.compose_rounds = 0;
    layout.compose_misses = 0;
    layout.composed = false;
    // SAFETY: 菜单窗口属于本线程；保存原过程再换上子类过程，只做绘制补正。
    layout.original = unsafe {
        SetWindowLongPtrW(
            window as HWND,
            GWLP_WNDPROC,
            menu_window_proc as *const () as isize,
        )
    };
    log(&format!("claim menu={menu:#x} window={window:#x}"));
    Some(window)
}

fn measure(item: &mut MEASUREITEMSTRUCT) {
    // 首帧绘制发生在窗口创建之后、WM_DRAWITEM 之前：在这里认领窗口，
    // Win10 才能在第一帧就带上圆角与主题外壳，而不是等鼠标划进菜单。
    SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(session) = slot.as_mut() else {
            return;
        };
        let Some(entry) = item
            .itemData
            .checked_sub(1)
            .and_then(|index| session.entries.get(index))
        else {
            return;
        };
        let menu = entry.menu;
        claim_window(session, menu);
    });
    let computed = SESSION.with(|slot| {
        let session = slot.borrow();
        let session = session.as_ref()?;
        let entry_id = item.itemData;
        let entry = session.entries.get(entry_id.checked_sub(1)?)?;
        let scale = scale(session.dpi);
        let layout = session.menus.iter().find(|layout| layout.menu == entry.menu);
        if entry.separator {
            return Some((1, entry.height));
        }
        // 含原生分隔线的弹出菜单会被经典菜单额外加宽 44px，无分隔线的子菜单只加宽 20px；
        // 先从测量值里扣掉这部分，让最终窗口宽度与原生一致。
        let extra = layout
            .filter(|layout| {
                layout
                    .items
                    .iter()
                    .any(|id| session.entries.get(id.saturating_sub(1)).is_some_and(|entry| entry.separator))
            })
            .map_or(CLASSIC_WIDTH_EXTRA_PLAIN, |_| CLASSIC_WIDTH_EXTRA_SEPARATOR);
        // 一次性对差值取整，避免 125%/150% 等缩放下两次取整产生 ±1px 漂移。
        let base = text_width(session.font, &entry.text) + px(scale, NATIVE_WIDTH_EXTRA - extra);
        let width = match layout {
            Some(layout) if layout.wide => widened_item_width(base, px(scale, extra)),
            _ => base,
        };
        Some((width, row_height(session, layout?, entry_id, entry)))
    });
    if let Some((width, height)) = computed {
        item.itemWidth = width.max(1) as u32;
        item.itemHeight = height.max(1) as u32;
    }
}

fn text_width(font: HFONT, text: &[u16]) -> i32 {
    // SAFETY: 只读取屏幕 DC 并选择本会话字体，返回前恢复并释放。
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            return (text.len() as i32) * 12;
        }
        let previous = if font.is_null() {
            std::ptr::null_mut()
        } else {
            SelectObject(hdc, font as HGDIOBJ)
        };
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, text.as_ptr(), text.len() as i32, &mut size);
        if !previous.is_null() {
            SelectObject(hdc, previous);
        }
        let _ = ReleaseDC(std::ptr::null_mut(), hdc);
        size.cx
    }
}

/// 勾选栏中心 + 垂直居中，返回勾选标记的绘制矩形。
fn check_rect(theme: HTHEME, dc: *mut c_void, row: &RECT, scale: f32, disabled: bool) -> Option<RECT> {
    let state = if disabled {
        MC_CHECKMARKDISABLED
    } else {
        MC_CHECKMARKNORMAL
    };
    let mut size = SIZE::default();
    // SAFETY: 主题句柄与 DC 来自当前绘制消息。
    unsafe {
        if GetThemePartSize(theme, dc, MENU_POPUPCHECK, state, std::ptr::null(), TS_TRUE, &mut size) != 0 {
            return None;
        }
    }
    if size.cx <= 0 || size.cy <= 0 {
        return None;
    }
    let left = row.left + px(scale, CHECK_CENTER) - size.cx / 2;
    let top = row.top + (row.bottom - row.top - size.cy) / 2;
    Some(RECT {
        left,
        top,
        right: left + size.cx,
        bottom: top + size.cy,
    })
}

/// 在兼容位图上画完再一次性 BitBlt 到目标 DC，避免逐帧重绘闪烁。
fn buffered(dc: *mut c_void, rect: &RECT, draw: impl FnOnce(*mut c_void, &RECT)) {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return;
    }
    // SAFETY: dc 来自本次菜单绘制；位图与内存 DC 都在本函数内创建并释放。
    unsafe {
        let memory = CreateCompatibleDC(dc);
        if memory.is_null() {
            draw(dc, rect);
            return;
        }
        let bitmap = CreateCompatibleBitmap(dc, width, height);
        if bitmap.is_null() {
            DeleteDC(memory);
            draw(dc, rect);
            return;
        }
        let previous = SelectObject(memory, bitmap as HGDIOBJ);
        let local = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        draw(memory, &local);
        let _ = BitBlt(dc, rect.left, rect.top, width, height, memory, 0, 0, SRCCOPY);
        SelectObject(memory, previous);
        DeleteObject(bitmap as HGDIOBJ);
        DeleteDC(memory);
    }
}

/// 计算某个菜单项在整窗里的行矩形。
fn row_rect(session: &Session, layout: &MenuLayout, width: i32, id: usize) -> Option<RECT> {
    let scale = scale(session.dpi);
    let left = px(scale, ITEM_LEFT);
    let right = width - px(scale, ITEM_LEFT);
    let mut top = px(scale, ITEM_TOP);
    for item in &layout.items {
        let entry = session.entries.get(item.saturating_sub(1))?;
        let height = row_height(session, layout, *item, entry);
        if *item == id {
            return Some(RECT {
                left,
                top,
                right,
                bottom: top + height,
            });
        }
        top += height;
    }
    None
}

/// 绘制一行的背景与内容；row 使用目标 DC 的坐标。
fn draw_row(
    session: &Session,
    layout: &MenuLayout,
    dc: *mut c_void,
    row: &RECT,
    id: usize,
    entry: &Entry,
    selected: bool,
) {
    let theme = session.theme;
    let scale = scale(session.dpi);
    // SAFETY: dc 与主题句柄来自本次绘制。
    unsafe {
        let _ = DrawThemeBackground(theme, dc, MENU_POPUPBACKGROUND, 0, row, std::ptr::null());
    }
    if entry.separator {
        // 主题分隔线固定画在矩形顶部 +2px，并在矩形横向范围内铺满；
        // 原生菜单的线位于 9px 行的第 5 行、左右各留 8px，这里用矩形偏移复现。
        let line = RECT {
            left: row.left + px(scale, SEPARATOR_MARGIN),
            top: row.top + px(scale, 2.0),
            right: row.right - px(scale, SEPARATOR_MARGIN),
            bottom: row.top + px(scale, 7.0),
        };
        // SAFETY: 同上。
        unsafe {
            let _ = DrawThemeBackground(theme, dc, MENU_POPUPSEPARATOR, 1, &line, std::ptr::null());
        }
        return;
    }
    // 文字使用系统菜单字体；DrawThemeText 在没有主题字体时沿用 DC 当前字体。
    let previous_font = if session.font.is_null() {
        std::ptr::null_mut()
    } else {
        // SAFETY: dc 属于本次绘制，字体由会话持有。
        unsafe { SelectObject(dc, session.font as HGDIOBJ) }
    };
    let disabled = entry.disabled;
    let item_state = if disabled { MPI_DISABLED } else { MPI_NORMAL };
    // 内容区：首项下移、末项上收各 3px，让菜单上下留白与左右视觉一致。
    let content = content_rect(session, layout, id, entry, row);
    if selected && !disabled {
        // GDI 与 GDI+ 混用时要先冲刷 GDI 批次，悬停泡泡才不会晚一帧出现。
        // SAFETY: 只刷新当前线程的 GDI 批次。
        unsafe {
            GdiFlush();
        }
        // SAFETY: 只读取系统菜单色。
        let menu = unsafe { GetSysColor(COLOR_MENU) as u32 };
        let color = row_background(dc, &content, scale).map_or(menu, |bg| hover_color(bg, menu));
        fill_hover(dc, &content, scale, color);
        // SAFETY: 同上，让泡泡先落到位再画文字。
        unsafe {
            GdiFlush();
        }
    }
    // 文字与勾选都在内容区内垂直居中。
    let mut text_rect = content;
    text_rect.left += px(scale, TEXT_LEFT_OFFSET);
    let flags = DT_SINGLELINE | DT_LEFT | DT_VCENTER;
    // SAFETY: 主题句柄、DC、文本与矩形都来自本会话。
    unsafe {
        let _ = DrawThemeText(
            theme,
            dc,
            MENU_POPUPITEM,
            item_state,
            entry.text.as_ptr(),
            entry.text.len() as i32,
            flags,
            0,
            &text_rect,
        );
    }
    if entry.checked {
        if let Some(rect) = check_rect(theme, dc, &content, scale, disabled) {
            // SAFETY: 同上。
            unsafe {
                let state = if disabled {
                    MC_CHECKMARKDISABLED
                } else {
                    MC_CHECKMARKNORMAL
                };
                let _ = DrawThemeBackground(theme, dc, MENU_POPUPCHECK, state, &rect, std::ptr::null());
            }
        }
    }
    if !previous_font.is_null() {
        // SAFETY: 恢复 DC 原有字体。
        unsafe {
            SelectObject(dc, previous_font);
        }
    }
}

/// 绘制线条式子菜单箭头（向右的折线）。
///
/// 颜色取系统菜单文字色，线宽与几何按 100% DPI 设计并同比缩放，垂直居中于内容区；
/// 用于在原过程绘制完成后覆盖系统可能补画的箭头。
fn draw_submenu_arrow(dc: *mut c_void, row: &RECT, scale: f32) {
    ensure_gdiplus();
    let width = ARROW_LINE_WIDTH * scale;
    let height = ARROW_LINE_HEIGHT * scale;
    let stroke = (ARROW_STROKE * scale).max(1.0);
    let right = (row.right - px(scale, ARROW_RIGHT_GAP)) as f32;
    let left = right - width;
    let center = (row.top + row.bottom) as f32 / 2.0;
    let top = center - height / 2.0;
    let bottom = center + height / 2.0;
    // SAFETY: dc 来自本次菜单绘制；GDI+ 对象都在本函数内创建并释放。
    unsafe {
        let mut graphics: *mut GpGraphics = std::ptr::null_mut();
        if GdipCreateFromHDC(GdiHdc(dc), &mut graphics) != Status(0) {
            return;
        }
        let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
        let _ = GdipSetPixelOffsetMode(graphics, PixelOffsetModeHalf);
        let mut path: *mut GpPath = std::ptr::null_mut();
        if GdipCreatePath(FillModeAlternate, &mut path) != Status(0) {
            let _ = GdipDeleteGraphics(graphics);
            return;
        }
        let _ = GdipAddPathLine(path, left, top, right, center);
        let _ = GdipAddPathLine(path, right, center, left, bottom);
        let mut pen: *mut GpPen = std::ptr::null_mut();
        let color = 0xFF00_0000 | GetSysColor(COLOR_MENUTEXT) as u32;
        if GdipCreatePen1(color, stroke, UnitPixel, &mut pen) == Status(0) {
            let _ = GdipSetPenLineJoin(pen, LineJoinRound);
            let _ = GdipDrawPath(graphics, pen, path);
            let _ = GdipDeletePen(pen);
        }
        let _ = GdipDeletePath(path);
        let _ = GdipDeleteGraphics(graphics);
    }
}

/// 菜单窗口的子类过程：转发系统消息，并处理私有合图消息。
///
/// 系统在选中项上会把箭头画成高亮文字色（浅色悬停底色上几乎不可见），
/// 造成悬停时箭头忽然变浅、移开后又恢复的闪烁；由 `draw` 在每次绘制后投递
/// `WM_MENU_REPAINT_ARROW`，待本轮系统绘制结束再统一重画成菜单文字色。
unsafe extern "system" fn menu_window_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if tracing() {
        log(&format!("proc msg={msg:#06x} window={:#x}", window as isize));
    }
    if msg == WM_MENU_REPAINT_ARROW {
        // 窗口此刻可能还没定尺寸/还没显示，由定时器继续补几轮。
        if !compose_window(window) {
            schedule_compose(window);
        }
        return 0;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_NCPAINT {
        // 经典菜单在这一步用原生颜色画 1px 立体边框与内边距，而且常常排在整窗合图
        // 之后（窗口定位、显示阶段的最后一次重绘），菜单上边或侧边因此会留一圈
        // 原生色，直到鼠标划进菜单才有下一次合图盖掉。直接整窗画成菜单主题并跳过
        // 原过程，原生外观从一开始就不会出现。
        if paint_window(window) {
            return 0;
        }
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_PRINT && wparam != 0 {
        // 宿主首帧把整个窗口打印进自己的缓冲（PRF_NONCLIENT|PRF_CLIENT），再整块拷回
        // 窗口。原过程在这一步先用原生颜色画客户区外的 3px 立体边框，随后拷上屏幕的
        // 缓冲就带着这圈边框（Win10 实测客户端 373x423、窗口 379x429），直到鼠标划进
        // 菜单触发下一轮合图才被盖掉。直接整窗画成菜单主题并跳过原过程，缓冲从第一帧
        // 起就是最终样式。
        log(&format!("WM_PRINT flags={wparam:#x}"));
        if paint_into(window, wparam as *mut c_void) {
            return 0;
        }    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_PRINTCLIENT && wparam != 0 {
        // 菜单宿主用自己的缓冲画首帧：它把缓冲 DC 交给菜单窗口的 WM_PRINTCLIENT，
        // 画完再整块拷到窗口上。这一步排在本模块合图之后，就会把原生底色与边框
        // 盖回来。直接把整窗内容画进它给的 DC，拷上屏幕的就一直是最终样式。
        log("WM_PRINTCLIENT");
        if paint_into(window, wparam as *mut c_void) {
            return 0;
        }
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_TIMER
        && wparam == COMPOSE_TIMER
    {
        // SAFETY: 定时器由本模块在同一窗口上设置。
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(window, COMPOSE_TIMER);
        }
        // 无论这一轮成功与否都继续补下一轮：系统的首帧绘制可能正好排在我们之后，
        // 多补几轮幂等合图才能保证最终画面上一定有文字。
        compose_window(window);
        schedule_compose(window);
        return 0;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_WINDOWPOSCHANGED {
        // 窗口刚定下尺寸、首帧还没画：先把圆角装好，否则第一帧是直角、之后才变圆。
        let mut size = None;
        SESSION.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(session) = slot.as_mut() else {
                return;
            };
            let Some(layout) = session
                .menus
                .iter_mut()
                .find(|layout| layout.window == Some(window as isize))
            else {
                return;
            };
            if layout.rounded {
                return;
            }
            let mut rect = RECT::default();
            // SAFETY: window 是当前菜单窗口。
            if unsafe { GetWindowRect(window, &mut rect) } == 0 {
                return;
            }
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width <= 0 || height <= 0 {
                return;
            }
            layout.rounded = true;
            layout.size = Some((width, height));
            size = Some((width, height));
        });
        if let Some((width, height)) = size {
            apply_native_rounding(window, width, height);
        }
        // 窗口显示出来的这一刻补投一次合图：高 DPI 下首帧绘制发生在窗口定位、
        // 显示之前，那时排的合图必然失败，等窗口真正可见时轮数往往已经用完。
        // `composed` 保证只补一次，避免与“重设区域 → 窗口位置变化”互相触发。
        let pending = SESSION.with(|slot| {
            let slot = slot.borrow();
            let Some(session) = slot.as_ref() else {
                return false;
            };
            session
                .menus
                .iter()
                .find(|layout| layout.window == Some(window as isize))
                .is_some_and(|layout| !layout.composed && !layout.items.is_empty())
        });
        // SAFETY: window 是当前菜单窗口，只查询可见性。
        if pending && window_visible(window) {
            // SAFETY: 只为把合图排在本轮系统绘制之后。
            unsafe {
                PostMessageW(window, WM_MENU_REPAINT_ARROW, 0, 0);
            }
        }
    }
    if let Some(name) = message_name(msg) {
        log(&format!("window {name} window={:#x}", window as isize));
    }

    let original = SESSION.with(|slot| {
        let slot = slot.borrow();
        slot.as_ref()
            .and_then(|session| {
                session
                    .menus
                    .iter()
                    .find(|layout| layout.window == Some(window as isize))
            })
            .map_or(0, |layout| layout.original)
    });
    if original == 0 {
        // SAFETY: 没有原过程时按默认窗口过程处理（正常不会发生）。
        return unsafe { DefWindowProcW(window, msg, wparam, lparam) };
    }
    // SAFETY: original 就是该窗口原本的窗口过程地址，类型与 WNDPROC 一致。
    let previous: WNDPROC = unsafe { std::mem::transmute(original) };
    // SAFETY: original 是本窗口原有过程，参数由系统按原样传入。
    let result = unsafe { CallWindowProcW(previous, window, msg, wparam, lparam) };
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_PAINT {
        // 系统自己画完这一帧后立刻补一次整窗合图：Win10 的主题菜单会在
        // `WM_DRAWITEM` 之后再刷一遍底色，先画的内容会被盖掉，只有排在后面的才留得住。
        log("window WM_PAINT composed after system paint");
        // 窗口此刻可能还没显示（首帧绘制早于 ShowWindow），失败时排一轮延迟合图补上。
        if !compose_window(window) {
            schedule_compose(window);
        }
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_NCDESTROY {
        // 窗口销毁后清掉绑定，避免后续菜单复用一个已经失效的句柄。
        SESSION.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(session) = slot.as_mut() else {
                return;
            };
            if let Some(layout) = session
                .menus
                .iter_mut()
                .find(|layout| layout.window == Some(window as isize))
            {
                layout.window = None;
                layout.original = 0;
                layout.rounded = false;
                layout.size = None;
                layout.compose_rounds = 0;
                layout.compose_misses = 0;
                layout.composed = false;
            }
        });
    }
    result
}

/// 菜单窗口是否已经显示出来；合图与延迟重排都以它为前提。
fn window_visible(window: HWND) -> bool {
    // SAFETY: 只查询窗口可见性。
    (unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(window) }) != 0
}

/// 菜单窗口客户区尺寸；仅用于诊断日志。
fn client_size(window: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: 只读取窗口客户区。
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect) } == 0 {
        return (0, 0);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// `WM_DRAWITEM` 的 DC 坐标原点相对菜单窗口左上角的偏移。
///
/// 菜单窗口带 3px 非客户区（窗口 238x186，客户区 232x180）。系统给的绘制 DC 有两种：
/// - 覆盖整窗的 DC（窗口自己的 DC，Win11 常见）：原点在窗口左上，偏移 (0,0)；
/// - 只有客户区大小的 DC（宿主缓冲，Win10 常见）：原点在客户区左上，偏移 (3,3)。
///
/// 不能用 `GetDCOrgEx` 判断：子菜单窗口在首次绘制时还没定位，窗口矩形还是 (0,0)，
/// 客户区 DC 的原点同样是 (0,0)，量出来永远是 0 偏移——首帧就整体右下偏 3px，
/// 直到本模块的整窗合图把它盖掉，看起来正是「多了一层向左上挪的遮罩」。
/// 这里改为按 DC 的可见范围判断，两种通道都不依赖窗口是否已经定位。
fn draw_dc_offset(window: HWND, dc: *mut c_void, bounds: &RECT) -> (i32, i32) {
    let (client_width, client_height) = client_size(window);
    if client_width <= 0 || client_height <= 0 {
        return (0, 0);
    }
    let mut clip = RECT::default();
    // SAFETY: dc 来自本次绘制，只查询裁剪区。
    unsafe {
        if GetClipBox(dc, &mut clip) == 0 {
            return (0, 0);
        }
    }
    let window_size = ((bounds.right - bounds.left) as u32, (bounds.bottom - bounds.top) as u32);
    dc_offset_from_clip(
        ((clip.right - clip.left) as u32, (clip.bottom - clip.top) as u32),
        (client_width as u32, client_height as u32),
        window_size,
    )
}

/// 由 DC 裁剪框尺寸、客户区尺寸与窗口尺寸推出绘制偏移（纯函数，便于单测）。
///
/// 只有整块客户区大小的 DC 才是客户区坐标；被裁到单项矩形等其它情况仍按窗口坐标画。
fn dc_offset_from_clip(
    clip: (u32, u32),
    client: (u32, u32),
    window: (u32, u32),
) -> (i32, i32) {
    if clip != client {
        return (0, 0);
    }
    // 客户区 DC 的原点在窗口左上内缩的非客户区宽度处，左右、上下各内缩一半差值。
    let dx = ((window.0.saturating_sub(client.0)) / 2).min(16) as i32;
    let dy = ((window.1.saturating_sub(client.1)) / 2).min(16) as i32;
    (dx, dy)
}

/// 本次绘制 DC 的裁剪框；仅用于诊断日志，用来判断画进去的内容会落在哪块坐标里。
fn clip_box(dc: *mut c_void) -> (i32, i32, i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: dc 是当前绘制消息的有效 DC，只查询裁剪区。
    let kind = unsafe { windows_sys::Win32::Graphics::Gdi::GetClipBox(dc, &mut rect) };
    if kind == 0 {
        (0, 0, 0, 0)
    } else {
        (rect.left, rect.top, rect.right, rect.bottom)
    }
}

/// 为该菜单窗口排一次延迟合图；最多补 `COMPOSE_MAX_ROUNDS` 轮。
///
/// 窗口还没显示时合图必然失败（高 DPI 下菜单项绘制早于窗口定位、显示，
/// 整个弹出过程甚至不发 `WM_PAINT`），这类失败不能计入轮数：否则轮数会在窗口
/// 真正可见之前用尽，原生边框一直留到鼠标划进菜单才被合成掉。
fn schedule_compose(window: HWND) {
    let proceed = SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(session) = slot.as_mut() else {
            return false;
        };
        let Some(layout) = session
            .menus
            .iter_mut()
            .find(|layout| layout.window == Some(window as isize))
        else {
            return false;
        };
        if !window_visible(window) {
            layout.compose_misses += 1;
            if layout.compose_misses > COMPOSE_MAX_MISSES {
                return false;
            }
            layout.compose_rounds = 0;
            return true;
        }
        layout.compose_misses = 0;
        layout.compose_rounds += 1;
        layout.compose_rounds <= COMPOSE_MAX_ROUNDS
    });
    if !proceed {
        return;
    }
    // SAFETY: window 是本线程的菜单窗口，定时器随窗口销毁自动清除。
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(
            window,
            COMPOSE_TIMER,
            COMPOSE_DELAY_MS,
            None,
        );
    }
}

/// 把整个菜单窗口画成最终样式：主题外壳、全部行、子菜单箭头。
///
/// 幂等，可在任何一次绘制里重复调用（合图、`WM_NCPAINT` 补画都用它）。
fn draw_full(session: &Session, layout: &MenuLayout, dc: *mut c_void, width: i32, height: i32) {
    let scale = scale(session.dpi);
    render(session, layout, dc, width, height);
    let mut top = px(scale, ITEM_TOP);
    for id in &layout.items {
        let Some(entry) = session.entries.get(id.saturating_sub(1)) else {
            break;
        };
        let row_height = row_height(session, layout, *id, entry);
        if entry.submenu {
            let row = RECT {
                left: px(scale, ITEM_LEFT),
                top,
                right: width - px(scale, ITEM_LEFT),
                bottom: top + row_height,
            };
            let content = content_rect(session, layout, *id, entry, &row);
            draw_submenu_arrow(dc, &content, scale);
        }
        top += row_height;
    }
}

/// 把整窗画成最终样式；`target` 为空表示画到窗口自己的 DC，否则画到调用方给的 DC。
///
/// 两个通道都要用：`WM_NCPAINT` 是经典菜单补画原生边框的时机，`WM_PRINTCLIENT`
/// 是菜单宿主往自己的缓冲里画首帧的时机（画完再整块拷到窗口上）。两者都可能排在
/// 整窗合图之后，谁最后画谁说了算，所以这两处都直接画成最终样式。
fn paint_window_to(window: HWND, target: Option<*mut c_void>) -> bool {
    SESSION.with(|slot| {
        let slot = slot.borrow();
        let Some(session) = slot.as_ref() else {
            return false;
        };
        let Some(layout) = session
            .menus
            .iter()
            .find(|layout| layout.window == Some(window as isize))
        else {
            return false;
        };
        if layout.items.is_empty() {
            return false;
        }
        let mut rect = RECT::default();
        // SAFETY: window 是当前菜单窗口，只读取尺寸。
        if unsafe { GetWindowRect(window, &mut rect) } == 0 {
            return false;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return false;
        }
        if let Some(dc) = target {
            if tracing() {
                log(&format!(
                    "paint_into window=({},{})-({},{}) clip={:?} client={}x{}",
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                    clip_box(dc),
                    client_size(window).0,
                    client_size(window).1
                ));
            }
            draw_full(session, layout, dc, width, height);
            return true;
        }
        // SAFETY: DC 只在本函数内获取与释放。
        unsafe {
            let dc = GetDCEx(window, std::ptr::null_mut(), DCX_WINDOW | DCX_CACHE);
            if dc.is_null() {
                return false;
            }
            draw_full(session, layout, dc, width, height);
            ReleaseDC(window, dc);
        }
        true
    })
}

/// 在窗口自己的 DC 上补画一次整窗（`WM_NCPAINT` 用）。
fn paint_window(window: HWND) -> bool {
    paint_window_to(window, None)
}

/// 把整窗画进调用方给的 DC（`WM_PRINTCLIENT` 用）。
fn paint_into(window: HWND, dc: *mut c_void) -> bool {
    paint_window_to(window, Some(dc))
}

/// 整窗合图：铺主题外壳、逐行绘制、补画子菜单箭头。
///
/// 必须在 `WM_DRAWITEM` 之外调用。菜单宿主在逐项绘制时会把 DC 裁剪到该项矩形
/// （Win10 主题菜单即如此），在其中整窗绘制等于只画了当前一行，其余行只剩系统底色，
/// 表现为“首次弹出没有文字”；而系统首帧自己的绘制也可能晚于 `WM_DRAWITEM`，
/// 把先画的内容盖回去。因此这里在消息循环里、系统画完之后再做一次幂等合图。
///
/// 返回 false 表示窗口此刻还不能绘制（尚未显示或尺寸为 0），需要再排一轮。
fn compose_window(window: HWND) -> bool {
    let mut rounding = None;
    let painted = SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(session) = slot.as_mut() else {
            return false;
        };
        let Some(index) = session
            .menus
            .iter()
            .position(|layout| layout.window == Some(window as isize))
        else {
            return false;
        };
        let mut window_rect = RECT::default();
        // SAFETY: window 是当前菜单窗口。
        if unsafe { GetWindowRect(window, &mut window_rect) } == 0 {
            return false;
        }
        let width = window_rect.right - window_rect.left;
        let height = window_rect.bottom - window_rect.top;
        if width <= 0 || height <= 0 {
            return false;
        }
        if !window_visible(window) {
            log("compose skipped invisible");
            return false;
        }
        // Win10 上 user32 会在窗口定位/显示的最后阶段重置窗口区域，只设一次会丢；
        // 所以每轮合图都重设一次（不重绘），等 user32 收手后区域就留住了。
        rounding = Some((width, height));
        let layout = &session.menus[index];
        // SAFETY: window 是菜单窗口；DC 只在本函数内获取与释放。
        unsafe {
            let dc = GetDCEx(window, std::ptr::null_mut(), DCX_WINDOW | DCX_CACHE);
            if dc.is_null() {
                return false;
            }
            // 系统可能在高亮色下补画自己的子菜单箭头，位置随系统版本/主题变化。
            // 整窗从底重绘一次把系统箭头一并盖掉，再画我们的箭头，避免 Win10 出现两个交错箭头。
            draw_full(session, layout, dc, width, height);
            ReleaseDC(window, dc);
        }
        session.menus[index].composed = true;
        log(&format!(
            "compose ok window={}x{}",
            width, height
        ));
        true
    });
    if let Some((width, height)) = rounding {
        apply_native_rounding(window, width, height);
    }
    painted
}

/// 整窗重绘菜单内容（背景、项、分隔线、勾选、文字）。
fn render(session: &Session, layout: &MenuLayout, dc: *mut c_void, width: i32, height: i32) {
    let full = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    buffered(dc, &full, |target, area| {
        // 主题背景铺满整窗，盖住经典外壳的底色与边距。
        // SAFETY: target 是本次绘制专用的内存 DC，主题句柄有效。
        unsafe {
            let _ = DrawThemeBackground(
                session.theme,
                target,
                MENU_POPUPBACKGROUND,
                0,
                area,
                std::ptr::null(),
            );
        }
        let scale = scale(session.dpi);
        let left = px(scale, ITEM_LEFT);
        let right = width - px(scale, ITEM_LEFT);
        let mut top = px(scale, ITEM_TOP);
        for id in &layout.items {
            let Some(entry) = session.entries.get(id.saturating_sub(1)) else {
                continue;
            };
            let height = row_height(session, layout, *id, entry);
            let row = RECT {
                left,
                top,
                right,
                bottom: top + height,
            };
            draw_row(session, layout, target, &row, *id, entry, layout.hot == Some(*id));
            top += height;
        }
    });
}

/// 在给定行矩形里画一项；行矩形来自本模块布局，或系统在 `WM_DRAWITEM` 里给的 `rcItem`。
fn render_row(session: &Session, layout: &MenuLayout, dc: *mut c_void, row: RECT, id: usize) {
    let Some(entry) = session.entries.get(id.saturating_sub(1)) else {
        return;
    };
    if entry.separator {
        return;
    }
    buffered(dc, &row, |target, area| {
        draw_row(session, layout, target, area, id, entry, layout.hot == Some(id));
    });
}

/// 只重绘一个菜单项所在行，避免悬停时整窗重绘导致高亮与箭头跳动。
///
/// `offset` 是宿主缓冲坐标相对窗口坐标的偏移（Win10 为左上角内缩量，其余通道为 0），
/// 行矩形先换算到目标 DC 的坐标空间再画。
fn render_item(
    session: &Session,
    layout: &MenuLayout,
    dc: *mut c_void,
    width: i32,
    id: usize,
    offset: (i32, i32),
) {
    let Some(row) = row_rect(session, layout, width, id) else {
        return;
    };
    render_row(session, layout, dc, shift_rect(&row, offset), id);
}

/// 把矩形按 DC 坐标系换算：减去宿主缓冲相对窗口左上角的偏移。
fn shift_rect(row: &RECT, offset: (i32, i32)) -> RECT {
    RECT {
        left: row.left - offset.0,
        top: row.top - offset.1,
        right: row.right - offset.0,
        bottom: row.bottom - offset.1,
    }
}

/// 窗口上是否已经装着覆盖整窗、且左上角确实被裁掉的圆角区域。
///
/// 只用外接矩形判断不够：user32 在定位/显示阶段会把区域覆盖成正的直角矩形，
/// 外接矩形同样覆盖整窗，据此跳过设置就会让菜单变回直角。所以再查一个角点：
/// 直角矩形包含 (0,0)，圆角区域把该点裁掉了。
fn rounded_region_present(window: HWND, width: i32, height: i32) -> bool {
    // SAFETY: 区域句柄由本函数创建，`GetWindowRgn` 成功时由它填充，用完即删。
    unsafe {
        let region = CreateRectRgn(0, 0, 1, 1);
        if region.is_null() {
            return false;
        }
        let present = GetWindowRgn(window, region) != 0;
        let mut bounds = RECT::default();
        let boxed = GetRgnBox(region, &mut bounds) != 0;
        // 直角矩形在左上角包含像素；圆角区域把左上角裁掉，该点不在区域内。
        let corner_cut = !point_in_region(region, 0, 0);
        DeleteObject(region as *mut _);
        present && region_matches(boxed, corner_cut, &bounds, width, height)
    }
}

/// 现有区域能否直接沿用：覆盖整窗且左上角确实被裁掉（纯函数，便于单测）。
fn region_matches(boxed: bool, corner_cut: bool, bounds: &RECT, width: i32, height: i32) -> bool {
    boxed
        && corner_cut
        && bounds.left <= 0
        && bounds.top <= 0
        && bounds.right >= width
        && bounds.bottom >= height
}

/// 点是否落在给定区域内（GDI 判定，供圆角区域检查使用）。
fn point_in_region(region: *mut c_void, x: i32, y: i32) -> bool {
    // SAFETY: region 由调用方保证有效，本函数只读。
    (unsafe { PtInRegion(region as _, x, y) }) != 0
}

/// Win11 支持窗口圆角偏好与边框颜色；Win10 上申请圆角会失败，
/// 这里退回窗口区域裁出同样的圆角，避免 Win10 菜单变成直角。
fn apply_native_rounding(window: HWND, width: i32, height: i32) {
    let preference = DWMWCP_ROUNDSMALL_VALUE;
    let border = NATIVE_BORDER_COLOR;
    // SAFETY: window 是当前菜单窗口；仅设置圆角偏好与 1px 边框颜色，不改变窗口结构。
    let result = unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &preference as *const _ as *const c_void,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
    // SAFETY: 同上；Win10 不支持该属性时会被忽略。
    unsafe {
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_BORDER_COLOR as u32,
            &border as *const _ as *const c_void,
            size_of::<u32>() as u32,
        );
    }
    if result == 0 {
        log(&format!("rounding dwm ok {width}x{height}"));
        return;
    }
    // SAFETY: 只读窗口 DPI。
    let dpi = unsafe { GetDpiForWindow(window) };
    let diameter = (WINDOW_RADIUS * scale(dpi) * 2.0).round().max(2.0) as i32;
    // 已有区域且确实是圆角（左上角被裁掉）时不再重设：`SetWindowRgn` 会重算非客户区并把
    // 窗口重新定位一次，子菜单刚显示时连排几轮合图，每轮重设就让窗口在淡入期间被反复
    // 重定位，表现为二级菜单刚展开时整体抖一下。user32 在定位/显示阶段可能把区域覆盖成
    // 直角矩形，所以判据不只看外接矩形，还要确认角点确实被裁掉。
    if rounded_region_present(window, width, height) {
        log(&format!("rounding region {width}x{height} dpi={dpi} 已存在，跳过"));
        return;
    }
    // SAFETY: 区域在 SetWindowRgn 成功后由系统接管，失败时自行释放。
    unsafe {
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
        let mut ok = 0;
        if !region.is_null() {
            // 第三个参数必须为 0：设成 1 会让系统把整窗标记为无效并重画一次，
            // 而经典菜单会在这次重画的 `WM_NCPAINT` 里画回 1px 立体边框、把右侧与
            // 底部内边距刷成 COLOR_MENU。这步排在本模块整窗合图之后，于是菜单
            // 右侧/底部会留下一条原生边框，直到下一次合图才消失（表现为“菜单
            // 区域还是原生样式，鼠标移进去才变”）。合图本来就整窗重画，不需要系统再补。
            ok = SetWindowRgn(window, region, 0);
            if ok == 0 {
                DeleteObject(region as *mut _);
            }
        }
        log(&format!(
            "rounding region {width}x{height} dpi={dpi} dwm=0x{result:x} region_ok={ok}"
        ));
    }
}

fn draw(item: &DRAWITEMSTRUCT) {
    let prepared = SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let session = slot.as_mut()?;
        let entry = session.entries.get(item.itemData.checked_sub(1)?)?;
        let menu = entry.menu;
        let layout = menu_layout(session, menu);
        if item.itemState & ODS_SELECTED != 0 {
            layout.hot = Some(item.itemData);
        } else if item.itemAction & ODA_SELECT != 0 && layout.hot == Some(item.itemData) {
            layout.hot = None;
        }
        Some(menu)
    });
    let Some(menu) = prepared else {
        return;
    };
    // Win11 的绘制 DC 就是菜单窗口 DC，可以反查；Win10 给的是宿主缓冲 DC，反查必然为 NULL，
    // 这时按窗口类名认领（测量阶段通常已经认领过，这里只是兜底）。
    let mut window = unsafe { WindowFromDC(item.hDC) };
    if window.is_null() {
        if let Some(claimed) = SESSION.with(|slot| {
            let mut slot = slot.borrow_mut();
            slot.as_mut()
                .and_then(|session| claim_window(session, menu))
        }) {
            window = claimed as HWND;
        }
    }
    if window.is_null() {
        // 连窗口都认领不到（例如宿主用了别的绘制路径）：直接按系统给的 rcItem 画，
        // 至少保证首帧有文字，而不是退回系统空白项。
        log(&format!(
            "draw item={} WindowFromDC=NULL 无候选窗口，按 rcItem 直绘",
            item.itemData
        ));
        SESSION.with(|slot| {
            let session = slot.borrow();
            if let Some(session) = session.as_ref() {
                if let Some(layout) = session.menus.iter().find(|layout| layout.menu == menu) {
                    render_row(session, layout, item.hDC, item.rcItem, item.itemData);
                }
            }
        });
        return;
    }
    let window_isize = window as isize;
    let mut window_rect = RECT::default();
    // SAFETY: window 有效。
    unsafe {
        if GetWindowRect(window, &mut window_rect) == 0 {
            return;
        }
    }
    let width = window_rect.right - window_rect.left;
    let height = window_rect.bottom - window_rect.top;
    // 窗口句柄变化时重新绑定、装子类并重新申请圆角。
    //
    // 子菜单关闭后再次打开，Windows 会创建新的菜单窗口；若只记住第一次的句柄，
    // 后续窗口既拿不到圆角，也收不到箭头补画消息，表现为「多开几次二级菜单就变直角」。
    let (bound, size_changed, needs_rounding) = SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(session) = slot.as_mut() else {
            return (false, false, false);
        };
        let layout = menu_layout(session, menu);
        let bound = layout.window != Some(window_isize);
        if bound {
            layout.window = Some(window_isize);
            layout.rounded = false;
            layout.size = None;
            layout.compose_rounds = 0;
            // SAFETY: 菜单窗口属于本线程；保存原过程后再换上子类过程，只做绘制补正。
            unsafe {
                layout.original = SetWindowLongPtrW(
                    window,
                    GWLP_WNDPROC,
                    menu_window_proc as *const () as isize,
                );
            }
        }
        // 尺寸变了说明上一次绘制用的是还没定下来的窗口大小，需要重新整窗合图。
        let size_changed = layout.size != Some((width, height));
        layout.size = Some((width, height));
        let needs_rounding = !layout.rounded;
        if needs_rounding {
            layout.rounded = true;
        }
        (bound, size_changed, needs_rounding)
    });
    if width <= 0 || height <= 0 {
        // 窗口还没定尺寸：先按 rcItem 画，合图时再按真实尺寸重画。
        SESSION.with(|slot| {
            let session = slot.borrow();
            if let Some(session) = session.as_ref() {
                if let Some(layout) = session.menus.iter().find(|layout| layout.menu == menu) {
                    render_row(session, layout, item.hDC, item.rcItem, item.itemData);
                }
            }
        });
        return;
    }
    if needs_rounding {
        apply_native_rounding(window, width, height);
    }
    // WM_DRAWITEM 给的 DC 有两种坐标原点：菜单窗口自己的 DC 以窗口左上为原点；
    // 宿主建的客户区缓冲 DC 以客户区左上为原点（窗口四周各有 3px 非客户区）。
    // 一律按窗口坐标画进去时，客户区缓冲那一帧会整体右下偏 3px，直到本模块的整窗合图
    // 把它盖掉——表现为鼠标移到某项上时文字/箭头“抖”一下，子菜单首帧也像多盖了一层
    // 向左上挪的遮罩。按 DC 的实际覆盖范围换算出偏移，再把行矩形换算回该 DC 的坐标。
    let offset = draw_dc_offset(window, item.hDC, &window_rect);
    if tracing() {
        log(&format!(
            "draw item={} clip={:?} rcItem=({},{},{},{}) client={}x{} offset=({},{}) window=({},{},{},{}) {width}x{height} bound={bound} resized={size_changed} visible={}",
            item.itemData,
            clip_box(item.hDC),
            item.rcItem.left,
            item.rcItem.top,
            item.rcItem.right,
            item.rcItem.bottom,
            client_size(window).0,
            client_size(window).1,
            offset.0,
            offset.1,
            window_rect.left,
            window_rect.top,
            window_rect.right,
            window_rect.bottom,
            window_visible(window),
        ));
    }
    SESSION.with(|slot| {
        let session = slot.borrow();
        if let Some(session) = session.as_ref() {
            if let Some(layout) = session.menus.iter().find(|layout| layout.menu == menu) {
                // 直接画进系统给的 DC：这是本次绘制唯一有效的目标，
                // 画到窗口 DC 上会被宿主随后的缓冲拷贝覆盖。
                render_item(session, layout, item.hDC, width, item.itemData, offset);
                // 子菜单项的线条箭头也在本行内补画，首帧不会留下系统的实心箭头。
                if let Some(entry) = session.entries.get(item.itemData.saturating_sub(1))
                    && entry.submenu
                    && let Some(row) = row_rect(session, layout, width, item.itemData)
                {
                    let row = shift_rect(&row, offset);
                    let content = content_rect(session, layout, item.itemData, entry, &row);
                    draw_submenu_arrow(item.hDC, &content, scale(session.dpi));
                }
            }
        }
    });
    // SAFETY: window 是当前菜单窗口；私有消息只会由本窗口的菜单循环派发。
    // 系统在 WM_DRAWITEM 返回后可能用高亮色补画箭头，这里把补画排到本轮绘制之后。
    unsafe {
        PostMessageW(window, WM_MENU_REPAINT_ARROW, 0, 0);
    }
    // 窗口刚绑定或尺寸刚变时，首帧很可能还没画完（Win10 尤其明显），
    // 再排几轮延迟合图作为兜底，确保文字一定能落到最终画面上。
    if bound || size_changed {
        schedule_compose(window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_metrics_scale_with_dpi() {
        // (dpi, 原生项高, 自绘行高, 分隔线高, 原生宽度附加)
        let cases = [
            (96, 22, 28, 9, 98),
            (120, 28, 36, 11, 123),
            (144, 33, 42, 14, 147),
            (168, 39, 50, 16, 172),
            (192, 44, 56, 18, 196),
            (240, 55, 70, 23, 245),
        ];
        for (dpi, native, row, separator, width_extra) in cases {
            assert_eq!(native_item_height(dpi), native, "dpi {dpi} 原生项高");
            assert_eq!(item_row_height(dpi), row, "dpi {dpi} 行高");
            assert_eq!(
                px(scale(dpi), SEPARATOR_HEIGHT),
                separator,
                "dpi {dpi} 分隔线高"
            );
            assert_eq!(
                px(scale(dpi), NATIVE_WIDTH_EXTRA),
                width_extra,
                "dpi {dpi} 宽度附加"
            );
        }
        // 100% 下行高严格是原生 +6px。
        assert_eq!(item_row_height(96) - native_item_height(96), 6);
    }

    #[test]
    fn width_compensation_rounds_once() {
        // 宽度差值只取整一次，避免 125% / 175% 等缩放下两次取整产生 ±1px 漂移。
        assert_eq!(px(1.25, NATIVE_WIDTH_EXTRA - CLASSIC_WIDTH_EXTRA_SEPARATOR), 68);
        assert_eq!(px(1.25, NATIVE_WIDTH_EXTRA - CLASSIC_WIDTH_EXTRA_PLAIN), 98);
        assert_eq!(px(1.5, NATIVE_WIDTH_EXTRA - CLASSIC_WIDTH_EXTRA_SEPARATOR), 81);
        assert_eq!(px(1.5, NATIVE_WIDTH_EXTRA - CLASSIC_WIDTH_EXTRA_PLAIN), 117);
        assert_eq!(px(1.75, NATIVE_WIDTH_EXTRA - CLASSIC_WIDTH_EXTRA_SEPARATOR), 95);
        assert_eq!(px(1.75, NATIVE_WIDTH_EXTRA - CLASSIC_WIDTH_EXTRA_PLAIN), 137);
        assert_eq!(px(2.0, NATIVE_WIDTH_EXTRA - CLASSIC_WIDTH_EXTRA_SEPARATOR), 108);
        assert_eq!(px(2.0, NATIVE_WIDTH_EXTRA - CLASSIC_WIDTH_EXTRA_PLAIN), 156);
    }

    #[test]
    fn hover_color_is_visible_on_windows_10() {
        // Win11：白底与浅灰菜单色差别足够，保持像素基线不变。
        assert_eq!(hover_color(0x00FF_FFFF, 0x00F0_F0F0), 0x00F0_F0F0);
        // Win10：菜单背景与 COLOR_MENU 同色时压暗一档，否则高亮完全看不见。
        assert_eq!(hover_color(0x00F0_F0F0, 0x00F0_F0F0), 0x00E5_E5E5);
        // 差别刚好达到阈值时仍沿用系统菜单色。
        assert_eq!(hover_color(0x00FF_FFFF, 0x00F7_F7F7), 0x00F7_F7F7);
    }

    #[test]
    fn wide_menu_adds_fifteen_percent_to_window_width() {
        // 100% DPI：60px 文字 + 原生 98px = 158px 窗口，加宽 15% 后为 182px。
        assert_eq!(widened_item_width(60 + 54, 44), 182 - 44);
        // 无分隔线的子菜单没有 44px 附加宽度，仍按窗口宽度放大。
        assert_eq!(widened_item_width(40 + 78, 20), 159 - 20);
    }

    #[test]
    fn dpi_scale_fallback_is_linear() {
        // 未知 DPI 时按 96 的倍数缩放，测试值本身保持线性。
        assert_eq!(scale(96), 1.0);
        assert_eq!(scale(120), 1.25);
        assert_eq!(scale(144), 1.5);
        assert_eq!(scale(168), 1.75);
        assert_eq!(scale(192), 2.0);
        assert_eq!(scale(240), 2.5);
        assert_eq!(scale(0), 1.0);
    }

    #[test]
    fn draw_offset_follows_dc_clip_size() {
        // 客户区大小的绘制 DC（Win10 宿主缓冲，窗口四周各 3px 非客户区）：
        // 行矩形整体要左上挪 3px，才能落在客户区坐标里。
        assert_eq!(dc_offset_from_clip((232, 180), (232, 180), (238, 186)), (3, 3));
        assert_eq!(dc_offset_from_clip((373, 423), (373, 423), (379, 429)), (3, 3));
        // 覆盖整窗的 DC（Win11 窗口自己的 DC）本来就是窗口坐标，不换算。
        assert_eq!(dc_offset_from_clip((238, 186), (232, 180), (238, 186)), (0, 0));
        // 被裁到单项矩形：不是客户区坐标，仍按窗口坐标画，保持原结果。
        assert_eq!(dc_offset_from_clip((232, 62), (232, 180), (238, 186)), (0, 0));
        // 高 DPI 的圆角/阴影让窗口比客户区大约更多时，仍按半边差值换算并封顶。
        assert_eq!(dc_offset_from_clip((766, 850), (766, 850), (782, 866)), (8, 8));
        assert_eq!(dc_offset_from_clip((100, 100), (100, 100), (200, 200)), (16, 16));
        // 窗口反而比客户区小（异常路径）时不产生负偏移。
        assert_eq!(dc_offset_from_clip((240, 190), (240, 190), (238, 186)), (0, 0));
    }

    #[test]
    fn rounding_region_is_reused_only_when_corner_is_cut() {
        let full = RECT {
            left: 0,
            top: 0,
            right: 238,
            bottom: 186,
        };
        // 圆角区域覆盖整窗且左上角被裁掉：可以沿用，不必重设。
        assert!(region_matches(true, true, &full, 238, 186));
        // user32 把区域覆盖成直角矩形：外接矩形同样覆盖整窗，但角点未被裁掉，必须重设。
        assert!(!region_matches(true, false, &full, 238, 186));
        // 外接矩形比窗口小（窗口在定位后变大）：必须重设。
        let smaller = RECT {
            left: 0,
            top: 0,
            right: 232,
            bottom: 180,
        };
        assert!(!region_matches(true, true, &smaller, 238, 186));
        // 没有区域或者读不到外接矩形。
        assert!(!region_matches(false, true, &full, 238, 186));
    }
}

