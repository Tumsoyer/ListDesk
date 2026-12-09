//! 右键菜单：桌面项与桌面空白都使用本项目的轻量自绘菜单。
//!
//! 桌面项如果走 IContextMenu，Shell 会把「重命名」交给不存在的视图；
//! 空白处走 Explorer 的桌面视图菜单会同步加载第三方 Shell 扩展，右键后要转圈才弹出。
//! 这里只保留能可靠执行的命令，菜单立即出现。

#![allow(unsafe_code)]

use std::path::Path;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::{ShellExecuteW,};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, IDYES, MB_ICONQUESTION, MB_YESNO,
    MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MessageBoxW, PostMessageW, SW_SHOWNORMAL,
    SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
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
    Paste,
    Quit,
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
    let recycle_bin = path.to_string_lossy() == "::{645FF040-5081-101B-9F08-00AA002F954E}";
    // SAFETY: 菜单句柄有效，文案是静态 UTF-16。
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("打开"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_LOCATION, w!("打开文件所在位置"));
        // 多选时不提供只作用于单项的管理员运行与重命名。
        if !multi {
            let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_RUNAS, w!("以管理员身份运行"));
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_COPY_PATH, w!("复制路径"));
        if writable {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_CUT, w!("剪切"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_COPY, w!("复制"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            if !multi {
                let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_RENAME, w!("重命名"));
            }
            let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_DELETE, w!("删除"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_PROPERTIES, w!("属性"));
        if recycle_bin {
            let _ = AppendMenuW(menu, MF_STRING, CMD_EMPTY_RECYCLE_BIN, w!("清空回收站"));
        }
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
    // 只有可写且有文件剪贴板时才显示「粘贴」，与快捷键 Ctrl+V 的可用条件一致。
    let can_paste = writable && clipboard::files().is_some();
    // SAFETY: 菜单句柄有效，文案是静态 UTF-16。
    unsafe {
        if can_undo {
            let _ = AppendMenuW(menu, MF_STRING, CMD_UNDO_DELETE, w!("撤销删除"));
        }
        if can_redo {
            let _ = AppendMenuW(menu, MF_STRING, CMD_REDO_DELETE, w!("重做删除"));
        }
        if can_undo || can_redo {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        if writable {
            let _ = AppendMenuW(menu, MF_STRING, CMD_NEW_FOLDER, w!("新建文件夹"));
            append_new_document_menu(menu);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_DISPLAY_SETTINGS, w!("显示设置"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_PERSONALIZE, w!("个性化"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, w!("刷新"));
        if can_paste {
            let _ = AppendMenuW(menu, MF_STRING, CMD_PASTE, w!("粘贴"));
        }
        append_sort_menu(menu, sort, descending);
        append_size_menu(menu, icon_size);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("退出"));
    }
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
        CMD_REFRESH => Action::Refresh,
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
fn append_new_document_menu(menu: windows::Win32::UI::WindowsAndMessaging::HMENU) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    // SAFETY: 子菜单句柄有效，文案是静态 UTF-16。
    unsafe {
        let _ = AppendMenuW(sub, MF_STRING, CMD_NEW_TEXT, w!("文本文档"));
        let _ = AppendMenuW(sub, MF_STRING, CMD_NEW_WORD, w!("Word 文档"));
        let _ = AppendMenuW(sub, MF_STRING, CMD_NEW_EXCEL, w!("Excel 工作表"));
        let _ = AppendMenuW(sub, MF_STRING, CMD_NEW_POWERPOINT, w!("PowerPoint 演示文稿"));
        let _ = AppendMenuW(menu, MF_POPUP | MF_STRING, sub.0 as usize, w!("新建"));
    }
}

/// 追加「图标大小」子菜单，当前档位打勾。
fn append_size_menu(menu: windows::Win32::UI::WindowsAndMessaging::HMENU, current: IconSize) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    for (command, size, text) in [
        (CMD_SIZE_SMALL, IconSize::Small, w!("小（16px）")),
        (CMD_SIZE_MEDIUM, IconSize::Medium, w!("中（24px）")),
        (CMD_SIZE_LARGE, IconSize::Large, w!("大（32px）")),
    ] {
        let flags = if size == current {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        // SAFETY: 子菜单句柄有效，文案是静态 UTF-16。
        unsafe {
            let _ = AppendMenuW(sub, flags, command, text);
        }
    }
    // SAFETY: menu 与 sub 都有效；sub 交给父菜单管理生命周期。
    unsafe {
        let _ = AppendMenuW(menu, MF_POPUP | MF_STRING, sub.0 as usize, w!("图标大小"));
    }
}

/// 追加「排序方式」子菜单：依据与升降序，当前项打勾。
fn append_sort_menu(
    menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    sort: SortKey,
    descending: bool,
) {
    // SAFETY: 子菜单句柄有效；父菜单销毁时会一并销毁子菜单。
    let Some(sub) = (unsafe { CreatePopupMenu() }).ok() else {
        return;
    };
    for (command, key, text) in [
        (CMD_SORT_NAME, SortKey::Name, w!("名称")),
        (CMD_SORT_SIZE, SortKey::Size, w!("大小")),
        (CMD_SORT_KIND, SortKey::Kind, w!("类型")),
        (CMD_SORT_MODIFIED, SortKey::Modified, w!("修改日期")),
    ] {
        let flags = if key == sort {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        // SAFETY: 子菜单句柄有效，文案是静态 UTF-16。
        unsafe {
            let _ = AppendMenuW(sub, flags, command, text);
        }
    }
    // SAFETY: 子菜单句柄有效。
    unsafe {
        let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
    }
    for (command, wanted, text) in [
        (CMD_SORT_ASC, false, w!("升序")),
        (CMD_SORT_DESC, true, w!("降序")),
    ] {
        let flags = if wanted == descending {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        // SAFETY: 子菜单句柄有效，文案是静态 UTF-16。
        unsafe {
            let _ = AppendMenuW(sub, flags, command, text);
        }
    }
    // SAFETY: menu 与 sub 都有效；sub 交给父菜单管理生命周期。
    unsafe {
        let _ = AppendMenuW(menu, MF_POPUP | MF_STRING, sub.0 as usize, w!("排序方式"));
    }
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
