//! 单实例：按当前会话的用户名命名互斥体，只放行第一个副本。

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, HANDLE, GetLastError};
use windows_sys::Win32::System::Threading::CreateMutexW;

static mut MUTEX: HANDLE = ptr::null_mut();

/// 返回 true 表示本进程是唯一实例。
pub fn acquire() -> bool {
    let user = std::env::var_os("USERNAME").unwrap_or_else(|| OsString::from("unknown"));
    let mut name: Vec<u16> = "Local\\cpui-desktop-".encode_utf16().collect();
    name.extend(user.encode_wide());
    name.push(0);
    // SAFETY: 名字以 NUL 结尾；句柄保存在静态变量中，进程存活期间不关闭。
    let handle = unsafe { CreateMutexW(ptr::null_mut(), 1, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: 本函数启动时只调用一次，写入静态句柄。
    unsafe {
        MUTEX = handle;
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}
