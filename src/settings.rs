//! 运行期设置：桌面接管、写操作、图标大小档位与排序。
//!
//! 全部保存在内存里，不读写任何配置文件；默认开启桌面接管与写操作。

/// 列表视图的三档大小，与文件管理器列表模式的观感对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconSize {
    /// 小：16px 图标、22px 行高、2px 行距、12px 字号。
    Small,
    /// 中（默认）：24px 图标、30px 行高、2px 行距、13px 字号。
    #[default]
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// 桌面接管开关，默认开启。
    pub takeover: bool,
    /// 改名、删除、新建等写操作开关，默认开启。
    pub write: bool,
    /// 列表图标大小档位，默认「中」。
    pub icon_size: IconSize,
    /// 桌面项排序依据，默认按名称。
    pub sort: SortKey,
    /// 排序方向，默认升序。
    pub descending: bool,
    /// 是否显示隐藏文件，默认关闭。
    pub show_hidden: bool,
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

impl Default for Settings {
    fn default() -> Self {
        Self {
            takeover: true,
            write: true,
            icon_size: IconSize::Medium,
            sort: SortKey::Name,
            descending: false,
            show_hidden: false,
        }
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
        assert_eq!(IconSize::default(), IconSize::Medium);
    }

    #[test]
    fn defaults_are_sorted_and_writable() {
        let settings = Settings::default();
        assert!(settings.takeover);
        assert!(settings.write);
        assert_eq!(settings.icon_size, IconSize::Medium);
        assert_eq!(settings.sort, SortKey::Name);
        assert!(!settings.descending);
        assert!(!settings.show_hidden);
    }
}
