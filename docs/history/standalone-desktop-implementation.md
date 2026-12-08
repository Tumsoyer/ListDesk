# 独立桌面版实现说明（rustyfiles-desktop）

面向：维护这套代码的开发者
配套：`standalone-desktop-product.md`（产品说明）、`standalone-desktop.md`（设计与实现说明）

> **两个分支共用同一套桌面**：设置 `desktop_without_dock`（默认关闭）打开后由 `rustyfiles.exe`
> 托管桌面，这是 `desktop-without-dock` 分支的形态；`rustyfiles-desktop.exe`、`--standalone-desktop`、
> 私有配置目录与独立便携包属于 `standalone-desktop` 分支。桌面视图、列表视图、样式与行为两边完全共用。

本文只描述**已经落地**的代码，不含未来方案。所有路径相对仓库根目录。

---

## 1. 分层与职责

```text
crates/rf-core/src/desktop/     纯模型与几何：DesktopItem、布局存储、网格间距、排序
        ▲
crates/rf-win/src/desktop/      Win32：列桌面文件夹、虚拟项注册表、图标提取、目录监视、cover 窗口
        ▲
crates/rf-app/src/shell/desktop/ GPUI 视图：绘制、命中、选中、拖放、菜单、重命名
        ▲
crates/rf-app/src/shell/desktop/host.rs  宿主：cover 窗口、壁纸跟随、层级校正、窗口存活
        ▲
crates/rf-app/src/standalone.rs  独立进程的 fn main（只开桌面窗口）
crates/rf-app/src/lib.rs         主程序正常启动路径：host::start（Dock'suz 桌面）
```

关键约束：**桌面视图不拥有数据模型**。它从 `source::Backend` 拿 `DesktopItems` 与布局 `Store`，
自己只保存“这一帧怎么摆”（`placed`、`list_rows`、`grid`）。所以列表视图是纯几何 + 渲染，
不新增任何持久化格式（视图模式除外，见第 5 节）。

---

## 2. 功能地图

桌面版由以下互相独立的能力组成，每一项都能单独理解和维护；按功能点分别提交，便于上游变基时逐个取舍。

| 功能 | 涉及文件 | 要点 |
|---|---|---|
| 视图模式与紧凑间距 | `rf-core/desktop/grid.rs`、`store.rs`，`rf-app/shell/desktop/tile.rs`、`mod.rs`、`args.rs` | `ViewMode`、`Spacing::COMPACT`、`--list-view/--view/--compact`，不动 `WINDOWS_11` |
| 列表视图 | `shell/desktop/list_view.rs`、`view.rs`、`menu_plan.rs`、`menus.rs`、`input.rs` | 纯布局算法、渲染、菜单、快捷键、F2 |
| 独立入口与隔离 | `bin/rustyfiles-desktop.rs`、`standalone.rs`、`lib.rs` | 新二进制、私有配置目录、入口裁剪、ShellExecute 打开路径 |
| 慢点击重命名 | `select.rs`、`input.rs` | 纯判定函数 + 系统双击间隔计时 |
| 名字索引闸门 | `settings.rs`、`standalone.rs` | `name_index_off()` 在 `Settings::load()` 之前 |
| 固定回收站图标 | `rf-win/desktop/binicon.rs` 及虚拟项链路 | 只读一个注册表键，不列回收站目录 |
| 文件快捷键与剪贴板 | `standalone.rs`、`input.rs`、`operations.rs`、`policy.rs`、`rf-win/clipboard.rs`、`wide.rs` | 完整键位、路径归一、剪切标记、同目录判定 |
| 壁纸跟随 | `host.rs`、`source.rs`、`view.rs` | 独立 Follower + 弱引用派发，进程内只装一次 |
| 主程序自己画桌面 | `host.rs`、`lib.rs`、`settings.rs`、`dock/control.rs`、`last_window.rs`、`menus.rs`、`desktop_page.rs` | `desktop_without_dock` 开关、与 dock 互斥、窗口生命周期与右键“退出” |
| 系统级副作用边界 | `background.rs`、`quick_search.rs` | 独立版不建托盘、不注册全局热键、不接管资源管理器 |
| 日志 | `logfile.rs`、`lib.rs`、`standalone.rs` | 落盘 + 已知 gpui 噪音过滤 |

