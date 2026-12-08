//! 系统壁纸读取与变化跟随：只读当前用户的桌面壁纸设置，不写注册表。

#![allow(unsafe_code)]

use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use cpui::{Bitmap, Waker};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RRF_RT_REG_SZ, RegCloseKey,
    RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

const DESKTOP_KEY: &str = "Control Panel\\Desktop";

/// 壁纸变化标志；界面取走后重新读取壁纸。
pub struct Watch {
    changed: Arc<AtomicBool>,
}

impl Watch {
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

/// 读取当前壁纸并解码为 RGBA；无法读取或解码时返回 None，界面改用纯色底。
pub fn load() -> Option<Bitmap> {
    if let Some(path) = wallpaper_path()
        && let Some(bitmap) = read_bitmap(&path)
    {
        return Some(bitmap);
    }
    let transcoded = std::env::var_os("APPDATA").map(|root| {
        PathBuf::from(root).join("Microsoft\\Windows\\Themes\\TranscodedWallpaper")
    })?;
    read_bitmap(&transcoded)
}

fn read_bitmap(path: &std::path::Path) -> Option<Bitmap> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Bitmap::from_jpeg(&bytes).ok();
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Bitmap::from_png(&bytes).ok();
    }
    Bitmap::from_jpeg(&bytes)
        .ok()
        .or_else(|| Bitmap::from_png(&bytes).ok())
}

/// `HKCU\\Control Panel\\Desktop` 的 Wallpaper 值。
fn wallpaper_path() -> Option<PathBuf> {
    let key = wide(DESKTOP_KEY);
    let value = wide("Wallpaper");
    let mut buffer = [0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: 键名与值名以 NUL 结尾；缓冲区由本栈持有，size 与容量一致。
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS || size < 2 {
        return None;
    }
    let len = (size as usize / 2).min(buffer.len());
    let text: String = buffer[..len]
        .iter()
        .take_while(|unit| **unit != 0)
        .filter_map(|unit| char::from_u32(u32::from(*unit)))
        .collect();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// 监视 Wallpaper 值；事件通知在后台线程里等待，变化后唤醒界面。
pub fn watch(waker: Waker, stop: Arc<AtomicBool>) -> Option<Watch> {
    let key = wide(DESKTOP_KEY);
    let mut opened: HKEY = ptr::null_mut();
    // SAFETY: 键名以 NUL 结尾，opened 是本栈变量。
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_NOTIFY, &mut opened) };
    if status != ERROR_SUCCESS {
        return None;
    }
    // SAFETY: 匿名、手动复位事件，无名字；句柄在监视线程结束时关闭。
    let event: HANDLE = unsafe { CreateEventW(ptr::null_mut(), 0, 0, ptr::null()) };
    if event.is_null() {
        // SAFETY: opened 由本函数打开且不再使用。
        unsafe {
            RegCloseKey(opened);
        }
        return None;
    }
    let changed = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&changed);
    let raw_key = opened as usize;
    let raw_event = event as usize;
    thread::spawn(move || watch_loop(raw_key as HKEY, raw_event as HANDLE, signal, waker, stop));
    Some(Watch { changed })
}

fn watch_loop(
    key: HKEY,
    event: HANDLE,
    changed: Arc<AtomicBool>,
    waker: Waker,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) {
        // SAFETY: key 与 event 由本线程持有；异步通知写事件，不读写其他内存。
        let status = unsafe { RegNotifyChangeKeyValue(key, 0, REG_NOTIFY_CHANGE_LAST_SET, event, 1) };
        if status != ERROR_SUCCESS {
            break;
        }
        // SAFETY: event 是有效句柄；只等待 250ms，便于检查退出标志。
        let wait = unsafe { WaitForSingleObject(event, 250) };
        if wait == WAIT_OBJECT_0 {
            // SAFETY: event 是本线程创建的手动复位事件。
            unsafe {
                ResetEvent(event);
            }
            changed.store(true, Ordering::Release);
            waker.wake();
            // 主题切换会连续写多个值，合并后再重新挂通知。
            thread::sleep(Duration::from_millis(200));
        }
    }
    // SAFETY: key 与 event 由本线程独占，循环结束后不再使用。
    unsafe {
        RegCloseKey(key);
        CloseHandle(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_png_wallpaper_file() {
        // 1 × 1 opaque red PNG。
        const RED: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0xc9, 0xfe, 0x92,
            0xef, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        let path = std::env::temp_dir().join(format!(
            "cpui-desktop-wallpaper-{}.png",
            std::process::id()
        ));
        std::fs::write(&path, RED).unwrap();
        let bitmap = read_bitmap(&path).expect("png decodes");
        let _ = std::fs::remove_file(&path);
        assert_eq!(bitmap.size(), (1, 1));
    }
}