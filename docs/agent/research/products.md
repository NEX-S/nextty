# 九个同类项目：我们为什么还要做一个 CLI？

**MCP、Skills、子 agent、goal 和单文件发行都不是独有卖点。** 项目的理由是一个更窄的需求：一个人，在可信的本地仓库里，切换开发、依赖审阅等工作方式；做完要拿到证据，等外部结果不要烧模型调用，中断回来不要把同一条写命令再跑一遍。本轮取样时只有反馈 MCP 和实验脚本；现有 Rust CLI 的用法见[项目首页](../../../README.md)。下文把同行可用的能力与我们的设计目标分开；“设计取舍”是从具体行为做的归纳，不是厂商自述，也不是性能排名。

## 人怎样知道事情做完了？

**ZCode：把「做到哪了」做成用户能看见的界面。** 在[目标模式](https://zcode.z.ai/cn/docs/goal)中显式设定 `/goal`，每轮结束单独校验，以文件、命令、测试等证据判断是否达成。上轮校验给出的下一步成为下一轮标题；清单项即使后来才完成，也留在首次出现的那一轮。用户可以看出目标如何推进，也能分清完成、暂停和用量到顶。我们借的是后一区分，不照搬独立模式：普通请求默认就是 goal，当前代码与指定用例已经足以验收时，不再为宣布成功多问模型。官方页面没有说明校验器的模型或存储实现。

**Claude Code：让人敢于尝试，也能中途改主意。** [工作原理](https://code.claude.com/docs/en/how-claude-code-works.md)里有两项不同的上下文优化：独立子 agent 自己消化工具调用，结束时给主会话摘要；MCP 工具定义可延后到 tool search 时加载。[`/rewind`](https://code.claude.com/docs/en/checkpointing.md)则给尝试错误方案的人一条退路：可以只恢复对话，或恢复受跟踪的文件。一个仅被 Bash 改过、未被文件编辑工具跟踪的文件不会因此还原，外部 API 操作也不会。我们的 [profile](../profiles.md)更简单：启用时只把显式选中的工具及 schema 交给模型，不做动态工具搜索；恢复只核对工作区与记录，**不提供文件回滚**。若需求是试两套实现再一键退回，Claude 的体验更完整。

**Antigravity CLI：让人审产物，不必盯着每次工具调用。** [官方产物审阅](https://antigravity.google/docs/cli/artifacts)展示了在里程碑暂停、查看提议和逐行反馈。批注对准某个具体改动，比一句「方向不对」更容易执行。我们的终端设计用 diff、路径、输入版本和测试结果给人核对，不做图形化产物审阅，也不声称日志等同于这套交互。

## 同一套引擎，要服务多少种入口？

**Codex：把一次执行做成不同客户端能驱动的协议。** [App Server](https://developers.openai.com/codex/app-server.md)把会话、一次用户请求和具体动作分成 thread、turn、item。客户端可恢复或分叉 thread，在 turn 运行中追加纠偏，订阅一条命令或一次编辑的开始与结束，不必解析终端文本。[CLI](https://developers.openai.com/codex/cli/features.md)另有沙箱与审批设置。另看固定版 0.169.0 的[目标表](https://github.com/openai/codex/blob/d32063f96c2dff1dc96af839b3952abb6acfeda4/codex-rs/state/goals_migrations/0001_thread_goals.sql)：原目标、状态、预算和已用量是字段，不靠回看聊天猜测。我们借后者，只做一个 Linux 终端和一个本地会话写入者，不建通用客户端协议或沙箱。**恢复对话不是重放命令；工具清单不是权限隔离。** 需要处理不可信仓库时，我们的首版不是等价替代。

**Kimi Code CLI：同一个会话可从终端或编辑器使用。** 现行 [MoonshotAI/kimi-code 的定版 README](https://github.com/MoonshotAI/kimi-code/blob/b9e1259e70bfaec992027899292df42e273f8690/README.md)说明了单文件发行、通过 ACP 接入编辑器、在独立上下文派出 `coder`、`explore`、`plan`。一个更值得学的[运行时改动记录](https://github.com/MoonshotAI/kimi-code/blob/b9e1259e70bfaec992027899292df42e273f8690/.changeset/tool-select-compaction-catalog.md)是把工具目录的增删合并成净变化：压缩历史后，对比当前目录，而不是把中途加了又删的工具重新介绍给模型。我们首版不做 ACP、插件市场或动态工具目录；固定当前 profile，按独立交付物委派而不是让每道题走固定角色。原型调研引用的 [Python 循环](https://github.com/MoonshotAI/kimi-cli/blob/9ab1286b8fe4e6bcd116949a27ce5e0ac3389c82/src/kimi_cli/soul/kimisoul.py)是[官方已归档的上一代](https://github.com/MoonshotAI/kimi-cli/blob/9ab1286b8fe4e6bcd116949a27ce5e0ac3389c82/README.md)：其中「压缩→上下文检查点→单步」可作历史参考，不能用来说明现行实现语言或还原文件的能力。

**Pi：把选择权留给使用者，而不是把所有工作方式内置。** [定版 README](https://github.com/earendil-works/pi/blob/a2195fa3a288731bab89a0f8ee086916995991c4/packages/coding-agent/README.md)把扩展、Skills、提示模板和主题做成可分享的包；这个版本的核心刻意不自带子 agent 或计划模式，不等于扩展无法提供。精简也没牺牲交互细节：[`runLoop`](https://github.com/earendil-works/pi/blob/a2195fa3a288731bab89a0f8ee086916995991c4/packages/agent/src/agent-loop.ts)在耗时的下一轮准备结束后，如果此前没领到用户输入，会再检查一次；这样压缩期间输入的「先别改」不必白等一轮，也不重复领消息。我们与 Pi 最接近，但划线不同：默认 goal、一次文件变化唤醒和受限委派属于宿主，不能因切 profile 而改变；外部能力走 stdio MCP，不给 profile 一套可改写循环的插件 API。

## 长任务怎样等待、恢复和记住经验？

**Hermes Agent：让经验跨会话复用，不止把聊天存起来。** [项目 README](https://github.com/NousResearch/hermes-agent/blob/9ec9c1c49ebb172cbb1e837f26de5dc3c83e09e9/README.md)描述了从复杂任务整理并改进 Skills、查找旧对话，以及用同一 gateway 服务 CLI 和消息渠道的工作方式。[存储文档](https://github.com/NousResearch/hermes-agent/blob/9ec9c1c49ebb172cbb1e837f26de5dc3c83e09e9/website/docs/developer-guide/session-storage.md)给出具体支撑：命名 profile 各有自己的状态库，用 SQLite FTS5 检索历史；该 profile 的 gateway 是规范会话记录的唯一写入者，不是整库所有表的唯一写者。我们的 profile 只是一套规则、手册和工具，不是一个长期在线的身份；[反馈 MCP](feedback.md)只给开发者收件，不能据此自动改技能。跨设备长期记忆是选择 Hermes 的理由，不是我们已经有的能力。

**DeepSeek Harness：让组合工具和处理中断有明确规则。** 这是可组合的运行层，不能只和终端界面比。[维护者文档](https://github.com/deepseek-ai/deepseek-harness/blob/841f76d3c51966375ebed9b25512ebce4ac02079/packages/core/agent-loop/README.zh.md)描述了两项互补的机制：可并行的工具进入有上限的执行池，独占调用要等，结果仍按模型原来的调用顺序交还；步骤失败后，已经记录调用但没有结果记为「结果未知」，没记录开始则记为「未开始」。前者不能当成后者重跑。我们更值得学的是这个判断：写命令可能已生效时，先验产物。单人 CLI 用 SQLite 记执行意图和结果即可，不必为此引入可替换的循环工厂和整套事件投影系统。

**Grok Build：让外部事情叫醒 agent。** [后台任务文档](https://docs.grok.com/build/features/background-tasks.md)区分了进程、待办、周期提示和 monitor：周期提示启动新一轮，monitor 脚本输出一行就在对话里产生一条通知。这给了用户自定义事件源的自由；一行通知不等于一次模型调用。我们的 monitor 更窄：等一个文件相对上次读取的内容或存在性发生变化，同一次等待只消费一次；普通测试等原进程句柄。代价是不能用它代替任意脚本订阅，收益目标是进度刷屏不打扰模型。

## 值得自己做的部分

最有说服力的检验，是让几个工具修**同一个真实回归**，而不是数功能。我们的[协作实验](token-efficiency.md)目前只比较了自己的策略：在同一 GLM 的两道合成修复题、每题三次中，单人全量材料、单人相关材料、两名子任务各收相关材料都是 **6/6**，总量分别为 **2,913、1,949、3,071 token**；另一道双路径追踪题用同一份规划，单人 **1/3**、两个 worker **2/3**。这足以支持「先给对材料，再决定要不要多派人」，不能推出我们比任何一款产品更省钱。

首版优先验证三件事：指定回归通过才交付；等进程或文件时不发模型请求；写命令结果未知时恢复不会再写一次。**有了可用 CLI，还要按相同仓库、验收、模型条件和整项用量做端到端对照，才能把这些取舍称为优势。** [架构合同](../architecture.md) · [开发验收](../development.md)
