# AGENTS.md

本文件是 ListDesk 的实现约定，放在仓库根以便各类 harness 自动读取，面向在本仓库工作的开发者与 AI 代理。
文档分工固定为三份：本文件管约定，`docs/product.md` 管产品行为与验收，`docs/development.md` 管架构与开发流程。
根目录 `README.md` 是对外发布说明，不承载实现细节。

## 项目定位

Windows x64 上的独立桌面进程。用 CPUI 以纯 CPU 绘制桌面层：壁纸、图标、标签与列表视图
都由本进程绘制；不打开文件管理器窗口，不注册默认文件管理器，不修改 Explorer 的 shell 注册表项。
覆盖窗口与 Explorer 桌面共存，退出后桌面恢复原样。

交互以鼠标为主、键盘为辅；产品范围只到日常桌面操作，只针对 Windows 用户，不做跨平台。
今后改动以更稳定、更无感为目标，不扩成管理工具。

产品的唯一名称是「列表桌面 ListDesk」，中文不简写为「列桌」。工程代号、crate 名、exe 文件名、
任务管理器显示名、窗口类名、互斥体名、托盘提示与气泡标题都用 ListDesk；仓库与代码里不再出现
立项时的临时名。

## 文档规范

- 只维护 `AGENTS.md`、`docs/product.md`、`docs/development.md` 三份文档；不要新增零散文档。
- 文档写最终态：不写「本轮修复」「改前改后」「旧版本」这类补丁式描述。
- 版本号、依赖版本、HEAD、产物大小、SHA-256 一律现场读取，不写进文档。
- 改动行为时同步改 `docs/product.md`；改动机制或模块边界时同步改 `docs/development.md`；改动约定时改本文件。

### 文档查阅

默认不读 `docs/`，只在下面的判断需要依据时才读，且先 `Grep` 章节标题定位，只读命中章节。

| 场景 | 读哪一节 |
|---|---|
| 改交互、默认值、菜单命令、快捷键 | `product.md`：功能范围、核心交互 |
| 判断某个要求是否越界或已被取舍 | `product.md`：非目标与已知边界 |
| 补验收项或单测覆盖范围 | `product.md`：验收清单、性能与质量 |
| 新增模块、跨模块改调用、确认职责归属 | `development.md`：模块职责 |
| 层级、z-order、DPI、逻辑/物理坐标 | `development.md`：窗口与层级、渲染 |
| 右键菜单、托盘、气泡、单实例 | `development.md`：菜单系统、托盘与单实例 |
| 打包发布、profile、调试日志、待验证项 | `development.md`：构建、测试与发布、调试、已知边界与待验证项 |

- 不读的情况：改已定位文件内的局部缺陷、纯重构不改行为、改注释或文案、跑构建、看日志。
- 一次只读命中章节，不整份通读；结论与文档冲突时先报给用户再动手。
- 表中章节名是定位键，须与 `docs/` 实际标题逐字一致；`docs/` 新增、改名或删除章节时同一次改动同步本表，
  改完用 `grep -n '^## \|^### ' docs/product.md docs/development.md` 核对，每个引用都要命中真实标题。

## 目录

- `src/`：全部实现，模块职责见 `docs/development.md`。开机启动只写当前用户 Run 项，不动系统级位置。
- `assets/icon/`：图标与资源。`listdesk.rc` 由 `build.rs` 编译，只引用 `listdesk.ico`；
  `listdesk.svg` 是该图标的设计源，`listdesk-<尺寸>.png` 是同一套图的逐尺寸导出。
  只保留在用的图标，新草稿验证完即删，不留在仓库里。
- `assets/new/`：新建 Office 文档的空白模板，由 `include_bytes!` 嵌入 exe。
- `docs/`：`product.md` 与 `development.md` 两份实现文档；本文件在根目录。
- `tools/`：维护脚本，当前只有生成 `THIRD-PARTY-NOTICES.md` 的声明生成器。
- `dist/ListDesk/`：便携发布目录（`ListDesk.exe`、`README.md`、`SHA256SUMS.txt`、
  `LICENSE`、`THIRD-PARTY-NOTICES.md`、`CPUI-LICENSE`、`CPUI-NOTICE`）；
  `dist/ListDesk-x64.zip` 是同样的内容打包。
