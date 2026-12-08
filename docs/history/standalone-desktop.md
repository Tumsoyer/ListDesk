# 独立桌面版（rustyfiles-desktop）

> 产品视角（战略意义、使用方式、界面细节）见 [`standalone-desktop-product.md`](standalone-desktop-product.md)；
> 开发视角（代码如何实现）见 [`standalone-desktop-implementation.md`](standalone-desktop-implementation.md)。
> 本文是桌面层的设计与实现说明：它是什么、包含哪些能力、代码怎么组织、如何编译运行与验收。

> **两个分支共用同一套桌面**：设置 `desktop_without_dock`（默认关闭）打开后由 `rustyfiles.exe`
> 托管桌面，这是 `desktop-without-dock` 分支的形态；`rustyfiles-desktop.exe`、`--standalone-desktop`、
> 私有配置目录与独立便携包属于 `standalone-desktop` 分支。桌面视图、列表视图、样式与行为两边完全共用。

本文档描述仓库中**已经落地**的方案。所有路径相对于仓库根目录。Rust 1.100.1（满足 1.95+）、Windows + VS Build Tools C++ 工作负载为目标环境。

同一份桌面有两种宿主：独立进程 `rustyfiles-desktop.exe`，以及主程序 `rustyfiles.exe` 自己（设置页「Masaüstü」的「Masaüstünü Dock olmadan çiz」，默认关闭）。两者共用 `shell/desktop/host.rs` 的 cover 窗口托管、壁纸跟随、层级校正与窗口存活判断；差别只在入口、配置目录，以及主程序模式下 dock 不与桌面并存。

---

## 0. 定位与几个刻意的设计取舍

1. **复用而不是复制**。桌面渲染的核心（`rf-core/src/desktop/`、`rf-app/src/shell/desktop/`）是与后台服务解耦的模型层，列表视图、紧凑布局都直接建在这两层里，`--desktop-preview` 与独立程序共用同一套代码。
2. **`WINDOWS_11` 保持实测值**。`Spacing::WINDOWS_11 = {icon:48,x:75,y:99}` 是“从 Explorer 导入图标位置时用来比对”的常量，桌面层用独立的 `Spacing::COMPACT = {icon:40,x:54,y:62}`，由 `--compact` 开启，且在 `rustyfiles-desktop` 中默认开启。这样桌面布局与原版互不影响。
3. **配置目录有完整的基础设施**。`settings::app_dir/local_data_dir`、`rf-dialog`、`rf-shellguard`、`single_instance::names_for` 都读取 `RUSTYFILES_CONFIG_DIR`，IPC 互斥体/管道名已经对该变量做哈希。独立程序只需用 `--config-dir` 指向自己的目录。
4. **形态是“独立进程 + 入口裁剪”**，不是物理上独立的 crate：`rustyfiles-desktop.exe` 仍由 `rf-app` 编译，因此仍链接那些 crate；但运行路径上不会调用安装器、更新检查、dock、搜索、索引、状态中心弹窗、IPC 监听。第 6 节给出“真正最小 crate”的做法。
5. **磁盘监视的边界**：桌面只监视自己那一个文件夹的 `ReadDirectoryChangesW`（`DesktopItems::start`），保证新建/删除文件后桌面更新；**没有**全局名称索引、USN Journal、搜索线程、后台扫描。若要连这个监视也不要，见第 6.3 节。
6. **只做桌面这一层，不碰全机器范围的东西**：不注册全局热键、不建托盘图标、不接管别的程序打开的资源管理器窗口——这些都属于主程序。壁纸、文件夹监视、cover 层级这类桌面自身的事则由独立入口自己负责。
7. **宿主代码只有一份**。cover 窗口、壁纸跟随、层级校正、窗口是否还开着，都在 `shell/desktop/host.rs`。`standalone.rs` 是独立进程的入口，主程序在正常启动路径里调用 `host::start`（`lib.rs`）。主程序画桌面时不启动 dock（`dock::control::wanted()` 为 `dock_enabled && !desktop_without_dock`），因为两者都会在 Explorer 的桌面上再画一层。

---

## 1. 模块与文件

### 新增

| 文件 | 职责 |
|---|---|
| `crates/rf-app/src/bin/rustyfiles-desktop.rs` | 独立二进制入口，只调用 `rf_app::standalone::main()`；带 `windows_subsystem = "windows"`，无控制台。 |
| `crates/rf-app/src/standalone.rs` | 独立运行时入口：参数解析、`--config-dir`/环境变量/默认目录优先级、设置 `RUSTYFILES_CONFIG_DIR`、只初始化 GPUI/Settings/进度汇/键位，然后交给 `shell/desktop/host.rs` 打开 cover 桌面窗口；`--all-monitors` 可一次铺满所有屏幕。 |
| `crates/rf-app/src/shell/desktop/host.rs` | 桌面宿主：每台显示器一个 cover 窗口（`open_all` / `open_monitor`）、壁纸跟随（`follow_wallpaper`）、层级校正（`keep_the_windows_in_place`）、布局文件是否已有视图（`layout_has_view_mode`），以及主程序自己画桌面时的开关与生命周期（`wanted` / `start` / `sync` / `windows_open` / `is_drawing`）。 |
| `crates/rf-app/src/shell/desktop/list_view.rs` | 列表视图的纯布局算法（`Metrics`、`RowGeom`、`layout()`、`max_scroll()`）与单元测试：一列排满转右一列、列宽=本列最长文件名、三档尺寸、横向滚动。 |
| `tests/standalone_config_dir.rs` | 守住“配置目录绝不落到上游 `%APPDATA%\rustyfiles`”的集成测试。 |

### 修改

