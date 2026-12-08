//! 桌面项读取、图标提取与打开/改名。只走本项目自己的 Win32 实现。

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, ReleaseDC,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGetFileInfoW,
    SHGetKnownFolderPath, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DI_NORMAL, DrawIconEx, HICON, SW_SHOWNORMAL,
};

#[derive(Debug, Clone)]
pub struct ShellItem {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub icon: Option<(u32, u32, Vec<u8>)>,
}

/// 读取当前用户的桌面文件夹路径。
pub fn desktop_dir() -> Option<PathBuf> {
    let mut raw: windows_sys::core::PWSTR = ptr::null_mut();
    // SAFETY: FOLDERID_Desktop 是常量，raw 由本函数持有并在之后释放。
    let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, 0, ptr::null_mut(), &mut raw) };
    if hr < 0 || raw.is_null() {
        return None;
    }
    let mut units = Vec::new();
    let mut i = 0;
    // SAFETY: SHGetKnownFolderPath 返回以 NUL 结尾的 CoTaskMem 字符串。
    unsafe {
        while *raw.add(i) != 0 {
            units.push(*raw.add(i));
            i += 1;
        }
        CoTaskMemFree(raw as *const c_void);
    }
    Some(PathBuf::from(String::from_utf16_lossy(&units)))
}

/// 列出桌面项，目录在前，名字不区分大小写排序。
pub fn load() -> Vec<ShellItem> {
    let Some(dir) = desktop_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut pairs: Vec<(String, bool)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.eq_ignore_ascii_case("desktop.ini") {
                return None;
            }
            let is_dir = entry.file_type().ok()?.is_dir();
            Some((name, is_dir))
        })
        .collect();
    crate::layout::sort_items(&mut pairs);
    pairs
        .into_iter()
        .map(|(name, is_dir)| {
            let path = dir.join(&name);
            let icon = icon_rgba(&path, 16);
            ShellItem {
                name,
                path,
                is_dir,
                icon,
            }
        })
        .collect()
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// 用 SHGetFileInfoW 取图标，再画进 32 位 DIB 得到 RGBA 像素。
fn icon_rgba(path: &Path, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let name = wide(path);
    let mut info = SHFILEINFOW::default();
    // SAFETY: name 以 NUL 结尾，info 是本栈上的有效结构。
    let ok = unsafe {
        SHGetFileInfoW(
            name.as_ptr(),
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON,
        )
    };
    if ok == 0 || info.hIcon.is_null() {
        return None;
    }
    let result = dib_from_icon(info.hIcon, size);
    // SAFETY: SHGetFileInfoW 返回的图标由调用方销毁。
    unsafe {
        DestroyIcon(info.hIcon);
    }
    result
}

fn dib_from_icon(icon: HICON, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: 取得屏幕 DC，随后在同一函数内释放。
    let screen = unsafe { GetDC(ptr::null_mut()) };
    if screen.is_null() {
        return None;
    }
    // SAFETY: screen 是当前有效 DC。
    let dc = unsafe { CreateCompatibleDC(screen) };
    let mut bitmap_info = BITMAPINFO::default();
    bitmap_info.bmiHeader.biSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
    bitmap_info.bmiHeader.biWidth = size as i32;
    bitmap_info.bmiHeader.biHeight = size as i32;
    bitmap_info.bmiHeader.biPlanes = 1;
    bitmap_info.bmiHeader.biBitCount = 32;
    bitmap_info.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut c_void = ptr::null_mut();
    // SAFETY: bitmap_info 与 bits 都是本栈变量，dc 有效。
    let bitmap = unsafe {
        CreateDIBSection(dc, &bitmap_info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0)
    };
    if bitmap.is_null() || bits.is_null() {
        // SAFETY: dc 有效，bitmap 可能为空，DeleteObject 接受空句柄。
        unsafe {
            DeleteDC(dc);
            ReleaseDC(ptr::null_mut(), screen);
        }
        return None;
    }
    // SAFETY: bitmap 已选入 dc，icon 有效。
    unsafe {
        let old = windows_sys::Win32::Graphics::Gdi::SelectObject(dc, bitmap);
        DrawIconEx(dc, 0, 0, icon, size as i32, size as i32, 0, ptr::null_mut(), DI_NORMAL);
        let len = (size as usize) * (size as usize) * 4;
        let bgra = std::slice::from_raw_parts(bits.cast::<u8>(), len);
        let mut rgba = Vec::with_capacity(len);
        for pixel in bgra.chunks_exact(4) {
            rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
        windows_sys::Win32::Graphics::Gdi::SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(ptr::null_mut(), screen);
        Some((size, size, rgba))
    }
}

/// 用 Windows 默认程序打开一项；文件夹交给资源管理器。
pub fn open(item: &ShellItem, hwnd: HWND) {
    let file = wide(&item.path);
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    // SAFETY: 字符串都以 NUL 结尾，hwnd 可为桌面窗口。
    unsafe {
        ShellExecuteW(
            hwnd,
            verb.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// 把拖入桌面的文件复制进桌面目录；同名时追加序号。
pub fn drop_files(paths: &[PathBuf]) -> std::io::Result<Vec<PathBuf>> {
    let Some(dir) = desktop_dir() else {
        return Ok(Vec::new());
    };
    let mut copied = Vec::new();
    for path in paths.iter().filter(|path| path.is_file()) {
        let name = path.file_name().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "拖入项没有文件名")
        })?;
        let target = unique_path(&dir.join(name));
        std::fs::copy(path, &target)?;
        copied.push(target);
    }
    Ok(copied)
}

fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().map(|ext| ext.to_string_lossy().into_owned());
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    for number in 2..1000 {
        let name = match &extension {
            Some(ext) => format!("{stem} ({number}).{ext}"),
            None => format!("{stem} ({number})"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

/// 重命名一项。默认只读开关由调用方检查。
pub fn rename(item: &ShellItem, new_name: &str) -> std::io::Result<()> {
    let parent = item.path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "桌面项没有父目录")
    })?;
    std::fs::rename(&item.path, parent.join(new_name))
}

/// 保留 HANDLE 导入，便于以后加入目录句柄监视；当前桌面读取不需要它。
#[allow(dead_code)]
fn _handle_type(_: HANDLE) {}