上游变基时按功能点分提交：解析 `git diff -U0`，按功能选 hunk 集合，用
`git hash-object -w` + `git update-index --cacheinfo` 逐块写索引，再 `git commit -F`。
行号偏移必须用「基准位置 + 之前已应用块的累计 delta」换算，插入块（`@@ -N,0 +…`）的落点是 `N` 而不是 `N-1`。

---

## 3. 进程入口与隔离

`lib.rs::main` 的最前面分流，**必须早于** `wait_for_the_old_one`、`installer::startup`、注册修复、dock、索引：

```rust
pub fn main() {
    start_mark("main");
    if standalone::is_arg(std::env::args().nth(1).as_deref()) {
        standalone::main();
        return;
    }
    wait_for_the_old_one();
    ...
}
```

`standalone.rs` 自己起一个 GPUI 应用，只初始化桌面真正需要的几项：

```rust
gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
    rf_win::shell::mark_ui_thread();
    gpui_kit::init(cx);
    crate::settings::name_index_off();          // 见第 8 节，必须在 Settings::load 之前
    cx.set_global(crate::settings::Settings::load());
    let ops = cx.new(crate::status_center::Ops::new);
    cx.set_global(crate::status_center::OpsGlobal(ops));   // 只作进度汇，不建弹窗
    cx.set_global(crate::tags::load());                    // 安全网，见下
    desktop::init(cx);                                     // 键位
    open(&a, monitor_index, cx);                           // 只有桌面窗口
});
```

没有出现：`installer::spawn_checks`、`background::start`、`search_pipe`、`NameIndex`、
`dock::control::start_if_wanted`、`status_center::sync_popup`、`state_api::apply`、
`look::ipc::send`、`rf_win::removal::start`、shell host 的 z-order watch。

**`Tags` 全局为什么必须注册**：`FolderView::refresh_auto_cols` 会读 `cx.global::<Tags>()`，
这条路径理论上不该在桌面版走到，但一旦走到（拖放回调里打开文件夹），panic 会穿过
`WindowsDragDropHandler` 的 C++ 边界，触发 `panic_cannot_unwind`，最终 `0xc0000409` abort。
注册一个空的 `Tags` 是成本最低的保险；真正的修复在 `open_item` / `open_virtual` / `open_location`
——独立模式下改用 `rf_win::shell::open` / `shellfolder::open`（ShellExecute），不创建 `FolderView`。

`STANDALONE: AtomicBool` 是这些分支的判据（`standalone::is_active()`），因为很多视图代码
拿不到“我是哪个进程”的上下文。

### 3.1 配置目录

```rust
pub fn resolve_config_dir(a: &PreviewArgs) -> PathBuf {
    if let Some(d) = a.config_dir.as_ref().filter(|d| !d.as_os_str().is_empty()) {
        return d.clone();                         // --config-dir
    }
    if let Some(d) = std::env::var_os(args::ENV_CONFIG_DIR).filter(|d| !d.is_empty()) {
        return PathBuf::from(d);                  // RUSTYFILES_CONFIG_DIR
    }
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("rustyfiles-desktop")
}
```

`use_config_dir()` 先 `create_dir_all`，再 `set_var("RUSTYFILES_CONFIG_DIR", dir)`——
Edition 2024 里 `set_var` 是 unsafe，这里安全的前提是“进程刚起、没有任何线程读过环境”。

IPC 隔离不需要新代码：`rf_win::single_instance::names_in_session()` 已经把该变量哈希进
mutex 与管道名（`…-{user}-{hash}`），所以两个进程不会互相接管。
`lib.rs` 里“是否修复默认文件管理器注册”的判据是 `RUSTYFILES_CONFIG_DIR.is_none()`，
独立版设了该变量，因此**不写注册表**。

---

## 4. 窗口：cover，而不是置顶窗口

用 `WindowKind::PopUp` 创建会被 gpui-pre-windows 加上 `WS_EX_TOPMOST`——一个覆盖全屏的置顶窗口，
任何程序都会被压在下面，任务栏还会被隐藏。正确做法是 `rf_win::desktop::cover`：

```rust
// 隐藏创建 → 换样式并接管窗口过程 → 摆到“显示器矩形少一行”
match cover::prepare(hwnd) {
    Ok(()) => { cover::place(hwnd, monitor_rect); }   // 屏 1668×931 → 窗口 (0,0)-(1668,930)
    Err(e) => log::error!("{e:#}"),
}
view.update(cx, |v, _| v.attach_desktop_window(hwnd));
```

