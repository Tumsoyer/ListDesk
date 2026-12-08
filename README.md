# cpui-desktop

Windows x64 上的独立桌面进程。它用 CPUI 以纯 CPU 绘制桌面层：壁纸、图标、标签与列表视图都由本进程绘制；不打开文件管理器窗口，不注册默认文件管理器，不修改 Explorer 的 shell 注册表项。

项目只支持 x64。版本、依赖、HEAD、产物大小与 SHA-256 以现场读取为准，本文档记录当前发布产物的实测值。

## 运行

```powershell
.\cpui-desktop.exe
```

桌面接管与写操作默认关闭。需要打开覆盖层时，在 `%LOCALAPPDATA%\cpui-desktop\settings.txt` 写入：

```text
takeover=true
write=false
```

也可用环境变量临时打开：`CPUIDESKTOP_TAKEOVER=1`、`CPUIDESKTOP_ENABLE_WRITE=1`。`write=true` 才允许重命名和把文件拖入桌面；只读场景下选中、打开、方向键和 F5 刷新不受影响。

退出优先用托盘菜单或桌面空白右键的「退出」；也可用任务管理器结束 `cpui-desktop.exe`，或命令行按 PID 结束。程序只影响自身实例，不结束 `explorer.exe`。

## 当前能力

- 全屏透明、无边框、不抢焦点、不进任务栏的覆盖窗口；窗口尺寸为主屏少一行，任务栏始终可见。
- 层级由本项目的 Win32 层维护：窗口子类拦截 `WM_WINDOWPOSCHANGING`，事件钩子在前台切换、最小化与 z-order 变化后校正，把覆盖窗口插到桌面宿主上方紧邻的窗口之后，固定在 Explorer 桌面之上、普通程序窗口之下，不使用 `WS_EX_TOPMOST`；Win+D 后仍显示本程序绘制的图标。
- 读取系统壁纸并解码绘制；监视 `Wallpaper` 注册表值，换壁纸后重新读取，不改写系统设置。
- 从 Win32 shell 读取桌面项并提取图标；列表视图按列向下排，列宽取该列最长文件名；排序与布局是带单测的纯函数。
- 单击选中、双击或回车打开、方向键移动、F2 重命名（写开关打开时）、F5 刷新；慢点击改名与多选尚未实现。
- 右键菜单走原生 shell：桌面项用 `IContextMenu`，空白处用桌面根文件夹的视图菜单，子菜单消息转给 `IContextMenu2/3`；空白菜单追加「刷新 / 修复桌面层级 / 退出」。
- 拖入桌面文件时在写开关打开时复制到桌面目录，同名自动追加序号。
- 会话级单实例互斥，第二个副本会直接退出。
- 系统托盘由 `Shell_NotifyIcon` 自建，菜单提供「修复桌面层级」与「退出」；退出也可以走桌面空白右键。

## 共存与排障

- 与 Explorer 桌面共存，不替换 shell；Explorer 重启后若层级异常，用托盘或桌面右键菜单的「修复桌面层级」。
- Win+D 后覆盖层仍紧贴桌面宿主；普通程序窗口始终盖在覆盖层之上。
- 若看不到图标：确认 `takeover=true`，并确认没有其他副本占用单实例互斥体。
- 桌面空白菜单里的「查看 / 排序」属于视图模式规格，当前没有这两项；原生菜单中的新建、属性、显示设置、终端等可以直接使用。
- 配置目录独立，不读写其他程序的设置、布局或缓存。

## 构建

```bash
cargo check --offline --all-targets
cargo test --offline
cargo build --release --offline
```

Release profile 使用 fat LTO 与 strip。CPUI 为 Apache 2.0，分发包保留 `CPUI-LICENSE` 与 `CPUI-NOTICE`。

## 发布产物

便携目录：`dist/cpui-desktop/`

| 文件 | 值 |
|---|---|
| 可执行文件 | `cpui-desktop.exe` |
| 大小 | 3,774,976 字节 |
| SHA-256 | `b3d43255887257ae879569ada41d90ce8c5711a4df639f90a0a948946c4f1364` |

## 已验证与未验证

已验证：x64 / Windows 11 真机；CPUI 0.1.4 编译与离线测试；窗口尺寸与层级读数；Win+D 后屏幕上是本程序绘制的列表图标；桌面项原生右键菜单与二级菜单；桌面空白原生菜单及「刷新 / 修复桌面层级 / 退出」；托盘菜单退出；桌面项图标和中文标签绘制；布局单测；单实例互斥；release 构建与 SHA-256。

未验证或未实现：ARM64 与其他 Windows 版本；多显示器逐屏绘制；桌面视图的「查看 / 排序」菜单项与视图模式；图标尺寸档位；壁纸切换后的跟随链路（代码已接，尚未真机换壁纸确认）；慢点击改名与多选；启动时间、空闲 CPU 与 8 小时稳定性采样。CPUI 0.1.4 未公开 `Ui::window_handle()` 与显示器 API，HWND 由进程内标题枚举取得，这一点已在代码中处理。
