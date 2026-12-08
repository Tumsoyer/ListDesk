//! 右键菜单：桌面项与桌面空白都使用本项目的轻量自绘菜单。
//!
//! 桌面项如果走 IContextMenu，Shell 会把「重命名」交给不存在的视图；
//! 空白处走 Explorer 的桌面视图菜单会同步加载第三方 Shell 扩展，右键后要转圈才弹出。
//! 这里只保留能可靠执行的命令，菜单立即出现。

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::path::Path;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW, FillRect,
    GetDC, GetSysColor, GetSysColorBrush, GetTextMetricsW, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, SetWindowRgn, WindowFromDC, COLOR_GRAYTEXT, COLOR_MENU, COLOR_MENUTEXT,
    DEFAULT_CHARSET, DT_CALCRECT, DT_CENTER, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FW_NORMAL,
    HBRUSH, HDC, HGDIOBJ, HFONT, LOGFONTW, TEXTMETRICW, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_SELECTED, ODT_MENU,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetWindowRect, HMENU, IDYES,
    MB_ICONQUESTION, MB_YESNO, MENUINFO, MF_OWNERDRAW, MF_POPUP, MF_SEPARATOR, MIM_STYLE,
    MNS_NOCHECK, MessageBoxW, NONCLIENTMETRICSW, PostMessageW, SPI_GETNONCLIENTMETRICS,
    SW_SHOWNORMAL, SetForegroundWindow, SetMenuInfo, SystemParametersInfoW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, WM_DRAWITEM, WM_MEASUREITEM, WM_NULL,
};

use crate::clipboard;
use crate::settings::{IconSize, SortKey};
use crate::shell_items::{self, NewDoc};

/// 菜单里由本项目处理的命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    Open,
    Rename,
    Copy,
    Cut,
    Delete,
    Refresh,
    Quit,
    Paste,
    NewFolder,
    NewDocument(NewDoc),
    UndoDelete,
    RedoDelete,
    SetIconSize(IconSize),
    SetSort(SortKey),
    SetSortOrder(bool),
}

const CMD_QUIT: usize = 0x8001;
const CMD_REFRESH: usize = 0x8002;
const CMD_OPEN: usize = 0x8003;
const CMD_ITEM_LOCATION: usize = 0x8010;
const CMD_ITEM_RUNAS: usize = 0x8011;
const CMD_ITEM_CUT: usize = 0x8012;
const CMD_ITEM_COPY: usize = 0x8013;
const CMD_ITEM_RENAME: usize = 0x8014;
const CMD_ITEM_DELETE: usize = 0x8015;
const CMD_ITEM_PROPERTIES: usize = 0x8016;
const CMD_ITEM_COPY_PATH: usize = 0x8017;
const CMD_EMPTY_RECYCLE_BIN: usize = 0x8018;
const CMD_SIZE_SMALL: usize = 0x8020;
const CMD_SIZE_MEDIUM: usize = 0x8021;
const CMD_SIZE_LARGE: usize = 0x8022;
const CMD_SORT_NAME: usize = 0x8040;
const CMD_SORT_SIZE: usize = 0x8041;
const CMD_SORT_KIND: usize = 0x8042;
const CMD_SORT_MODIFIED: usize = 0x8043;
const CMD_SORT_ASC: usize = 0x8044;
const CMD_SORT_DESC: usize = 0x8045;
const CMD_NEW_FOLDER: usize = 0x8030;
const CMD_PASTE: usize = 0x8039;
const CMD_NEW_TEXT: usize = 0x8031;
const CMD_NEW_WORD: usize = 0x8032;
const CMD_NEW_EXCEL: usize = 0x8033;
const CMD_NEW_POWERPOINT: usize = 0x8034;
const CMD_UNDO_DELETE: usize = 0x8035;
const CMD_REDO_DELETE: usize = 0x8038;
const CMD_DISPLAY_SETTINGS: usize = 0x8036;
const CMD_PERSONALIZE: usize = 0x8037;

/// 显示桌面项或桌面背景的菜单。`path` 是项路径；`background` 为 true 时显示空白菜单。
pub fn show(
    path: &Path,
    background: bool,
    owner: HWND,
    writable: bool,
    icon_size: IconSize,
    sort: SortKey,
    descending: bool,
    can_undo: bool,
    can_redo: bool,
    multi: bool,
    position: Option<(f32, f32)>,
) -> Action {
    if background {
        show_background_menu(
            owner,
            writable,
            icon_size,
            sort,
            descending,
            can_undo,
            can_redo,
            position,
        )
    } else {
        show_item_menu(path, owner, writable, multi, position)
    }
}