- z-order 由窗口过程钉在 Explorer 桌面之上、所有普通窗口之下；
- 层级校正是**事件驱动**：`cover::ZWatch`（`SetWinEventHook` 监听前台切换、最小化开始/结束），
  40ms 合并一次，UI 线程再 `cover::reinsert_if_needed()`。没有定时器、没有 `EnumWindows` 轮询；
  实测空闲 0.31%–0.47% 单核，桌面静止时这条路径完全不运行。
- 少数工具重排窗口但不发前台事件（替换 shell、Explorer 重启）：右键菜单的
  **「修复桌面层级」** → `cover::reinsert_all()` 手动校正。

视图侧需要两件事：

```rust
// 1:1 画整块显示器，不做“窗口小于画布就缩放”的预览逻辑
fn is_desktop_surface(&self) -> bool { self.cover.is_some() || standalone::is_active() }
// 告诉窗口“只有按在图标上才激活”，点空白不抢前台程序的键盘
pub fn attach_desktop_window(&mut self, hwnd: isize)   // 记下 cover 句柄，重置 hover 通知
```

### 4.1 宿主只有一份：独立进程与主程序

`open_monitor` / `open_all`、`follow_wallpaper`、`keep_the_windows_in_place` 都在 `host.rs`，独立入口与主程序都调用它们：

```rust
// standalone.rs：一个进程只有桌面
host::follow_wallpaper(cx);
if all { host::open_all(&a, cx) } else { host::open_monitor(&a, i, cx) };
host::keep_the_windows_in_place(cx);

// host.rs，由 lib.rs 在正常启动路径调用
pub fn start(cx: &mut App) {
    MAY.store(true, Ordering::Relaxed);
    super::init(cx);                                  // 桌面自己的键位
    let open = cx.try_global::<Settings>().is_some_and(wanted);
    sync(open, cx);
}
```

- `wanted(s) = s.desktop_without_dock && s.shell_desktop_cover`：设置页第一条开关，且没选“保留 Windows 的桌面”。
- `own_args()`：`compact = true`、`writable = true`；`app_dir()` 的布局文件没有 `view_mode` 时 `list_view = true`；
  只设了 `RUSTYFILES_CONFIG_DIR` 的测试副本按 `cover::real_desktop_guard` 回退只读。
- `sync` 比较 `windows_open(cx)` 与目标状态，开则建窗口并 `remember`，关则 `close_all`（同时清掉 `WallpaperHost` 的弱引用）。
  `settings::update` 只在 `desktop_without_dock` / `shell_desktop_cover` 变化时调用它，所以拖动其他设置不会闪窗口。
- 壁纸 Follower 与 `ZWatch` 由 `start_watching_once` 保证每进程一次：桌面关掉再打开仍然有效，因此 `keep_the_windows_in_place` 的任务不会因为 cover 列表暂时为空而退出。
- `last_window::settle` 把 `host::windows_open` 当作“桌面已打开”；`menus.rs` 的「修复桌面层级」「退出」在 `standalone::is_active() || host::is_drawing()` 时出现。

---

## 5. 视图模式：模型与持久化

`ViewMode` 进布局文件，旧文件没有这个字段时按 `IconGrid`：

```rust
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode { #[default] IconGrid, List }

pub struct Store {
    #[serde(default)] pub view_mode: ViewMode,
    #[serde(default)] pub compact_spacing: bool,
    ...
}
```

`compact_spacing` 让紧凑网格也成为**用户选择**的一部分，而不是命令行开关的副作用：

```rust
pub fn metrics_at(&self, scale_percent: u32) -> GridMetrics {
    let spacing = self.spacing.or_else(|| self.compact_spacing.then_some(Spacing::COMPACT));
    metrics_spaced(self.icon_size_step(), scale_percent, spacing)
}
```

`Spacing::COMPACT = { icon: 40, x: 54, y: 62 }` 是**新常量**，不动 `WINDOWS_11`（48/75/99）：
后者是“从 Explorer 导入图标位置时用来比对”的实测值，改它会破坏导入，也会改变原版布局。

首次启动默认列表视图的判定在 `standalone.rs`，而不是写死进模型：

```rust
// 布局文件里已经有 view_mode：尊重用户上次的选择
fn layout_has_view_mode(dir: &Path) -> bool { /* 读 desktop-layout.json，看有没有 view_mode 键 */ }

if !wants_grid && !layout_has_view_mode(&dir) { a.list_view = true; }
```

