# 新会话提示词

这份文件提供可直接整段复制的会话起点。项目是 `E:/git-hub/cpui-desktop`：
用 CPUI 从零构建的 Windows x64 独立桌面进程，只画桌面、不开文件管理器，不依赖任何旧项目代码。
`docs/AGENTS.md` 是实现约定的事实来源，产品与交互以 `docs/product-design.md` 为准；
本文只给可复制的启动指令、里程碑任务、检查清单与踩坑。
版本、依赖、HEAD、产物大小与 SHA-256 一律现场读取。

---

## 1. 通用启动指令（每个新会话都先贴这一段）

````text
你在维护 cpui-desktop：Windows x64 上的独立桌面进程，用 CPUI 以纯 CPU 绘制桌面，
不打开文件管理器，不复用任何旧项目的代码、crate、路径或模块。

先读 docs/AGENTS.md，再按 docs/README.md 的索引读本次任务需要的文档。
产品与交互相关的任务必须读 docs/product-design.md；docs/history/ 只是旧文档快照，
其中 standalone-desktop-product.md 的产品设计部分是 product-design.md 的来源，
其余内容可作为踩坑参考，不是实现规格。
回答用中文；版本、HEAD、依赖和产物信息一律现场读取，不照抄提示词里的数字。

红线（完整约定见 docs/AGENTS.md）：
- 中文提交，一条提交一件事，每个提交单独过 cargo check --offline --all-targets。
- 不整文件 rustfmt；只提交语义改动。
- 新增设置默认关闭且有独立开关；不为桌面关闭全局索引或全局副作用。
- 只做 x64，不声称其他平台已验证；不 push。
- 只结束本次启动的进程，不改注册表 shell、不结束 explorer.exe。
- 文档用最终态口吻，不写补丁式措辞。

开始前先报告：当前目录内容、是否已有 git 仓库、git status、HEAD、
Cargo.toml 是否存在、CPUI 版本与 API 从哪里读到。有未提交改动先报告，不要覆盖。

任务：[在这里写这次要做的事]
````

---

## 2. 施工任务：从零构建独立桌面版

### 2.1 可复制的提示词

````text
任务：在 E:/git-hub/cpui-desktop 从零构建一个独立桌面进程，用 CPUI（DEEIX-AI/cpui，
纯 CPU 渲染的 Rust 原生 UI 框架）接管 Windows 桌面：壁纸、图标、标签、右键菜单、
重命名、拖放。只画桌面，不开文件管理器；不引用任何旧项目的 crate、模块、路径或配置目录，
Win32 层在本项目内从头实现。只做 x64，不 push。

动手前先确认三件事，报告后再写代码：
1. 项目落点：E:/git-hub/cpui-desktop。若该目录已有不属于本项目的文件，先停下报告；
   若我要改位置，先问我。
2. 依赖方式：CPUI 版本与 API 从 crates.io / cpui.io / 克隆的源码现场读取，
   不照抄旧数字；Cargo.toml 由本项目自己创建，不引用外部旧 crate 的 path 依赖。
3. 现场状态：目录清单、是否 git 仓库、git status、HEAD、Cargo.toml 是否存在；
   工作区若有改动先报告，不要覆盖。

先读 docs/AGENTS.md、docs/product-design.md 和 docs/README.md。
产品行为、界面规格与验收按 docs/product-design.md 执行；docs/history/standalone-desktop-product.md
的产品设计部分是它的来源，需要溯源时再回看原文。旧文档里的 crate 名、文件路径、设置项和命令都不适用，
其余内容只用来识别「换框架也不会自动消失」的纯 Win32 问题。

技术基线（代码里再确认）：
- CPUI 0.1.x，Apache 2.0，winit + softbuffer 在 CPU 上光栅化，无 GPU 上下文；Windows 10 已验证。
  发布 profile 用 fat LTO + strip；示例 exe 大小不能当成本项目产物大小。
- Ui 实现 raw_window_handle::HasWindowHandle：ui.window_handle() → RawWindowHandle::Win32 → hwnd。
  这是把桌面窗口交给本项目 cover 做层级控制的入口。
- 窗口能力：Options::transparent(true)、decorations(false)、focused(false)、
  skip_taskbar(true)、click_through(true)，以及 ui.set_window_position/size、ui.monitors()、
  ui.window_monitor()。CPUI 没有 always-on-bottom，层级靠 Win32 子类 + 事件驱动校正。
- 常驻方式：cpui::run_in_background + App::update + Waker，从后台线程收托盘点击、
  目录/注册表变化、壁纸变化后唤醒。