fn show_item_menu(
    path: &Path,
    owner: HWND,
    writable: bool,
    multi: bool,
    position: Option<(f32, f32)>,
) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return Action::None;
    };
    mark_no_check(menu);
    let font = begin_menu();
    let recycle_bin = path.to_string_lossy() == "::{645FF040-5081-101B-9F08-00AA002F954E}";
    append_item(menu, CMD_OPEN, "打开");
    append_item(menu, CMD_ITEM_LOCATION, "打开文件所在位置");
    // 多选时不提供只作用于单项的管理员运行与重命名。
    if !multi {
        append_item(menu, CMD_ITEM_RUNAS, "以管理员身份运行");
    }
    append_item(menu, CMD_ITEM_COPY_PATH, "复制路径");
    if writable {
        append_separator(menu);
        append_item(menu, CMD_ITEM_CUT, "剪切");
        append_item(menu, CMD_ITEM_COPY, "复制");
        append_separator(menu);
        if !multi {
            append_item(menu, CMD_ITEM_RENAME, "重命名");
        }
        append_item(menu, CMD_ITEM_DELETE, "删除");
    }
    append_separator(menu);
    append_item(menu, CMD_ITEM_PROPERTIES, "属性");
    if recycle_bin {
        append_item(menu, CMD_EMPTY_RECYCLE_BIN, "清空回收站");
    }
    let command = track_menu(menu, owner, position, font);
    match command {
        CMD_OPEN => Action::Open,
        CMD_ITEM_LOCATION => {
            let argument = format!("/select,\"{}\"", path.display());
            shell_execute(owner, "open", Path::new("explorer.exe"), Some(&argument));
            Action::None
        }
        CMD_ITEM_RUNAS => {
            shell_execute(owner, "runas", path, None);
            Action::None
        }
        CMD_ITEM_COPY_PATH => {
            clipboard::set_text(&path.display().to_string());
            Action::None
        }
        CMD_EMPTY_RECYCLE_BIN => {
            if confirm(owner, w!("确定清空回收站吗？"), w!("清空回收站")) {
                shell_items::empty_recycle_bin(owner.0);
            }
            Action::Refresh
        }
        CMD_ITEM_CUT => Action::Cut,
        CMD_ITEM_COPY => Action::Copy,
        CMD_ITEM_RENAME => Action::Rename,
        CMD_ITEM_DELETE => Action::Delete,
        CMD_ITEM_PROPERTIES => {
            shell_execute(owner, "properties", path, None);
            Action::None
        }
        _ => Action::None,
    }
}