切换动作只有一个，三个入口都走它：

```rust
pub(super) fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
    if self.view_mode == mode { return; }
    self.store.edit().set_view_mode(mode);
    self.view_mode = mode;
    self.list_scroll = 0.0;
    self.touch_layout();
    self.peers.for_others(me, cx, |v, cx| { v.view_mode = mode; v.list_scroll = 0.0; v.recompute(cx); });
    self.recompute(cx);   // ← 必须。只通知别人、不重建自己，会得到一个空列表（见 6.3）
}
```

---

## 6. 列表视图

### 6.1 几何：`list_view.rs`

规则来自资源管理器的“列表”：一项一行，**列优先**，列宽等于本列最长文件名。

```rust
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

pub const LIST_LEFT: u32 = 8;
pub const LIST_TOP: u32 = 8;
pub const TEXT_PAD: u32 = 6;
pub const COL_GAP: u32 = 16;
pub const MIN_COL_W: u32 = 110;
```

```rust
pub fn layout(text_w: &[f32], work: Rect, scale_percent: u32, m: Metrics) -> ListLayout {
    let s = |v: u32| scaled(v, scale_percent.max(50)).max(1) as i32;
    let step = s(m.row_h) + s(m.gap);
    let inner_h = (work.height() as i32 - s(LIST_TOP) * 2).max(step);
    let per_col = (inner_h / step).max(1) as usize;        // 一列放几行
    let columns = text_w.len().div_ceil(per_col);
    let icon = s(m.icon) as f32;
    let pad = s(TEXT_PAD) as f32;
    let min_w = s(MIN_COL_W) as f32;

    let mut longest = vec![0f32; columns];
    for (i, w) in text_w.iter().enumerate() {              // 每列最长名字
        let c = i / per_col;
        longest[c] = longest[c].max(*w);
    }
    let widths: Vec<i32> = longest.iter()
        .map(|w| (icon + pad * 4.0 + w).max(min_w).round() as i32)
        .collect();

    // 列累加 x；第 i 项落在 (i / per_col, i % per_col)
}
```

`ListLayout { rows: Vec<RowGeom>, columns, width }`，`RowGeom::rect(scroll)` 是滚动后的命中矩形
（也是选中高亮的宽度）。`max_scroll(width, work) = (width - work.width()).max(0)`。

没有纵向滚动：列数就是按可用高度算出来的。列太宽时横向滚。

### 6.2 重建：`rebuild_placed`

```rust
let list = self.view_mode == ViewMode::List;
...
if list {
    let show_ext = cx.global::<Settings>().show_extensions;
    let m = list_view::Metrics::of(self.store.get().icon_size_step());
    self.list_metrics = m;
    let font = scaled(m.font, spec.scale_percent) as f32;
    // 先测每个名字的宽度（canvas 像素），再算列
    let widths: Vec<f32> = self.placed.iter()
        .map(|p| self.item(&p.id).map_or(0.0, |it| Self::list_text_w(cx, &self.shown_name(it, show_ext), font)))
        .collect();
    let lay = list_view::layout(&widths, spec.work, spec.scale_percent, m);
    for (p, r) in self.placed.iter_mut().zip(lay.rows.iter()) {
        p.cell = Cell::new(r.col as u32, r.row as u32);   // 选择/键盘导航靠它
        p.hit = r.rect(0.0);
    }
    self.list_width = lay.width;
    self.list_rows = lay.rows;
    self.list_scroll = self.list_scroll.clamp(0.0, list_view::max_scroll(self.list_width, spec.work));
} else {
    self.list_rows.clear();
    self.list_width = 0;
    self.list_scroll = 0.0;
}
```

`list_text_w` 用 `App::text_system()` 按字形 advance 逐个累加，所以列宽紧贴内容；
字体缺某个字形时按 `0.56 × 字号`（窄字符）或 `1.0 × 字号`（CJK）估算，不会把宽度算成 0。
图标网格的 `wrap_label` 另有“字符数 × 字号 × 0.6”的首帧兜底。

把 `Cell` 设成 `(列, 行)` 之后，`select.rs` 的方向键、Shift 扩展、Home/End 全部自动正确：
Down 走一列、Right 进入下一列，不需要为列表写第二套导航。

### 6.3 渲染

`render()` 里只有一处分支，两种画法互斥：

