# cpui-desktop 文档目录

本目录是 `cpui-desktop` 唯一维护的文档源。项目从零开始，代码、依赖与实现约定都不来自
`rustyfiles`；这里的文档也只描述本项目。

## 文档清单

| 文档 | 读者与用途 |
|---|---|
| `AGENTS.md` | 施工约定与事实来源：硬约束、架构边界、实现约束、真机验证、施工顺序 |
| `product-design.md` | 本项目产品与交互规格：定位、用户场景、操作、界面、性能目标、验收 |
| `session-prompts.md` | 新会话可直接复制的启动指令、里程碑提示词、检查清单与踩坑 |
| `README.md` | 本索引 |
| `history/` | 旧文档快照；`standalone-desktop-product.md` 的产品设计部分是 `product-design.md` 的来源 |

开新会话先读 `AGENTS.md`；做产品/交互相关的任务再读 `product-design.md`；
最后按当前任务读 `session-prompts.md` 对应章节。
版本、依赖、HEAD、产物大小与 SHA-256 一律现场读取，不照抄文档里的历史数字。

## `history/` 的作用

`history/standalone-desktop-product.md` 的定位、战略意义、目标用户、日常操作、界面细节、
性能取舍与验收建议已提炼成 `product-design.md`，需要溯源时回看原文。
另外两份文档记录旧项目的桌面实现细节，帮助识别「换个框架也不会自动消失」的纯 Win32 问题。
旧文档里的 crate 名、文件路径、设置项和命令都不适用于本项目；实现决策以 `AGENTS.md` 为准，
产品行为以 `product-design.md` 为准。
