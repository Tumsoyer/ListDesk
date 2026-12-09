//! 系统壁纸读取与变化跟随：只读当前用户的桌面壁纸设置，不写注册表。

#![allow(unsafe_code)]

use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use cpui::{Bitmap, Waker};
use windows::Win32::Graphics::GdiPlus::{
    BitmapData, GdipBitmapLockBits, GdipBitmapUnlockBits, GdipCreateBitmapFromFile,
    GdipCreateBitmapFromScan0, GdipDeleteGraphics, GdipDisposeImage, GdipDrawImageRectI,
    GdipGetImageGraphicsContext, GdipGetImageHeight, GdipGetImageWidth, GdipSetInterpolationMode,
    GdipSetPixelOffsetMode, GdiplusStartup, GdiplusStartupInput, GpBitmap, GpGraphics, GpImage,
    ImageLockModeRead, InterpolationModeHighQualityBilinear, PixelOffsetModeHighQuality, Rect,
    Status,
};
use windows::core::PCWSTR;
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
///
/// `target` 是壁纸将绘制的物理像素尺寸。CPUI 遇到「绘制尺寸小于位图尺寸」的图像时，
/// 会额外生成并常驻一份缩放到绘制尺寸的副本（4K 原图约 32MB），缩放后原图与副本同时
/// 留在内存里。这里在解码阶段就按目标尺寸缩放，CPUI 便不会再建副本，画质与它自己的
/// 平均缩放同级，内存省下一份整图。壁纸比目标还小时保持原尺寸，由 CPUI 放大绘制。
pub fn load(target: Option<(u32, u32)>) -> Option<Bitmap> {
    if let Some(path) = wallpaper_path()
        && let Some(bitmap) = read_bitmap(&path, target)
    {
        return Some(bitmap);
    }
    let transcoded = std::env::var_os("APPDATA").map(|root| {
        PathBuf::from(root).join("Microsoft\\Windows\\Themes\\TranscodedWallpaper")
    })?;
    read_bitmap(&transcoded, target)
}

fn read_bitmap(path: &std::path::Path, target: Option<(u32, u32)>) -> Option<Bitmap> {
    if let Some(bitmap) = gdi_plus_bitmap(path, target) {
        return Some(bitmap);
    }
    // GDI+ 不可用时退回 CPUI 自带解码，保持旧行为（原图常驻，CPUI 再建缩小副本）。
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

static GDIPLUS: std::sync::Once = std::sync::Once::new();

/// GDI+ 只在进程内启动一次；仅用于把壁纸解码成目标尺寸的位图。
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

/// GDI+ 的 32 位 ARGB 像素格式（PixelFormat32bppARGB）。
const PIXEL_FORMAT_ARGB: i32 = 0x0026_200A;

/// 用 GDI+ 解码壁纸，并直接绘制成不超过 `target` 的位图；任何一步失败都返回 None。
fn gdi_plus_bitmap(path: &std::path::Path, target: Option<(u32, u32)>) -> Option<Bitmap> {
    ensure_gdiplus();
    let mut wide_path: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    wide_path.push(0);
    let mut source: *mut GpBitmap = std::ptr::null_mut();
    // SAFETY: 路径以 NUL 结尾；source 由本函数接收并在结束时释放。
    if unsafe {
        GdipCreateBitmapFromFile(PCWSTR::from_raw(wide_path.as_ptr()), &mut source)
    } != Status(0)
        || source.is_null()
    {
        return None;
    }
    let image: *mut GpImage = source.cast();
    let (mut width, mut height) = (0u32, 0u32);
    // SAFETY: source 是有效 GDI+ 位图，两个宽度高度变量在本栈上。
    unsafe {
        let _ = GdipGetImageWidth(image, &mut width);
        let _ = GdipGetImageHeight(image, &mut height);
    }
    if width == 0 || height == 0 {
        // SAFETY: source 不再使用。
        unsafe {
            let _ = GdipDisposeImage(image);
        }
        return None;
    }
    // 只缩小不放：目标比原图大时保留原尺寸，交给 CPUI 放大绘制。
    if let Some((target_width, target_height)) = target {
        width = width.min(target_width.max(1));
        height = height.min(target_height.max(1));
    }
    // SAFETY: 目标尺寸已约束为正值；source 由 scaled_bitmap 负责释放。
    unsafe { scaled_bitmap(source, width, height) }
}

/// 把 `source` 绘制成 `width × height` 的 ARGB 位图并取出 RGBA 像素；结束时释放 `source`。
///
/// # Safety
///
/// `source` 必须是本函数独占的有效 GDI+ 位图指针。
unsafe fn scaled_bitmap(source: *mut GpBitmap, width: u32, height: u32) -> Option<Bitmap> {
    let mut target: *mut GpBitmap = std::ptr::null_mut();
    // SAFETY: 尺寸为正；scan0 传 None 表示由 GDI+ 分配像素缓冲区。
    if unsafe {
        GdipCreateBitmapFromScan0(
            width as i32,
            height as i32,
            0,
            PIXEL_FORMAT_ARGB,
            None,
            &mut target,
        )
    } != Status(0)
        || target.is_null()
    {
        // SAFETY: source 由调用方创建，本函数负责释放。
        unsafe {
            let _ = GdipDisposeImage(source.cast());
        }
        return None;
    }
    let mut graphics: *mut GpGraphics = std::ptr::null_mut();
    // SAFETY: target 有效，graphics 是本栈变量。
    if unsafe { GdipGetImageGraphicsContext(target.cast(), &mut graphics) } != Status(0) {
        // SAFETY: 两个位图都不再使用。
        unsafe {
            let _ = GdipDisposeImage(target.cast());
            let _ = GdipDisposeImage(source.cast());
        }
        return None;
    }
    // SAFETY: graphics 属于 target；把源图铺满目标位图，缩小采样与 CPUI 的平均缩放同级。
    unsafe {
        let _ = GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBilinear);
        let _ = GdipSetPixelOffsetMode(graphics, PixelOffsetModeHighQuality);
        let _ = GdipDrawImageRectI(graphics, source.cast(), 0, 0, width as i32, height as i32);
        let _ = GdipDeleteGraphics(graphics);
        let _ = GdipDisposeImage(source.cast());
    }
    unsafe {
        let pixels = lock_rgba(target, width, height);
        let _ = GdipDisposeImage(target.cast());
        pixels
    }
}