```rust
if let Some(frame) = &frame && self.view_mode != ViewMode::List { /* 原 tile 循环 */ }
if self.view_mode == ViewMode::List && let Some(frame) = &frame {
    tiles = self.list_elements(frame, window, cx);
    ghosts.clear();
    outline = None;              // 列表没有自由坐标，不画拖动落点
}
```

`list_elements` 复用图标缓存与标签描边，只是换成“横排”：

```rust
let lm = self.list_metrics;
let icon_canvas_px = scaled(lm.icon, self.scale_percent());
let mut small = *frame;
small.icon_px = icon_canvas_px;            // 16 / 24 / 32，按档位取图
let font = self.map.len(scaled(lm.font, self.scale_percent()) as f32);
...
div().id(("dlist-row", i))
    .absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
    .flex().items_center().gap(px(pad)).px(px(pad)).rounded(px(3.))
    .when(selected, |d| d.bg(Hsla { a: 0.30, ..p.accent }).border_color(p.selection_border))
    .when(!selected, |d| d.hover(|s| s.bg(Hsla { a: 0.12, ..p.accent })))
    .child(/* icon */)
    .child(Self::list_label(&name, text_w, line_h, font, frame.shadow, u))
```

`list_label` 是单行省略号 + 与网格同结构的 9 层描边，但边缘层更实（`label_shadow::LIST_LAYERS`）：列表字号只有 12–15 px，浅色壁纸上要比网格更多的墨色才读得清。描边数字与对比度由纯函数单测守住，字号和列宽测量不受影响。

滚轮分离逻辑：

```rust
if !ev.modifiers.control {
    if self.view_mode == ViewMode::List {
        // 列表没有缩放，也没有纵向滚动：滚轮走横向，和资源管理器一致
        let step = if dx.abs() > dy.abs() { dx } else { dy };
        let max = list_view::max_scroll(self.list_width, self.canvas_rect());
        self.list_scroll = (self.list_scroll + step * self.map.unit()).clamp(0.0, max);
        cx.stop_propagation();
    }
    return;
}
// Ctrl + 滚轮：图标大小（两种模式都有效）
```

重命名框随行高：高度 `clamp(20, 26)`，宽度按输入文字实测 + 18px，限制在列宽内（最小 72）。

### 6.4 七条实现约束

1. **切换视图必须重建自己**。`set_view_mode()` 末尾的 `self.recompute(cx)` 不能省：
   `list_elements` 遇到 `rows.get(i) == None` 就 `break`，只通知 peers 会让本机列表空白。
   `render()` 发现 store 的模式被别人改了时，也走 `rebuild_placed()` 而不是只改 `self.view_mode`。
2. **列表尺寸统一由 `Metrics::of(size)` 供给**。图标、行高、字号都按档位取，布局与绘制共用同一份数据；
   不要在列表渲染里写死数字，否则三档尺寸只有一档生效。
3. **快捷键要兼容键盘布局**。GPUI 把 `Shift+6` 报成布局字符（部分布局是 `^`）并丢掉 Shift，
   只绑 `ctrl-shift-6` 不触发。`bind_view_key()` 用 `rf_win::keys::shifted_char(0x36)`
   动态补一条字符绑定；字母/数字形态跳过，避免抢占普通 `Ctrl+键`。图标大小的 2/3/4 同样处理。
4. **独立入口自己绑文件列表的键**。桌面视图的上下文是 `FolderView DesktopView`，
   `actions::bind()` 里 Ctrl+C/X/V/A、Delete、F5、Alt+Enter、Ctrl+Z/Y 都绑在 `FolderView` 上。
   `standalone.rs` 在 `desktop::init()` 之前调 `actions::bind(cx)` / `actions::bind_user(cx)`（顺序与主窗口一致）；
   列表已绑但桌面原本没有处理器的 `PageUp/Down`、`Shift+PageUp/Down`、
   `ExtendFirst/Last`、`CopyPathQuoted` 在 `input.rs` 里接上。
