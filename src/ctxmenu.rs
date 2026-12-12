//! 右键菜单：桌面项与桌面空白都使用本项目的轻量自绘菜单。
//!
//! 桌面项如果走 IContextMenu，Shell 会把「重命名」交给不存在的视图；
//! 空白处走 Explorer 的桌面视图菜单会同步加载第三方 Shell 扩展，右键后要转圈才弹出。
//! 这里只保留能可靠执行的命令，菜单立即出现。

#![allow(unsafe_code)]

use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::{ShellExecuteW,};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetCursorPos, IDYES, MB_ICONQUESTION, MB_YESNO,
    MessageBoxW, PostMessageW, SW_SHOWNORMAL, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
};
use crate::bandizip;
use crate::clipboard;
use crate::menu_owner;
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
    /// 桌面空白菜单的「刷新」：刷新视图并让当前剪贴板内容不再可粘贴。
    RefreshAndInvalidatePaste,
    Paste,
    Quit,
    NewFolder,
    NewDocument(NewDoc),
    UndoDelete,
    RedoDelete,
    SetIconSize(IconSize),
    SetSort(SortKey),
    SetSortOrder(bool),
    /// 交给已安装的 Bandizip 压缩：目标文件在弹菜单时定下，菜单文字就是它。
    BandizipCompress(PathBuf),
    /// 交给 Bandizip 的「自动解压」。
    BandizipExtract,
}

const CMD_QUIT: usize = 0x8001;
const CMD_REFRESH: usize = 0x8002;
const CMD_PASTE: usize = 0x8004;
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
const CMD_BANDIZIP_COMPRESS: usize = 0x8019;
const CMD_BANDIZIP_EXTRACT: usize = 0x801a;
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
    can_paste: bool,
    multi: bool,
    bandizip_entry: Option<bandizip::Entry>,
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
            can_paste,
            position,
        )
    } else {
        show_item_menu(path, owner, writable, multi, bandizip_entry, position)
    }
}