| 文件 | 职责 |
|---|---|
| `crates/rf-app/Cargo.toml` | `[[bin]] name = "rustyfiles-desktop"`。 |
| `crates/rf-app/src/lib.rs` | `pub mod standalone`；`main()` 最前面识别 `--standalone-desktop` 并提前返回，**先于** `wait_for_the_old_one()`、`installer::startup()`、注册修复、dock、索引；日志统一走 `logfile::install()`。 |
| `crates/rf-app/src/logfile.rs` | 日志落盘 `Tee` + 已知 gpui 窗口生命周期噪音的过滤 `Quiet`；`install()` 供主程序与独立版共用。 |
| `crates/rf-app/src/background.rs` | `machine_wide_side_effects_allowed()`：托盘与资源管理器接管只在主程序启用。 |
| `crates/rf-app/src/quick_search.rs` | `disable_hotkey()`：独立版不持有全局热键。 |
| `crates/rf-app/src/settings.rs` | 名字索引闸门 `name_index_off()` / `name_index_allowed()`，必须在 `Settings::load()` 之前调用；`desktop_without_dock` 开关（默认关闭），`update()` 里开关变化时调用 `host::sync`。 |
| `crates/rf-app/src/dock/control.rs` | `wanted()` 统一启动与运行期的判断：主程序自己画桌面时 dock 不启动（已在运行的会被停掉）。 |
| `crates/rf-app/src/last_window.rs` | `settle()` 把 `host::windows_open` 也算作“桌面已打开”：关掉最后一个文件夹窗口时进程留在托盘，桌面不消失。 |
| `crates/rf-app/src/desktop_page.rs` | 「Masaüstü」页第一条开关与说明文字；“桌面是否在画”同时看 dock 的桌面部件与主程序自己的桌面。 |
| `crates/rf-app/src/shell/desktop/args.rs` | `ARG_STANDALONE`、`ENV_CONFIG_DIR`；`PreviewArgs` 增加 `list_view`/`compact`/`config_dir`；解析 `--list-view`、`--view=list|icons`、`--compact`、`--config-dir[=]`。 |
| `crates/rf-core/src/desktop/grid.rs` | `Spacing::COMPACT`（保留 `WINDOWS_11` 实测值及其测试）。 |
| `crates/rf-core/src/desktop/store.rs` | `ViewMode { IconGrid, List }`，`Store` 增加 `view_mode`、`compact_spacing`（`#[serde(default)]`，旧布局文件兼容），`metrics_at()` 支持紧凑网格。 |
| `crates/rf-app/src/shell/desktop/source.rs` | `with_windows_grid(store, compact)`：新布局才写紧凑网格；已有布局不改动；`read_wallpaper()` 为独立版与启动读共用。 |
| `crates/rf-app/src/shell/desktop/tile.rs` | `TileLayout::compact()`：`top=3, gap=1, pad=1`，文字贴近图标。 |
| `crates/rf-app/src/shell/desktop/view.rs` | 视图模式/滚动/行几何状态；`rebuild_placed()` 按档位生成多列 `RowGeom`；`refresh_hits`/`cell_rect_of` 支持行矩形；`render` 分支绘制列表；`list_elements()`、`list_label()`、`set_view_mode()`、`toggle_view()`、`attach_desktop_window()`、`wallpaper_changed()`；网格与列表绘制都读剪切标记。 |
| `crates/rf-app/src/shell/desktop/select.rs` | `renames_on_click()` 与 `Selection::alone_at_cursor()`（慢点击重命名的纯判定）。 |
| `crates/rf-app/src/shell/desktop/input.rs` | 慢点击计时与拖动保护；视图切换键；列表滚轮；`PageUp/Down`、`Shift+PageUp/Down`、`ExtendFirst/Last`；从别处复制后点桌面时按剪贴板状态激活窗口。 |
| `crates/rf-app/src/shell/desktop/operations.rs` | 桌面自己的复制/剪切/粘贴；带引号复制路径；写/清 `cut_marks`；同目录剪切粘贴结束剪切态。 |
| `crates/rf-app/src/shell/desktop/policy.rs` | `cut_into_same_dir()` 判定剪切后粘回原目录。 |
| `crates/rf-app/src/shell/desktop/mod.rs` | 动作 `ToggleView / IconGridView / ListView`；`f2` 绑到 `DesktopView` 上下文；文件列表键位沿用 `actions::bind()`。 |
| `crates/rf-app/src/shell/desktop/menu_plan.rs` / `menus.rs` | “查看”子菜单的图标/列表两项与三档尺寸，显示当前项圆点与快捷键。 |
| `crates/rf-win/src/clipboard.rs` / `wide.rs` | Shell 路径统一反斜杠；`can_paste()` 供键盘粘贴与右键菜单共用。 |
| `crates/rf-win/src/desktop/binicon.rs` | 固定回收站图标：只读一个注册表键，不列任何回收站目录。 |

直接复用的既有能力：壁纸读取（`source::read_wallpaper`）、虚拟图标、显示/隐藏图标、排序、自动排列、对齐网格、外部拖放、Windows 原生右键菜单（`IContextMenu` 封装）、重命名、`--monitor N`、`--writable`、`--folder`。

---

## 2. 关键实现

### 2.1 独立配置目录（共存的核心）

```rust
// crates/rf-app/src/standalone.rs
pub fn resolve_config_dir(a: &PreviewArgs) -> PathBuf {
    if let Some(d) = a.config_dir.as_ref().filter(|d| !d.as_os_str().is_empty()) {
        return d.clone();                       // --config-dir 最高优先级
    }
    if let Some(d) = std::env::var_os(args::ENV_CONFIG_DIR).filter(|d| !d.is_empty()) {
        return PathBuf::from(d);                // 其次环境变量
    }
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join(DEFAULT_DIR_NAME)
    // Windows: %APPDATA%\rustyfiles-desktop —— 绝不会是 %APPDATA%\rustyfiles
}

fn use_config_dir(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    unsafe { std::env::set_var("RUSTYFILES_CONFIG_DIR", dir) }; // 在任何线程/设置读取之前
}
```

IPC 隔离不需要新代码：`rf_win::single_instance::names_in_session()` 把 `RUSTYFILES_CONFIG_DIR` 做哈希并拼进 mutex / pipe 名：

```rust
let suffix = match std::env::var_os("RUSTYFILES_CONFIG_DIR") {
    Some(dir) => format!("-{:08x}", hash(lowercased_dir)),
    None => String::new(),
};
(format!(r"Local\rustyfiles-{user}{suffix}"), format!(r"\\.\pipe\rustyfiles-{user}{suffix}"))
```

`settings.toml`、`desktop-layout.json`、壁纸缓存都经 `settings::app_dir()` / `local_data_dir()` 读同一变量，因此全部落在新目录内。`lib.rs` 用 `RUSTYFILES_CONFIG_DIR.is_none()` 判断是否修复默认文件管理器注册，独立版设了该变量，**不写注册表**。

### 2.2 启动入口裁剪

```rust
// crates/rf-app/src/lib.rs —— 必须放在所有后台启动之前
pub fn main() {
    start_mark("main");
    if standalone::is_arg(std::env::args().nth(1).as_deref()) {
        standalone::main();
        return;
    }
    wait_for_the_old_one();
    installer::startup();          // 独立版不会走到
    ...
}
```