/// 桌面空白菜单：不加载 Explorer 的视图菜单与第三方 Shell 扩展，弹出没有等待。
fn show_background_menu(
    owner: HWND,
    writable: bool,
    icon_size: IconSize,
    sort: SortKey,
    descending: bool,
    can_undo: bool,
    can_redo: bool,
    position: Option<(f32, f32)>,
) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return Action::None;
    };
    mark_no_check(menu);
    let font = begin_menu();
    if can_undo {
        append_item(menu, CMD_UNDO_DELETE, "撤销删除");
    }
    if can_redo {
        append_item(menu, CMD_REDO_DELETE, "重做删除");
    }
    if can_undo || can_redo {
        append_separator(menu);
    }
    if writable {
        if clipboard::files().is_some() {
            append_item(menu, CMD_PASTE, "粘贴");
        }
        append_item(menu, CMD_NEW_FOLDER, "新建文件夹");
        append_new_document_menu(menu);
        append_separator(menu);
    }
    append_item(menu, CMD_DISPLAY_SETTINGS, "显示设置");
    append_item(menu, CMD_PERSONALIZE, "个性化");
    append_separator(menu);
    append_item(menu, CMD_REFRESH, "刷新");
    append_sort_menu(menu, sort, descending);
    append_size_menu(menu, icon_size);
    append_separator(menu);
    append_item(menu, CMD_QUIT, "退出");
    match track_menu(menu, owner, position, font) {
        CMD_UNDO_DELETE => Action::UndoDelete,
        CMD_REDO_DELETE => Action::RedoDelete,
        CMD_PASTE => Action::Paste,
        CMD_NEW_FOLDER => Action::NewFolder,
        CMD_NEW_TEXT => Action::NewDocument(NewDoc::Text),
        CMD_NEW_WORD => Action::NewDocument(NewDoc::Word),
        CMD_NEW_EXCEL => Action::NewDocument(NewDoc::Excel),
        CMD_NEW_POWERPOINT => Action::NewDocument(NewDoc::PowerPoint),
        CMD_DISPLAY_SETTINGS => {
            shell_execute(
                owner,
                "open",
                Path::new("ms-settings:display"),
                None,
            );
            Action::None
        }
        CMD_PERSONALIZE => {
            shell_execute(
                owner,
                "open",
                Path::new("ms-settings:personalization"),
                None,
            );
            Action::None
        }
        CMD_REFRESH => Action::Refresh,
        CMD_QUIT => Action::Quit,
        CMD_SIZE_SMALL => Action::SetIconSize(IconSize::Small),
        CMD_SIZE_MEDIUM => Action::SetIconSize(IconSize::Medium),
        CMD_SIZE_LARGE => Action::SetIconSize(IconSize::Large),
        CMD_SORT_NAME => Action::SetSort(SortKey::Name),
        CMD_SORT_SIZE => Action::SetSort(SortKey::Size),
        CMD_SORT_KIND => Action::SetSort(SortKey::Kind),
        CMD_SORT_MODIFIED => Action::SetSort(SortKey::Modified),
        CMD_SORT_ASC => Action::SetSortOrder(false),
        CMD_SORT_DESC => Action::SetSortOrder(true),
        _ => Action::None,
    }
}

/// 追加「新建」子菜单：文本文档与 Word / Excel / PowerPoint 空白文档。
fn append_new_document_menu(menu: HMENU) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    mark_no_check(sub);
    append_item(sub, CMD_NEW_TEXT, "文本文档");
    append_item(sub, CMD_NEW_WORD, "Word 文档");
    append_item(sub, CMD_NEW_EXCEL, "Excel 工作表");
    append_item(sub, CMD_NEW_POWERPOINT, "PowerPoint 演示文稿");
    append_popup(menu, sub, "新建");
}

/// 追加「图标大小」子菜单，当前档位打勾。
fn append_size_menu(menu: HMENU, current: IconSize) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    mark_no_check(sub);
    for (command, size, text) in [
        (CMD_SIZE_SMALL, IconSize::Small, "小（16px）"),
        (CMD_SIZE_MEDIUM, IconSize::Medium, "中（24px）"),
        (CMD_SIZE_LARGE, IconSize::Large, "大（32px）"),
    ] {
        append_checked_item(sub, command, text, size == current);
    }
    append_popup(menu, sub, "图标大小");
}

/// 追加「排序方式」子菜单：依据与升降序，当前项打勾。
fn append_sort_menu(menu: HMENU, sort: SortKey, descending: bool) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    mark_no_check(sub);
    for (command, key, text) in [
        (CMD_SORT_NAME, SortKey::Name, "名称"),
        (CMD_SORT_SIZE, SortKey::Size, "大小"),
        (CMD_SORT_KIND, SortKey::Kind, "类型"),
        (CMD_SORT_MODIFIED, SortKey::Modified, "修改日期"),
    ] {
        append_checked_item(sub, command, text, key == sort);
    }
    append_separator(sub);
    for (command, wanted, text) in [
        (CMD_SORT_ASC, false, "升序"),
        (CMD_SORT_DESC, true, "降序"),
    ] {
        append_checked_item(sub, command, text, wanted == descending);
    }
    append_popup(menu, sub, "排序方式");
}

/// 菜单恢复原生样式：左侧保留勾选栏，仅行高略高。
const MENU_LEFT_PAD: f32 = 30.0;
/// 普通项的右侧留白。
const MENU_RIGHT_PAD: f32 = 10.0;
/// 子菜单项右侧额外给箭头留出的宽度。
const MENU_ARROW_PAD: f32 = 20.0;
/// 勾选标记距菜单左边缘的位置。
const MENU_CHECK_PAD: f32 = 9.0;
/// 行高在原生菜单基础上额外增加的高度。
const MENU_ROW_EXTRA: f32 = 13.0;

