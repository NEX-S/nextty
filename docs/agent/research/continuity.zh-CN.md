# 2. 默认持续运行：谁决定继续，谁证明完成？

**每条普通请求自带持续语义。** 开发者不必创建 goal、切换 persistent 或选择更高 effort。对一句解释，回答就可以结束；对“修复、跑完测试、确认结果”，中间汇报、工具响应和构建完成都不能替代最终交付。等待时没有新的决策，就不应唤醒模型。

## Codex：分清四层证据

**1. 用户体验。** [官方长任务说明](https://learn.chatgpt.com/docs/long-running-work.md)把原先的跨回合提醒与在**同一回合**内接收反馈并继续其他工作区分开。受支持的模型可让两个命令都进入 Persistent；桌面产品说明中的开关、模型限定和默认关闭是产品策略。Resting 间隔不用模型 token，重新检查和采取行动会消耗。批准边界不随持续性放宽。同页的交互式 CLI 段仍介绍 `/goal` 进入 Goal；不可把应用上的入口和 Resting 行为当成所有 CLI 的保证。

**2. 跨回合的 goal。** 固定 [rust-v0.177.4 源码](https://github.com/openai/codex/tree/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/ext/goal)。线程保存目标、状态、使用量与延期信息。[扩展](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/ext/goal/src/extension.rs#L171)区分恢复和空闲事件；[运行时](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/ext/goal/src/runtime.rs#L492)在 `restore_after_resume` 重读 active，在 `continue_if_idle` 持目标变更许可，检查延期、线程存活和当前状态，再尝试 `start_goal_turn_if_idle`。重建目标并不等于重新派发工作；清除与续跑不能各自读取旧状态再行动。

[延续模板](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/ext/goal/templates/goals/continuation.md)要求区分真实进展、确认仍活的等待、无进展。连续三回合同一阻塞再报告 blocked 属于给模型的指引；[空回复测试](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/app-server/tests/suite/v2/thread_goal_empty_responses.rs)是针对另一种可判定现象的宿主行为。[计数实现](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/ext/goal/src/accounting.rs#L229)仅在自动续跑、无活动、且空终答或中断时累计，其他情形清零。非空文字、计划和压缩事件都可算作活动。因此只说“还在处理”也能躲过空回合计数。空回复可机械识别，有活动却无进展是另一种问题。

**3. 单回合持续。** 同一标签的 [PersistentModeState](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core/src/context/world_state/persistent_mode.rs)把固定指令与预算分开。已知内容的哈希不变就不重复注入；关闭或替换时显式撤销旧指令。预算快照把 turn ID 与指令一起散列，单独记录 deadline；同回合只改期限时只发送变更。由此可借鉴**稳定前缀和增量状态**，不能推出最后一条回答将自动重采样。

[持续模板](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/prompts/templates/persistent_mode.md#L3-L13)写的是“如果交付后再次被采样”。唤醒来自运行时。在[回合收尾路径](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core/src/session/turn.rs#L879-L931)，Stop hook 要求继续却没有可构造的提示时只发警告；能构造提示才把它写入历史并沿该分支继续。产品开关、模型指令、可等待的事件与循环跳转应分别查证。

[模型目录字段](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/protocol/src/openai_models.rs#L607)允许替换默认指令和省略回合预算。正刷新间隔到期后的首次模型请求才更新期限，缺省、null 或 0 不刷新。[场景测试](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core/tests/suite/scenarios.rs#L1032)及归档快照覆盖无人输入时 12/24 小时更新、自定义间隔、不更新等情形。[sleep](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core/src/tools/handlers/sleep.rs)可被新输入打断，单次上限 12 小时。**指令期限、睡眠上限、用户预算、程序是否完成是四个独立事实**。[Responses 的 persistent reasoning](https://developers.openai.com/api/docs/guides/persistent-reasoning.md)又是 API 能力，对期限、clock 和 effort 有自己的约束。nextty 的持续性不能依赖特定提供方支持它。

**4. 入口的版本差异。** 标签中的 [TUI 枚举](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/tui/src/slash_command.rs)有 Goal 而没有 Persistent 命令，但[特性声明](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/features/src/lib.rs#L749)已有相关能力。另一份主分支快照 [92892fd 的分派](https://github.com/openai/codex/blob/92892fd465cc99adbcd66cc041e9d801e4af9fad/codex-rs/tui/src/chatwidget/slash_dispatch.rs#L464)与[测试](https://github.com/openai/codex/blob/92892fd465cc99adbcd66cc041e9d801e4af9fad/codex-rs/tui/src/chatwidget/tests/slash_commands.rs#L977)显示：可用时 `/persistent` 可切换，裸 `/goal` 只开启，带任务的输入存在作为普通消息传递的路径；不可用时仍可走旧目标菜单或创建目标。不要根据一个字符串推断发行版的默认行为。

## Claude Code：把判定、等待、授权分开

[官方 goal 说明](https://code.claude.com/docs/en/goal.md)将 `/goal` 描述为会话级、基于提示的 Stop hook。回合结束时另一个计费的小模型依据条件和对话返回已满足、尚未满足及理由、或不可能。它不能自行去读文件或执行测试。**独立判定不等于独立取证。** 连续缺少工具进展可暂停循环并保留条件，部分需人工处理的错误会清除目标。恢复活动目标会重置轮数和计时。

- 后台 shell 或子代理未结束时推迟判定，后台结果送达会启动新回合。默认首次检查间隔 30 分钟，后续 60、120 分钟封顶；交互模式两次用户提示之间每目标最多三次空闲检查，非交互 `-p` 只在回合结束时处理到期检查。另见[回合失败规则](https://code.claude.com/docs/en/goal.md#other-errors-retry-or-pause-the-goal)：过载、断连等暂时错误最多自动重试三次再暂停。两种“三次”分别数定时检查与请求故障。
- [定时循环](https://code.claude.com/docs/en/scheduled-tasks.md)按时间触发，自动批准决定能否执行；两者都不能证明交付达标。[排队消息](https://code.claude.com/docs/en/interactive-mode.md)与[附着运行中的会话](https://code.claude.com/docs/en/sessions.md)也不是从日志重新创建后台程序。
- [版本记录](https://github.com/anthropics/claude-code/blob/cc4456619c7e1019f5005a626481190c1b72a85d/CHANGELOG.md)列出 2.1.139 引入 goal，2.1.333 修复中断后排队消息缺少工具结果，2.1.336 修复重启后重复执行已停止的工作。归档的老包 2.1.76 不能证明这些功能；新包 2.1.347 的发布完整性也不是运行时行为的证据。

## 追加进入系统后，何时才算生效？

| 所在层次 | 实际边界 | 对 nextty 的含义 |
|---|---|---|
| Codex 客户端与 App Server | [协议](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/app-server-protocol/src/protocol/v2/turn.rs#L360)指明 `expected_turn_id`；[追加测试](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/app-server/tests/suite/v2/turn_steer.rs#L41)要求存在活动回合，[中断测试](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/app-server/tests/suite/v2/turn_interrupt.rs#L181)拒绝已结束回合 | 目标、回合和动作身份不能用一个“忙”标志替代。中断过时回合不应杀掉新回合 |
| Codex 核心 | [采样循环](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core/src/session/turn.rs#L718)将模型要求跟进与待处理输入取并集；同一文件的 `drain_in_flight` 处理在途工具。中断路径受配置影响 | 让反馈进入既有循环，但已开始的工具需要单独收尾。不能把丢弃文本流等同于撤销写入 |
| [Responses WebSocket](https://developers.openai.com/api/docs/guides/steering.md) | `response.steer.accepted` 表示排队，后续仍可能失败或等待工具结果；队列属于连接，断开后不能假定仍在 | 这是特定模型和传输的契约，nextty 的 HTTP 请求不依赖它。用本地日志确认受理，不能向两处重复追加 |
| Claude Agent SDK | [Python SDK](https://github.com/anthropics/claude-agent-sdk-python/blob/aa3a9b6721a86d7d5391aac91042b46f6db563c6/src/claude_agent_sdk/_internal/query.py#L1012)按 request ID 等待控制回复。[流式指南](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode.md#interrupt-claudes-response)说明中断后仍应读到本次 ResultMessage，未消费输入随后仍可能送达 | 控制回复、一个回答结束、外部动作有结果是不同事实。nextty 停止后明确要求再次输入，不照搬 SDK 的排队策略 |

[截断恢复测试](https://github.com/anthropics/claude-agent-sdk-python/blob/aa3a9b6721a86d7d5391aac91042b46f6db563c6/e2e-tests/test_truncating_resume.py)用预期丢弃的提示 UUID 校验分叉；[文件检查点](https://code.claude.com/docs/en/agent-sdk/file-checkpointing.md#limitations)则只还原受跟踪的本地内容。Bash 和子代理对尚未被主会话工具登记文件的改动通常不在内。SDK 测试、产品说明和发行包是三种证据，不能据前两者推断闭源二进制的实现。

## 压缩时，哪些工作还在继续？

| 实现与证据 | 进入下一次请求的内容 | 对 nextty 的取舍 |
|---|---|---|
| [Claude Code 压缩说明](https://code.claude.com/docs/en/context-window.md#what-survives-compaction) | 历史摘要、重读的项目规则、最多五份最近修改文件的内容或路径、仍在运行的后台任务提示；技能正文受上限约束 | 路径只能帮助重读，不能证明现在的内容等于旧版本。压缩不应让后台任务重启 |
| [Codex 0.177.4 前缀安装](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core/src/session/compaction_replacement.rs#L37-L89) | 持锁复核历史代次、长度和授权主体，保留准备期间追加的后缀，再推进窗口；不匹配则不安装 | 若未来异步处理旧历史，只替换仍有效的前缀。现阶段在唯一驱动内按组裁剪，省去后台请求和提交竞争 |
| [Codex 未消费的消息](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core/src/compact_pending_input.rs) | 用普通推理已读到的序号确定未消费的 agent 消息，受单项大小限制，摘要放在待收内容前 | 压缩器看过、模型已收到、执行已确认分别取证。对照[再次压缩后恢复的测试](https://github.com/openai/codex/blob/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core/tests/suite/compact_resume_fork.rs#L351) |

[Claude 故障指南](https://code.claude.com/docs/en/troubleshooting.md#auto-compaction-stops-with-a-thrashing-error)记录了刚压缩完又被同一个大结果填满的循环。区别两种失败：**一次请求装不下**时，nextty 能缩短旧历史再发送；**每次都能装下却读回同一内容**时，反复缩窗不会带来新事实。此时 agent 应改读目标范围或等版本变化；若根本没有可缩短内容，指出需要缩小的输入。不要因看到多次 `Window` 就自动宣告失败：持续到达的新日志也会多次跨窗。

## nextty 的默认行为

| 场景 | 当前行为 | 仍需模型或用户判断 |
|---|---|---|
| 普通请求 | 两端共用 [Session::drive](../../../agent-core/src/session.rs) 和持续指令。检查一旦标记 `check=true`，无编辑也必须确认通过 | 目标是否覆盖、是否有遗漏；任务无关的后台服务不妨碍回答 |
| 等待命令 | `terminal_read.wait` 最多 1800 秒，返回观察结果；仍在跑的同一必检命令不能重复提交 | 继续读原 pane 与 command，还是需要处理前台提示。超时不是进程退出 |
| 等待文件 | `monitor` 先订阅再比版本。不指定期限可等到变化、错误或取消；指定 1–1800 秒时在意图中记绝对到期时刻，到期提交结果和终结，不再请求模型 | 文件一次变化未必满足要求。恢复不续期，期限也不是全任务的预算 |
| 改向 | [面板](../../../src/agent/panel.rs)可追加一条待受理消息，满时保留草稿；[harness](../../../src/agent/harness.rs)等必要回执。旧批次中无意图的标未派发，有意图无回执的标未知 | 旧检查是否仍覆盖新约束。追加沿用任务键，不撤销已发生的动作 |
| 停止、受阻、验收失败 | [Store](../../../agent-core/src/store.rs)持久化终结。停止、监视到期或单独的 `blocked(reason,need)` 需新消息才继续原任务；已答复或验收失败后普通新消息另起任务 | 消除真实障碍；相同补证提示再次未解决可以失败，新缺项可再补。不要把所有传输错误都视为验收失败 |

[默认 800k 实验](../development.zh-CN.md#跨窗后还能查到失败吗)中，模型最后一次尝试提前交付时，最初失败的命令已离开发送窗口，但宿主仍保留其退出码并要求补证。这里的“持续”有两条独立条件：请求还能装下，且原来的交付约束仍然有效。

有效持续依靠**当前任务有下一步时继续、有可等待对象时休眠、没有授权路径时交还决定权**。它不保证主机重启后无人值守地自动开工。排序和恢复细节见[架构](../architecture.zh-CN.md)，中断实验见[开发验证](../development.zh-CN.md)。