```rust
// crates/rf-app/src/standalone.rs —— 独立版自己的 GPUI 启动
gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
    rf_win::shell::mark_ui_thread();
    gpui_kit::init(cx);
    crate::settings::name_index_off();                    // Settings::load 之前
    crate::quick_search::disable_hotkey();                // 不抢全局热键
    cx.set_global(crate::settings::Settings::load());     // 读的是独立目录
    let ops = cx.new(crate::status_center::Ops::new);
    cx.set_global(crate::status_center::OpsGlobal(ops));   // 只作进度汇，不建弹窗
    cx.set_global(crate::tags::load());                    // 安全网，见下
    desktop::init(cx);                                     // 桌面键位
    crate::actions::bind(cx);                              // 文件列表键位（Ctrl+C/X/V…）
    crate::actions::bind_user(cx);
    follow_wallpaper(cx);                                  // 系统壁纸跟随
    open(&a, monitor_index, cx);                           // 只有桌面窗口
});
```

没有出现：`installer::spawn_checks`、`background::start`、`search_pipe`、`NameIndex`、
`dock::control::start_if_wanted`、`status_center::sync_popup`、`state_api::apply`、
`look::ipc::send`、`rf_win::removal::start`、shell host 的 z-order watch。

**`Tags` 全局为什么必须注册**：`FolderView::refresh_auto_cols` 会读 `cx.global::<Tags>()`；这条路径理论上不该在桌面版走到，但一旦走到（拖放回调里打开文件夹），panic 会穿过 `WindowsDragDropHandler` 的 C++ 边界触发 `panic_cannot_unwind`，最终 `0xc0000409` abort。注册一个空的 `Tags` 是成本最低的保险；真正保证不走到它的是 `open_item` / `open_virtual` / `open_location` 在独立模式下改用 `rf_win::shell::open` / `shellfolder::open`（ShellExecute），不创建 `FolderView`。

`STANDALONE: AtomicBool` 是这些分支的判据（`standalone::is_active()`），因为很多视图代码拿不到“我是哪个进程”的上下文。

### 2.3 cover 窗口与层级

以隐藏的 `WindowKind::PopUp` 创建 → `cover::prepare()` 换成 `WS_POPUP + WS_EX_TOOLWINDOW`（无任务栏按钮、不进 Alt+Tab）、去掉 `WS_EX_TOPMOST` 并接管窗口过程 → `cover::place()` 放到“显示器矩形少一行”的位置（屏 1668×931 → 窗口 `(0,0)-(1668,930)`）。z-order 由窗口过程钉在 Explorer 桌面之上、所有普通窗口之下。

层级校正是**事件驱动**：`cover::ZWatch` 用 `SetWinEventHook` 监听前台切换、最小化开始/结束，40ms 合并一次，UI 线程再 `cover::reinsert_if_needed()`。桌面静止时完全不运行——没有定时器，也没有 `EnumWindows` 轮询。少数工具重排窗口但不发前台事件（替换 shell、Explorer 重启），由右键菜单的**「修复桌面层级」** → `cover::reinsert_all()` 手动校正。

视图侧两件事：

```rust
// 1:1 画整块显示器，不做“窗口小于画布就缩放”的预览逻辑
fn is_desktop_surface(&self) -> bool { self.cover.is_some() || standalone::is_active() }
// 只有按在图标上才激活窗口；点空白处不抢前台程序的键盘
pub fn attach_desktop_window(&mut self, hwnd: isize)
```

`source.rs::specs_for()` 用 `MonitorInfo::spec()`（画布=整块显示器），图标排在 `spec.work` 工作区内，不会被任务栏挡住。

### 2.4 列表视图布局算法（资源管理器式多列）

```rust
// crates/rf-app/src/shell/desktop/list_view.rs
/// 三档尺寸在列表里的含义：图标边长、行高、行距、名称字号（100% 时）。
pub struct Metrics { pub icon: u32, pub row_h: u32, pub gap: u32, pub font: u32 }
impl Metrics {
    pub const fn of(size: IconSize) -> Metrics {
        match size {
            IconSize::Small  => Metrics { icon: 16, row_h: 22, gap: 2, font: 12 },
            IconSize::Medium => Metrics { icon: 24, row_h: 30, gap: 2, font: 13 },
            IconSize::Large  => Metrics { icon: 32, row_h: 40, gap: 3, font: 15 },
        }
    }
}
pub const COL_GAP: u32 = 16;    // 两列之间
pub const MIN_COL_W: u32 = 110; // 短名字也不会细成一条

/// text_w：每个项目名称测量出的宽度（canvas 像素，按显示顺序）
pub fn layout(text_w: &[f32], work: Rect, scale_percent: u32, m: Metrics) -> ListLayout {
    let step = s(m.row_h) + s(m.gap);
    let per_col = ((work.height() - 2 * s(LIST_TOP)) / step).max(1);   // 一列能放几行
    let columns = text_w.len().div_ceil(per_col);
    // 每列宽度 = 该列最长名字 + 图标 + 内边距（下限 MIN_COL_W）
    let widths: Vec<i32> = (0..columns).map(|c| {
        let longest = text_w[c * per_col..].chunks(per_col).next().max_by(f32::total_cmp);
        (icon + pad * 4.0 + longest).max(min_w)
    }).collect();
    // 列坐标依次累加；第 i 项落在 (i / per_col, i % per_col)
    ...
}
```

要点：

* **纵向排满一列，再起右边一列**（`i / per_col` 是列、`i % per_col` 是行），不是“一列到底 + 纵向滚动”。
* **每列宽度只由本列最长文件名决定**：`rebuild_placed()` 里用 `App::text_system()` 按字形 advance 逐个测宽（`DesktopView::list_text_w`），列宽紧贴内容，长名字不会把整行拉宽。字体缺字形时按 `0.56 × 字号`（窄字符）或 `1.0 × 字号`（CJK）估算。
* 选择/键盘导航复用 `select.rs`：列表模式下 `Cell` 设成 `(列, 行)`，Down/Up 走一列、Right 进入下一列、Home/End 首尾、Shift+方向扩展选择全部自动正确。
* 命中矩形（也是选中高亮的宽度）就是 `list_rows[i].rect(scroll)`；`cell_rect_of()` 在列表模式返回同一矩形。
* 横向滚动：列总宽超出窗口时，滚轮更新 `list_scroll` 并 clamp 到 `max_scroll(list_width, work)`；不需要纵向滚动，列数按可用高度算出。Ctrl+滚轮仍是图标大小。
* **切换视图后必须重建自己**：`set_view_mode()` 除通知其它显示器外，还要 `self.recompute(cx)`；`render()` 从 store 追上别的显示器改的模式时也走 `rebuild_placed()`。