/// 一个自绘菜单项。原生菜单只携带一个整数，这里按下标保存文案。
struct OwnerItem {
    text: String,
    submenu: bool,
    checked: bool,
    /// 子菜单句柄；子菜单项的数据可能以句柄形式回到绘制消息。
    handle: isize,
}

thread_local! {
    static OWNER_ITEMS: RefCell<Vec<OwnerItem>> = const { RefCell::new(Vec::new()) };
    /// 当前弹出菜单使用的系统字体；菜单结束后清零。
    static OWNER_FONT: Cell<isize> = const { Cell::new(0) };
    /// 勾选标记与子菜单箭头使用 Marlett 字体，与原生菜单一致。
    static OWNER_MARK_FONT: Cell<isize> = const { Cell::new(0) };
    /// 悬停用的浅色高亮画刷；按菜单背景色推导，避免刺眼的系统蓝。
    static OWNER_HOVER: Cell<isize> = const { Cell::new(0) };
    /// 已经设置过圆角区域的菜单窗口，避免每次重绘都重复设置。
    static OWNER_MENU_WINDOW: Cell<isize> = const { Cell::new(0) };
}

/// 处理自绘菜单的测量与绘制消息；返回 Some(1) 表示已处理，原窗口过程不必再转发。
pub fn handle_owner_draw(msg: u32, _wparam: usize, lparam: isize) -> Option<isize> {
    if lparam == 0 {
        return None;
    }
    match msg {
        WM_MEASUREITEM => {
            // SAFETY: WM_MEASUREITEM 的 lParam 按 Win32 约定指向 MEASUREITEMSTRUCT。
            let item = unsafe { &mut *(lparam as *mut MEASUREITEMSTRUCT) };
            if item.CtlType != ODT_MENU {
                return None;
            }
            measure_item(item);
            Some(1)
        }
        WM_DRAWITEM => {
            // SAFETY: WM_DRAWITEM 的 lParam 按 Win32 约定指向 DRAWITEMSTRUCT。
            let item = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
            if item.CtlType != ODT_MENU {
                return None;
            }
            draw_item(item);
            Some(1)
        }
        _ => None,
    }
}

/// 取菜单项文案；`data` 通常是下标 + 1，子菜单项也可能是子菜单句柄。
fn item_at(data: usize) -> Option<(String, bool, bool)> {
    if data == 0 {
        return None;
    }
    OWNER_ITEMS.with(|items| {
        let items = items.borrow();
        if data <= items.len() {
            let item = &items[data - 1];
            return Some((item.text.clone(), item.submenu, item.checked));
        }
        items
            .iter()
            .find(|item| item.handle == data as isize)
            .map(|item| (item.text.clone(), item.submenu, item.checked))
    })
}

/// 记录文案并返回其在菜单数据里的下标 + 1。
fn push_item(text: &str, submenu: bool, checked: bool, handle: isize) -> usize {
    OWNER_ITEMS.with(|items| {
        let mut items = items.borrow_mut();
        items.push(OwnerItem {
            text: text.to_owned(),
            submenu,
            checked,
            handle,
        });
        items.len()
    })
}

/// 自绘项不使用系统勾选栏；勾选标记由本模块绘制。
fn mark_no_check(menu: HMENU) {
    let info = MENUINFO {
        cbSize: std::mem::size_of::<MENUINFO>() as u32,
        fMask: MIM_STYLE,
        dwStyle: MNS_NOCHECK,
        ..Default::default()
    };
    // SAFETY: menu 有效，info 是有效栈变量。
    unsafe {
        let _ = SetMenuInfo(menu, &info);
    }
}

