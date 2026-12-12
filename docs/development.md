# 开发说明

## 技术基线

全部建立在现有开源生态之上，不自造窗口层、图形栈或 FFI：

- Rust edition 2024，`rust-version = 1.89`；二进制名 `ListDesk`，版本 `0.1.0`，不发布到 crates.io。
  crate 名是 `listdesk`，用户可见名称统一为「列表桌面 ListDesk」。
- 绘制与窗口：`cpui 0.1.4`（启用 `jpeg` 特性），纯 CPU 光栅化；其窗口层是 `winit 0.30`，
  无障碍信息走 `accesskit 0.25`，文本分段用 `icu_segmenter`，JPEG 解码用 `zune-jpeg`。
  CPUI 属于 Rust 新的原生 UI 方向（即时模式、纯 CPU 光栅、不依赖 GPU），本项目把界面整体
  交给它：`DesktopApp::ui()` 一次调用画出整个窗口，事件循环、绘制与无障碍树都不自己实现。
- Win32：`windows 0.62` 负责 shell / COM / GDI+ / DWM / UxTheme 等高层接口，`windows-sys 0.61` 负责
  窗口、注册表、线程、输入、剪贴板等底层调用；两者都是微软官方维护的绑定。
- 图标与版本资源：`embed-resource 3.0` 编译 `assets/icon/listdesk.rc`，无外部资源编译器依赖。
- Release profile：fat LTO、strip、`codegen-units = 1`、`panic = "abort"`；
  发布版使用 `windows_subsystem = "windows"`，调试版保留 stderr。

CPUI 0.1.4 没有公开窗口句柄、显示器 API、系统托盘、全局热键与单实例互斥，
`ContextMenu` 只是自绘控件。因此本项目自带 Win32 层：`cover` 管窗口与层级，
`tray` 管托盘与气泡，`single_instance` 管互斥，`ctxmenu` + `menu_owner` 管右键菜单。
改动这些模块时不要假设 CPUI 会提供对应能力。

## 进程模型

`src/main.rs`：先 `single_instance::acquire()`；第二个副本调用 `tray::notify_running_instance()`
请求运行实例弹气泡后返回。首个副本先 `OleInitialize` 再启动
`cpui::run_in_background(Options::new("ListDesk"), DesktopApp::new(settings))`：桌面枚举、Shell
图标与拖放都要求主线程已完成 OLE/STA 初始化，而 CPUI 要到创建窗口时才初始化它。

`DesktopApp` 的 `update` 在首帧用 `app.open_window(Window::MAIN, cover::options())`
打开覆盖窗口（标题 `ListDesk`，同时用于进程内按标题枚举 HWND）。列表在**第一帧的 `ui()`**
里加载（`load_pending`）：此时窗口已建好、OLE 已初始化、窗口尺寸也已知，第一帧就按真实
窗口尺寸画出完整列表，不会先出一帧空桌面。随后：

1. 起后台线程 `cover::attach_and_watch`：找到 HWND、安装窗口子类与 WinEvent 钩子并周期校正；
   首次确认「覆盖层在桌面宿主之上」时置一次重载请求并唤醒重绘，界面收到后重载列表，
   等价于用户手动「刷新」，不留下空桌面；
2. 等 `cover::is_ready()` 后弹「已启动」气泡；
3. 为用户桌面与公共桌面各起一个 `folderwatch`；
4. 起 `wallpaper::watch`，并按当前窗口尺寸加载壁纸。

之后主循环由 CPUI 驱动；后台线程只通过 `Waker` 唤醒界面。固定节奏读鼠标位置的只有悬停提示：
`start_hover_watch` 每 40ms 读 `cover::cursor_position()`，在 `relayout` 同步的命中快照上测试，
停约 450ms 后在轮询线程调 `shell_items::info_tip`（按文件元数据组合类型、大小与修改日期，
虚拟项给系统说明文字），拿到文本再唤醒绘制；命中变化、移出窗口或进入改名态即清除。位置避让由纯函数
`tip_position` 计算并有单测。
鼠标、键盘、右键与拖放先进入 `pending_*` 字段，在同一帧的 `update` 里处理并重绘，
选中反馈不等待额外唤醒。退出由 `stop` 标志与 `Waker` 让主循环结束。