5. **剪贴板和 Shell 只认反斜杠**。混合分隔符（`E:/dir\file.txt`）会让
   `SHCreateItemFromParsingName` 返回 `0x80070057`，表现为 Ctrl+C 有剪贴板、Ctrl+V 没反应。
   `rf_win::clipboard::shell_path()` 在写入/读取 CF_HDROP 时把 `/` 归一成 `\`；
   `wide::shell_name()` 对普通本地路径同样归一（FTP 地址相反，保留 issue 223 的语义）。
   两处缺一不可：只改剪贴板时，粘到 `E:/...` 目录仍会失败。
6. **剪切变浅要写/读 `cut_marks`**。`cut_marks` 用剪贴板序号记住正在移动的路径，
   桌面 `copy_selection()` 调用 `cut_marks::cutting/written`，`tile()` / `list_elements()` 读 `is_cut()`
   画 0.45 透明度；剪切期间一条 400 ms 短轮询（只在有标记时活着）驱动重画，剪贴板被别处换掉后恢复。
   `policy::cut_into_same_dir()` 让“剪切后粘回原目录”和资源管理器一致：不搬动文件但结束剪切标记，
   真正移动要换一个目标目录。
7. **键盘快捷键要先有前台和焦点**。右键菜单的「粘贴」是鼠标事件，窗口不在前台也能执行；
   Ctrl+V 则要按键先到桌面。cover 窗口 `focus: false` 且「点空白处不激活」以免抢走用户程序的键盘，
   `on_pointer_up()` 收起框选时把 `clipboard::can_paste()`（剪贴板有文件/虚拟文件）也算作激活理由，
   只有文本时仍不抢焦点。`can_paste()` 与右键菜单共用同一判断，UI 线程调用不额外阻塞。

---

## 7. 慢点击重命名

判定是纯函数，放在 `select.rs`，可以单测：

```rust
pub fn renames_on_click(click_count: usize, mods: Mods, was_only: bool, was_renaming: bool) -> bool {
    click_count == 1 && !mods.ctrl && !mods.shift && was_only && !was_renaming
}
```

`was_only` 由 `sel.selected.len() == 1 && sel.is_selected(id)` 得来；`click_count >= 2` 在
`on_tile_down` 里已经 `return`（打开），所以双击不会误入改名。

计时用系统双击间隔，而不是写死 500ms：

```rust
fn arm_slow_click(&mut self, id: &ItemId, window: &Window, cx: &mut Context<Self>) {
    self.slow_click_serial += 1;
    let serial = self.slow_click_serial;
    self.slow_click = Some((id.clone(), serial));
    let wait = Duration::from_millis(unsafe { GetDoubleClickTime() } as u64);
    cx.spawn_in(window, async move |this, cx| {
        cx.background_executor().timer(wait).await;
        let _ = this.update_in(cx, |v, window, cx| {
            if v.slow_click.as_ref() != Some(&(id.clone(), serial)) { return; }   // 被取消了
            v.slow_click = None;
            if v.renaming.is_none() && v.sel.alone_at_cursor(&id) {               // 选区还没变
                v.begin_rename_of(&id, window, cx);
            }
        });
    }).detach();
}
```

`alone_at_cursor` = 仍然唯一选中 + `cursor` 还指着它。方向键/打字改变选区时它自然为 false，
不需要额外挂取消逻辑。

取消点（都只是 `self.slow_click = None`）：

| 位置 | 原因 |
|---|---|
| `on_tile_down` 开头 | 任何新的按下（含双击的第一下） |
| `on_tile_right` / `on_background_down` / `on_background_right` | 换目标 / 开菜单 |
| `begin_drag` | 移动而非改名 |
| `renames_on_click` 的 `was_renaming` | 已经在改名时不重复进入 |

`begin_drag` 另有一道保护：**正在改名时按下的那一手不算拖动**，否则按住 500ms 后框弹出、手一动就成了拖自己。

`GetDoubleClickTime()` 本身约 0.6µs，没有常驻开销；定时任务只在“已唯一选中再点一次”时创建，
到点或被取消即结束。

---

## 8. 名字索引闸门

索引器会把每个固定盘走一遍、之后每秒追一次 USN 变更日志，空转实测 17–19% 单核。
桌面版没有搜索框，所以从根上不启动它。

```rust
// settings.rs
static NO_NAME_INDEX: AtomicBool = AtomicBool::new(false);

pub fn name_index_off() { NO_NAME_INDEX.store(true, Ordering::Relaxed); }

pub fn name_index_allowed(asked: bool) -> bool {
    index_wanted(asked, NO_NAME_INDEX.load(Ordering::Relaxed))
}