/// 开始构建一弹出菜单：清空上一条菜单的文案，并准备系统菜单字体。
/// 桌面菜单与托盘菜单共用这套自绘逻辑。
pub fn begin_menu() -> Option<HFONT> {
    OWNER_ITEMS.with(|items| items.borrow_mut().clear());
    let mut metrics = NONCLIENTMETRICSW::default();
    metrics.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
    // SAFETY: metrics 已填好 cbSize，函数只写入该结构。
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    if !ok {
        OWNER_FONT.with(|state| state.set(0));
        return None;
    }
    let mut font = metrics.lfMenuFont;
    if font.lfHeight == 0 {
        font.lfHeight = -12;
    }
    font.lfWidth = 0;
    // 原生菜单的勾选与箭头是 Marlett 字体图形，按菜单字号同样创建一份。
    let mark = marlett_font(font.lfHeight);
    OWNER_MARK_FONT.with(|state| {
        state.set(mark.map(|handle| handle.0 as isize).unwrap_or(0));
    });
    let hover = hover_brush();
    OWNER_HOVER.with(|state| {
        state.set(hover.map(|brush| brush.0 as isize).unwrap_or(0));
    });
    OWNER_MENU_WINDOW.with(|state| state.set(0));
    // SAFETY: font 是系统填充的 LOGFONTW，只读。
    let handle = unsafe { CreateFontIndirectW(&font) };
    if handle.is_invalid() {
        OWNER_FONT.with(|state| state.set(0));
        None
    } else {
        OWNER_FONT.with(|state| state.set(handle.0 as isize));
        Some(handle)
    }
}

/// 创建 Marlett 字体；它用普通字符绘制原生菜单的对勾与子菜单箭头。
fn marlett_font(height: i32) -> Option<HFONT> {
    let mut font = LOGFONTW::default();
    font.lfHeight = height;
    font.lfWeight = FW_NORMAL.0 as i32;
    font.lfCharSet = DEFAULT_CHARSET;
    for (slot, unit) in font
        .lfFaceName
        .iter_mut()
        .zip("Marlett".encode_utf16())
    {
        *slot = unit;
    }
    // SAFETY: font 是本栈变量，face name 以 NUL 结尾。
    let handle = unsafe { CreateFontIndirectW(&font) };
    if handle.is_invalid() { None } else { Some(handle) }
}

/// 由菜单背景色推导浅色悬停色：浅色背景略压暗，深色背景略提亮。
fn hover_brush() -> Option<HBRUSH> {
    let background = unsafe { GetSysColor(COLOR_MENU) };
    let r = (background & 0xFF) as i32;
    let g = ((background >> 8) & 0xFF) as i32;
    let b = ((background >> 16) & 0xFF) as i32;
    let light = (r + g + b) / 3 > 140;
    let shift = |value: i32| -> u32 {
        if light {
            value.saturating_sub(14) as u32
        } else {
            (value + 24).min(255) as u32
        }
    };
    let color = COLORREF(shift(r) | (shift(g) << 8) | (shift(b) << 16));
    // SAFETY: 只创建 GDI 画刷，失败时返回空句柄。
    let brush = unsafe { CreateSolidBrush(color) };
    if brush.is_invalid() { None } else { Some(brush) }
}

/// 给菜单窗口加圆角区域，接近 Windows 11 原生菜单的外观。
fn round_menu_window(hdc: HDC) {
    // SAFETY: hdc 是绘制消息提供的菜单 DC。
    let window = unsafe { WindowFromDC(hdc) };
    if window.0.is_null() {
        return;
    }
    if OWNER_MENU_WINDOW.with(Cell::get) == window.0 as isize {
        return;
    }
    let mut rect = RECT::default();
    // SAFETY: window 有效，rect 是本栈变量。
    if unsafe { GetWindowRect(window, &mut rect) }.is_err() {
        return;
    }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let radius = 16;
    // SAFETY: 只创建区域；成功后所有权交给窗口系统。
    let region = unsafe { CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius) };
    if region.is_invalid() {
        return;
    }
    if unsafe { SetWindowRgn(window, Some(region), true) } != 0 {
        OWNER_MENU_WINDOW.with(|state| state.set(window.0 as isize));
    }
}