- CPUI 缺失的能力必须自己写：系统托盘、全局热键、单实例互斥、原生 shell 右键菜单
  （CPUI 的 ContextMenu 是自绘的，不是 IContextMenu）。
- ui() 每帧可能跑两次，且只有第一次报告交互结果；文件操作、计时器、Waker 注册
  放到 App::update 或事件处理里。

分四个里程碑，每个单独可编译、能跑才算完成，不要一口气铺开：
M1 窗口与层级：全屏透明、无边框、不抢焦点、不进任务栏的 CPUI 窗口；取 HWND 接本项目 cover
   的层级控制；实测 Win+D、切换程序、开关菜单后图标始终是我们画的。
   CPUI 的 layered window 与 WM_WINDOWPOSCHANGING 子类是否冲突必须实测。
M2 数据与绘制：从 Win32 shell 读桌面项，纯函数做排序/布局并配单测；画图标与标签；
   支持选中、双击打开、F2 重命名、方向键。
M3 系统能力：壁纸读取与跟随、原生 shell 右键菜单、拖放、托盘退出、单实例、
   开/关桌面的设置（默认关闭，独立开关）。
M4 成品：release 构建、README 使用说明、便携包目录、SHA-256、共存与排障说明。

每步验证：
- cargo check --offline --all-targets（新依赖未进缓存时去掉 --offline）；
- cargo test --offline；
- 真机抓图确认桌面画出来、Win+D 后没有回退原生图标、右键菜单没有左右阴影；
- 只结束本次启动的进程，不碰其他副本。

提交与收尾：
- 中文提交，一条提交只做一件事，每个提交单独能过 cargo check；不整文件 rustfmt；不 push。
- 文档用最终态口吻，不写「本轮修复 / 改前改后」。
- 最后报告：项目路径与 HEAD、CPUI 版本、四个里程碑各自状态、产物路径与 SHA-256、
  已验证与未验证的行为（尤其 ARM64 与其他 Windows 版本不要冒充已测）。
````

### 2.2 检查清单

| 阶段 | 必须留下的证据 |
|---|---|
| 开工前 | 目录清单、git 状态、HEAD、CPUI 版本与来源、依赖方式 |
| 设计 | 从 `docs/AGENTS.md` 第 4 节筛出的适用约束清单；对照 `docs/product-design.md` 的行为与界面规格写进项目设计说明 |
| M1 | 取到 HWND 的代码位置、Win+D / 切程序 / 开关菜单的抓图与层级读数 |
| M2 | 纯函数与单测清单、图标与标签抓图 |
| M3 | 每项系统能力由谁提供（CPUI / 自写）、失败时的回退方案 |
| M4 | release 产物路径与 SHA-256、README 中的共存与排障步骤 |
| 收尾 | 中文提交拆分、每个提交单独 cargo check 的结果、未验证项清单 |

### 2.3 容易踩的坑

- **换框架不等于修好层级**：Win+D 回退原生桌面来自 cover 的状态机与事件过滤，
  这是框架无关的纯逻辑；CPUI 消除的是 GPU 渲染器切换那一类不稳定，不要指望它自动修层级。
- **layered window 与窗口子类**：CPUI 的 `transparent(true)` 在 Windows 上通过 layered window 实现，
  而 cover 靠改写 `WM_WINDOWPOSCHANGING` 的 `hwndInsertAfter` 固定窗口层级；两者能否共存在实测前不成立。
- **`ui()` 不是事件处理器**：每帧可能执行两次，第二次不报告交互；副作用放到 `App::update`
  或后台线程。
- **原生菜单不是 CPUI 的 ContextMenu**：桌面右键必须走 `IContextMenu` / `TrackPopupMenu`，
  否则「新建 / 打开方式 / 属性」不会出现。
- **托盘、全局热键、单实例在 CPUI 0.1 里没有**：不要写「自带」的文档。
- **性能数字要现场测**：官方数据来自 Apple M4 Pro，旧文档里的实测值也不是本项目数据，
  只能当目标量级参考，不能照抄进本项目文档。
- **产品设计与实现源码要分开看**：产品设计取 `docs/product-design.md`（源自 `history/standalone-desktop-product.md`），
  但旧文档里的 crate 名、命令行、配置目录和实测数字不能带入本项目代码或文档。
- **旧项目只留在 `history/`**：不要从旧文档里复制 crate 名、路径和设置项到本项目代码。
- **许可证**：CPUI 是 Apache 2.0；分发时保留 LICENSE 与 NOTICE。

---

## 3. 后续新会话类型（占位）

按同一格式追加：**可复制提示词 → 检查清单 → 容易踩的坑**。
公共背景始终引用第 1 节，不在每个场景里重复项目介绍。
