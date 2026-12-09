//! 开机启动开关：只操作当前用户的 `HKCU\...\Run` 项，不写配置文件、不动系统级位置。
//!
//! 勾选状态以 Run 项为准，并尊重 Windows「启动应用」设置里的禁用标记：
//! 用户在系统设置里关掉后，托盘菜单不会误显示为已启用。

#![allow(unsafe_code)]

use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY, REG_SZ,
    REG_OPTION_NON_VOLATILE, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteValueW, RegGetValueW, RegSetValueExW,
};

/// 当前用户的自启项。
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Windows 记录自启项启用/禁用的位置，值名与 Run 项一致。
const APPROVED_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
/// 注册表值名，同时是任务管理器「启动应用」里显示的名称。
const VALUE_NAME: &str = "ListDesk";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// 生成 Run 项的命令：始终用引号包裹绝对路径，含空格的目录也能正确启动。
fn command_line(exe: &Path) -> String {
    let path = exe.to_string_lossy();
    format!("\"{}\"", path.trim_matches('"'))
}

/// Windows 的启用标记是 12 字节，首字节 2 为启用、3 为禁用；缺项视为启用。
fn approved_enabled(bytes: &[u8]) -> bool {
    !matches!(bytes.first(), Some(&3))
}

/// 读取当前是否会在登录时启动。
pub fn is_enabled() -> bool {
    let value = wide(VALUE_NAME);
    // SAFETY: 键名与值名以 NUL 结尾；缓冲区由本栈持有，size 与容量一致。
    let present = unsafe {
        let mut buffer = [0u16; 2048];
        let mut size = (buffer.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            wide(RUN_KEY).as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        );
        status == ERROR_SUCCESS
    };
    if !present {
        return false;
    }
    approved_enabled(&approval_bytes())
}

/// 读取 Windows 对该自启项的启用标记；没有记录时返回空切片（按启用处理）。
fn approval_bytes() -> Vec<u8> {
    let mut buffer = [0u8; 12];
    let mut size = buffer.len() as u32;
    // SAFETY: 键名与值名以 NUL 结尾；缓冲区由本栈持有，size 与容量一致。
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(APPROVED_KEY).as_ptr(),
            wide(VALUE_NAME).as_ptr(),
            RRF_RT_REG_BINARY,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status == ERROR_SUCCESS {
        buffer[..(size as usize).min(buffer.len())].to_vec()
    } else {
        Vec::new()
    }
}

/// 写入或删除自启项；Run 键可能根本不存在（没有任何自启项时），所以写入时用创建语义。
pub fn set_enabled(enabled: bool) -> bool {
    let key = wide(RUN_KEY);
    let mut handle: HKEY = ptr::null_mut();
    // SAFETY: 键名以 NUL 结尾；handle 与本栈上的 disposition 只由系统写入。
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            ptr::null(),
            &mut handle,
            ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    let value = wide(VALUE_NAME);
    // SAFETY: handle 由本函数打开；值名以 NUL 结尾，数据在函数返回前有效。
    let result = unsafe {
        let result = if enabled {
            match std::env::current_exe() {
                Ok(exe) => {
                    let data = wide(&command_line(&exe));
                    let bytes = data.len() * 2;
                    RegSetValueExW(
                        handle,
                        value.as_ptr(),
                        0,
                        REG_SZ,
                        data.as_ptr().cast(),
                        bytes as u32,
                    )
                }
                Err(_) => 1,
            }
        } else {
            let result = RegDeleteValueW(handle, value.as_ptr());
            // 值本来就不存在，视作已关闭。
            if result == ERROR_FILE_NOT_FOUND {
                ERROR_SUCCESS
            } else {
                result
            }
        };
        RegCloseKey(handle);
        result
    };
    if result != ERROR_SUCCESS || !enabled {
        return result == ERROR_SUCCESS;
    }
    // 用户在 Windows 设置里禁用过这一项时，重新勾选要一并解除禁用标记。
    clear_disabled_approval();
    true
}

/// 把启动应用设置里的禁用标记改回启用；没有记录时无需操作。
fn clear_disabled_approval() {
    if approved_enabled(&approval_bytes()) {
        return;
    }
    let key = wide(APPROVED_KEY);
    let mut handle: HKEY = ptr::null_mut();
    // SAFETY: 键名以 NUL 结尾；handle 与本栈上的 disposition 只由系统写入。
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            ptr::null(),
            &mut handle,
            ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return;
    }
    // 首字节 2 表示启用，其余 11 字节沿用系统写入的保留值。
    let data = [2u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    // SAFETY: handle 有效；值名与数据在函数返回前有效。
    unsafe {
        RegSetValueExW(
            handle,
            wide(VALUE_NAME).as_ptr(),
            0,
            REG_BINARY,
            data.as_ptr(),
            data.len() as u32,
        );
        RegCloseKey(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn command_line_quotes_paths_with_spaces() {
        let path = PathBuf::from("C:\\Users\\Some One\\ListDesk.exe");
        assert_eq!(command_line(&path), "\"C:\\Users\\Some One\\ListDesk.exe\"");
    }

    #[test]
    fn command_line_does_not_double_existing_quotes() {
        let path = PathBuf::from("\"D:\\ListDesk.exe\"");
        assert_eq!(command_line(&path), "\"D:\\ListDesk.exe\"");
    }

    #[test]
    fn approval_state_follows_windows_flag() {
        assert!(approved_enabled(&[]));
        assert!(approved_enabled(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!approved_enabled(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    }
}
