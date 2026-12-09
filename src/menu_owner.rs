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
use std::sync::Once;

use windows::Win32::Graphics::GdiPlus::{
    GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreateSolidFill,
    GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipFillPath, GdipSetPixelOffsetMode,
    GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath,
    GpSolidFill, FillModeAlternate, PixelOffsetModeHalf, SmoothingModeAntiAlias, Status,
};
use windows::Win32::Graphics::Gdi::HDC as GdiHdc;
use windows_sys::Win32::Foundation::{HWND, RECT, SIZE};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWM_WINDOW_CORNER_PREFERENCE,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, GetDC, GetDCEx, GetSysColor, GetTextExtentPoint32W,
    ReleaseDC, SelectObject, WindowFromDC, COLOR_MENU, DCX_CACHE, DCX_WINDOW, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, HGDIOBJ, HFONT,
};
use windows_sys::Win32::UI::Controls::{
    CloseThemeData, DrawThemeBackground, DrawThemeText, GetThemePartSize, OpenThemeData, HTHEME,
    MC_CHECKMARKDISABLED, MC_CHECKMARKNORMAL, MENU_POPUPBACKGROUND, MENU_POPUPCHECK, MENU_POPUPITEM,
    MENU_POPUPSEPARATOR, MENU_POPUPSUBMENU, MPI_DISABLED, MPI_NORMAL, MSM_DISABLED,
    MSM_NORMAL, ODA_SELECT, ODS_SELECTED, ODT_MENU, TS_TRUE, DRAWITEMSTRUCT, MEASUREITEMSTRUCT,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SystemParametersInfoForDpi,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetMenuItemCount, GetWindowRect, InsertMenuItemW, SystemParametersInfoW, HMENU,
    MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFS_GRAYED, MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_DATA,
    MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_SUBMENU, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS,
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
/// 子菜单箭头部件右边缘距菜单项矩形右边缘的距离。
const ARROW_RIGHT_GAP: f32 = 12.0;
/// 原生悬停泡泡相对菜单项矩形的左右内缩（100% DPI 实测）。
const HOVER_INSET: f32 = 5.0;
/// 原生悬停泡泡的圆角半径（100% DPI 实测）。
const HOVER_RADIUS: f32 = 4.0;

const MENU_CLASS: [u16; 5] = [b'M' as u16, b'e' as u16, b'n' as u16, b'u' as u16, 0];
const DWMWCP_ROUNDSMALL_VALUE: DWM_WINDOW_CORNER_PREFERENCE = 3;

/// 当前线程正在显示的菜单里的一项。
struct Entry {
    text: Vec<u16>,
    checked: bool,
    disabled: bool,
    submenu: bool,
    separator: bool,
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
    /// 是否已申请 DWM 圆角。
    rounded: bool,
}

/// 当前线程的菜单会话。
struct Session {
    dpi: u32,
    /// 当前 DPI 下原生菜单项高度（按 100% DPI 实测值同比缩放）。
    item_height: i32,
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

/// 用系统菜单背景色绘制原生样式的圆角悬停泡泡。
///
/// Win11 的弹出菜单在 owner-draw 模式下不再使用 MENU_POPUPITEM 的热态主题画刷
/// （系统主题给出的是强调色），原生菜单实际是 COLOR_MENU 的圆角矩形，因此这里按
/// 实测几何用 GDI+ 抗锯齿复刻；颜色仍只读取系统 COLOR_MENU。
fn fill_hover(dc: *mut c_void, row: &RECT, scale: f32) {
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
            let menu_color = GetSysColor(COLOR_MENU) as u32;
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(0xFF00_0000 | menu_color, &mut brush) == Status(0) {
                let _ = GdipFillPath(graphics, brush as *mut GpBrush, path);
                let _ = GdipDeleteBrush(brush as *mut GpBrush);
            }
            let _ = GdipDeletePath(path);
        }
        let _ = GdipDeleteGraphics(graphics);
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
    let item_height = native_item_height(dpi);
    SESSION.with(|slot| {
        *slot.borrow_mut() = Some(Session {
            dpi,
            item_height,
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
        rounded: false,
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
        submenu,
        separator,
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

fn measure(item: &mut MEASUREITEMSTRUCT) {
    let computed = SESSION.with(|slot| {
        let session = slot.borrow();
        let session = session.as_ref()?;
        let entry = session.entries.get(item.itemData.checked_sub(1)?)?;
        let scale = scale(session.dpi);
        let width = if entry.separator {
            1
        } else {
            // 含原生分隔线的弹出菜单会被经典菜单额外加宽 44px，无分隔线的子菜单只加宽 20px；
            // 先从测量值里扣掉这部分，让最终窗口宽度与原生一致。
            let extra = session
                .menus
                .iter()
                .find(|layout| layout.menu == entry.menu)
                .filter(|layout| {
                    layout
                        .items
                        .iter()
                        .any(|id| session.entries.get(id.saturating_sub(1)).is_some_and(|entry| entry.separator))
                })
                .map_or(CLASSIC_WIDTH_EXTRA_PLAIN, |_| CLASSIC_WIDTH_EXTRA_SEPARATOR);
            // 一次性对差值取整，避免 125%/150% 等缩放下两次取整产生 ±1px 漂移。
            text_width(session.font, &entry.text) + px(scale, NATIVE_WIDTH_EXTRA - extra)
        };
        Some((width, entry.height))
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

fn arrow_rect(theme: HTHEME, dc: *mut c_void, row: &RECT, scale: f32, disabled: bool) -> Option<RECT> {
    let state = if disabled { MSM_DISABLED } else { MSM_NORMAL };
    let mut size = SIZE::default();
    // SAFETY: 主题句柄与 DC 来自当前绘制消息。
    unsafe {
        if GetThemePartSize(theme, dc, MENU_POPUPSUBMENU, state, std::ptr::null(), TS_TRUE, &mut size) != 0 {
            return None;
        }
    }
    if size.cx <= 0 || size.cy <= 0 {
        return None;
    }
    let right = row.right - px(scale, ARROW_RIGHT_GAP);
    let top = row.top + (row.bottom - row.top - size.cy) / 2;
    Some(RECT {
        left: right - size.cx,
        top,
        right,
        bottom: top + size.cy,
    })
}

/// 按原生版式重绘整个菜单窗口（背景、项、分隔线、勾选、箭头、文字）。
fn render(session: &Session, layout: &MenuLayout, dc: *mut c_void, width: i32, height: i32) {
    let theme = session.theme;
    let scale = scale(session.dpi);
    let full = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    // SAFETY: dc 是菜单窗口 DC，主题句柄有效。
    unsafe {
        let _ = DrawThemeBackground(theme, dc, MENU_POPUPBACKGROUND, 0, &full, std::ptr::null());
    }
    // 文字使用系统菜单字体；DrawThemeText 在没有主题字体时沿用 DC 当前字体。
    let previous_font = if session.font.is_null() {
        std::ptr::null_mut()
    } else {
        // SAFETY: dc 属于本次绘制，字体由会话持有。
        unsafe { SelectObject(dc, session.font as HGDIOBJ) }
    };
    let left = px(scale, ITEM_LEFT);
    let right = width - px(scale, ITEM_LEFT);
    let mut top = px(scale, ITEM_TOP);
    for id in &layout.items {
        let Some(entry) = session.entries.get(id.saturating_sub(1)) else {
            continue;
        };
        let row = RECT {
            left,
            top,
            right,
            bottom: top + entry.height,
        };
        // 项内内容按原生行高排版，多出来的 6px 留在行底部，保持文字基线不动。
        let content = RECT {
            left,
            top,
            right,
            bottom: top + session.item_height,
        };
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
        } else {
            let disabled = entry.disabled;
            let selected = layout.hot == Some(*id);
            let item_state = if disabled { MPI_DISABLED } else { MPI_NORMAL };
            if selected && !disabled {
                fill_hover(dc, &row, scale);
            }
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
            if entry.submenu {
                if let Some(rect) = arrow_rect(theme, dc, &content, scale, disabled) {
                    // SAFETY: 同上。
                    unsafe {
                        let state = if disabled { MSM_DISABLED } else { MSM_NORMAL };
                        let _ = DrawThemeBackground(theme, dc, MENU_POPUPSUBMENU, state, &rect, std::ptr::null());
                    }
                }
            }
        }
        top += entry.height;
    }
    if !previous_font.is_null() {
        // SAFETY: 恢复 DC 原有字体。
        unsafe {
            SelectObject(dc, previous_font);
        }
    }
}

fn draw(item: &DRAWITEMSTRUCT) {
    let menu = SESSION.with(|slot| {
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
    let Some(menu) = menu else {
        return;
    };
    // SAFETY: hDC 属于菜单窗口的客户区 DC，可反查其窗口。
    let window = unsafe { WindowFromDC(item.hDC) };
    if window.is_null() {
        return;
    }
    let window_isize = window as isize;
    // 首次看到该菜单窗口时绑定，并申请 DWM 小圆角。
    let needs_rounding = SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(session) = slot.as_mut() else {
            return false;
        };
        let layout = menu_layout(session, menu);
        if layout.window.is_none() {
            layout.window = Some(window_isize);
        }
        if layout.window == Some(window_isize) && !layout.rounded {
            layout.rounded = true;
            return true;
        }
        false
    });
    if needs_rounding {
        let preference = DWMWCP_ROUNDSMALL_VALUE;
        let border = NATIVE_BORDER_COLOR;
        // SAFETY: window 是当前菜单窗口；仅设置圆角偏好与 1px 边框颜色，不改变窗口结构。
        unsafe {
            let _ = DwmSetWindowAttribute(
                window,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                &preference as *const _ as *const c_void,
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                window,
                DWMWA_BORDER_COLOR as u32,
                &border as *const _ as *const c_void,
                size_of::<u32>() as u32,
            );
        }
    }
    let mut window_rect = RECT::default();
    // SAFETY: window 有效。
    unsafe {
        if GetWindowRect(window, &mut window_rect) == 0 {
            return;
        }
    }
    let width = window_rect.right - window_rect.left;
    let height = window_rect.bottom - window_rect.top;
    // SAFETY: 取窗口 DC（含非客户区），用于整窗外壳与菜单项绘制。
    let dc = unsafe { GetDCEx(window, std::ptr::null_mut(), DCX_WINDOW | DCX_CACHE) };
    if dc.is_null() {
        return;
    }
    SESSION.with(|slot| {
        let session = slot.borrow();
        if let Some(session) = session.as_ref() {
            if let Some(layout) = session.menus.iter().find(|layout| layout.menu == menu) {
                render(session, layout, dc, width, height);
            }
        }
    });
    // SAFETY: dc 由 GetDCEx 获取。
    unsafe {
        ReleaseDC(window, dc);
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
}

