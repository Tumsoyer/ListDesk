//! 右键菜单：桌面项用轻量自绘菜单，桌面背景用原生 Shell 菜单。
//!
//! 桌面项如果走 IContextMenu，Shell 会把「重命名」交给不存在的视图，
//! 而且加载第三方 Shell 扩展会让菜单出现明显的忙光标。这里只保留能可靠执行的命令。

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{w, HSTRING, Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFO, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    IContextMenu, IContextMenu2, IContextMenu3, SHFileOperationW, SHFILEOPSTRUCTW, SHGetDesktopFolder,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, IDYES, MB_ICONQUESTION, MB_YESNO,
    MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MessageBoxW, PostMessageW, SW_SHOWNORMAL,
    SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_DRAWITEM,
    WM_INITMENUPOPUP, WM_MEASUREITEM, WM_NULL,
};

use crate::settings::IconSize;

/// 菜单里由本项目处理的命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Open,
    Rename,
    Copy,
    Cut,
    Refresh,
    Repair,
    Quit,
    SetIconSize(IconSize),
}

const CMD_FIRST: u32 = 1;
const CMD_LAST: u32 = 0x7fff;
const CMD_REPAIR: usize = 0x8000;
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
const CMD_SIZE_SMALL: usize = 0x8020;
const CMD_SIZE_MEDIUM: usize = 0x8021;
const CMD_SIZE_LARGE: usize = 0x8022;