### 2.5 列表视图渲染与视图切换

```rust
// crates/rf-app/src/shell/desktop/view.rs
fn list_elements(&mut self, frame: &Frame, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
    let lm = self.list_metrics;                                  // 当前档位（rebuild_placed 按 store 算好）
    let mut small = *frame;
    small.icon_px = scaled(lm.icon, self.scale_percent());       // 16 / 24 / 32，按档位取图
    let font = self.map.len(scaled(lm.font, self.scale_percent()) as f32);
    ...
    let mut el = div()
        .id(("dlist-row", i))
        .absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
        .flex().items_center().gap(px(pad)).px(px(pad)).rounded(px(3.))
        .when(selected, |d| d.bg(Hsla { a: 0.30, ..p.accent }).border_color(p.selection_border))
        .child(/* icon */)
        .child(Self::list_label(&name, text_w, line_h, font, frame.shadow, u)); // 单行省略号+列表专用描边
    el = el
        .on_mouse_down(MouseButton::Left,  cx.listener(... on_tile_down ...))
        .on_mouse_down(MouseButton::Right, cx.listener(... on_tile_right ...));
    ...
}
```

```rust
pub(super) fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
    if self.view_mode == mode { return; }
    self.store.edit().set_view_mode(mode);   // 写进独立目录的 desktop-layout.json
    self.view_mode = mode;
    self.list_scroll = 0.0;
    self.touch_layout();
    let me = cx.entity_id();
    self.peers.for_others(me, cx, |v, cx| {  // 多显示器同步
        v.view_mode = mode; v.list_scroll = 0.0; v.recompute(cx);
    });
    self.recompute(cx);                       // 自己也要重建，否则列表为空
}
```

`render()` 里只有一处分支，两种画法互斥：

```rust
if let Some(frame) = &frame && self.view_mode != ViewMode::List { /* tile 循环 */ }
if self.view_mode == ViewMode::List && let Some(frame) = &frame {
    tiles = self.list_elements(frame, window, cx);
    ghosts.clear();
    outline = None;              // 列表没有自由坐标，不画拖动落点
}
```

入口有三个：右键 → 查看 → 图标视图/列表视图；`Ctrl+Shift+6` 切换；命令行 `--list-view` / `--view=list`。快捷键兼容键盘布局：GPUI 把 `Shift+6` 报成布局字符（部分布局是 `^`）并丢掉 Shift，`bind_view_key()` 用 `rf_win::keys::shifted_char(0x36)` 动态补绑字符形式；字母/数字形态跳过，避免抢占普通 `Ctrl+键`。图标大小的 2/3/4 用同样处理。

### 2.6 紧凑间距与文字可读性

```rust
// grid.rs
pub const COMPACT: Spacing = Spacing { icon: 40, x: 54, y: 62 };

// tile.rs
pub fn compact(m: GridMetrics, scale_percent: u32) -> TileLayout {
    let mut t = TileLayout::new(m, scale_percent);
    t.top = s(3); t.gap = s(1); t.pad = s(1);
    t
}

// view.rs —— 9 层紧贴字形
const LABEL_HALO: [(f32, f32, f32); 9] = [
    (-1.,0.,0.55), (1.,0.,0.55), (0.,-1.,0.55), (0.,1.,0.55),
    (-1.,-1.,0.45), (1.,-1.,0.45), (-1.,1.,0.45), (1.,1.,0.45),
    (0.,2.,0.25),
];
```

`wrap_label` 在 `layout_line` 测量为 0（首帧/字体未就绪）时回退为“字符数 × 字号 × 0.6”，并给标签加 `overflow_hidden()`，长文件名在列宽内换行/省略。首帧兜底让图标不会在字体就绪前堆到一处。

### 2.7 主程序自己画桌面（Dock'suz）

设置页「Masaüstü」的第一条开关 `desktop_without_dock`（默认关闭）让主程序自己托管桌面：同一个进程、同一套配置目录、同一份布局与壁纸，不再需要 dock 子进程，也不需要独立版。

```rust
// host.rs —— 什么时候画
pub fn wanted(s: &Settings) -> bool {
    s.desktop_without_dock && s.shell_desktop_cover   // 「Windows'un kendi masaüstünü kullan」优先
}

// lib.rs —— 正常启动路径，settings 读完之后；预览、dock、选择器、快速搜索不进来
if pick.is_none() && !quick_search && !bar_preview && !no_window {
    shell::desktop::host::start(cx);
}

// settings.rs —— 开关变化时立刻开/收窗口
if s.desktop_without_dock != old.desktop_without_dock || s.shell_desktop_cover != old.shell_desktop_cover {
    crate::shell::desktop::host::sync(crate::shell::desktop::host::wanted(&s), cx);
}
```

* **窗口**：每台显示器一个 `DesktopView`（等同独立版的 `--all-monitors`），仍是 `WS_POPUP + WS_EX_TOOLWINDOW` 的 cover 窗口，创建时隐藏、由 `cover::place` 显示。
* **首帧与本版一致**：`own_args()` 固定 `compact = true`、`writable = true`；布局文件里还没有 `view_mode` 时先给列表视图（`layout_has_view_mode`），用户切过一次之后以布局文件为准。
* **键位**：`start()` 调 `desktop::init(cx)`，补上桌面自己的 F2、三档尺寸、`Ctrl+Shift+6`、`Shift+方向键`；文件列表的键位仍由 `lib.rs` 的 `actions::bind` 绑定，两边都在 `DesktopView` 上下文里解析，互不覆盖。
* **只读保护**：只设了 `RUSTYFILES_CONFIG_DIR`（测试副本）而没有 `RUSTYFILES_DESKTOP_DIR` 时，真实桌面按 `cover::real_desktop_guard` 的规则保持只读，测试目录里的开关不会改到用户的桌面。
* **dock 互斥**：`dock::control::wanted()` 在 `desktop_without_dock` 打开时返回 false；启动时 `start_if_wanted` 同样会把残留的 dock 停掉，运行中改开关由 `sync_process` 处理。
* **生命周期**：桌面窗口计入“桌面已打开”（`last_window::settle` 读 `host::windows_open`），关掉最后一个文件夹窗口不会退出；桌面右键菜单的「Masaüstü katmanını onar」与「Çıkış」在 `standalone::is_active() || host::is_drawing()` 时出现，后者结束进程。双击桌面上的文件夹由主程序打开文件管理器窗口（`standalone::is_active()` 仍为 false，走 `open.rs` 的交接）。
* **开关切换**：关掉开关收掉窗口，再打开时重新按 `own_args()` 建窗口；壁纸 Follower 与 `ZWatch` 每个进程只装一次（`start_watching_once`），所以它们不随桌面关闭而失效——这也是 `keep_the_windows_in_place` 的任务不再在 cover 列表为空时退出的原因。