- 根目录 `README.md` 与 `LICENSE` 发布时复制进 `dist/ListDesk/`，两份保持一致。

## 协作与汇报

- 收到指令直接执行；只有缺关键参数、需要授权或与红线冲突时才提问，不逐段征求确认。
- 汇报以结果开头：结论、命令结果的含义、改动的文件与未决项；不复述探索过程，不贴完整输出。
- 简单问题简单答，一两句话即可，不加标题、清单与代码块。
- 工具与大段命令输出只把摘要留在上下文，原文落到 `.tmp/`（已被 git 忽略），汇报里给出相对路径，需要时再读；
  结果很短或下一步还要直接引用时不落盘。
- 落盘文件只保留命令、输出与时间戳，不含密钥、令牌与个人信息；任务收尾后按需覆盖或删除。

## 上下文预算

- 定位先 `Grep`/`Glob` 拿行号，再 `Read` 带 `offset`/`limit` 读片段；长文件不整份通读，不出现「读到末尾」式的全量读取。
- 同一文件的读取结果当轮复用；确需重读只看改动附近的行，不复述已读内容。
- 日志排查先 `Grep` 关键行，只把命中的几十行拉进上下文；整份日志留在 `%TEMP%` 或按上节落 `.tmp/`。
- 构建、测试、抓帧的长输出只留结论与失败行，成功路径不贴原文。
- 探索有结论后另起分支继续（带上下文的 Fork 或新对话 + 交接要点），不把废弃的试错一直背在上下文里；
  同一探索不重复重启，重启前先用一两句话记下已排除的可能。
- 界面上的「折叠」只改显示，不减少发送给模型的上下文；省 token 靠上面的读取粒度与分支，不靠折叠。

## 构建与验证

```bash
cargo check --offline --all-targets
cargo test --offline
cargo build --release --offline
```

- 每次改动单独通过 `cargo check --offline --all-targets`，不留警告。
- 涉及行为的功能改动补单元测试并跑 `cargo test --offline`。
- 发布用 release 构建；profile 固定 fat LTO、strip、单 codegen unit、`panic = "abort"`。
- 发布版是 Windows GUI 子系统，双击不出现控制台；调试构建保留 stderr。
- **不要在本机直接运行 `ListDesk.exe`**：它会接管当前桌面。界面验证用离屏渲染、
  `PrintWindow` 抓帧或由用户在真机执行；布局与换算优先用纯函数单测覆盖。
- 真机验证至少覆盖 100% 缩放与 4K 200%；层级必须在 Win+D、切换程序、开关菜单后实测。

## 提交与发布

- 一个任务一个提交；提交信息用中文一句话说明结果。
- 未经明确要求不 push，不改写历史。
- 发布时按顺序：`check` → `test` → `build --release` → 更新 `dist/ListDesk/ListDesk.exe`、
  `SHA256SUMS.txt` 与 `dist/ListDesk-x64.zip` → 同步根 `README.md` 与 dist 副本（含产物大小与 SHA-256）。
- 分发包必须保留本项目 `LICENSE`、`THIRD-PARTY-NOTICES.md`，以及 CPUI 的 `CPUI-LICENSE` 与 `CPUI-NOTICE`。
- 依赖增删后重新生成 `THIRD-PARTY-NOTICES.md`（按链接进二进制的组件列出名称、版本、许可证与版权行）。
  许可证不得引入 copyleft：`LGPL` / `GPL` / `MPL` 等需先确认再决定。

## 实现红线

1. **CPUI 0.1.4 缺的能力自己补**：没有公开 HWND、系统托盘、全局热键、单实例互斥；
   这些都由本项目的 `cover`、`tray`、`single_instance` 等模块实现，不要假设 CPUI 自带。
2. **层级不用 topmost**：覆盖窗口不用 `WS_EX_TOPMOST`。用窗口子类拦截 `WM_WINDOWPOSCHANGING`，
   配合 `SetWinEventHook` 事件校正，把窗口插到桌面宿主上方紧邻的窗口之后；宿主先找 Progman 下的
   `SHELLDLL_DefView`，找不到再枚举 WorkerW。Win32 的 `SetWindowPos(hwnd, insert_after, …)`
   是把窗口放到 `insert_after` 下方，方向不能反。
