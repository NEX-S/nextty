# 运行边界的补充一手资料

2026-12-02 取样。这里保留可定位的原出处、短引或自行核读的摘要，不镜像整站；网页及引文保留原作者权利。它们分别回答不同问题，不能用产品博客替代系统调用或数据库的保证。

- [OpenAI，Harness engineering](https://openai.com/index/harness-engineering/)，「We made repository knowledge the system of record」：作者回顾完整说明一次注入挤占上下文，采用一份短地图导向版本化资料。它描述一个团队的经验，不证明所有仓库需要同一目录结构。
- [Anthropic，Writing effective tools for agents](https://www.anthropic.com/engineering/writing-tools-for-agents)，「Returning meaningful context」「Optimizing tool responses for token efficiency」：同一项任务里常一起用的事实可由工具一次返回，长结果可按需分页、过滤或分段读取。作者给出的 Claude Code 默认输出限额是产品配置，不是本 CLI 的通用阈值。
- [Anthropic，Demystifying evals for AI agents](https://www.anthropic.com/engineering/demystifying-evals-for-ai-agents)，「Types of graders」「Collect tasks for the initial eval dataset」：轨迹和实际结果回答不同问题；使用中报告的失败可成为按结果评分的回归任务。由此只采纳“人工复现后再纳入用例”，不据此引入线上遥测或评委模型。
- [Pi 作者 Mario Zechner 的工程笔记](https://mariozechner.at/posts/2025-11-30-pi-coding-agent/)，2025-11-30，「Structured split tool results」「Minimal toolset」「No sub-agents」：模型所需文本量与人要检查的证据量不同；作者也提出子 agent 让上下文交接和排错变难。这是当时作者的取舍，不是现行 Pi 功能清单。对照[固定提交的循环源码](https://github.com/earendil-works/pi/blob/a2195fa3a288731bab89a0f8ee086916995991c4/packages/agent/src/agent-loop.ts)。
- [Codex 社区 issue #62385](https://github.com/openai/codex/issues/62385)，报告者在 0.169.0 描述恢复时选择的执行环境与启动时不同。这里把它用作反例：恢复前先确定工作区和权限。它是用户报告，不据此断定其他版本或本地 CLI 也有此问题。
- [Anthropic Messages，Streaming](https://platform.claude.com/docs/en/build-with-claude/streaming.md)，「Event types」「Input JSON delta」「Error events」：工具参数增量是 JSON 字符串片段，最终输入是对象；流内也可能出现 error。首版契约要求完整且正常终止的消息，绝不执行半截参数。页面为滚动协议说明，不是性能资料。
- [SQLite，Transactions §2.1](https://sqlite.org/lang_transaction.html#read_transactions_versus_write_transactions) 和 [locking_mode](https://sqlite.org/pragma.html#pragma_locking_mode)：单库可并发读、同一时刻只一个写事务；EXCLUSIVE 模式在取得排他锁后可跨提交持有，直到连接关闭等释放条件。仅靠“SQLite 单写”不能防止两份 CLI 在事务之间交替执行同一条命令。
- [Linux inotify(7)](https://man7.org/linux/man-pages/man7/inotify.7.html)，「NOTES」「BUGS」：相同事件能被合并，队列能溢出；不能通过计数通知来计数实际写入。通知只表示该**重新读取**目标文件。
- [bubblewrap v0.11.0 README](https://github.com/containers/bubblewrap/blob/9ca3b05ec787acfb4b17bed37db5719fa777834f/README.md#sandbox-security)，「Sandbox security」：它是构造隔离环境的工具，具体保障取决于调用者传入的策略。安装了 bwrap、没有报错、用户批准过三者均不能单独证明隔离有效。