## 模块职责

| 模块 | 职责 |
|---|---|
| `main.rs` | 单实例、默认设置、启动 CPUI 主循环 |
| `build.rs` | 编译资源脚本，把图标与版本信息嵌入 exe |
| `desktop_app.rs` | 应用状态、输入分发、选择、改名、刷新、菜单动作、悬停提示轮询与绘制、生命周期 |
| `cover.rs` | 覆盖窗口选项、HWND 查找、z-order 校正、DPI 与逻辑/物理坐标换算、鼠标回退位置 |
| `shell_items.rs` | shell 命名空间枚举、图标提取、显示名、排序、打开、属性、悬停信息提示、删除、新建文档 |
| `layout.rs` | 纯函数列表布局：列宽、行位置、命中与选中移动 |
| `ctxmenu.rs` | 三套菜单的命令集与弹出流程，菜单动作的 `Action` 枚举 |
| `menu_owner.rs` | `MF_OWNERDRAW` 菜单外壳与项绘制、按显示器 DPI 的度量、DWM 圆角 |
| `clipboard.rs` | `CF_HDROP` 读写与剪贴板序号 |
| `folderwatch.rs` | `ReadDirectoryChangesW` 监视桌面目录并合并唤醒 |
| `wallpaper.rs` | 壁纸路径、GDI+ 解码与缩放、注册表变化监视 |
| `tray.rs` | `Shell_NotifyIcon`、托盘菜单、自绘气泡、二次启动通知 |
| `autostart.rs` | 当前用户 Run 项的读取与写入、启动应用禁用标记的兼容 |
| `bandizip.rs` | 检出 Bandizip、入口判定、压缩包命名，启动它压缩或解压，不跟踪结果 |
| `settings.rs` | 进程内设置与三档图标常量 |
| `single_instance.rs` | 会话级命名互斥体 |
| `menu_lab.rs` | 调试用菜单实验台，只在调试构建编译、由 `--menu-lab` 启动 |

## 窗口与层级

- **取 HWND**：CPUI 不暴露句柄，`cover::find_cover_window` 在本进程内按标题枚举顶层窗口，
  结果缓存在 `COVER_HWND`；窗口失效后重新枚举。
- **窗口选项**：按主屏工作区（`SPI_GETWORKAREA`，物理像素）换算成逻辑位置与尺寸后铺满，
  `WS_POPUP`、无边框、不抢焦点、不进任务栏、不透明、不穿透。任务栏占着工作区之外的那一条，
  覆盖层在结构上盖不到它，不必再靠抢一帧让位；自动隐藏打开时工作区就是整屏，窗口随之变回整屏。
- **外框校正**：CPUI 的 `request_inner_size` 设的是客户区，无边框窗口在 192 DPI 下外框仍带约
  13px 的不可见边框，窗口会落到工作区之外（如 `(-13,-13) 3866x2186`），壁纸四边各被裁 13px。
  `fit_to_work_area` 在 `reinsert` 里按工作区物理像素 `SetWindowPos`，客户区正好等于工作区。
  任务栏挪边、改高度、开关自动隐藏都会广播 `WM_SETTINGCHANGE`，子类据此立刻置位重排，
  外框在百毫秒内跟到新工作区，不必等一秒级自检。
- **列表排版区**：窗口等于工作区，列表取工作区在窗口内的部分（`work_area_physical` 返回物理四边，
  减去 `client_origin_physical` 给出的客户区原点，`sync_work_rect` 换成逻辑矩形）。
  任务栏在上下左右任意一边时这块区域都正好等于窗口，列数与行数按可用宽高算；
  `relayout` 把从 `(0,0)` 起算的布局整体平移到工作区左上角。
- **层级**：不用 `WS_EX_TOPMOST`。子类拦截 `WM_WINDOWPOSCHANGING`，把请求的插入位置改成
  `insert_after` 给出的窗口；已经正确时保留 `SWP_NOZORDER`。