fn index_wanted(asked: bool, desktop: bool) -> bool { asked && !desktop }
```

闸门放在唯一的启动/停止函数入口：

```rust
fn sync_name_index(on: bool, excluded: &[String], hard_drives: bool, drives: &[String]) {
    if crate::background::side_process() { return; }
    let on = name_index_allowed(on);      // 桌面进程里恒为 false
    ...
}
```

调用时序是关键：**必须在 `Settings::load()` 之前**。

```rust
crate::settings::name_index_off();
crate::quick_search::disable_hotkey();
cx.set_global(crate::settings::Settings::load());   // load 内部就 apply_side_effects()
```

`load()` 内部就 `apply_side_effects()`，两个开关都要先立标记。`settings.toml` 里的 `name_index = true` 保持原样，
主窗口照旧建索引；独立版的 `%APPDATA%\rustyfiles-desktop\index\*.rfidx` 不再更新。
`quick_search.rs` / `workspace.rs` 取 `index_on` 时走 `settings::name_index_allowed(…)`，
桌面进程里恒为 false，以后加搜索会直接读磁盘，也不会误报“正在建索引”。

---

## 9. 回收站：固定一张图标

桌面进程不查询回收站内容：图标固定一张，“清空回收站”始终可用。作为对照，
`SHQueryRecycleBinW(NULL)` 要遍历每个盘的回收站目录（本机 14829 项 / 68GB，单次 14.6 秒），
且每次 `refresh_virtuals()` 都会再问一次——这条调用在桌面链路里完全不存在。

### 9.1 取图：只读一个注册表键

```rust
pub const BIN_ICON_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\DefaultIcon";

pub fn fixed_icon(px: u32) -> Option<Bgra> {
    let (file, index) = registered_spec()?;
    let raw = crate::dock::icons::extract_resource(&file, index, px)?;
    Some(crate::dock::icons::fit_square(&raw, px))
}