3. **覆盖层不透明，壁纸自己画**：CPUI 的 `transparent` 走 layered window，与窗口子类行为不能假设；
   壁纸取 `HKCU\Control Panel\Desktop` 的 `Wallpaper`，回退 `TranscodedWallpaper`，只读不写。
4. **壁纸按绘制尺寸解码**：解码时就缩放到主屏物理像素尺寸（`min(原图, screen_size_physical)`），
   避免 CPUI 为「绘制尺寸小于位图」常驻一份缩小副本；GDI+ 失败才回退 CPUI 的全尺寸解码。
   解码目标跟着绘制尺寸走，窗口只铺工作区，按窗口尺寸解码会把图压扁。
   绘制时宽度撑满屏幕、高度按原比例换算（`wallpaper_draw_size`）：超出屏幕的上下部分对称裁掉，
   不足时垂直居中留边，两种情况都保持宽高比，不压缩形变；偏移由 `wallpaper_offset` 减掉
   屏幕原点在客户区里的位置，任务栏那一侧交给窗口边界裁掉。
5. **右键菜单用 `TrackPopupMenu` + 自绘项**：命令集由本项目维护，`menu_owner` 处理
   `WM_MEASUREITEM` / `WM_DRAWITEM`。不要换回 `IContextMenu`：桌面项「重命名」会依赖不存在的视图，
   空白菜单会同步加载第三方 Shell 扩展、右键后转圈；也不要用 CPUI 的 `ContextMenu` 替代。
   自绘只画当前行，整窗合图必须在 `WM_DRAWITEM` 之外做（宿主可能已把 DC 裁剪到该项矩形），
   否则 Win10 上首次弹出会只剩底色、鼠标划进去才出文字。
6. **坐标先分清逻辑与物理**：CPUI 用逻辑像素，系统指标与鼠标位置是物理像素。
   覆盖窗口按主屏工作区（`cover::options`）铺满，`reinsert` 再用 `fit_to_work_area`
   按物理像素把外框校正回工作区；任务栏占着工作区之外那一条，结构上盖不到它。
   列表只排在工作区里（`cover::work_area_physical` → `DesktopApp::sync_work_rect`），
   壁纸按整屏坐标绘制、由窗口边界裁掉任务栏一侧，所以 `self.window_size` 只是窗口大小，
   屏幕尺寸一律走 `cover::screen_size_logical` / `screen_size_physical`。
   回退鼠标坐标按窗口 DPI 换算；菜单用 `ClientToScreen`。
   菜单行高、宽度、字号、分隔线按窗口所在显示器 DPI 同比缩放，行高基准是实测 22px。
7. **设置只在内存**：不读写任何配置文件；开关全部放在托盘菜单与桌面右键菜单，重启恢复默认。
   唯一例外是开机启动：它必须持久化，且只写当前用户的 `HKCU\...\Run` 值，默认关闭、可随时取消。
8. **桌面视图是列表**：不实现图标网格、图标拖动、视图切换或文件搜索；不要为这些预留结构。
9. **不碰 Explorer**：不结束 `explorer.exe`，不改 shell 注册表项，不注册成默认文件管理器。
10. **不把第三方 Shell 扩展拉回菜单**：桌面空白菜单只保留本项目能可靠执行的命令，右键立即弹出是刻意取舍；
    桌面项菜单里的 Bandizip 入口是直接启动已安装程序，不加载任何 Shell 扩展。
11. **单实例按会话隔离**：互斥体名为 `Local\ListDesk-<用户名>`；第二个副本只请求运行中的实例弹气泡，
    然后退出。
12. **范围只到日常桌面操作**：不为「更全能的工具」增加功能；鼠标为主、键盘为辅。新增能力只用于补齐
    既有交互（如框选这类选择方式）或把专业工作交给已安装的工具（如 Bandizip），不内置压缩这类子系统。

## 调试

- 层级问题：设 `LISTDESK_COVER_LOG=1`，日志写到 `%TEMP%\listdesk-cover.log`。
- 键盘与剪贴板链路：动作日志写到 `%TEMP%\listdesk-actions.log`，只记动作，不记输入文本。
- 抓帧：按窗口类名与进程 ID 枚举窗口，用 `PrintWindow(hwnd, memdc, 2)` 取图。
- 内存：真机静置采样专用工作集，区分启动解码峰值与静置常驻值。
