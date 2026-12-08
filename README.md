# cpui-desktop

Windows x64 上的独立桌面进程。它用 CPUI 以纯 CPU 绘制桌面层：壁纸透出系统桌面，图标、标签与列表视图由本进程绘制；不打开文件管理器窗口，不注册默认文件管理器，不修改 Explorer 的 shell 注册表项。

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

结束进程用任务管理器结束 `cpui-desktop.exe`，或命令行按 PID 结束；程序只影响自身实例，不结束 `explorer.exe`。

## 当前能力

- 全屏透明、无边框、不抢焦点、不进任务栏的覆盖窗口；窗口尺寸为主屏少一行，任务栏始终可见。
- 层级由本项目的 Win32 层维护：窗口子类拦截 `WM_WINDOWPOSCHANGING`，事件钩子在前台切换与最小化后校正，把覆盖层钉在 Explorer 桌面宿主之上、普通程序窗口之下，不使用 `WS_EX_TOPMOST`。
- 从 Win32 shell 读取桌面项并提取图标；列表视图按列向下排，列宽取该列最长文件名；排序与布局是带单测的纯函数。
- 单击选中、双击或回车打开、方向键移动、F2 重命名（写开关打开时）、F5 刷新；慢点击改名与多选保留在后续计划。
- 拖入桌面文件时在写开关打开时复制到桌面目录，同名自动追加序号。
- 会话级单实例互斥，第二个副本会直接退出。
- 壁纸由系统桌面透出，本进程不绘制、不改写壁纸。

## 共存与排障

- 与 Explorer 桌面共存，不替换 shell；Explorer 重启后若层级异常，重启本进程即可重新校正。
- Win+D 后覆盖层仍紧贴桌面宿主；普通程序窗口始终盖在覆盖层之上。
- 若看不到图标：确认 `takeover=true`，并确认没有其他副本占用单实例互斥体。
- 若右键菜单或托盘退出不可用：这些系统能力尚未接入，见下方未验证项。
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
| 大小 | 3,590,656 字节 |
| SHA-256 | `31189d878ff6e4544f56b877e83fe5ddb8276d982b2efaf27d9ccc9ea3de7310` |

## 已验证与未验证

已验证：x64 / Windows 11 真机；CPUI 0.1.4 编译与离线测试；窗口尺寸与层级读数；Win+D 与 Alt+Tab 后 z-order；桌面项图标和中文标签绘制；布局单测；单实例互斥；release 构建与 SHA-256。

未验证或未实现：ARM64 与其他 Windows 版本；多显示器逐屏绘制；系统托盘退出；原生 shell 右键菜单（`IContextMenu` / `TrackPopupMenu`）；壁纸变化的显式监视链路；慢点击改名与多选；性能数字的 8 小时采样。CPUI 0.1.4 未公开 `Ui::window_handle()` 与显示器 API，HWND 由进程内标题枚举取得，这一点已在代码中处理。