- **不声明全屏应用**：自动隐藏时覆盖层铺满整屏，Shell 会按全屏应用处理它：激活时撤掉任务栏的
  `WS_EX_TOPMOST` 并把任务栏排到覆盖层下方，不透明的覆盖层于是把任务栏整条挡住。
  `attach_and_watch` 在安装子类后调用 `SetPropW(hwnd, L"NonRudeHWND", 1)`，声明它不是全屏窗口，
  Shell 跳过对它的全屏自动判定，任务栏不再被降级。属性挂在 HWND 上，显示之后设置同样生效，
  不必隐藏再显示，Explorer 重启后也不必重设。
- **插入位置**：`insert_after` 默认返回「桌面宿主上方紧邻的窗口」；任务栏被 Shell 因别的原因
  （开始菜单、显示桌面预览）降级、不再是置顶窗口且仍排在宿主附近时，改返回任务栏本身，
  覆盖层插到任务栏下方，不透明的覆盖层不会挡住它。向上找任务栏有步数上限，
  任务栏离得太远说明它上面还压着别的窗口，此时不跟过去。
- **宿主发现**：先找 Progman 下的 `SHELLDLL_DefView`；找不到再枚举 WorkerW。
  Win32 的 `SetWindowPos(hwnd, insert_after, …)` 是把窗口放到 `insert_after` 下方，方向不能反。
- **事件驱动**：`SetWinEventHook` 监听前台切换、最小化结束与 z-order 变化，
  只置位 `NEEDS_REINSERT`，由钩子线程合并后执行 `reinsert`；另有一秒级自检兜底。
  合并窗口从第一个事件起算，之后到来的事件不再顺延：任务栏隐藏与恢复会连发几十毫秒的
  z-order 事件，顺延式合并会把校正一直往后推，直到动画结束才动。
- **任务栏让位检查**：Explorer 调整任务栏自身的 z-order 不给本进程发事件，而且它降级任务栏时
  就把任务栏插在桌面宿主正上方——那里可能正是覆盖层所在的槽位，不透明的覆盖层会把它整条挡住。
  事件钩子与主循环共用同一个消息泵，重排期间会被拖住几十毫秒，所以这项检查放在独立线程
  `spawn_tray_watchdog` 里：每 2ms 读一次任务栏扩展样式（句柄缓存，Explorer 重启后由 `IsWindow`
  检出再查），只在任务栏已降级时从覆盖层往下按上限找它，找到就 `SetWindowPos` 让到任务栏下方。
  余下的延迟是 `SetWindowPos` 等界面线程放行的一帧时间，实测遮挡稳定在一帧左右。
  窗口与任务栏矩形不相交时（只铺工作区、任务栏在它外面）覆盖层根本挡不到任务栏，
  线程降到 20ms 只做存在性检查；是否相交由每秒自检按 `rects_overlap` 算一次，存在
  `TRAY_OVERLAP` 里。
- **外框校正只在必要时**：`fit_to_work_area` 先比对当前外框，已经正好贴合工作区就直接返回；
  `reinsert` 在已经就位时也不调 `SetWindowPos`，因此它可以被上面的高频检查反复调用，
  不会引起整窗重排。「已就位」按目标位置判定：目标是任务栏时看它下方紧邻窗口是不是覆盖层，
  目标是桌面宿主时看宿主上方紧邻窗口是不是覆盖层。不能统一用「插入目标的直接下方」，
  因为插入目标可能是置顶窗口，覆盖层只能落到非置顶层顶端，会变成每秒重排一次。
- **坐标**：CPUI 用逻辑像素，系统指标与鼠标位置是物理像素。
  `cover::dpi_scale()` / `window_dpi_scale()` 读取 DPI；`logical_to_screen` 用 `ClientToScreen`
  转物理；`cursor_position` 用 `GetCursorPos` + `ScreenToClient` 转回逻辑。

## 渲染

- **壁纸**：`wallpaper::load(Some(target))` 用 GDI+ 解码，目标尺寸为
  `min(原图, 主屏物理尺寸)`（`screen_size_physical`）；用 `InterpolationModeHighQualityBilinear` 与
  `PixelOffsetModeHighQuality` 缩放，锁定位图后转 RGBA，交给 `Bitmap::from_rgba`。
  任何一步失败回退 CPUI 的全尺寸 JPEG / PNG 解码。这样 CPUI 不会为「绘制尺寸小于位图」
  再生成一份常驻的平均缩放副本。解码目标必须是整屏而不是窗口：窗口只铺工作区，
  按窗口尺寸解码会把图压扁，再按整屏比例画就走形。