---

## 3. 功能行为

### 3.1 视图模式与三档尺寸

默认进入列表视图，但只在“布局文件里还没记录过视图”时生效；用户一旦在菜单里选过，之后以他的选择为准。`--view=icons` 可覆盖首次默认。三档尺寸在两种视图里都生效：小 16/22/12、中 24/30/13、大 32/40/15（图标 px / 行高 px / 字号 px），列表的行距为 2/2/3。右键菜单显示当前项圆点与对应快捷键。菜单文案提供简/繁中文与英式英语，其余语言按仓库既有流程回退英文。

### 3.2 慢点击重命名

Windows 桌面的基础手势：某个图标已是**唯一选中**的那一个，过一会儿再单击一次进入编辑。判定是纯函数，放在 `select.rs` 可以单测：

```rust
let again = renames_on_click(ev.click_count, mods,
                             self.sel.selected.len() == 1 && self.sel.is_selected(id),
                             was_renaming);
if again { self.arm_slow_click(id, window, cx); }
```

* `renames_on_click`：`click_count == 1`、无 Ctrl/Shift、该图标独占选区、此前没在改名。`click_count >= 2` 在 `on_tile_down` 里已 `return`（打开），双击永远不会误入改名。
* `arm_slow_click`：`cx.spawn_in` 等 `GetDoubleClickTime()` 毫秒；醒来要看“序列号没被换掉”（`slow_click == Some((id, serial))`）且 `sel.alone_at_cursor(id)`（仍独占选区、键盘光标还在它身上），才 `begin_rename_of`。倒计时期间任何新的按下、右键、空白处按下/右键、开始拖动都会把 `slow_click` 清掉；方向键/打字改变光标或选区时靠 `alone_at_cursor` 自然失效。
* `begin_drag` 另有一道：正在改名时按下的那一手不算拖动（否则按住不放 500ms 后改名框弹出，接着一动就成了拖自己）。列表与网格共用 `on_tile_down`，行为一致。
* `GetDoubleClickTime()` 本身约 0.6µs，没有常驻开销；定时任务只在“已唯一选中再点一次”时创建，到点或被取消即结束。

### 3.3 重命名框

高度 `EDIT_H = 20`（等于 gpui-component 的 `Size::XSmall`），字号 12px（与桌面标签同字号，任意 DPI 下逻辑尺寸一致）。宽度按当前输入文字实测宽度 + 18px 内边距，最小 72px，并 clamp 在列宽/瓦片宽度内，输入时随文字增长。图标视图里与 tile 文字同宽、水平居中；列表视图里与行内文字对齐。

输入框用 `capture_key_down` 在捕获阶段拦下 `escape` → `stop_propagation` → 派发 `ClearSelection` → `cancel_rename()`，避免输入框抢到键盘后 Esc 被吞、随后失焦反而提交改动。`F2` 绑到 `DesktopView` 上下文（`KeyBinding::new("f2", RenameItem, Some("DesktopView"))`），与右键菜单进入改名并存。输入框不会因为失焦而偷偷提交。

### 3.4 名字索引闸门

桌面版只显示一个文件夹、没有搜索框，因此不启动名字索引器：它会把每个本地固定盘走一遍，之后每秒追一次卷的变更日志（USN journal）。闸门是纯函数：

```rust
static NO_NAME_INDEX: AtomicBool = AtomicBool::new(false);
pub fn name_index_off() { NO_NAME_INDEX.store(true, Ordering::Relaxed); }
pub fn name_index_allowed(asked: bool) -> bool {
    index_wanted(asked, NO_NAME_INDEX.load(Ordering::Relaxed))
}
fn index_wanted(asked: bool, desktop: bool) -> bool { asked && !desktop }
```

闸门放在唯一的启动/停止函数入口 `sync_name_index()` 里。**调用时序关键**：必须在 `Settings::load()` 之前，因为 `load()` 内部就 `apply_side_effects()`，晚一步索引器已经启动。`settings.toml` 里的 `name_index = true` 保持原样，主窗口照旧建索引、照旧用它搜索；独立版的 `%APPDATA%\rustyfiles-desktop\index\*.rfidx` 不再更新。`quick_search` / `search_pipe` 取 `index_on` 时走 `name_index_allowed(…)`，桌面进程里恒为 false，读磁盘也不误报“正在建索引”。

### 3.5 回收站：固定一张图标

回收站图标固定用 Windows 给“空桶”留的那张，桌面进程**完全不读回收站**。取图只读一个注册表键：

```rust
pub const BIN_ICON_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\DefaultIcon";

pub fn fixed_icon(px: u32) -> Option<Bgra> {
    let (file, index) = registered_spec()?;
    let raw = crate::dock::icons::extract_resource(&file, index, px)?;
    Some(crate::dock::icons::fit_square(&raw, px))
}
```

* 取 `empty` 值而不是默认值：`DefaultIcon` 的默认值是“当前状态”那张，`empty`（本机 `imageres.dll,-55`）才固定，也尊重用户换过的图标主题。`full` 与默认值只作后备。
* `icon_spec` 解析：先展开 `%SystemRoot%` 一类环境变量再 trim 引号；索引取**最后一个逗号**之后且必须是整数，否则整串当路径（文件名可含逗号）；负索引原样保留（资源 ID）；空串/只有逗号返回 `None`。
* 按尺寸缓存（`ImageCache::bin_icon`，键 `bin-fixed`+px），一次注册表读、一次提取，之后不再问任何人。
* 桌面进程里不存在 `recycle_full` / `SystemVirtuals` 的 shell 询问 / `BinFollow` / `binwatch.rs` 等链路；`ScratchVirtuals` 退化为 `NoVirtuals`。其它虚拟项（此电脑、用户文件夹）仍走 shell 图标。
* 菜单语义：`EmptyBin` 的判断是 `!ctx.read_only && !ctx.bin_locked`，**始终可用**，桶空时由 Windows 自己确认，点了什么也不发生。侧栏（文件管理器窗口的回收站项）是另一条路径，仍按自己的查询显示空/满。

