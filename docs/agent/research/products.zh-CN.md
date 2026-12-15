# 1. 终端里的下一代 agent

**让用户按结果交代工作，按证据接手工作。** 当一项任务从两分钟延伸到数小时，用户最关心的是：还在等谁、哪些操作已经发生、能否改方向、哪里可以查证。nextty 与从空目录启动的聊天 CLI 最大的区别，是它与用户共享已经存在的终端、前台程序和本机或远端文件。可靠的目标身份和可接管性比多一个角色按钮更重要。

## 走一条完整路径

用户说：“修复导入器忽略空行的问题，保留原有整数处理；测试跑完再告诉我。”当前 pane 正由用户的交互程序占用。

1. 在当前会话先定位文件与现有用例。工作目录、文件所在主机和 PTY 前台状态均来自宿主。已有文件工具足够时不创建新终端。无关程序仍在运行不妨碍这项工作。
2. 选能使旧版失败的输入。多个导入器可分别检查，但共享“空行”和“行号”的定义。单一改动直接完成，独立分支返回版本化候选，一人整合。
3. 工具结果先记账，界面按发生位置显示文件差异、命令或委派结果。自包含测试用本地 `run`；需要用户现有环境才选空闲 pane，用 `shell` 和同一命令的读取。首次超时显示仍在等待什么，不重复敲命令。
4. 用户补充“空白字符也算空行”时，旧测试仍是事实，但不再覆盖全部要求。先保存已执行动作的回执，补充用例，再决定下一步。若用户说“停”，取消助手自己的观察，不能顺便终止用户的前台程序。
5. 交付时说明改了什么、用什么输入、在哪个版本上检查、还有什么没测。掉线后先确认仍是同一工作区、命令和文件版本；无法确认就标未知。会话回退不是文件撤销。

这是**目标交互**，不是对当前版本的功能清单。面板已经能在忙时追加一条指令，CLI 则使用显式恢复。是否理解了“空白字符”、测试是否覆盖以及掉线后能否确认同一命令，不能由输入回执保证。见[架构边界](../architecture.zh-CN.md)。

## 十种参照，十项取舍