- **壁纸绘制尺寸**：`wallpaper_draw_size` 以横向为准，宽度恒等于屏幕宽，高度按原比例换算。
  高度超出屏幕（如 1920×1200 源图撑满 3840 宽后为 2400 高）时上下对称裁掉，不足时垂直居中留边；
  两种情况都不压缩、不留左右黑边。壁纸按整屏坐标绘制：偏移由 `wallpaper_offset` 减掉
  屏幕原点在客户区里的位置（`screen_origin`），任务栏那一侧由窗口边界裁掉，画面不随窗口位移。
- **列表**：`layout::list_layout` 是纯函数，输入名称、窗口尺寸、图标框、行高、行距与字宽估算，
  输出每项的矩形；列宽取该列最长名称。桌面项图标按物理像素取图，绘制时缩放到逻辑图标框。
- **标签**：shell 图标还原预乘 alpha；标签在浅色壁纸上带淡描边与右下方投影。
- **改名层**：选区按真实字形宽度计算；光标 1 物理像素、约 530ms 闪烁；IME 预编辑文本
  与候选位置由 `ui.set_ime_caret` 跟随插入点。
- **选中**：多选统一画底色，主项记录光标位置；剪切项整体降透明度。

## 输入与文件操作

- **鼠标**：单击选中；双击用 500ms 判定，只打开被点项并收拢为单选；选中项慢点一次进入改名；
  右键先把选中底色切到该项再弹菜单。
- **键盘**：方向键与 Home/End/PageUp/PageDown 移动，Shift 扩选；Enter 打开、F2 改名、
  F5 / `Ctrl+R` 刷新、Delete / `Shift+Delete` 删除、`Ctrl+Z/Y` 撤销重做、`Alt+Enter` 属性、
  `Shift+F10` 菜单、`Ctrl+C/X/V` 剪贴板、路径复制与三档图标切换。
- **改名**：默认选主名（文件不含最后一个扩展名与前面的点）；输入不带扩展名时保留原扩展名；
  回车或点击别处提交；F2 以外的慢点路径与双击判定共用计时。
- **剪贴板**：`CF_HDROP` 与 Explorer 互通，Shell 路径统一反斜杠（否则
  `SHCreateItemFromParsingName` 返回 `0x80070057`）。复制可重复粘贴并追加序号；
  桌面空白菜单的「刷新」记录当前剪贴板序号，序号未变化前不提供粘贴。
- **删除与撤销**：删除走 shell 文件操作并允许进回收站；撤销按原始路径从回收站还原，
  重做重新删除最近一项。批量操作与单项共用同一条 `selected_paths` 链路。
  改名、删除、撤销 / 重做、粘贴、新建与拖入都在入口检查写开关，关闭时直接返回。
- **拖入**：CPUI 的拖放落到 `pending_drops`，写开关打开时复制到桌面目录，同名追加序号。
- **新建文档**：使用内置空白模板生成文本文档、Word、Excel、PowerPoint 文件，不依赖 Office。
- **Bandizip**：只负责启动它，本进程不压缩任何数据。安装目录取自 `HKLM` / `HKCU` 的
  `Software\Bandizip` 下 `ProgramFolder`，命令入口按 `Bandizip.exe`、`bc.exe`、`bz.exe`
  依次探测；压缩用 `c`，目标名在弹菜单时算好并写进菜单文字，解压用 `x -target:auto`。
  子进程固定工作目录、`CREATE_NO_WINDOW`、stdout/stderr 置空，启动后不等待，也不依据退出码
  回报结果。

## 菜单系统

`ctxmenu.rs` 定义三套命令集（桌面项、桌面空白、托盘）与 `Action`；弹出统一用
`CreatePopupMenu` + `TrackPopupMenu`，项由 `menu_owner` 自绘：

- 行高比系统默认增加 6px，行高基准是实测 22px，不用 `SM_CYMENU` 的 20px。
- 行高、宽度补偿、字号、分隔线与箭头按窗口所在显示器的 DPI 同比缩放；
  宽度补偿只对差值取整一次，避免 125% / 175% 双重取整漂移。
