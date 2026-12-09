# cpui-desktop 项目约定

本文件是 `cpui-desktop` 的施工约定与事实来源。项目是 Windows x64 上的独立桌面进程：
用 CPUI 以纯 CPU 绘制壁纸、图标、标签和交互层，接管桌面但不打开文件管理器。
这是一个全新项目，不复用、不引用、不复制任何旧桌面项目的代码、crate、路径或模块；
产品与交互设计已提炼到 `docs/product-design.md`；`docs/history/` 记录本项目自己的开发历程，
用于理解决策来由与复查踩坑，不是实现依据。

## 1. 先读什么

| 文档 | 用途 |
|---|---|
| `docs/AGENTS.md` | 本文件：硬约束、架构边界、实现约束、验证方式 |
| `docs/product-design.md` | 本项目产品与交互规格：定位、用户场景、操作、界面、性能与验收 |
| `docs/README.md` | 文档索引与目录用途 |
| `docs/session-prompts.md` | 新会话可直接复制的启动指令与施工提示词 |
| `docs/history/development-history.md` | 开发历程：时间线、关键决策、真机问题与取舍，用于理解现状来由 |

版本、依赖、HEAD、产物大小与 SHA-256 一律现场读取，不照抄本文件里的历史数字。

## 2. 硬约束

1. 回答与提交信息全部用中文；一条提交只做一件事，标题简短，正文写清「原来怎样、为什么改、改了哪些」。
2. 每个提交必须单独通过 `cargo check --offline --all-targets`；中间提交编不过就无法定位问题。
3. 不整文件 `rustfmt`，不顺手重排未改动的行；只提交语义改动。
4. 编译检查默认加 `--offline`；新依赖未进本地缓存时才去掉它重试。
5. 新增设置默认关闭，并有独立开关；不为桌面单独关闭全局索引或全局副作用。
6. 文档用最终态口吻，不写「本轮修复 / 改前改后 / 旧版本」这类补丁式措辞。
7. 只做 x64；不声称 ARM64 或其他 Windows 版本已验证；不 push。
8. 不引用旧桌面项目的 crate、模块或配置目录；Win32 层在本项目内从头实现。
9. 结束进程时只结束本次启动实例，不碰其他副本，不改注册表 shell、不结束 `explorer.exe`。
10. 新依赖、许可证和分发方式需要先确认；CPUI 为 Apache 2.0，产物需保留 LICENSE/NOTICE。

## 3. 架构边界

- CPUI 负责全屏透明窗口、输入事件与软件光栅化；无 GPU 上下文。
- Win32 层由本项目自己实现，建议按职责拆分：`cover`（层级）、`shell_items`、`wallpaper`、
  `wallwatch`、`ctxmenu`、`dnd`、`tray`、`single_instance`、`settings`、`logging`。
- 桌面视图不持有文件数据模型；数据从 Win32 shell 层读取后交给绘制层，规则放在纯函数模块并配单测。
- `ui()` 每帧可能执行两次，且只有第一次报告交互结果。文件操作、计时器、Waker 注册等副作用
  放到 `App::update` 或事件处理里，不放在 `ui()` 中。
- 常驻方式：`cpui::run_in_background` + `App::update` + `Waker`，由后台线程收托盘、目录、
  注册表和壁纸变化后唤醒界面。
- 从 `ui.window_handle()` 取 `RawWindowHandle::Win32` 得到 HWND，交给本项目的 `cover` 做层级控制。

## 4. 实现约束（动相关代码前先看）

- **cover 不能用 `WS_EX_TOPMOST`**：会压住一切并盖掉任务栏。桌面层用
  `WS_POPUP + WS_EX_TOOLWINDOW`，层级靠事件驱动校正。
- **层级稳定性必须实测**：Win+D、切换程序、开关菜单后都要确认图标仍是我们画的。
  `WM_WINDOWPOSCHANGING` 子类、`WINEVENT_SKIPOWNPROCESS` 过滤和 RAISED 状态机是重点嫌疑处；
  CPUI 的 `transparent` 在 Windows 上走 layered window，与窗口子类是否冲突不能假设成立；
  发布版覆盖层为不透明，壁纸由本进程绘制。
- **Shell 路径统一用反斜杠**：`E:/dir` 拼出 `E:/dir\file.txt` 会让
  `SHCreateItemFromParsingName` 报 `0x80070057`，复制成功但粘贴无效。路径归一只在一处做，
  所有剪贴板/拖放入口共用。
- **不查询回收站内容**：图标固定取 `CLSID\{645FF040-…}\DefaultIcon` 的 `empty` 值；
  「清空回收站」始终可用。不要引入逐盘遍历回收站的目录监视链。
- **索引不归桌面**：本程序不实现文件搜索或索引。将来若需要搜索，索引归宿主程序，
  不要为桌面单独加「只读就关索引」的闸门。
- **壁纸由本进程读取与绘制**：取 `HKCU\Control Panel\Desktop` 的 `Wallpaper`，读不到时回退
  `TranscodedWallpaper`；解码时直接缩放到窗口的物理绘制尺寸，避免 CPUI 为「绘制尺寸小于位图」
  再常驻一份缩小副本；用注册表异步通知跟随变化，只读不写。
- **焦点规则**：cover 是 `focus: false` 的窗口，点空白处不激活。从别的程序复制文件后，
  按 Ctrl+V 前需要在剪贴板 `can_paste()` 时激活桌面；纯文本场景保持不抢焦点的例外。
- **右键菜单用 `TrackPopupMenu` + 自绘项**：命令集由本项目维护，`menu_owner` 处理
  `WM_MEASUREITEM` / `WM_DRAWITEM`。不要换回 `IContextMenu`：桌面项「重命名」会依赖不存在的
  视图，空白菜单也会同步加载第三方 Shell 扩展、右键后转圈；也不要用 CPUI 的 `ContextMenu`
  替代，它拿不到原生条目。菜单行高按显示器 DPI 缩放，基准是实测 22px。
- **组合键绑两种匹配**：部分键盘布局上 `Ctrl+Shift+6` 之类打出的字符不同，同时绑字符与虚拟键。
- **CPUI 0.1 缺失的能力自己补**：系统托盘、全局热键、单实例互斥、右键菜单都不是
  CPUI 自带，不要写「自带」的文档。
- **性能数字现场测**：官方数据来自 Apple M4 Pro，不能照抄进本项目文档。

## 5. 真机验证

- 屏幕是 1668×931；注入鼠标必须用实际屏幕坐标，不能按缩略图反推。
- 抓界面用 `PrintWindow(hwnd, memdc, 2)` 写 DIB/BMP；按窗口类名和 pid 枚举 `EnumWindows` 找窗口。
- `cdb` 附加后退出用 `qd`，不要用 `q` 杀掉被调试进程。
- `tasklist` 输出是 GBK，Python 解码用 `errors="replace"`。
- 后台启动返回 `exit 127` / `exit 1` 可能是上一轮进程终止通知；先用进程列表确认，别盲目改代码。
- 构建与测试：`cargo check --offline --all-targets`、`cargo test --offline`、
  `cargo build --release`；产物记录大小与 SHA-256。

## 6. 施工顺序

按 `docs/session-prompts.md` 的里程碑推进：M1 窗口与层级 → M2 数据与绘制 →
M3 系统能力 → M4 成品。每个里程碑单独可编译、能跑并留下抓图证据后才算完成。
产品行为与界面规格对照 `docs/product-design.md`，验收按其中的第 8 节执行。