### 3.6 文件操作与快捷键

独立入口调 `desktop::init()` 之前先 `actions::bind(cx)` / `actions::bind_user(cx)`：桌面视图上下文含 `FolderView`，文件列表的 Ctrl+C/X/V/A、Delete、F5、Alt+Enter、Ctrl+Z/Y 都绑在它上面；F2、三档图标、Ctrl+Shift+6 由桌面自己绑。补齐的还有 `PageUp/Down`、`Shift+PageUp/Down`、`ExtendFirst/Last`、`CopyPathQuoted`。

桌面自己的复制/剪切/粘贴在 `shell/desktop/operations.rs`：`Ctrl+Shift+C` 复制纯路径，`Ctrl+Alt+C` 复制带引号路径；剪贴板写/读 CF_HDROP 时把本地路径的 `/` 归一成 `\`（FTP 地址相反），`wide::shell_name()` 同样归一——Shell 的 `SHCreateItemFromParsingName` 收到混合分隔符会返回 `0x80070057`，表现为 Ctrl+C 有剪贴板、Ctrl+V 什么都不做。两条路径必须一起归一。

剪切态走全局 `cut_marks`（按剪贴板序号记住正在移动的路径）：桌面 `copy_selection()` 同样写标记，`tile()` / `list_elements()` 都读 `is_cut()` 画 0.45 透明度，剪切期间用一条 400ms 的短轮询（只在有标记时活着）驱动重画，剪贴板被别处换掉后也会恢复。`policy::cut_into_same_dir()` 处理“剪切后粘回原目录”：和资源管理器一样不搬动文件，但清掉剪切标记让用户看出粘贴被接收；真正移动要换一个目标目录，跨目录链路已真机验证。

快捷键要先有前台和焦点。cover 窗口 `focus: false` 且“点空白处不激活”，以免抢走用户程序的键盘；从文件夹窗口复制回来后点桌面空白处，前台仍是那个程序，Ctrl+V 发给了它。`on_pointer_up()` 收起框选时，除“框到了图标”外，也把 `clipboard::can_paste()`（剪贴板有文件/虚拟文件）算作激活理由；只有文本时仍不抢焦点。`can_paste()` 与右键菜单共用同一判断，UI 线程调用不额外阻塞。

### 3.7 壁纸跟随

独立入口在 `desktop::init()` 之后、`open()` 之前调 `follow_wallpaper(cx)`，自己启动壁纸 Follower：监听 `Control Panel\Desktop`、`Explorer\Wallpapers`、`Themes` 文件夹，事件去抖后由 `Tracker` 比对。读取器 `StandaloneWallpaper` 与启动读走同一条路径 `source::read_wallpaper()`——这条路径在 Explorer 在不在时都能读，因为独立程序没有自己的 shell 桌面，旁边的原版也可能没启动。

变化经 channel 送回 UI 线程，派发给 `WallpaperHost` 里登记的每个 view 的 `wallpaper_changed()`，和 dock 桌面走同一个入口；view 用弱引用登记，关闭后不影响。Follower 存在 `WallpaperHost` 里保活，drop 即停止监听。回调里有一条 `debug` 日志（`wallpaper changed (…)`），默认日志级别不输出，排障时用 `RUST_LOG=warn,rf_app=debug` 打开。

### 3.8 与原版共存：系统级副作用的边界

独立版是桌面层，没有 quick search 窗口、托盘图标和文件管理器窗口，因此全机器范围的东西都归主程序：

* `quick_search::disable_hotkey()` 让 `hotkey_owner()` 返回 false，`sync()` 直接返回，不注册 `Alt+Space` 也不打印警告。和名字索引一样，开关必须在 `Settings::load()` 之前。
* `background::machine_wide_side_effects_allowed()` 在 `side_process()` 之外再排除 `standalone::is_active()`，`sync_tray()` 和 `sync_explorer_catch()` 因此不启动；主程序、dock、DirectLook 的行为不变。

### 3.9 日志

日志走 `logfile::install()`：主程序落盘到设置目录的 `rustyfiles.log`（1 MB 轮转 `.old`），独立版写 `desktop.log` 与 stderr。`logfile::Quiet` 包装 `env_logger`，只丢弃两类 gpui 窗口生命周期噪音——`0x80070578`（按错误码匹配，不按系统本地化措辞）与 `handling active status change for window`；其余 ERROR 原样透出。

这两条来自弹出菜单每次开关创建/销毁的原生窗口：销毁后激活回调仍在队列里，跑到 `handle.update()` 时窗口已移除（`context("window not found")`）；`WindowsWindow::Drop` 里 `DestroyWindow`/`ShowWindowAsync` 一路的 `log_err()` 撞上已销毁 HWND 报 `ERROR_INVALID_WINDOW_HANDLE`。它们出自 `gpui-pre-util::log_error_with_caller`，按调用者文件路径推 target，fork 源码不在 `crates/` 下所以 target 为空（日志 `ERROR]` 后无模块名，这是识别特征）。过滤放在日志层，不改 gpui 这个外部 git 依赖。

### 3.10 测试守护

纯逻辑都抽成可测函数，这是这套代码的既有风格：

| 模块 | 测什么 |
|---|---|
| `list_view` | 列优先换列、列宽=本列最长名、三档递进、空桌面、横向滚动上限 |
| `select` | `renames_on_click` 的五种输入、`alone_at_cursor` 在选区变化后失效 |
| `menu_plan` | 查看子菜单顺序、空桶也可清空、只读/临时桌面的禁用 |
| `settings` | `index_wanted` 四象限 |
| `binicon` | 规格解析（负索引/引号/含逗号的路径/空串）、真实注册表键取图 |
| `policy` | `cut_into_same_dir` 同目录判定 |
| `clipboard` / `wide` | Shell 路径正反斜杠归一（FTP 保留斜杠） |
| `logfile` | 噪音过滤命中、其它 ERROR 必须留下（反向断言） |
| `standalone_config_dir`（集成测试） | 配置目录绝不落到上游目录 |

---

## 4. 编译与测试

环境：Rust 稳定版 ≥ 1.95（本机 1.100.1）、VS Build Tools 2022 C++ 工作负载、Windows 10/11。

```powershell
cargo build -p rf-app --bin rustyfiles-desktop                  # dev
cargo build --release -p rf-app --bin rustyfiles-desktop        # 发布版（thin LTO）
cargo build --profile fast -p rf-app --bin rustyfiles-desktop   # 无 LTO，快速迭代
cargo build -p rf-app --bin rustyfiles        # 兼容入口：也支持 --standalone-desktop

