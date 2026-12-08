//! 原生 Shell 右键菜单：IContextMenu + TrackPopupMenu。
//!
//! CPUI 的 ContextMenu 是自绘菜单，不能替代 Shell 的「新建 / 打开方式 / 属性」。
//! 这里对桌面项取其 IContextMenu，对桌面背景取文件夹视图的 IContextMenu，
//! 再把菜单消息转给 IContextMenu2/3，子菜单才能正常展开。

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::path::Path;

use windows::core::{w, Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, CMF_CANRENAME, CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu,
    IContextMenu2, IContextMenu3, IShellItem, SHCreateItemFromParsingName, SHGetDesktopFolder,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_SEPARATOR, MF_STRING, PostMessageW,
    SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_DRAWITEM,
    WM_INITMENUPOPUP, WM_MEASUREITEM, WM_NULL,
};

/// 菜单里由本项目处理的命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Open,
    Refresh,
    Repair,
    Quit,
}

const CMD_FIRST: u32 = 1;
const CMD_LAST: u32 = 0x7fff;
const CMD_REPAIR: usize = 0x8000;
const CMD_QUIT: usize = 0x8001;
const CMD_REFRESH: usize = 0x8002;
const CMD_OPEN: usize = 0x8003;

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

/// 显示桌面项或桌面背景的原生菜单。`path` 是项路径；`background` 为 true 时按文件夹背景处理。
pub fn show(path: &Path, background: bool, owner: HWND) -> Action {
    // SAFETY: 在 UI 线程初始化 COM；已经初始化时返回 S_FALSE，同样需要配对反初始化。
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let context = if background {
        desktop_context(owner)
    } else {
        item_context(path)
    };
    let action = match context {
        Some(context) => show_shell_menu(&context, background, owner),
        None => show_fallback(background, owner),
    };
    if initialized {
        // SAFETY: 与上面的 CoInitializeEx 一一配对。
        unsafe {
            CoUninitialize();
        }
    }
    action
}

fn item_context(path: &Path) -> Option<IContextMenu> {
    let path = windows::core::HSTRING::from(path.to_string_lossy().as_ref());
    // SAFETY: 路径是有效 Unicode 字符串；返回的接口由 Rust 包装管理引用计数。
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&path, None).ok()?;
        item.BindToHandler::<_, IContextMenu>(None, &BHID_SFUIObject)
            .ok()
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

fn show_shell_menu(context: &IContextMenu, background: bool, owner: HWND) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return show_fallback(background, owner);
    };
    // SAFETY: 菜单句柄有效；命令号范围保留给 Shell，项目命令放在范围之外。
    let added = unsafe {
        context
            .QueryContextMenu(menu, 0, CMD_FIRST, CMD_LAST, CMF_NORMAL | CMF_EXPLORE | CMF_CANRENAME)
            .is_ok()
    };
    if !added {
        // SAFETY: menu 由本函数创建，失败路径同样销毁。
        unsafe {
            let _ = DestroyMenu(menu);
        }
        return show_fallback(background, owner);
    }
    if background {
        // SAFETY: 菜单句柄有效，文案是静态 UTF-16。
        unsafe {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, w!("刷新"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_REPAIR, w!("修复桌面层级"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("退出"));
        }
    }
    let action = track_menu(menu, context, owner);
    // SAFETY: menu 由本函数创建，使用完毕销毁。
    unsafe {
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
    }
    action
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
fn show_fallback(background: bool, owner: HWND) -> Action {
    // SAFETY: menu 由本函数创建并在返回前销毁。
    let menu = unsafe { CreatePopupMenu() }.ok();
    let Some(menu) = menu else {
        return Action::None;
    };
    // SAFETY: 菜单句柄有效，文案是静态 UTF-16。
    unsafe {
        if background {
            let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, w!("刷新"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_REPAIR, w!("修复桌面层级"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("退出"));
        } else {
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("打开"));
        }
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
        CMD_OPEN => Action::Open,
        _ => Action::None,
    }
}