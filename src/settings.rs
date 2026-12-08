//! 独立配置：桌面接管、写操作与图标大小档位。
//!
//! 默认开启桌面接管与写操作；首次运行自动生成 settings.txt，所有开关都能在界面里切换。

use std::path::PathBuf;

/// 列表视图的三档大小，与文件管理器列表模式的观感对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconSize {
    /// 小（默认）：16px 图标、22px 行高、2px 行距、12px 字号。
    #[default]
    Small,
    /// 中：24px 图标、30px 行高、2px 行距、13px 字号。
    Medium,
    /// 大：32px 图标、40px 行高、3px 行距、15px 字号。
    Large,
}

impl IconSize {
    pub fn icon_px(self) -> u32 {
        match self {
            Self::Small => 16,
            Self::Medium => 24,
            Self::Large => 32,
        }
    }

    pub fn row_height(self) -> f32 {
        match self {
            Self::Small => 22.0,
            Self::Medium => 30.0,
            Self::Large => 40.0,
        }
    }

    pub fn row_gap(self) -> f32 {
        match self {
            Self::Small => 2.0,
            Self::Medium => 2.0,
            Self::Large => 3.0,
        }
    }

    pub fn font_px(self) -> f32 {
        match self {
            Self::Small => 12.0,
            Self::Medium => 13.0,
            Self::Large => 15.0,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "small" => Some(Self::Small),
            "medium" => Some(Self::Medium),
            "large" => Some(Self::Large),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// 桌面接管开关，默认开启。
    pub takeover: bool,
    /// 改名、删除、新建等写操作开关，默认开启。
    pub write: bool,
    /// 列表图标大小档位，默认「小」。
    pub icon_size: IconSize,
    /// 桌面项排序依据，默认按名称。
    pub sort: SortKey,
    /// 排序方向，默认升序。
    pub descending: bool,
}

/// 桌面项排序依据；文件夹始终排在文件前面。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Kind,
    Modified,
}

impl SortKey {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Size => "size",
            Self::Kind => "type",
            Self::Modified => "date",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "name" => Some(Self::Name),
            "size" => Some(Self::Size),
            "type" | "kind" => Some(Self::Kind),
            "date" | "modified" => Some(Self::Modified),
            _ => None,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            takeover: true,
            write: true,
            icon_size: IconSize::Small,
            sort: SortKey::Name,
            descending: false,
        }
    }
}

impl Settings {
    /// 配置目录只属于本项目，不读写其他程序的设置。
    pub fn config_dir() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("cpui-desktop"))
    }

    fn config_path() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join("settings.txt"))
    }

    pub fn load() -> Self {
        let mut settings = Self::default();
        let mut loaded = false;
        if let Some(path) = Self::config_path()
            && let Ok(text) = std::fs::read_to_string(path)
        {
            loaded = true;
            for line in text.lines() {
                let line = line.trim();
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let value = value.trim();
                let enabled = value.eq_ignore_ascii_case("true");
                match key.trim() {
                    "takeover" => settings.takeover = enabled,
                    "write" => settings.write = enabled,
                    "icons" => {
                        if let Some(size) = IconSize::parse(value) {
                            settings.icon_size = size;
                        }
                    }
                    "sort" => {
                        if let Some(sort) = SortKey::parse(value) {
                            settings.sort = sort;
                        }
                    }
                    "order" => settings.descending = value.eq_ignore_ascii_case("desc"),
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
        if !loaded {
            // 首次运行直接生成配置文件，用户不需要手工创建或编辑。
            let _ = settings.save();
        }
        settings
    }

    /// 保存开关与图标大小；切换档位后写回，重启仍保持。
    pub fn save(&self) -> std::io::Result<()> {
        let Some(dir) = Self::config_dir() else {
            return Ok(());
        };
        std::fs::create_dir_all(&dir)?;
        let text = format!(
            "takeover={}\nwrite={}\nicons={}\nsort={}\norder={}\n",
            self.takeover,
            self.write,
            self.icon_size.as_str(),
            self.sort.as_str(),
            if self.descending { "desc" } else { "asc" }
        );
        std::fs::write(dir.join("settings.txt"), text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_match_the_three_size_table() {
        assert_eq!(
            (
                IconSize::Small.icon_px(),
                IconSize::Small.row_height(),
                IconSize::Small.row_gap(),
                IconSize::Small.font_px()
            ),
            (16, 22.0, 2.0, 12.0)
        );
        assert_eq!(
            (
                IconSize::Medium.icon_px(),
                IconSize::Medium.row_height(),
                IconSize::Medium.row_gap(),
                IconSize::Medium.font_px()
            ),
            (24, 30.0, 2.0, 13.0)
        );
        assert_eq!(
            (
                IconSize::Large.icon_px(),
                IconSize::Large.row_height(),
                IconSize::Large.row_gap(),
                IconSize::Large.font_px()
            ),
            (32, 40.0, 3.0, 15.0)
        );
        assert_eq!(IconSize::default(), IconSize::Small);
    }

    #[test]
    fn icon_size_names_round_trip() {
        for size in [IconSize::Small, IconSize::Medium, IconSize::Large] {
            assert_eq!(IconSize::parse(size.as_str()), Some(size));
        }
        assert_eq!(IconSize::parse("LARGE"), Some(IconSize::Large));
        assert_eq!(IconSize::parse("huge"), None);
    }

    #[test]
    fn sort_keys_round_trip() {
        for key in [SortKey::Name, SortKey::Size, SortKey::Kind, SortKey::Modified] {
            assert_eq!(SortKey::parse(key.as_str()), Some(key));
        }
        assert_eq!(SortKey::parse("modified"), Some(SortKey::Modified));
        assert_eq!(SortKey::parse("unknown"), None);
        assert_eq!(Settings::default().sort, SortKey::Name);
        assert!(!Settings::default().descending);
    }
}