cargo test -p rf-core --lib desktop
cargo test -p rf-win  --lib desktop
cargo test -p rf-app  --lib desktop
cargo test -p rf-app  --lib settings
cargo test -p rf-app  --lib logfile
cargo test -p rf-app  --test standalone_config_dir
cargo fmt --all -- --check
```

当前测试结果（离线）：rf-app desktop 178、rf-core desktop 177、rf-win desktop 82、rf-app settings 86、logfile 3、rf-win wall 34、clipboard 6、wide 22，`standalone_config_dir` 2，全部通过。

手工验收清单：

1. 8 个图标默认列间距约 54px、行距约 62px；文字在任何壁纸上可读，边缘无模糊雾状影。
2. 右键 → 查看 → 列表视图：项目按列向下排列，排满转右一列；每列宽度等于该列最长文件名；悬停变色、单击选中（高亮只覆盖该列宽）、双击打开、右键菜单、Shift/Ctrl 多选均有效；列数超出窗口时滚轮横向滚动。
3. 三档尺寸在列表里行距 22/30/40px、图标 16/24/32px、字号 12/13/15；菜单三项都能选中并立即重排；从“小图标 + 图标网格”切回列表，列表正常绘制。
4. `Ctrl+Shift+6` 来回切换；切换后重启程序仍保持上次视图。
5. 单击选中 → 隔 1.2s 再点一次 → 出现重命名框且全选；Esc 还原；双击仍是打开；按住拖动 1.3s 不弹框。
6. 复制/剪切/粘贴：`Ctrl+C/X/V/A`、`F2`、`Delete`、`Alt+Enter`、`Ctrl+Z/Y`、带引号路径；剪切后图标与文字一起变浅，粘回原目录浅色结束；从别的文件夹复制后点桌面空白处再 `Ctrl+V` 能粘贴。
7. 壁纸：运行时在 Windows 设置里换壁纸，桌面同步更新，不重启。排障时 `RUST_LOG=warn,rf_app=debug` 看 `wallpaper changed` 行。
8. 多显示器：`--monitor 2` 只在第二屏出现；`--all-monitors` 每屏一个窗口。
9. 桌面不置顶：打开资源管理器/浏览器，窗口出现在桌面之上；任务栏始终可见；右键菜单最后一项“退出”关闭桌面。
10. IPC 共存：先开原版 rustyfiles，再开桌面版；两者互不接管窗口；不出现托盘图标重复、`Alt+Space` 占用警告。
11. 检查 `%APPDATA%\rustyfiles` 的 `settings.toml` / `desktop-layout.json` 修改时间未变；新目录 `%APPDATA%\rustyfiles-desktop` 中被创建。

真机脚本在 `.workbuddy/`（已 gitignore，本机探针，不进仓库）：`cpu_probe.py` 采样 CPU、`thread_probe.py` 看线程、`ui_probe.py shot NAME` 用 GDI 截图、`PrintWindow(hwnd, mem, 2)` 抓 cover 窗口画面放大看细节、`cdb -p <pid> -c "~*k 16;qd"` 抓线程栈（退出用 `qd`，用 `q` 会把 debuggee 一起杀掉）。注入鼠标必须用**实际屏幕坐标**（本机 1668×931），看图工具显示的是缩略图，别按缩略图算。`tasklist` 输出是 GBK，Python 解码要 `errors="replace"`。

---

## 5. 命令行启动与视图切换

```text
rustyfiles-desktop.exe --standalone-desktop                 # 主屏，私有配置目录，只读，资源管理器式列表视图
rustyfiles-desktop.exe --standalone-desktop --writable      # 允许桌面文件操作
rustyfiles-desktop.exe --standalone-desktop --monitor 2     # 第 2 块显示器（1-based）
rustyfiles-desktop.exe --standalone-desktop --all-monitors  # 每块显示器一个窗口
rustyfiles-desktop.exe --standalone-desktop --list-view     # 明确以列表视图启动
rustyfiles-desktop.exe --standalone-desktop --view=icons    # 图标网格（会记进布局文件）
rustyfiles-desktop.exe --standalone-desktop --folder D:\demo --writable
rustyfiles-desktop.exe --standalone-desktop --config-dir C:\rf-desktop-cfg

set RUSTYFILES_CONFIG_DIR=C:\rf-desktop-cfg
rustyfiles-desktop.exe --standalone-desktop                 # 用环境变量指定配置目录

rustyfiles.exe --standalone-desktop --list-view             # 兼容入口，效果相同
rustyfiles.exe --desktop-preview --list-view                # 原来的预览窗口也可用列表视图
```

运行中切换：右键桌面 → **查看 → 列表视图**，或按 `Ctrl+Shift+6`。选择写进布局文件，下次启动保留。

---

## 6. 从“独立进程”到“真正最小 crate”

第一阶段的可执行文件已经在**运行路径**上不启动任何服务；这一节是把编译依赖也切干净的做法，供后续瘦身后采用。

### 6.1 给 `rf-core` / `rf-win` 加特性门

```toml
# crates/rf-core/Cargo.toml
[features]
default = ["full"]
full = []
desktop-only = []

# crates/rf-core/src/lib.rs
#[cfg(feature = "full")] pub mod organize;
#[cfg(feature = "full")] pub mod transfer;
#[cfg(feature = "full")] pub mod navtree;
#[cfg(feature = "full")] pub mod previewpane;
#[cfg(feature = "full")] pub mod propcols;
#[cfg(feature = "full")] pub mod history;
#[cfg(feature = "full")] pub mod addrcmd;
#[cfg(feature = "full")] pub mod hotkey;
#[cfg(feature = "full")] pub mod openrules;
#[cfg(feature = "full")] pub mod shelf;
#[cfg(feature = "full")] pub mod tags;
#[cfg(feature = "full")] pub mod treemap;
#[cfg(feature = "full")] pub mod wintags;
// 保留：desktop、entry、sort、sortkeys、format、recycle_bin、rename、thumbcache、
//       textload、touched、namefilter、geom/grid/...（desktop 子模块）
```

`rf-win` 同理，把 `index/`、`search/`、`transfer/`、`ferry/`、`hyperdownload/`、`weather/`、`toast/`、`default_fm/`、`jumplists/`、`design/` 置入 `full`，只保留 `desktop/`、`shell/`、`keys/`、`thumbs/`、`sta/`、`encoding/`、`portable/`、`single_instance/`、`vfiles/`、`dnd/`。

### 6.2 新建轻量 crate

```toml
# crates/rf-desktop/Cargo.toml
[package]
name = "rf-desktop"
version.workspace = true
edition.workspace = true