fn show_item_menu(
    path: &Path,
    owner: HWND,
    writable: bool,
    multi: bool,
    bandizip_entry: Option<bandizip::Entry>,
    position: Option<(f32, f32)>,
) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return Action::None;
    };
    let recycle_bin = path.to_string_lossy() == "::{645FF040-5081-101B-9F08-00AA002F954E}";
    // 菜单仍是原生弹出菜单，项改为自绘只为把每行调高 6px；文字、勾选与箭头由系统主题绘制。
    let raw = menu.0 as isize;
    menu_owner::begin(owner.0 as isize);
    menu_owner::add_item(raw, CMD_OPEN, "打开", false, false);
    menu_owner::add_item(raw, CMD_ITEM_LOCATION, "打开文件所在位置", false, false);
    // 多选时不提供只作用于单项的管理员运行与重命名。
    if !multi {
        menu_owner::add_item(raw, CMD_ITEM_RUNAS, "以管理员身份运行", false, false);
    }
    menu_owner::add_item(raw, CMD_ITEM_COPY_PATH, "复制路径", false, false);
    // 交给 Bandizip 的入口：只在检出安装时出现，压缩那条直接写目标文件名。
    let bandizip_target = match &bandizip_entry {
        Some(bandizip::Entry::Compress(target)) => Some(target.clone()),
        _ => None,
    };
    if writable {
        menu_owner::add_separator(raw);
        menu_owner::add_item(raw, CMD_ITEM_CUT, "剪切", false, false);
        menu_owner::add_item(raw, CMD_ITEM_COPY, "复制", false, false);
        menu_owner::add_separator(raw);
        if !multi {
            menu_owner::add_item(raw, CMD_ITEM_RENAME, "重命名", false, false);
        }
        menu_owner::add_item(raw, CMD_ITEM_DELETE, "删除", false, false);
        // 压缩 / 自动解压那一条。
        if let Some(entry) = &bandizip_entry {
            menu_owner::add_separator(raw);
            let id = match entry {
                bandizip::Entry::Compress(_) => CMD_BANDIZIP_COMPRESS,
                bandizip::Entry::Extract => CMD_BANDIZIP_EXTRACT,
            };
            menu_owner::add_item(raw, id, &entry.label(), false, false);
        }
    }
    menu_owner::add_separator(raw);
    menu_owner::add_item(raw, CMD_ITEM_PROPERTIES, "属性", false, false);
    if recycle_bin {
        menu_owner::add_item(raw, CMD_EMPTY_RECYCLE_BIN, "清空回收站", false, false);
    }
    let command = track_menu(menu, owner, position);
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
        CMD_BANDIZIP_COMPRESS => bandizip_target.map_or(Action::None, Action::BandizipCompress),
        CMD_BANDIZIP_EXTRACT => Action::BandizipExtract,
        CMD_ITEM_PROPERTIES => {
            shell_items::properties(path, owner.0);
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
    can_paste: bool,
    position: Option<(f32, f32)>,
) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return Action::None;
    };
    // 「粘贴」是否可用由调用方按剪贴板与刷新标记决定，与快捷键 Ctrl+V 的条件一致。
    // 菜单仍是原生弹出菜单，项改为自绘只为把每行调高 6px。
    let raw = menu.0 as isize;
    menu_owner::begin(owner.0 as isize);
    // 桌面空白菜单内容较长，宽度在原生基础上加宽 15%，文字左侧偏移保持不变。
    menu_owner::set_wide(raw);
    if can_undo {
        menu_owner::add_item(raw, CMD_UNDO_DELETE, "撤销删除", false, false);
    }
    if can_redo {
        menu_owner::add_item(raw, CMD_REDO_DELETE, "重做删除", false, false);
    }
    if can_undo || can_redo {
        menu_owner::add_separator(raw);
    }
    if writable {
        menu_owner::add_item(raw, CMD_NEW_FOLDER, "新建文件夹", false, false);
        append_new_document_menu(raw);
        menu_owner::add_separator(raw);
    }
    menu_owner::add_item(raw, CMD_REFRESH, "刷新", false, false);
    if can_paste {
        menu_owner::add_item(raw, CMD_PASTE, "粘贴", false, false);
    }
    append_sort_menu(raw, sort, descending);
    append_size_menu(raw, icon_size);
    menu_owner::add_separator(raw);
    menu_owner::add_item(raw, CMD_DISPLAY_SETTINGS, "显示设置", false, false);
    menu_owner::add_item(raw, CMD_PERSONALIZE, "个性化", false, false);
    menu_owner::add_separator(raw);
    menu_owner::add_item(raw, CMD_QUIT, "退出", false, false);
    match track_menu(menu, owner, position) {
        CMD_UNDO_DELETE => Action::UndoDelete,
        CMD_REDO_DELETE => Action::RedoDelete,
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
        CMD_REFRESH => Action::RefreshAndInvalidatePaste,
        CMD_PASTE => Action::Paste,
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
fn append_new_document_menu(menu: isize) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    let raw = sub.0 as isize;
    menu_owner::add_item(raw, CMD_NEW_TEXT, "文本文档", false, false);
    menu_owner::add_item(raw, CMD_NEW_WORD, "Word 文档", false, false);
    menu_owner::add_item(raw, CMD_NEW_EXCEL, "Excel 工作表", false, false);
    menu_owner::add_item(raw, CMD_NEW_POWERPOINT, "PowerPoint 演示文稿", false, false);
    menu_owner::add_popup(menu, raw, "新建");
}

/// 追加「图标大小」子菜单，当前档位打勾。
fn append_size_menu(menu: isize, current: IconSize) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    let raw = sub.0 as isize;
    for (command, size, text) in [
        (CMD_SIZE_SMALL, IconSize::Small, "小（16px）"),
        (CMD_SIZE_MEDIUM, IconSize::Medium, "中（24px）"),
        (CMD_SIZE_LARGE, IconSize::Large, "大（32px）"),
    ] {
        menu_owner::add_item(raw, command, text, size == current, false);
    }
    menu_owner::add_popup(menu, raw, "图标大小");
}

/// 追加「排序方式」子菜单：依据与升降序，当前项打勾。
fn append_sort_menu(menu: isize, sort: SortKey, descending: bool) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    let raw = sub.0 as isize;
    for (command, key, text) in [
        (CMD_SORT_NAME, SortKey::Name, "名称"),
        (CMD_SORT_SIZE, SortKey::Size, "大小"),
        (CMD_SORT_KIND, SortKey::Kind, "类型"),
        (CMD_SORT_MODIFIED, SortKey::Modified, "修改日期"),
    ] {
        menu_owner::add_item(raw, command, text, key == sort, false);
    }
    menu_owner::add_separator(raw);
    for (command, wanted, text) in [
        (CMD_SORT_ASC, false, "升序"),
        (CMD_SORT_DESC, true, "降序"),
    ] {
        menu_owner::add_item(raw, command, text, wanted == descending, false);
    }
    menu_owner::add_popup(menu, raw, "排序方式");
}

fn track_menu(
    menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    owner: HWND,
    position: Option<(f32, f32)>,
) -> usize {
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
    // SAFETY: menu 由本函数创建，使用完毕销毁。
    unsafe {
        let _ = DestroyMenu(menu);
        menu_owner::finish();
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
    }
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
