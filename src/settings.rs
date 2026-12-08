//! 独立配置：默认关闭桌面接管与写操作，可用环境变量或配置文件显式打开。

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// 桌面接管开关，默认关闭。
    pub takeover: bool,
    /// 改名、删除、新建等写操作开关，默认关闭。
    pub write: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            takeover: false,
            write: false,
        }
    }
}

impl Settings {
    /// 配置目录只属于本项目，不读写其他程序的设置。
    pub fn config_dir() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("cpui-desktop"))
    }

    pub fn load() -> Self {
        let mut settings = Self::default();
        if let Some(path) = Self::config_dir().map(|dir| dir.join("settings.txt"))
            && let Ok(text) = std::fs::read_to_string(path)
        {
            for line in text.lines() {
                let line = line.trim();
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let enabled = value.trim().eq_ignore_ascii_case("true");
                match key.trim() {
                    "takeover" => settings.takeover = enabled,
                    "write" => settings.write = enabled,
                    _ => {}
                }
            }
        }
        if std::env::var_os("CPUIDESKTOP_TAKEOVER").is_some() {
            settings.takeover = true;
        }
        if std::env::var_os("CPUIDESKTOP_ENABLE_WRITE").is_some() {
            settings.write = true;
        }
        settings
    }
}