- 菜单外壳用 UxTheme 部件重绘背景、边框、分隔线、悬停、勾选栏与箭头，
  并向 DWM 申请小圆角；Win10 没有该属性，退回窗口区域裁切，半径 6 逻辑像素，
  与 Win11 小圆角视觉接近。user32 会在窗口定位、显示阶段覆盖区域，所以每次合图前先查
  现有区域：只在缺失或尺寸不符时重设，避免重复 `SetWindowRgn` 把窗口反复重新定位。
  重设区域时 `SetWindowRgn` 的重绘参数必须为 0：为 1 会让
  系统把整窗标记为无效并重画一次，经典菜单在这轮 `WM_NCPAINT` 里画回 1px 立体边框、
  把右侧与底部内边距刷成 `COLOR_MENU`，而这步正排在整窗合图之后，菜单会带上一条
  原生边框，直到下一次合图才消失（表现为“首帧是原生样式，鼠标移进去才变”）。
- 菜单只有 `HMENU`，没有公开的窗口句柄：`WM_MEASUREITEM` 阶段用 `EnumThreadWindows`
  按类名 `#32768` 认领本线程唯一的未绑定菜单窗口，换上子类过程，因而首帧之前
  绑定与圆角都已就绪；候选窗口不唯一时跳过，留给绘制阶段确认。
- 子菜单重建后重新绑定绘制并再次申请圆角；箭头为 1 逻辑像素线宽的线条式折线，
  在项行内补画，整窗合图消除系统重复箭头。
- 桌面空白菜单宽度在原生基础上加宽 15%，首末项留白对称。
- 绘制时序：`WM_DRAWITEM` 把当前项直接画进系统给的 `hDC`。Win10 给的是宿主缓冲 DC，
  `WindowFromDC` 反查为 NULL，画到窗口 DC 上会被宿主随后的拷贝覆盖；窗口认领不到
  或尚未定尺寸时按系统给的 `rcItem` 直绘，保证首帧就有文字。整窗合图（外壳、全部行、
  箭头）在回调之外做：`WM_DRAWITEM` 投递私有消息、`WM_PAINT` 在原过程之后补画、
  并在窗口首次定尺寸时排若干轮 20ms 的延迟合图兜底。合图是幂等的，重复绘制不可见。
- 菜单窗口的首帧不走 `WM_PAINT`：宿主用 `WM_PRINT`（`PRF_NONCLIENT|PRF_CLIENT`）把整个
  窗口打印进自己的缓冲，再整块拷回窗口。经典菜单窗口带 3px 非客户区（200% 实测窗口
  379x429、客户区 373x423、客户区原点偏移 (3,3)），原过程会在这圈非客户区里画 1px 立体
  边框与原生底色；同一遍打印里的客户区绘制又被裁在客户区内，于是首帧四边留着原生边框，
  直到鼠标划进菜单触发下一轮合图（表现为“首帧有深色边框，鼠标一晃才变”）。因此 `WM_PRINT`、
  `WM_PRINTCLIENT` 与 `WM_NCPAINT` 都由本模块接管：把这些 DC 整窗画成菜单主题并跳过原过程，
  宿主拷上屏幕的就是最终样式。
  高 DPI 下菜单项绘制还会早于窗口定位、显示，那时排的合图必然失败，所以“窗口不可见”的
  失败不计入延迟合图轮数，窗口显示出来时再补投一次合图。
- `WM_DRAWITEM` 的 `hDC` 有两种坐标原点：覆盖整窗的 DC 以窗口左上为原点；
  只有客户区大小的 DC（宿主缓冲）以客户区左上为原点，窗口四周各有 3px 非客户区
  （实测窗口 238x186、客户区 232x180）。本模块布局用的是窗口坐标，若一律按窗口坐标画进
  客户区大小的 DC，这一帧在屏幕上整体右下偏 3px：悬停项时文字与箭头“抖”一下，子菜单首帧
  像多盖了一层向左上挪的遮罩，直到下一轮整窗合图盖掉。
  所以绘制前按 DC 的裁剪框判断坐标系：裁剪框等于整块客户区时按「窗口比客户区大出的
  一半」换算行矩形与箭头（`dc_offset_from_clip`，封顶 16px），其余情况按 0 处理。
  不能用 `GetDCOrgEx`：子菜单窗口首次绘制时尚未定位，窗口矩形与客户区 DC 原点都是 (0,0)，
  量出来永远是 0 偏移，这正是「多展开几次二级菜单就抖动」的成因。