fn registered_spec() -> Option<(PathBuf, i32)> {
    let from = |root: &windows_registry::Key| {
        let key = root.open(BIN_ICON_KEY).ok()?;
        // "empty" 是固定那张；"full" 与键的默认值只作后备（自定义主题可能只写了其中之一）
        let spec = ["empty", "full", ""].into_iter().find_map(|name| key.get_string(name).ok())?;
        icon_spec(&spec)
    };
    from(&CURRENT_USER).or_else(|| from(&LOCAL_MACHINE))
}
```

**为什么读 `empty` 而不是默认值**：`DefaultIcon` 的默认值是“当前状态”那张——本机满桶时它等于 `full`
（`imageres.dll,-54`），读它图标就会跟着桶变。`empty`（`-55`）才是固定的，也尊重用户换过的图标主题。

`icon_spec` 的解析规则（都有单测）：

- 先展开 `%SystemRoot%` 一类环境变量，再 trim 引号；
- 索引取**最后一个逗号**之后，且必须是整数；不是整数就把整串当路径（文件名里可以有逗号）；
- 负索引原样保留（`PrivateExtractIconsW` 用负索引表示资源 ID）；
- 空串、只有逗号 → `None`。

### 9.2 缓存与绘制

```rust
// image_cache.rs：键 bin-fixed + px，一次提取后永久缓存
pub fn bin_icon(&mut self, px: u32, cx: &mut Context<Self>) -> Option<Arc<RenderImage>>
```

```rust
// view.rs::icon_for
let got = if k == VirtualKind::RecycleBin {
    self.images.update(cx, |c, cx| c.bin_icon(frame.icon_px, cx))
} else {
    self.images.update(cx, |c, cx| c.shell_icon(&k.parsing_name(), frame.icon_px, cx))
};
```

其它虚拟项（此电脑、用户文件夹、控制面板…）仍走 shell 图标，不受影响。

### 9.3 桌面链路里不存在的东西

桌面侧没有 `recycle_full` 字段、`SystemVirtuals` 的 shell 询问、`BinFollow` / `BinWatch`、
`binwatch.rs` 目录监视或 `Coalescer::sender`；`ScratchVirtuals` 是 `NoVirtuals`。
因此桌面进程少一个监视器和一条线程。

菜单语义：`ItemCtx::bin_full` 不存在，`EmptyBin` 的判断是
`!ctx.read_only && !ctx.bin_locked`——**始终可用**，桶空时由 Windows 自己确认。

侧栏（文件管理器窗口的“回收站”项）是另一条路径，仍按自己的查询显示空/满，与桌面链路无关。

---

## 10. 测试与真机验证

### 10.1 单测

```powershell
cargo test --offline -p rf-core --lib desktop       # 177 passed
cargo test --offline -p rf-win  --lib desktop       #  82 passed（含 binicon 两条）
cargo test --offline -p rf-app  --lib desktop       # 177 passed
cargo test --offline -p rf-app  --lib settings      #  86 passed（含 index_wanted 四条）
cargo test --offline -p rf-app  --test standalone_config_dir   # 2 passed
```

纯逻辑都抽成了可测函数，这是这套代码的既有风格，新代码保持：

| 模块 | 测什么 |
|---|---|
| `list_view` | 列优先换列、列宽=本列最长名、三档递进、空桌面、横向滚动上限 |
| `select` | `renames_on_click` 的五种输入、`alone_at_cursor` 在选区变化后失效 |
| `menu_plan` | 查看子菜单顺序、空桶也可清空、只读/临时桌面的禁用 |
| `settings` | `index_wanted` 四象限 |
| `binicon` | 规格解析（负索引/引号/含逗号的路径/空串）、真实注册表键取图 |

### 10.2 真机脚本

在 `.workbuddy/`（已 gitignore），都是本机探针，不进仓库：

- `cpu_probe.py idle 10` / `watch 14`：按 500ms 采样进程 CPU，算单核占比；
- `thread_probe.py`：线程数与名字；
- `ui_probe.py shot NAME`：GDI 截图；点击坐标必须用**实际屏幕坐标**（1668×931），
  看图工具显示的是缩略图，别按缩略图算；
- `cdb -p <pid> -c "~*k 16;qd"`：抓各线程栈。**退出用 `qd`**，用 `q` 会把 debuggee 一起杀掉。

`PrintWindow(hwnd, mem, 2)` 抓 cover 窗口画面，再按 BGRA 转 BMP 放大，用于确认图标细节
（例如满桶机器上画的是空桶图）。

### 10.3 实测基线

| 场景 | 数值 |
|---|---|
| 空闲 CPU（无索引） | 0.16%–0.31% 单核 |
| 启动 14s 内 | 每 500ms 0–31ms，合计约 126ms |
| 空闲线程 | 47–48 |
| cover 层级校正（事件驱动） | 0.31%–0.47% 单核，桌面静止时不运行 |

---

## 11. 编译、运行与参数

```powershell
cargo build --offline -p rf-app --bin rustyfiles-desktop
cargo build --offline -p rf-app --bins          # 两个二进制都编
cargo build --profile fast -p rf-app --bin rustyfiles-desktop   # 无 LTO
```

```text
rustyfiles-desktop.exe --standalone-desktop
rustyfiles-desktop.exe --standalone-desktop --writable
rustyfiles-desktop.exe --standalone-desktop --monitor 2
rustyfiles-desktop.exe --standalone-desktop --all-monitors
rustyfiles-desktop.exe --standalone-desktop --view=icons
rustyfiles-desktop.exe --standalone-desktop --config-dir C:\rf-desktop-cfg
```

`--standalone-desktop` 也被 `rustyfiles.exe` 接受（兼容入口）。`--compact` 在独立版里恒为 true，
`--view=icons` 可覆盖首次的列表默认。

---

## 12. 已知限制与下一步

1. **多显示器各起一个加载器**：`--all-monitors` 每屏一个 `DesktopItems`，各自一个文件夹监视。
   要收敛的话走 `Hosted` / `Peers` 的 cover 模式：读一次 `source::load`，再 `for_canvas(i)` 分发。
2. **i18n**：桌面菜单提供 `zh-Hans` / `zh-Hant` / `en-GB` 译文；其余 40 多个语言回退英文，
   与仓库既有批量翻译流程一致。
3. **第二阶段裁剪**：目前是“独立进程 + 入口裁剪”，仍链接全部 crate。彻底瘦身需要
   `rf-core` / `rf-win` 的 feature gate（`desktop-only`）加一个独立 `rf-desktop` crate，
   细节见 `standalone-desktop.md` 第 5 节。
4. **侧栏回收站**属于文件管理器：仍查空/满，只在那个窗口打开时发生一次。
5. **`--writable` 下的文件操作**走 `status_center::transfer/delete`，但独立进程只建了 `OpsGlobal`
   进度汇、没有状态中心弹窗，异常提示由 `prompt` 在桌面窗口内显示；建议每次改动后跑一次复制/删除冒烟。
