//! 桌面文件剪贴板：通过 CF_HDROP 与 Explorer 互通 Ctrl+C / Ctrl+X / Ctrl+V。

use std::path::PathBuf;
use std::ptr;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Shell::DROPFILES;

const CF_HDROP: u32 = 15;
const CF_UNICODETEXT: u32 = 13;
const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
const PREFERRED_DROP_EFFECT: &str = "Preferred DropEffect";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Copy,
    Move,
}

#[derive(Debug)]
pub struct Files {
    pub paths: Vec<PathBuf>,
    pub mode: Mode,
}

/// 把文件列表写入剪贴板，Explorer 里可以直接粘贴。
pub fn set_files(paths: &[PathBuf], mode: Mode) -> bool {
    if paths.is_empty() {
        return false;
    }
    let hwnd = crate::cover::find_cover_window().unwrap_or(ptr::null_mut());
    // SAFETY: 剪贴板打开期间只在本函数内操作，离开前关闭。
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        let _ = EmptyClipboard();
        let written = write_dropfiles(paths) && write_effect(mode);
        CloseClipboard();
        written
    }
}

/// 复制路径等纯文本到剪贴板。
pub fn set_text(text: &str) -> bool {
    let hwnd = crate::cover::find_cover_window().unwrap_or(ptr::null_mut());
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: 剪贴板打开期间只写入本函数分配的内存，离开前关闭。
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        let _ = EmptyClipboard();
        let bytes = text.len() * 2;
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if handle.is_null() {
            CloseClipboard();
            return false;
        }
        let base = GlobalLock(handle);
        if base.is_null() {
            GlobalFree(handle);
            CloseClipboard();
            return false;
        }
        ptr::copy_nonoverlapping(text.as_ptr().cast::<u8>(), base.cast::<u8>(), bytes);
        GlobalUnlock(handle);
        let written = !SetClipboardData(CF_UNICODETEXT, handle).is_null();
        if !written {
            GlobalFree(handle);
        }
        CloseClipboard();
        written
    }
}

/// 读取剪贴板里的文件列表与复制/剪切标记。
pub fn files() -> Option<Files> {
    // SAFETY: 剪贴板打开期间只读取，函数返回前关闭。
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return None;
        }
        let files = read_files();
        CloseClipboard();
        files
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

unsafe fn write_dropfiles(paths: &[PathBuf]) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let header = std::mem::size_of::<DROPFILES>();
    let mut utf16: Vec<u16> = Vec::new();
    for path in paths {
        utf16.extend(path.as_os_str().encode_wide());
        utf16.push(0);
    }
    utf16.push(0);
    let payload = utf16.len() * 2;
    // SAFETY: GlobalAlloc 返回可移动内存，写入前加锁。
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, header + payload) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: handle 有效且大小足够。
    let base = unsafe { GlobalLock(handle) };
    if base.is_null() {
        // SAFETY: handle 由 GlobalAlloc 分配，失败路径释放。
        unsafe { GlobalFree(handle) };
        return false;
    }
    let drop = DROPFILES {
        pFiles: header as u32,
        pt: windows_sys::Win32::Foundation::POINT { x: 0, y: 0 },
        fNC: 0,
        fWide: 1,
    };
    // SAFETY: 头部与字符串都写入已分配的内存。
    unsafe {
        ptr::write_unaligned(base.cast::<DROPFILES>(), drop);
        ptr::copy_nonoverlapping(
            utf16.as_ptr().cast::<u8>(),
            base.cast::<u8>().add(header),
            payload,
        );
        GlobalUnlock(handle);
    }
    // SAFETY: 成功后内存归系统所有，不再释放。
    if unsafe { SetClipboardData(CF_HDROP, handle) }.is_null() {
        // SAFETY: 系统没有接管，释放自己分配的内存。
        unsafe { GlobalFree(handle) };
        return false;
    }
    true
}