- 圆角区域只在缺失或尺寸不符时才设置：`SetWindowRgn` 会重算非客户区并重新定位窗口，
  子菜单刚显示时连排几轮合图，每轮重设会让窗口在淡入期间被反复重定位，表现为刚展开时整体抖一下。

不要换回 `IContextMenu`：桌面项「重命名」会交给不存在的视图，空白菜单会同步加载
第三方 Shell 扩展、右键后转圈。也不要换成 CPUI 的自绘 `ContextMenu`，它拿不到原生条目。

排查菜单绘制时用 `set LISTDESK_MENU_LOG=1` 再启动，日志写到 `%TEMP%\listdesk-menu.log`，
记录每次 `WM_DRAWITEM` 的窗口矩形、绑定/尺寸变化，以及菜单窗口收到的消息号。
调试构建另有 `ListDesk.exe --menu-lab`（`LAB_MODE=plain|cover|cover-fg|tray`）单独弹一个同款
菜单，不必接管桌面就能抓帧，收起时把 `TrackPopupMenu` 返回的命令号打到 stderr。`tray` 用
隐藏的零尺寸宿主、并在窗口过程里弹菜单，模拟托盘回调，用来验证点击后能否拿回命令号。
实验台按产品一致设为每显示器 V2 DPI 感知：不设成同样感知就退化成 96 DPI 的虚拟坐标，
宿主绘制路径也跟着变，高 DPI 下才出现的问题无从复现。

## 托盘与单实例

- 托盘在后台线程创建一个不显示的顶层窗口（`WS_POPUP` + `WS_EX_TOOLWINDOW`）作为消息宿主：
  `TaskbarCreated` 是广播消息，只有顶层窗口收得到。图标身份 GUID 由 exe 完整路径派生：
  同一路径重启沿用同一条目与用户设置，换目录则得到一条新的有效身份。Windows 把 GUID 与
  首次注册时的二进制路径绑定，固定 GUID 在 exe 改名或搬移后会加不上图标，设置页还会留下
  一条条失效条目。添加后必须 `NIM_SETVERSION` 到 v4；回调消息是 `WM_APP + 1`，左键是
  `NIN_SELECT` / `NIN_KEYSELECT`、右键是 `WM_CONTEXTMENU`，菜单走同一套 `menu_owner`。
- 图标添加失败（登录早期 Explorer 还没建好托盘）时保留消息循环，按 2 秒间隔重试；同时
  监听 `TaskbarCreated`，Explorer 重启后重新添加。
- 托盘图标用 `LoadImageW` 按 `SM_CXSMICON`（配合系统 DPI）精确取帧，不用 `LoadIconW`：
  后者只挑最接近的一帧（通常是 32px），交给托盘后再由 Explorer 缩到 16px，小尺寸下笔画
  糊在一起。`listdesk.ico` 的 16/20/24/32 帧为这些像素尺寸单独绘制，图形铺满画布，不靠
  系统缩放；加载失败才退回共享的系统图标，此时不销毁句柄。
- 气泡是自绘置顶窗口：不经过 `Shell_NotifyIcon` 的气球，也不等托盘图标就绪，图标加不上时
  照样提示；`HTTRANSPARENT` 鼠标穿透、箭头光标、定时销毁。
- 二次启动通知：第二个副本按类名找到运行实例的隐藏托盘窗口，投递注册消息，
  实例收到后弹「已在运行」气泡。
- 开机启动：托盘菜单项每次弹出时从注册表读取勾选状态。勾选写入
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 的 `ListDesk` 值（带引号的 exe 绝对路径），
  取消则删除该值；系统「启动应用」页面里的禁用标记（`StartupApproved\Run`，首字节 3 为禁用）
  会让菜单显示未启用，重新勾选时一并清除。切换结果用气泡反馈。
- 退出走托盘或桌面空白菜单，置 `stop` 后 `Waker` 唤醒主循环结束；`tray::shutdown` 移除图标。