/// 菜单结束：释放字体并清空文案。
pub fn finish_menu(font: Option<HFONT>) {
    OWNER_FONT.with(|state| state.set(0));
    let mark = OWNER_MARK_FONT.with(|state| state.replace(0));
    let hover = OWNER_HOVER.with(|state| state.replace(0));
    OWNER_MENU_WINDOW.with(|state| state.set(0));
    OWNER_ITEMS.with(|items| items.borrow_mut().clear());
    // SAFETY: 字体与画刷由 begin_menu 创建，使用完毕后释放。
    unsafe {
        if let Some(font) = font {
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
        if mark != 0 {
            let _ = DeleteObject(HGDIOBJ(mark as *mut core::ffi::c_void));
        }
        if hover != 0 {
            let _ = DeleteObject(HGDIOBJ(hover as *mut core::ffi::c_void));
        }
    }
}

/// 自绘菜单项；保留原生勾选栏的占位，勾选标记另行绘制。
pub fn append_item(menu: HMENU, command: usize, text: &str) {
    append_menu_item(menu, command, text, false);
}

/// 带勾选状态的菜单项，勾选标记画在原生勾选栏里。
pub fn append_checked_item(menu: HMENU, command: usize, text: &str, checked: bool) {
    append_menu_item(menu, command, text, checked);
}

fn append_menu_item(menu: HMENU, command: usize, text: &str, checked: bool) {
    let data = push_item(text, false, checked, 0);
    // SAFETY: menu 有效；data 是自绘项的数据，文案与字体由本模块绘制。
    unsafe {
        let _ = AppendMenuW(menu, MF_OWNERDRAW, command, PCWSTR(data as *const u16));
    }
}

pub fn append_separator(menu: HMENU) {
    // SAFETY: menu 有效；分隔线不需要文案。
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    }
}

fn append_popup(menu: HMENU, sub: HMENU, text: &str) {
    let data = push_item(text, true, false, sub.0 as isize);
    // SAFETY: menu 与 sub 都有效；sub 交给父菜单管理生命周期。
    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_POPUP | MF_OWNERDRAW,
            sub.0 as usize,
            PCWSTR(data as *const u16),
        );
    }
}

/// 按文字宽度估算菜单项尺寸：字号与系统菜单一致，仅行高略高一点。
fn measure_item(item: &mut MEASUREITEMSTRUCT) {
    let Some((text, submenu, _checked)) = item_at(item.itemData) else {
        return;
    };
    let scale = crate::cover::dpi_scale();
    let pad = |value: f32| (value * scale).round() as i32;
    let font = OWNER_FONT.with(Cell::get);
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut text_width = pad(units.len() as f32 * 9.0);
    let mut text_height = pad(16.0);
    // SAFETY: 只读取屏幕 DC 与字体度量；句柄均在本调用内释放。
    unsafe {
        let hdc = GetDC(None);
        if !hdc.0.is_null() {
            let previous = if font != 0 {
                SelectObject(hdc, HGDIOBJ(font as *mut core::ffi::c_void))
            } else {
                HGDIOBJ(std::ptr::null_mut())
            };
            let mut metrics = TEXTMETRICW::default();
            if GetTextMetricsW(hdc, &mut metrics) != false {
                text_height = metrics.tmHeight.max(1);
            }
            let mut rect = RECT::default();
            let drawn = DrawTextW(hdc, &mut units, &mut rect, DT_CALCRECT | DT_SINGLELINE);
            if drawn > 0 {
                // DT_CALCRECT 的返回值是文字高度，宽度看矩形。
                text_width = (rect.right - rect.left).max(1);
            }
            if font != 0 {
                let _ = SelectObject(hdc, previous);
            }
            let _ = ReleaseDC(None, hdc);
        }
    }
    let right = if submenu { MENU_ARROW_PAD } else { MENU_RIGHT_PAD };
    item.itemWidth = (text_width + pad(MENU_LEFT_PAD) + pad(right)).max(0) as u32;
    item.itemHeight = (text_height + pad(MENU_ROW_EXTRA)).max(1) as u32;
}

