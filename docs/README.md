# cpui-desktop 文档目录

本目录是 `cpui-desktop` 唯一维护的文档源。项目从零开始，不复用任何旧桌面项目的
代码、依赖或实现约定；这里的文档也只描述本项目。

## 文档清单

| 文档 | 读者与用途 |
|---|---|
| `AGENTS.md` | 施工约定与事实来源：硬约束、架构边界、实现约束、真机验证、施工顺序 |
| `product-design.md` | 本项目产品与交互规格：定位、用户场景、操作、界面、性能目标、验收 |
| `session-prompts.md` | 新会话可直接复制的启动指令、里程碑提示词、检查清单与踩坑 |
| `README.md` | 本索引 |
| `history/development-history.md` | 本项目开发历程：时间线、关键决策、真机问题与取舍 |

开新会话先读 `AGENTS.md`；做产品/交互相关的任务再读 `product-design.md`；
最后按当前任务读 `session-prompts.md` 对应章节。
版本、依赖、HEAD、产物大小与 SHA-256 一律现场读取，不照抄文档里的历史数字。

## `history/` 的作用

`history/development-history.md` 按时间顺序记录本项目从立项到当前形态的开发脉络：
每个阶段做了什么、为什么这样取舍、在真机上踩过哪些坑。它用于理解现状的来由、
复查同类问题，不是实现规格。
当前实现决策以 `AGENTS.md` 为准，产品行为以 `product-design.md` 为准；
文档、代码与提交历史冲突时，以后两者与实际代码为准。
