# Agent reference library

[六项研究](../../docs/agent/research/README.zh-CN.md) · [架构](../../docs/agent/architecture.zh-CN.md) · [复测步骤](../../docs/agent/development.zh-CN.md)

## 2026-12-15 UTC：上下文、重放和工作流边界

[本批清单](2026-12-15.tsv)在[前批 102 项](2026-12-14.tsv)之外新增 20 份原件，新增文件与前批内容无重复。前批两个 Codex 版本各保留相同的 LICENSE 和 NOTICE，所以两批共 122 条记录、120 个不同的 SHA-256。每行依次是原件哈希、本目录下的路径、HTTPS 来源。Git 跟踪清单和探针；第三方原件保存在本地 `material/`，按上游许可查阅，不加载到产品。新检出仓库如需原件，按清单第三列下载到临时目录，校验匹配后再放到第二列指定的位置。滚动文档有变动时保留新旧两版，不能用新网页冒充旧证据。

- **Codex**：9 份 [core 源码和测试](material/dec15/codex/codex-rs/core/)与 [0.177.4 对应提交](https://github.com/openai/codex/tree/50c90d2e9294930c2a5ee77eb106498f1e2a096e/codex-rs/core) 的 Git blob 和大小逐一核对。顺序读[未被普通推理消费的消息](material/dec15/codex/codex-rs/core/src/compact_pending_input.rs)、[异步准备](material/dec15/codex/codex-rs/core/src/session/async_compaction.rs)、[提交时重验前缀并保留后缀](material/dec15/codex/codex-rs/core/src/session/compaction_replacement.rs)、[重建测试](material/dec15/codex/codex-rs/core/src/session/compaction_replay_tests.rs)、[恢复与分叉测试](material/dec15/codex/codex-rs/core/tests/suite/compact_resume_fork.rs)。
- **Claude Code**：[压缩后保留的内容](material/dec15/claude/context-window.md)、[压缩后立即重新填满](material/dec15/claude/troubleshooting.md)、[动态工作流何时重做](material/dec15/claude/workflows.md)。另对照 [Grok 后台任务和提示队列](material/dec15/grok/background-tasks.md)、LangGraph [检查点](material/dec15/langgraph/checkpointers.md)和[中断](material/dec15/langgraph/interrupts.md)。这些是文档快照，不能代替对指定发行包的运行验证。
- **配置**：[Agent Skills](material/dec15/guides/skills-spec.md)、[MCP 工具](material/dec15/guides/mcp-tools.md)及[传输](material/dec15/guides/mcp-stdio.md)。以 nextty 的工具选择、已读版本和恢复对照为准。
- **论文**：[MemGPT v1](material/dec15/papers/memgpt-v1.pdf)区分窗口内工作区和可查询历史；[Lost in the Middle v3](material/dec15/papers/lost-in-the-middle-v3.pdf)改变相关文档位置测利用率。前者用于设计取舍，后者用于构造反例，都不提供 nextty 的阈值。

## 2026-12-14 UTC / 12-15 上海：持续运行与效率专题

[首批资料清单](2026-12-14.tsv)

`material/` 是本地只读研究素材，不随 Git 分发，也不自动加载给模型。本轮清单列出 102 个文件的 SHA-256、相对本目录的路径和 HTTPS 原址。包含 58 个与固定提交 Git blob 匹配的原文件（含许可与测试）、23 份产品或 API 指南、9 篇厂商与社区文章、8 份论文和 2 套 npm 平台包及元数据。沿用下文旧样本，包括已核对提交的 Pi，不重复下载；旧样本不计入这 102 项。滚动网页若发生变化，请保存为新样本，不要原地覆盖旧版。

从仓库根核验两批共 122 份本地文件，成功时不输出：

```sh
awk -F '\t' 'FNR>1 {print $1 "  references/agents/" $2}' references/agents/2026-12-14.tsv references/agents/2026-12-15.tsv | sha256sum --check --quiet
```

只读查阅，保留上游各自的条款。未执行包内代码，未反编译第三方客户端。对两个压缩包核验了 npm 元数据中的 SHA-512 integrity、包名与版本，直接从 tar 流检查 ELF 头（64 位小端 x86-64）。这是分发样本的完整性检查，**不是**源到二进制的可复现构建证明。发行包只在本机留存：

| 平台包 | 本地包 / 原始元数据 | 可执行成员 |
|---|---|---|
| OpenAI Codex 0.177.4 Linux x64 | [tgz](material/releases/codex-0.177.4-linux-x64.tgz) · [npm](https://registry.npmjs.org/@openai%2fcodex/0.177.4-linux-x64) | `package/vendor/x86_64-unknown-linux-musl/bin/codex`，300,694,200 B |
| Claude Code 2.1.347 Linux x64 | [tgz](material/releases/claude-2.1.347.tgz) · [npm](https://registry.npmjs.org/@anthropic-ai%2fclaude-code-linux-x64/2.1.347) | `package/claude`，313,025,280 B |

从 [dec14](material/dec14/) 按问题读，不要把标签、主分支与滚动页面拼成同一版本：

- **Codex**：[稳定标签的持续状态](material/dec14/codex/codex-rs/core/src/context/world_state/persistent_mode.rs)、[旧目标续跑](material/dec14/codex/codex-rs/ext/goal/src/runtime.rs)、[场景测试](material/dec14/codex/codex-rs/core/tests/suite/scenarios.rs)，提交 `50c90d2`。对照 [另一提交的命令分派](material/dec14/codex-main/codex-rs/tui/src/chatwidget/slash_dispatch.rs)（`92892fd`）和[产品说明](material/dec14/guides/codex-long-running.md)。
- **Claude Code**：[版本记录](material/dec14/claude/CHANGELOG.md)、[goal](material/dec14/guides/claude-goal.md)、[会话恢复](material/dec14/guides/claude-sessions.md)、[子代理](material/dec14/guides/claude-sub-agents.md)、[团队](material/dec14/guides/claude-teams.md)。公开契约与缺陷修复记录比猜测内部类图更有用。
- **同类实现**：[Grok Build 会话](material/dec14/guides/grok-sessions.md)、[Antigravity 会话](material/dec14/guides/antigravity-conversations.html)、[ZCode 工作流](material/dec14/guides/zcode-workflow.html)、[DeepSeek 的消息认领](material/dec14/deepseek/packages/core/agent-loop/src/agent.ts)、[Kimi 的工具选择](material/dec14/kimi/packages/agent-core-v2/src/agent/loop/toolSelectPolicy.ts)、[Hermes 检索](material/dec14/hermes/tools/session_search_tool.py)、[Pi 提交前再读输入](../tui/pi/packages/agent/src/agent-loop.ts)。
- **论文**：[MiniMax Code v1](material/dec14/papers/minimax-code-v1.pdf) 与 [0.8.5 实现](material/dec14/minimax/packages/harness/src/agent-host/runner/ptc/run-code-tool.ts) 分开读。[遮蔽旧观察](material/dec14/papers/masking-v3.pdf)、[Harness Effects](material/dec14/papers/harness-effects-v1.pdf)、[云环境下的图与判定](material/dec14/papers/cloud-graph-v2.pdf)、[CodeMonkeys](material/dec14/papers/codemonkeys-v2.html) 分别提供反例或消融。只在本地研究，遵循原件许可。
- **实践**：[厂商与社区原文](material/dec14/industry/)；[本仓库的离线验收探针](receipt_probe.py) 只连接本机回环服务，覆盖验收反例、读取范围、服务端拒绝和重开基准，见[复测入口](../../docs/agent/development.zh-CN.md)。

### 追加、取消与可靠性复核

[continuation](material/continuation/) 补入 19 份原件。下载时按 Git 树的对象 ID 复核源码，再将全部原件按字节写入同一份清单。按以下顺序阅读：

- **Codex 0.177.4**：先读 [App Server 追加测试](material/continuation/codex/codex-rs/app-server/tests/suite/v2/turn_steer.rs)和[中断测试](material/continuation/codex/codex-rs/app-server/tests/suite/v2/turn_interrupt.rs)，再读 [turn.rs](material/continuation/codex/codex-rs/core/src/session/turn.rs) 中待处理输入、采样与在途工具的交界。沿用同一提交的 [LICENSE](material/dec14/codex/LICENSE) 和 [NOTICE](material/dec14/codex/NOTICE)。[Responses WebSocket 指南](material/continuation/guides/steering.md) 是另一层协议，不是该 CLI 全部路由的实现说明。
- **Claude Code 公开交互层**：[流式输入](material/continuation/guides/claude-streaming.md)、[会话](material/continuation/guides/claude-session.md)、[检查点范围](material/continuation/guides/claude-checkpointing.md)；Python Agent SDK [客户端](material/continuation/claude-sdk/src/claude_agent_sdk/client.py)和[控制回执](material/continuation/claude-sdk/src/claude_agent_sdk/_internal/query.py)，提交 [aa3a9b6](https://github.com/anthropics/claude-agent-sdk-python/tree/aa3a9b6721a86d7d5391aac91042b46f6db563c6)，[MIT](material/continuation/claude-sdk/LICENSE)。这是调用方实现，不代表闭源 CLI 内部算法。
- **三篇方法论文**：Kapoor 等 [AI Agents That Matter](material/continuation/papers/agents-matter-v1.pdf) §2.2 的成本与质量前沿；Yao 等 [τ-bench](material/continuation/papers/tau-bench-v1.pdf) pp.4–5 的终态、轨迹和一致性；Kim 等 [Towards a Science of Scaling Agent Systems](material/continuation/papers/scaling-agents-v1.pdf) §4.2 的领域差异。原件均为 v1，来源与下载摘要见清单，不用论文数值替代本地验收。

## Earlier collection

These are reading copies, not dependencies, plugins or model input. The files under `material/` are present in this working copy and excluded from Git; the upstream links below also work from a fresh clone. Unchanged source files carry the upstream license and notices alongside them. Vendor documentation and release packages retain their own terms. None of the third-party packages was installed, executed or reverse engineered.

Collected from pinned samples and public originals on 2026-12-02 through 2026-12-05. Read the [research findings](../../docs/agent/research/README.md) for interpretation, the [architecture](../../docs/agent/architecture.md) for what nextty does, and the [development guide](../../docs/agent/development.md) for what has actually been tested.

## Two CLIs in depth

- **OpenAI Codex CLI:** [turn loop and reconstruction](material/codex/codex.rs) and [rollout writer](material/codex/recorder.rs). Compare `run_task`, `run_turn` and `reconstruct_history_from_rollout` with `rollout_writer`: a durable entry is not a receipt from an external command. The [core source](https://github.com/openai/codex/tree/80d6a3868ef1414e0fb1c2e28a369f2ef4fa4dcc/codex-rs/core/src) and the [local Linux x86-64 musl binary](material/codex/codex-x86_64-unknown-linux-musl.zst) are from [rust-v0.63.0](https://github.com/openai/codex/releases/tag/rust-v0.63.0), not the latest release. The compressed binary is 14,820,681 bytes; SHA-256 `8658b31c986469d2d5806f3a6f58f616bda12c14aaa125dd021f0c7e71453dd3` matches the [release asset metadata](https://api.github.com/repos/openai/codex/releases/tags/rust-v0.63.0). Static inspection: valid zstd stream, x86-64 static PIE ELF. [License](material/codex/LICENSE) and [notice](material/codex/NOTICE).
- **Codex goals, a different revision:** [goal table](material/codex-goal/thread_goals.sql) and [event publication](material/codex-goal/events.rs) from [rust-v0.169.0](https://github.com/openai/codex/tree/d32063f96c2dff1dc96af839b3952abb6acfeda4/codex-rs). These describe objective, status, budget and notifications in that revision. They do **not** describe the older binary.
- **Anthropic Claude Code:** [official npm distribution, 2.1.76](material/claude/claude-code-2.1.76.tgz), [local registry record](material/claude/npm-2.1.76.json), [registry upstream](https://registry.npmjs.org/@anthropic-ai%2fclaude-code/2.1.76). The archive matches the registry's SHA-512 integrity field; SHA-256 `f6364b77b650378f6c9082d837848750c59fdb0fdeb02a78f9cae88702bb7aa5`. It contains the distributed `cli.js` and `LICENSE.md`, not an open-source checkout. Separately, read the [loop](material/claude/how-claude-code-works.md) ([upstream](https://code.claude.com/docs/en/how-claude-code-works.md)), [checkpoint limits](material/claude/checkpointing.md) ([upstream](https://code.claude.com/docs/en/checkpointing.md)) and [dynamic workflows](material/claude/workflows.md) ([upstream](https://code.claude.com/docs/en/workflows.md)). These are rolling documentation, not release notes for 2.1.76.

- **Rolling client and delegation contracts:** Codex's [local App Server guide](material/codex/app-server.md) ([official original](https://developers.openai.com/codex/app-server.md), SHA-256 `2dba6ed6b5673dbcb5a5ca928fcc9b1efbafc27d021bcd51b6bfdc5d5930a7c9`) distinguishes the thread, turn and items; read a completed turn's status. Claude's [subagent guide](https://code.claude.com/docs/en/sub-agents) was consulted online, not mirrored: child context and tool restrictions are separate decisions. Read the local Claude loop and checkpoint guides above for the offline material. Neither rolling guide describes a specific archived binary.

## Seven other product references

- **Grok Build:** [local background-task guide](material/grok-build/background-tasks.md) · [xAI original](https://docs.grok.com/build/features/background-tasks.md). A periodic prompt starts a turn; a line of monitor output creates a notification. Those are different events.
- **Antigravity CLI:** [local artifact review page](material/antigravity/artifacts.html) · [Google original](https://antigravity.google/docs/cli/artifacts). Review at a milestone and comment on a change; this documents a user interaction, not transaction semantics.
- **DeepSeek Harness:** [agent-loop contract](material/deepseek/agent-loop.md) and [inbox source](material/deepseek/inbox.ts) from the official [pinned package](https://github.com/deepseek-ai/deepseek-harness/tree/841f76d3c51966375ebed9b25512ebce4ac02079/packages/core/agent-loop), MIT. Look for exclusive barriers, model-order tool results and handling a recorded start without a result. This is not the separate Super-agent research prototype.
- **ZCode:** [local goal guide](material/zcode/goal.html) · [Z.ai original, Chinese](https://zcode.z.ai/cn/docs/goal). It distinguishes a finished turn from a verified goal. The page does not identify the verifier's model.
- **Kimi Code CLI:** [README](material/kimi-code/README.md) and [tool-catalog change note](material/kimi-code/tool-select-compaction-catalog.md) from [MoonshotAI/kimi-code](https://github.com/MoonshotAI/kimi-code/tree/b9e1259e70bfaec992027899292df42e273f8690), MIT. Read the subagent contexts and the example of a tool added and removed before the next announcement. Do not attribute the [archived Python predecessor](https://github.com/MoonshotAI/kimi-cli/tree/9ab1286b8fe4e6bcd116949a27ce5e0ac3389c82) to this release.
- **Hermes Agent:** [session storage](material/hermes/session-storage.md) · [pinned original](https://github.com/NousResearch/hermes-agent/blob/9ec9c1c49ebb172cbb1e837f26de5dc3c83e09e9/website/docs/developer-guide/session-storage.md), MIT. A profile's searchable conversation history and the authority to write session records serve different purposes.
- **Pi:** reuse the [existing local loop source](../tui/pi/packages/agent/src/agent-loop.ts) · [pinned original](https://github.com/earendil-works/pi/blob/1901df0ad8221e85eb9694b3383c0d478267d28f/packages/agent/src/agent-loop.ts), MIT. Follow the second steering check after potentially slow turn preparation; no second checkout is needed.

## Harness and coordination reading

- **Industry and community:** Anthropic's [workflow vs. agent distinction](material/reading/anthropic-building.txt) ([original](https://www.anthropic.com/engineering/building-effective-agents)) and [long-running harness experiment](material/reading/anthropic-long-running.txt) ([original](https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents)) are local article-text extracts. Compare [OpenAI's inner agent loop](https://openai.com/index/unrolling-the-codex-agent-loop/) with [Osmani's outer work-discovery loop](https://addyosmani.com/blog/loop-engineering/). For an executable counterexample, read [LangGraph's interrupt contract](material/reading/langgraph-interrupts.md) ([original](https://docs.langchain.com/oss/python/langgraph/interrupts.md)): resuming a node can repeat earlier statements.
- **Agent-computer interface:** Yang et al., [SWE-agent, v3](material/reading/swe-agent.pdf) ([paper and attribution](https://arxiv.org/abs/2405.15793v3), CC BY 4.0). Table 3 compares tools on the same 300 SWE-bench Lite tasks. Original PDF SHA-256 `d171e0693060b910ceb2cddd0fd4bc7cae302005d42d0d8059bfdbe056c3adba`.
- **Loop and graph engineering:** Lulla et al., [Loop Engineering, v3](material/papers/loop-v3.pdf) ([version](https://arxiv.org/abs/2608.21884v3)); Feng et al., [Graph Engineering, v2](material/papers/graph-v2.pdf) ([version](https://arxiv.org/abs/2608.21156v2)). Both are unmodified PDFs, CC BY 4.0. The first reports adoption and an evidence gap; the second reviews graph-based structures. Neither benchmarks nextty.
- **Coordination failures:** Cemri et al., [MAST, v3](material/papers/MAST-v3.pdf) ([version](https://arxiv.org/abs/2503.13657v3), CC BY-NC-ND 4.0). Unmodified PDF, SHA-256 `1b9e317a2a421e60ca2b2eda4a30844557a01e63286a790890c0ecef32d25460`. Distinguish the initial 150 traces used to develop the taxonomy from the larger annotated dataset.
- **Communication cost:** Wang et al., [AgentDropout, ACL 2025](material/papers/agent-dropout-acl2025.pdf) ([paper and attribution](https://aclanthology.org/2025.acl-long.1170/), CC BY 4.0), SHA-256 `eee2efb4169045f6144d4a103de6bc9b358ac3c5592264a45a4a96fbf0e0dbbc`. Experiments removing communication and agents, not a performance comparison with nextty.
- **Process lifetime:** [Tokio process module](material/tokio/process.rs) and [license](material/tokio/LICENSE), from the project's locked Tokio 1.54.1 ([upstream](https://github.com/tokio-rs/tokio/blob/b53b2001ed2ccfd9b87e32a0c6da1a1eebdc80b8/tokio/src/process/mod.rs#L199-L222), MIT). Dropping a handle is not process-group cancellation; the module documents `kill_on_drop` and best-effort zombie reaping.
- **Three Cairns, three different claims:** read the [oritera fact/intent/hint excerpt](material/oritera/README-excerpt.md) ([original](https://github.com/oritera/Cairn/blob/8e7e0ea67552383851dfcabfba0c4e9c8d007878/README.md), AGPLv3); [echo's short JSONL digest implementation](material/echo/blackboard.py) ([original](https://github.com/echo-toolkit/cairn/blob/5666bd292856f1882906af43f732920cb60bdac8/cairn/blackboard.py), AGPL-3.0-or-later); and the [independent omp extension description](material/omp/README-excerpt.md) ([original](https://github.com/duhd/omp-cairn-blackboard/blob/d061e85fb9c309db58e32fb15f90719200450618/README.md), MIT). Only the general coordination material is included. A recorded claim is not a file lock, a permission grant or a passed check.