/// 绘制一个菜单项：选中时用高亮底色，子菜单在右侧画箭头。
fn draw_item(item: &DRAWITEMSTRUCT) {
    let Some((text, submenu, checked)) = item_at(item.itemData) else {
        return;
    };
    let scale = crate::cover::dpi_scale();
    let pad = |value: f32| (value * scale).round() as i32;
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let font = OWNER_FONT.with(Cell::get);
    let mark_font = OWNER_MARK_FONT.with(Cell::get);
    let hdc = item.hDC;
    if hdc.0.is_null() {
        return;
    }
    // SAFETY: 绘制消息给出的 DC 与矩形均有效，绘制范围由 rcItem 限定。
    unsafe {
        round_menu_window(hdc);
        // 悬停用按菜单背景推导的浅色高亮，而不是列表选择用的蓝色。
        let hover = OWNER_HOVER.with(Cell::get);
        let background = if selected && hover != 0 {
            HBRUSH(hover as *mut core::ffi::c_void)
        } else {
            GetSysColorBrush(COLOR_MENU)
        };
        let _ = FillRect(hdc, &item.rcItem, background);
        let color = if disabled { COLOR_GRAYTEXT } else { COLOR_MENUTEXT };
        let _ = SetTextColor(hdc, COLORREF(GetSysColor(color)));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let previous = if font != 0 {
            SelectObject(hdc, HGDIOBJ(font as *mut core::ffi::c_void))
        } else {
            HGDIOBJ(std::ptr::null_mut())
        };
        let mut rect = item.rcItem;
        rect.left += pad(MENU_LEFT_PAD);
        rect.right -= pad(if submenu { MENU_ARROW_PAD } else { MENU_RIGHT_PAD });
        let mut units: Vec<u16> = text.encode_utf16().collect();
        let _ = DrawTextW(hdc, &mut units, &mut rect, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
        if checked || submenu {
            let mark_previous = if mark_font != 0 {
                SelectObject(hdc, HGDIOBJ(mark_font as *mut core::ffi::c_void))
            } else {
                HGDIOBJ(std::ptr::null_mut())
            };
            if checked {
                // Marlett 的 'a' 就是原生菜单里的对勾。
                let mut mark: Vec<u16> = vec![b'a' as u16];
                let mut mark_rect = item.rcItem;
                mark_rect.left += pad(MENU_CHECK_PAD);
                mark_rect.right = mark_rect.left + pad(16.0);
                let _ = DrawTextW(
                    hdc,
                    &mut mark,
                    &mut mark_rect,
                    DT_SINGLELINE | DT_VCENTER | DT_CENTER,
                );
            }
            if submenu {
                // Marlett 的 '4' 是原生菜单的右向子菜单箭头。
                let mut arrow: Vec<u16> = vec![b'4' as u16];
                let mut arrow_rect = item.rcItem;
                arrow_rect.right -= pad(4.0);
                arrow_rect.left = arrow_rect.right - pad(14.0);
                let _ = DrawTextW(
                    hdc,
                    &mut arrow,
                    &mut arrow_rect,
                    DT_SINGLELINE | DT_VCENTER | DT_CENTER,
                );
            }
            if mark_font != 0 {
                let _ = SelectObject(hdc, mark_previous);
            }
        }
        if font != 0 {
            let _ = SelectObject(hdc, previous);
        }
    }
}

fn track_menu(menu: HMENU, owner: HWND, position: Option<(f32, f32)>, font: Option<HFONT>) -> usize {
    let mut point = windows::Win32::Foundation::POINT::default();
    // SAFETY: point 是本栈变量，owner 是本进程窗口。
    unsafe {
        if position.is_none() {
            let _ = GetCursorPos(&mut point);
        }
        let _ = SetForegroundWindow(owner);
    }
    if let Some((x, y)) = position {
        // 键盘菜单给的是 CPUI 逻辑坐标，原生菜单需要屏幕物理坐标。
        let (x, y) =
            crate::cover::logical_to_screen(owner.0 as windows_sys::Win32::Foundation::HWND, x, y);
        point.x = x;
        point.y = y;
    }
    // SAFETY: menu 有效；TPM_RETURNCMD 让返回值直接是命令号。
    let command = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            None,
            owner,
            None,
        )
    }
    .0 as usize;
    // SAFETY: menu 由本函数创建，使用完毕销毁；字体在菜单关闭后释放。
    unsafe {
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
    }
    finish_menu(font);
    command
}

fn shell_execute(owner: HWND, verb: &str, file: &Path, parameters: Option<&str>) {
    let verb = HSTRING::from(verb);
    let file = HSTRING::from(file.to_string_lossy().as_ref());
    let parameters = parameters.map(HSTRING::from);
    // SAFETY: 所有字符串在调用期间有效，owner 是本进程窗口。
    unsafe {
        ShellExecuteW(
            Some(owner),
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            parameters
                .as_ref()
                .map_or(PCWSTR::null(), |value| PCWSTR(value.as_ptr())),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn confirm(owner: HWND, text: PCWSTR, title: PCWSTR) -> bool {
    // SAFETY: owner 是本进程窗口，文案是静态 UTF-16。
    let answer = unsafe {
        MessageBoxW(
            Some(owner),
            text,
            title,
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    answer == IDYES
}
