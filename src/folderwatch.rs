//! 桌面文件夹监视：只在桌面目录发生变化时唤醒界面刷新，不做全盘监视。

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use cpui::Waker;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};

/// 变化标志与退出标志由界面和后台线程共享。
pub struct Watch {
    changed: Arc<AtomicBool>,
}

impl Watch {
    /// 取走「桌面有变化」标志；返回 true 时界面应重新读取桌面项。
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

/// 开始监视桌面目录；目录无法打开时返回 None，界面仍可手动刷新。
pub fn start(dir: &Path, waker: Waker, stop: Arc<AtomicBool>) -> Option<Watch> {
    let path = dir.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    // SAFETY: 路径以 NUL 结尾；共享模式允许 Explorer 等程序同时访问目录。
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let changed = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&changed);
    let raw = handle as usize;
    thread::spawn(move || watch_loop(raw as HANDLE, signal, waker, stop));
    Some(Watch { changed })
}

fn watch_loop(handle: HANDLE, changed: Arc<AtomicBool>, waker: Waker, stop: Arc<AtomicBool>) {
    let filters = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_CREATION;
    let mut buffer = vec![0u8; 16 * 1024];
    while !stop.load(Ordering::Acquire) {
        let mut returned = 0u32;
        // SAFETY: handle 由本线程持有；缓冲区与返回长度都是本栈有效内存。
        let ok = unsafe {
            ReadDirectoryChangesW(
                handle,
                buffer.as_mut_ptr().cast::<c_void>(),
                buffer.len() as u32,
                0,
                filters,
                &mut returned,
                ptr::null_mut(),
                None,
            )
        };
        if ok == 0 {
            break;
        }
        if returned > 0 {
            changed.store(true, Ordering::Release);
            waker.wake();
            // 一次建多个文件会连发多条通知，短暂合并后再读取下一批。
            thread::sleep(Duration::from_millis(120));
        }
    }
    // SAFETY: handle 由本线程独占，循环结束后不再使用。
    unsafe {
        CloseHandle(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_a_new_file_in_the_watched_directory() {
        let dir = std::env::temp_dir().join(format!("cpui-desktop-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let watch = start(&dir, Waker::new(|| {}), Arc::clone(&stop)).expect("watch starts");
        std::fs::write(dir.join("new.txt"), b"x").unwrap();
        let mut seen = false;
        for _ in 0..50 {
            if watch.take_changed() {
                seen = true;
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        stop.store(true, Ordering::Release);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(seen, "目录新文件应触发变化标志");
    }
}