| 产品与原件 | 可核对的机制 | 对 nextty 的决定 |
|---|---|---|
| [Claude Code](https://code.claude.com/docs/en/goal.md) · [检查点](https://code.claude.com/docs/en/checkpointing.md) | 会话级条件判定与工具授权分离。检查点跟踪被编辑工具登记的路径，不能撤销所有外部动作 | 交付证据必须可重新检查；区分对话回退、文件版本与已提交副作用。不要默认增加评审模型 |
| [Codex CLI 与 App Server](https://developers.openai.com/codex/app-server.md) · [持续工作](https://learn.chatgpt.com/docs/long-running-work.md) | thread、turn、item 和工作目标不是同一状态；中断也会结束 turn。新持续机制可以在一轮内吸收反馈 | CLI 与面板共用一个驱动者，进度可见而不提前交付。版本差异见[两款 CLI 深入对照](continuity.zh-CN.md) |
| [Grok Build](https://docs.grok.com/build/features/background-tasks.md) · [会话分叉](https://docs.grok.com/build/features/sessions.md) | 计时提示、进程、监视通知和待办不同；复制对话与选用 worktree 是不同操作 | 通知不等于调用模型，分叉不等于文件隔离。沿用事件等待，不扫描全局进程寻找工作 |
| [Antigravity CLI](https://antigravity.google/docs/cli/artifacts/) · [历史范围](https://antigravity.google/docs/cli/conversations/) | 按目录组织会话，在里程碑复核产物并给行级意见 | 直接展示已有差异回执和原始命令，不用转述取代原件；目录不足以确认重建后的工作区身份 |
| [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness/tree/841f76d3c51966375ebed9b25512ebce4ac02079/packages/core/agent-loop) | 队列认领、步骤边界、可并行与独占工具、结果按模型顺序交回。有开始无结果不能视为未开始 | 继承认领和恢复语义；同一对话根工具仍按序执行，只有独立 worker 并发。不要把另一个 Super-agent 原型的服务搬入终端 |
| [ZCode](https://zcode.z.ai/cn/docs/goal) · [动态工作流](https://zcode.z.ai/cn/docs/workflow) | 目标进度可见，编排脚本可在执行前查看阶段、角色及并发数并批准 | 区分上一轮结束与交付完成。只有大量固定步骤且可复演时才考虑脚本，普通任务没有第二个模式 |
| [Kimi Code](https://github.com/MoonshotAI/kimi-code/blob/b9e1259e70bfaec992027899292df42e273f8690/packages/agent-core-v2/src/agent/loop/toolSelectPolicy.ts) · [目录变化](https://github.com/MoonshotAI/kimi-code/blob/b9e1259e70bfaec992027899292df42e273f8690/.changeset/tool-select-compaction-catalog.md) | 发请求前选择可见工具、整理历史；压缩后按工具目录净变化披露 | 固定 profile 下优先稳定前缀；不要重放已经撤回的能力。该 TypeScript 版本不是早期 Python CLI |
| [Hermes Agent](https://github.com/NousResearch/hermes-agent/blob/9ec9c1c49ebb172cbb1e837f26de5dc3c83e09e9/website/docs/developer-guide/session-storage.md) · [检索实现](https://github.com/NousResearch/hermes-agent/blob/9ec9c1c49ebb172cbb1e837f26de5dc3c83e09e9/tools/session_search_tool.py) | 网关独占与运行代次保护写权，检索可返回截断标记和定位点 | nextty 只需每会话独占写入；可检索文本不是事实账本，不能据记忆认定命令成功 |
| [Pi](https://github.com/earendil-works/pi/blob/1901df0ad8221e85eb9694b3383c0d478267d28f/packages/agent/src/agent-loop.ts#L210-L215) | 慢速准备前未取到追加时才再查 steering，跟进与打断分开 | 压缩、等槽位、重试后到真正派发前仍要检查停止与新输入，不让一次过时写入漏过去 |
| [MiniMax Code](https://github.com/MiniMax-AI/minimax-code/blob/eccd4e06eef3dac11878fecdc33c034ef215b9f3/docs/architecture.md) | 运行时管理队列、上下文与长期工作，工具层提供批量调用，Bunny 预览版另存工作状态 | 取局部筛选、减少往返和按需检索；不用再加一套状态数据库、JS 运行时或多项目指挥台。见[论文复算](efficiency.zh-CN.md) |

产品文档说明外部行为，固定源码只说明那个版本的路径。上述比较未运行厂商客户端、没有同题竞技，不据此给产品排优劣。原件、版本和校验方法见[参考目录](../../../references/agents/README.md)。

## 同一句追加，应影响哪一步？

用户在构建期间补充“空白字符也算空行”。如果这是另一个独立任务，[ZCode 目标队列](https://zcode.z.ai/cn/docs/goal)等当前任务结束再触发就合理；[Grok 提示队列](https://docs.grok.com/build/features/background-tasks.md#prompt-queue)还允许编辑、重排、删除或发送。若它改变的是**当前**交付，等旧答案发完才处理就晚了。

[Pi 的两次取信](https://github.com/earendil-works/pi/blob/1901df0ad8221e85eb9694b3383c0d478267d28f/packages/agent/src/agent-loop.ts#L184-L215)解决准备期间的时间差：第一次取到就不再取，避免本应逐条送达的两条消息挤进同一轮。[DeepSeek 的认领和归还](https://github.com/deepseek-ai/deepseek-harness/blob/841f76d3c51966375ebed9b25512ebce4ac02079/packages/core/agent-loop/src/agent.ts#L286-L410)解决另一件事：取走的消息没有走到提交点，队列未被清空时还有机会退回。它们分别回答“哪一轮看见”和“谁还负责这条输入”。

nextty 选择让面板忙时提交直接改变当前任务。用一条时间线验收：用户已提交 → `Input` 入账 → 旧工具的结果或未执行原因进入模型上下文 → 新要求出现在下一次决策中 → 新用例通过。前四步都不能替代最后一步；日志中的提交顺序可以与模型收到的消息顺序不同。需要独立任务时另开会话。

## 从产品功能回到三件可观察的事

| 用户此刻要知道 | nextty 已有事实 | 不应代替用户做的推断 |
|---|---|---|
| “我发的修改要求收到了吗？” | 面板草稿、待受理提交、日志里的 `Input` 是三个阶段。先闭合旧工具调用，再将追加发给模型 | 按下 Enter 不代表已持久化，持久化也不证明新要求已经实现 |
| “它为什么在等？” | 命令行显示命令、耗时和退出状态；`monitor` 行显示本次观察。日志中的 `blocked` 有原因和解除所需信息 | 观察超时或控制通道中断不等于程序失败；不要为找进展自动向共享终端敲键 |
| “这些改动能交给我了吗？” | 面板从已记录的编辑显示差异，父方检查实际工作树，同一主机复核登记的版本 | 差异不是 Git 净改动，检查通过不是产品验收；会话恢复不保证原 PTY 存在 |

**同一套交互，三类验收。** 代码任务要能用失败输入区分新旧行为；终端值守要能指明等待对象、最后观察和结束原因；只读材料核对要列明版本、来源和缺口。三者共享输入、回执和停止规则，只改变取证方法。对用户而言最有用的新增功能应先通过一个反例：例如断线后同一目录有另一条同号命令，界面能否明确告诉用户“结果未确认”，而不是显示旧检查通过。

## 产品边界

- **工作界面**：一次提交，进度落在相应工具行。等待显示对象和时限，阻塞显示缺少的决定，完成链接到实际证据。用户无需一直盯着逐字输出。
- **执行界面**：文本优先，覆盖式界面才用通用屏幕。宿主只报告可核实事实；解释内容与决定下一步是 agent 的工作。目录、SSH 主机和命令不能从界面文字猜测。
- **工作记忆**：进行中的任务保留目标、补充约束、未确认动作和证据定位；可丢弃的是历史展示副本，不是唯一回执。不建立跨项目自动吸收资料的长期记忆。
- **成功判据**：同一任务分别在 CLI、面板、重启后走通。短问不多一次审查，等待期零模型请求，停止后零新动作，未知写入零自动重放，报告指出真实验收对象与限制。性能单独量，不以“更多 agent”替代验收。

[架构取舍](../architecture.zh-CN.md) · [开发与复现](../development.zh-CN.md)