[[bin]]
name = "rustyfiles-desktop"
path = "src/main.rs"

[dependencies]
rf-core = { workspace = true, default-features = false, features = ["desktop-only"] }
rf-win  = { workspace = true, default-features = false, features = ["desktop-only"] }
gpui-kit.workspace = true
gpui-pre-windows = "0.3.11"
anyhow.workspace = true
log.workspace = true
env_logger = "0.11"
dirs.workspace = true
serde.workspace = true
serde_json.workspace = true
chrono.workspace = true
parking_lot.workspace = true
smallvec.workspace = true
crossbeam-channel.workspace = true
futures.workspace = true
image = { workspace = true, default-features = false, features = ["png", "ico"] }
windows = { workspace = true, features = [
  "Win32_Foundation", "Win32_System_Com", "Win32_System_Ole", "Win32_System_Registry",
  "Win32_System_Threading", "Win32_System_Pipes", "Win32_UI_Shell", "Win32_UI_Shell_Common",
  "Win32_UI_WindowsAndMessaging", "Win32_UI_Input_KeyboardAndMouse", "Win32_Graphics_Gdi",
  "Win32_Graphics_Imaging", "Win32_Storage_FileSystem", "Win32_System_DataExchange"
] }
```

从桌面版依赖中移除：`ureq`/`velopack`（更新检查/安装器）、`rf-archive`/`sevenz-rust2`/`zstd`/`tar`/`zip`/`flate2`/`lzma-rust2`（压缩包）、`rf-nearby`（附近分享）、`rf-player`/`filmcraft-*`/`rustdecoder`（播放器）、`mail-parser`（DirectLook）、`syntect`/`ttf-parser`/`resvg`（高亮/字体预览/SVG）、`notify`（全局监视，桌面自身文件夹的监视保留在 rf-win desktop 内），以及 `windows` 的 Capture/Media/Notifications/网络等特性。

`rf-win` 本身仍是大 crate；要连它的编译依赖也最小，需把 `rf-win/src/desktop/` 单独抽成 `rf-desktop-win`，收益主要是编译时间而非运行占用。

### 6.3 严格“零后台线程”选项

`DesktopItems::start()` 的 `watch_registry` 参数可关掉注册表监视（scratch 模式已这样）。若连文件夹监视也要关，加 `watch_files: bool` 并在 `DesktopItems::start_with_bin_dirs()` 里跳过 watcher，由 `Refresh`（F5）重新 list 一次目录，对应参数 `--no-watch`；代价是外部程序改文件后桌面不会自动更新。

---

## 7. 与已安装原版共存的运行示例

```powershell
cd E:\git-hub\rustyfiles
cargo build --release -p rf-app --bin rustyfiles-desktop
copy target\release\rustyfiles-desktop.exe "C:\Tools\rustyfiles-desktop.exe"

# 原版还在 %APPDATA%\rustyfiles，照常用它打开文件管理器 / dock
"C:\Tools\rustyfiles-desktop.exe" --standalone-desktop --writable --list-view

# 便携 U 盘场景：连目录都完全自定义
"C:\Tools\rustyfiles-desktop.exe" --standalone-desktop --config-dir "E:\portable\rf-desktop" --writable

dir "%APPDATA%\rustyfiles\settings.toml"
dir "%APPDATA%\rustyfiles-desktop\settings.toml"
dir "%APPDATA%\rustyfiles-desktop\desktop-layout.json"
```

两个 exe 可以同时运行：mutex/pipe 名因 `RUSTYFILES_CONFIG_DIR` 的哈希后缀而不同；桌面版不注册默认文件管理器、不启动 dock、不写 Explorer 注册表。退出方式：右键桌面空白处 → 退出，或任务管理器结束 `rustyfiles-desktop.exe`；cover 窗口没有任务栏按钮，`Alt+F4` 不会关。

---

## 8. 实测基线

测试机 1668×931、RDP 会话、Windows 11；数据是实测值，不是承诺，不同机器绝对值会变，量级关系应保持。

| 场景 | 数值 |
|---|---|
| 空闲 CPU（无索引） | 0.16%–0.31% 单核 |
| 启动 14s 内 CPU | 每 500ms 0–31ms，合计约 126ms |
| 空闲线程 | 47–48（无索引、无回收站监视） |
| 层级校正（事件驱动） | 0.31%–0.47% 单核；桌面静止时完全不运行 |
| 空目录桌面（稳定后） | 工作集 77 MB / 私有 76 MB / 线程 40 / 句柄 566 |
| 240 个模拟桌面项 | 工作集 124 MB / 私有 141 MB |
| 真实桌面（可写 + 列表） | 工作集 198 MB，其中约 100 MB 是 GPU 专用映射；实际堆内存约 80–120 MB |
| 空闲 90s CPU 增量 | 0.06s，单核 0.07%、多核折算 0.006% |

内存随项目数线性增长，主要来自图标位图缓存和文本布局；若要优化，方向是限制图标位图缓存上限，而不是动渲染循环。虚拟地址空间显示为 5.0 GB 时，约 76% 是“保留未用”地址，不占物理内存。

壁纸跟随验证：真机 scratch 桌面运行时改两次壁纸，日志出现 `first:true`（启动读）后两次 `pictures:true`，计数 +2。

---

## 9. 已知限制

* `--writable` 下的文件操作走 `status_center::transfer/delete`，独立进程只建 `OpsGlobal` 进度汇、没有状态中心弹窗，异常提示由 `prompt` 在桌面窗口内显示。
* 多显示器 `--all-monitors` 会为每个窗口各起一个桌面加载器（各自一个文件夹 watcher）。若要严格单加载器，改用 `Hosted`/`Peers` 的 cover 模式：读一次 `source::load`，再 `for_canvas(i)` 分发。
* 语言：简/繁中文与英式英语已补齐，其余 40 多个语言回退英文，与仓库既有翻译流程一致。
* 桌面覆盖在 Explorer 桌面之上（不是替换 shell），Explorer 重启后可能需要“修复桌面层级”。
* 侧栏（文件管理器窗口里的回收站）仍按自己的查询显示空/满，只在那个窗口打开时发生一次。
* 目前是绿色 exe + 命令行，正式分发需要安装器与开机自启。