/// 锁定位图像素并转成 RGBA；壁纸是背景，Alpha 一律按不透明处理。
///
/// # Safety
///
/// `bitmap` 必须是有效、本函数独占的 32 位 ARGB GDI+ 位图指针。
unsafe fn lock_rgba(bitmap: *mut GpBitmap, width: u32, height: u32) -> Option<Bitmap> {
    let rect = Rect {
        X: 0,
        Y: 0,
        Width: width as i32,
        Height: height as i32,
    };
    let mut data = BitmapData::default();
    // SAFETY: rect 与位图像素范围一致，data 由本函数接收。
    if unsafe {
        GdipBitmapLockBits(
            bitmap,
            &rect,
            ImageLockModeRead.0 as u32,
            PIXEL_FORMAT_ARGB,
            &mut data,
        )
    } != Status(0)
    {
        return None;
    }
    let row_bytes = width as usize * 4;
    let stride = data.Stride as isize;
    let step = stride.abs();
    let mut rgba = vec![0u8; row_bytes * height as usize];
    if !data.Scan0.is_null() && step >= row_bytes as isize {
        for row in 0..height as usize {
            // 自下而上存储的位图 Stride 为负，内存首行对应图像末行。
            let line_index = if stride >= 0 {
                row
            } else {
                height as usize - 1 - row
            };
            let offset = line_index as isize * step;
            // SAFETY: Scan0 指向锁定的像素区，行 offset 落在本帧缓冲区范围内。
            let line = unsafe {
                std::slice::from_raw_parts((data.Scan0 as *const u8).offset(offset), row_bytes)
            };
            let out = &mut rgba[row * row_bytes..(row + 1) * row_bytes];
            // GDI+ 是 BGRA，CPUI 要 RGBA。
            for (src, dst) in line.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 0xFF;
            }
        }
    }
    // SAFETY: data 来自上面的 LockBits。
    unsafe {
        let _ = GdipBitmapUnlockBits(bitmap, &mut data);
    }
    Bitmap::from_rgba(width, height, rgba)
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
        let bitmap = read_bitmap(&path, None).expect("png decodes");
        let _ = std::fs::remove_file(&path);
        assert_eq!(bitmap.size(), (1, 1));
    }
}