thread_local! {
    static MENU2: RefCell<Option<IContextMenu2>> = const { RefCell::new(None) };
    static MENU3: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

/// 把菜单消息转给 Shell 的 IContextMenu2/3；由覆盖窗口过程在 TrackPopupMenu 期间调用。
pub fn handle_menu_message(umsg: u32, wparam: usize, lparam: isize) -> Option<isize> {
    if let Some(menu) = MENU3.with(|slot| slot.borrow().clone()) {
        let mut result = LRESULT(0);
        // SAFETY: 菜单对象在 TrackPopupMenu 返回前一直存活；参数原样来自窗口过程。
        unsafe {
            let _ = menu.HandleMenuMsg2(umsg, WPARAM(wparam), LPARAM(lparam), Some(&mut result));
        }
        return Some(result.0);
    }
    // 只实现 IContextMenu2 的处理程序没有 HandleMenuMsg2，子菜单消息仍要转发。
    if matches!(umsg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM)
        && let Some(menu) = MENU2.with(|slot| slot.borrow().clone())
    {
        // SAFETY: 同 IContextMenu3 分支，菜单对象在弹出期间存活。
        unsafe {
            let _ = menu.HandleMenuMsg(umsg, WPARAM(wparam), LPARAM(lparam));
        }
        return Some(0);
    }
    None
}

/// 显示桌面项或桌面背景的菜单。`path` 是项路径；`background` 为 true 时按文件夹背景处理。
pub fn show(
    path: &Path,
    background: bool,
    owner: HWND,
    writable: bool,
    icon_size: IconSize,
) -> Action {
    if !background {
        return show_item_menu(path, owner, writable);
    }
    // SAFETY: 在 UI 线程初始化 COM；已经初始化时返回 S_FALSE，同样需要配对反初始化。
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let action = match desktop_context(owner) {
        Some(context) => show_shell_menu(&context, owner, icon_size),
        None => show_fallback(owner, icon_size),
    };
    if initialized {
        // SAFETY: 与上面的 CoInitializeEx 一一配对。
        unsafe {
            CoUninitialize();
        }
    }
    action
}

fn show_item_menu(path: &Path, owner: HWND, writable: bool) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return Action::None;
    };
    // SAFETY: 菜单句柄有效，文案是静态 UTF-16。
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("打开"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_LOCATION, w!("打开文件所在位置"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_RUNAS, w!("以管理员身份运行"));
        if writable {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_CUT, w!("剪切"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_COPY, w!("复制"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_RENAME, w!("重命名"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_DELETE, w!("删除"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_ITEM_PROPERTIES, w!("属性"));
    }
    let mut point = windows::Win32::Foundation::POINT::default();
    // SAFETY: point 是本栈变量，owner 是本进程窗口。
    unsafe {
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(owner);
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
        CMD_ITEM_CUT => Action::Cut,
        CMD_ITEM_COPY => Action::Copy,
        CMD_ITEM_RENAME => Action::Rename,
        CMD_ITEM_DELETE => {
            delete_to_recycle_bin(path, owner);
            Action::Refresh
        }
        CMD_ITEM_PROPERTIES => {
            shell_execute(owner, "properties", path, None);
            Action::None
        }
        _ => Action::None,
    }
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

fn delete_to_recycle_bin(path: &Path, owner: HWND) {
    // SAFETY: owner 是本进程窗口，文案是静态 UTF-16。
    let answer = unsafe {
        MessageBoxW(
            Some(owner),
            w!("确定把选中项移到回收站吗？"),
            w!("删除"),
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    if answer != IDYES {
        return;
    }
    let mut from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    // SAFETY: from 以双 NUL 结尾；操作结构在调用期间有效。
    let mut operation: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    operation.hwnd = owner;
    operation.wFunc = FO_DELETE;
    operation.pFrom = PCWSTR(from.as_ptr());
    operation.fFlags = (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0) as u16;
    // SAFETY: 路径与结构都有效，删除失败由系统自行提示。
    unsafe {
        SHFileOperationW(&mut operation);
    }
}

fn desktop_context(owner: HWND) -> Option<IContextMenu> {
    // 桌面根文件夹的视图对象带有桌面专有项（新建、显示设置、个性化、在终端中打开），
    // 用桌面目录的 IShellFolder 只会得到普通文件夹菜单。
    // SAFETY: 只取进程内的 shell 接口，ViewObject 由 COM 管理引用计数。
    unsafe {
        let folder = SHGetDesktopFolder().ok()?;
        folder.CreateViewObject(owner).ok()
    }
}

fn show_shell_menu(context: &IContextMenu, owner: HWND, icon_size: IconSize) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return show_fallback(owner, icon_size);
    };
    // SAFETY: 菜单句柄有效；命令号范围保留给 Shell，项目命令放在范围之外。
    let added = unsafe {
        context
            .QueryContextMenu(menu, 0, CMD_FIRST, CMD_LAST, CMF_NORMAL | CMF_EXPLORE)
            .is_ok()
    };
    if !added {
        // SAFETY: menu 由本函数创建，失败路径同样销毁。
        unsafe {
            let _ = DestroyMenu(menu);
        }
        return show_fallback(owner, icon_size);
    }
    // SAFETY: 菜单句柄有效，文案是静态 UTF-16。
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, w!("刷新"));
        append_size_menu(menu, icon_size);
        let _ = AppendMenuW(menu, MF_STRING, CMD_REPAIR, w!("修复桌面层级"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("退出"));
    }
    let action = track_menu(menu, context, owner);
    // SAFETY: menu 由本函数创建，使用完毕销毁。
    unsafe {
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
    }
    action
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

fn track_menu(
    menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    context: &IContextMenu,
    owner: HWND,
) -> Action {
    let menu2 = context.cast::<IContextMenu2>().ok();
    let menu3 = context.cast::<IContextMenu3>().ok();
    MENU2.with(|slot| *slot.borrow_mut() = menu2);
    MENU3.with(|slot| *slot.borrow_mut() = menu3);
    let mut point = windows::Win32::Foundation::POINT::default();
    // SAFETY: point 是本栈变量，owner 是本进程窗口。
    unsafe {
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(owner);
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
    .0;
    MENU2.with(|slot| *slot.borrow_mut() = None);
    MENU3.with(|slot| *slot.borrow_mut() = None);
    match command as usize {
        CMD_REPAIR => Action::Repair,
        CMD_QUIT => Action::Quit,
        CMD_REFRESH => Action::Refresh,
        CMD_SIZE_SMALL => Action::SetIconSize(IconSize::Small),
        CMD_SIZE_MEDIUM => Action::SetIconSize(IconSize::Medium),
        CMD_SIZE_LARGE => Action::SetIconSize(IconSize::Large),
        CMD_OPEN => Action::Open,
        command if command >= CMD_FIRST as usize && command <= CMD_LAST as usize => {
            invoke(context, command - CMD_FIRST as usize, owner);
            Action::None
        }
        _ => Action::None,
    }
}

fn invoke(context: &IContextMenu, offset: usize, owner: HWND) {
    let info = CMINVOKECOMMANDINFO {
        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
        fMask: 0,
        hwnd: owner,
        // MAKEINTRESOURCEA(offset)：整数命令号放在指针值里。
        lpVerb: PCSTR(offset as *const u8),
        lpParameters: PCSTR::null(),
        lpDirectory: PCSTR::null(),
        nShow: windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL.0,
        dwHotKey: 0,
        hIcon: HANDLE::default(),
    };
    // SAFETY: info 是有效的调用结构；context 在菜单返回前一直存活。
    unsafe {
        let _ = context.InvokeCommand(&info);
    }
}

/// Shell 菜单取不到时的最小回退：至少让界面能刷新、修复与退出。
fn show_fallback(owner: HWND, icon_size: IconSize) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return Action::None;
    };
    // SAFETY: 菜单句柄有效，文案是静态 UTF-16。
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, w!("刷新"));
        append_size_menu(menu, icon_size);
        let _ = AppendMenuW(menu, MF_STRING, CMD_REPAIR, w!("修复桌面层级"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("退出"));
    }
    let mut point = windows::Win32::Foundation::POINT::default();
    // SAFETY: point 是本栈变量，owner 是本进程窗口。
    unsafe {
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(owner);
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
    .0;
    // SAFETY: menu 由本函数创建。
    unsafe {
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
    }
    match command as usize {
        CMD_REFRESH => Action::Refresh,
        CMD_REPAIR => Action::Repair,
        CMD_QUIT => Action::Quit,
        CMD_SIZE_SMALL => Action::SetIconSize(IconSize::Small),
        CMD_SIZE_MEDIUM => Action::SetIconSize(IconSize::Medium),
        CMD_SIZE_LARGE => Action::SetIconSize(IconSize::Large),
        CMD_OPEN => Action::Open,
        _ => Action::None,
    }
}