## 设置与生命周期

设置全部在内存，不读写配置文件：接管开关、写开关、三档图标、排序依据与方向、隐藏文件。
默认开启接管与写操作、中图标、名称升序、不显示隐藏文件。关闭写开关只拦截改名、删除、
撤销 / 重做、粘贴、新建与拖入，选中、打开、复制、剪切与刷新不受影响。重启恢复默认。
唯一持久化设置是开机启动，默认关闭，状态存在当前用户的 Run 项里。

## 构建、测试与发布

```bash
cargo check --offline --all-targets
cargo test --offline
cargo build --release --offline
```

单元测试覆盖纯布局、三档常量、排序与文件夹优先、DPI 换算（含 3840×2160 @ 200% 与
3840×2080 工作区）、壁纸绘制尺寸（16:9 零裁剪、1.6 比例上下裁切、超宽留边）、壁纸整屏坐标偏移
（任务栏在四边时的屏幕原点换算）、工作区在客户区里的逻辑矩形（任务栏在上下左右四边）、
覆盖层与任务栏矩形是否相交、菜单度量（96–240 DPI）、改名辅助、写开关拦截、剪贴板去重、
回收站元数据等。
界面行为用 `PrintWindow(hwnd, memdc, 2)` 抓帧验证；层级必须在 Win+D、切换程序、
开关菜单后实测；内存用真机静置采样，区分启动解码峰值与静置常驻值。

资源嵌入：`build.rs` 用 `embed-resource` 编译 `assets/icon/listdesk.rc`，把 ICO 与
`VS_VERSION_INFO` 写进 exe。托盘按资源 ID 1 加载同一图标，加载失败才退回系统默认图标；
任务管理器显示名来自 exe 文件名与版本信息中的 `FileDescription`。

发布：`dist/ListDesk/` 放 exe、README、`SHA256SUMS.txt`、`LICENSE`、`THIRD-PARTY-NOTICES.md`、
`CPUI-LICENSE`、`CPUI-NOTICE`；
打包 `dist/ListDesk-x64.zip`；同步根 README 与 dist 副本的产物大小与 SHA-256。

## 调试

- 层级：`LISTDESK_COVER_LOG=1`，日志写 `%TEMP%\listdesk-cover.log`，每行带毫秒时间戳，
  记录接管、`NonRudeHWND` 设置、每次 `reinsert` 的插入目标与任务栏看门狗的让位记录。
- 键盘与剪贴板链路：`%TEMP%\listdesk-actions.log`，只记动作，不记输入文本。
- 菜单绘制：`LISTDESK_MENU_LOG=1`，日志写 `%TEMP%\listdesk-menu.log`。
- 代码里 `#![allow(unsafe_code)]` 只开在 Win32 模块；新增 unsafe 尽量收在模块内的小函数，
  用 `// SAFETY:` 说明句柄与缓冲区生命周期。

## 已知边界与待验证项

- 只实现主屏，多显示器逐屏绘制、跨屏 DPI 切换未实现。
- 只有列表视图：没有图标网格、图标拖动、视图切换、「查看」菜单。
- 只面向 Windows x64：其他 Windows 版本与 ARM64 未验证；不规划跨平台。
- 从 Explorer 反向粘贴、`Ctrl+X` 跨目录移动未真机验证。
- 壁纸跟随链路已实测：Windows 聚焦换图会写 `HKCU\Control Panel\Desktop`（`REG_NOTIFY_CHANGE_LAST_SET`
  命中），`Wallpaper` 值改指向新的 `DesktopSpotlight\Assets\Images\image_N.jpg`，解码源图立即可读。
  轮播（每分钟重写 `TranscodedWallpaper`）也会命中，代价是每次约 32MB 的瞬时尖峰。
  聚焦下载图走同一套键写入，但本机尚未成功拉取过内容（`RetrieveIrisContentSuccess=false`），未实测。
- 启动时间、8 小时稳定性采样、运行中修改缩放比例尚未验证。
- Win10 的菜单圆角、悬停、箭头与首帧文字已在本机抓帧确认；Win11 走 DWM 圆角与
  窗口 DC 分支，首帧与子菜单箭头仍需在 Win11 上复核。