unsafe fn write_effect(mode: Mode) -> bool {
    let name = wide(PREFERRED_DROP_EFFECT);
    // SAFETY: name 以 NUL 结尾。
    let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    if format == 0 {
        return false;
    }
    // SAFETY: 分配 4 字节写入 DROPEFFECT。
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: handle 有效。
    let base = unsafe { GlobalLock(handle) };
    if base.is_null() {
        unsafe { GlobalFree(handle) };
        return false;
    }
    let effect = if mode == Mode::Move {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    // SAFETY: 4 字节写入已分配内存。
    unsafe {
        ptr::write_unaligned(base.cast::<u32>(), effect);
        GlobalUnlock(handle);
    }
    if unsafe { SetClipboardData(format, handle) }.is_null() {
        unsafe { GlobalFree(handle) };
        return false;
    }
    true
}

unsafe fn read_files() -> Option<Files> {
    // SAFETY: 剪贴板已打开。
    if unsafe { IsClipboardFormatAvailable(CF_HDROP) } == 0 {
        return None;
    }
    // SAFETY: 剪贴板已打开。
    let handle = unsafe { GetClipboardData(CF_HDROP) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: 剪贴板内存有效，只在解锁前读取。
    let base = unsafe { GlobalLock(handle) };
    if base.is_null() {
        return None;
    }
    // SAFETY: DROPFILES 头在内存起始处。
    let drop = unsafe { ptr::read_unaligned(base.cast::<DROPFILES>()) };
    // SAFETY: pFiles 指向字符串区。
    let strings = unsafe { base.cast::<u8>().add(drop.pFiles as usize) };
    let mut paths = Vec::new();
    if drop.fWide != 0 {
        let mut offset = 0usize;
        loop {
            // SAFETY: 字符串区以双 NUL 结尾。
            let start = unsafe { strings.add(offset).cast::<u16>() };
            let mut len = 0usize;
            // SAFETY: 同上。
            while unsafe { *start.add(len) } != 0 {
                len += 1;
            }
            if len == 0 {
                break;
            }
            // SAFETY: 已量出长度。
            let slice = unsafe { std::slice::from_raw_parts(start, len) };
            paths.push(PathBuf::from(String::from_utf16_lossy(slice)));
            offset += (len + 1) * 2;
        }
    } else {
        let mut offset = 0usize;
        loop {
            // SAFETY: ANSI 字符串区以双 NUL 结尾。
            let start = unsafe { strings.add(offset) };
            let mut len = 0usize;
            while unsafe { *start.add(len) } != 0 {
                len += 1;
            }
            if len == 0 {
                break;
            }
            let slice = unsafe { std::slice::from_raw_parts(start, len) };
            paths.push(PathBuf::from(String::from_utf8_lossy(slice).into_owned()));
            offset += len + 1;
        }
    }
    // SAFETY: 读取完毕解锁。
    unsafe {
        GlobalUnlock(handle);
    }
    if paths.is_empty() {
        return None;
    }
    Some(Files {
        paths,
        mode: read_effect().unwrap_or(Mode::Copy),
    })
}

fn read_effect() -> Option<Mode> {
    let name = wide(PREFERRED_DROP_EFFECT);
    // SAFETY: name 以 NUL 结尾。
    let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    if format == 0 {
        return None;
    }
    // SAFETY: 剪贴板已打开。
    if unsafe { IsClipboardFormatAvailable(format) } == 0 {
        return None;
    }
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return None;
    }
    let base = unsafe { GlobalLock(handle) };
    if base.is_null() {
        return None;
    }
    // SAFETY: 格式内容为 4 字节 DROPEFFECT。
    let effect = unsafe { ptr::read_unaligned(base.cast::<u32>()) };
    unsafe {
        GlobalUnlock(handle);
    }
    Some(if effect & DROPEFFECT_MOVE != 0 {
        Mode::Move
    } else {
        Mode::Copy
    })
}

/// 让编译器确认 HANDLE 类型已使用；剪贴板句柄本身就是 HANDLE。
#[allow(dead_code)]
fn _handle_type(_: HANDLE) {}
