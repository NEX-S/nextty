# 4. 多套工作流怎样共用一个终端助手？

一次交付只选一个根 profile。在相同权限下改变做事步骤，用 Skill；需要独立意见时，在同一次交付下指定 worker；授权、输出去向或根工具变了，另开会话。这样开发流程和报告流程可以复用同一份验收机制，也不会让人误以为切换提示词能撤回一次终端输入。

## 从四套工作树提取需求

2026-12-15（上海）对照 [先前调查](profiles.md) 重新统计 `~/GitHub` 中的工作树。按常规文件计数，不跟随链接，不执行脚本，不读取密钥或搬运原文。数量只描述样本，**不是启用状态，也不是应在 nextty 注册多少个角色**。

| 样本 | 本地观察 | 建议保留的交付要求 | 最小映射 |
|---|---|---|---|
| `claude-dev` | `templates` 中 5 份角色 Markdown，1 份 Skill | 复现输入、最小改动、原行为和回归检查；失败保留原因 | 内置 dev；约定较长再加手册 |
| `claude-rt` | `.claude` 下 4 份角色、14 份 Skill；顶层 `hooks` 下 5 个文件，另有集成声明 | 仅对获授权且已脱敏的既有防御记录，区分事实、推测、缺口和处置建议 | 只读复核；不迁移 hook、运行权限或外部集成 |
| `claude-ba` | 顶层 3 份角色、6 份 Skill；`.claude/agents`、`.claude/skills`、`.agents/skills` 各有 3 个链接 | 离线材料的版本、来源、静态事实与不能得出的结论 | 既有报告用只读手册；自有样本需静态元数据时另选最小工具集，绝不执行样本 |
| `claude-oa` | `.claude/skills` 下 3 份 Skill，根无 `.git` 目录 | 组件、版本、锁文件与许可证证据；区分声明与实际包含 | 只读复核，按需加载出处核对手册 |

不要把链接当成额外角色，不要求每个资料目录是 Git 仓库。流程的共同点是**依据什么交付**，不是上游客户端的目录布局。原客户端的安装器、钩子、权限和历史都不产生 nextty 的授权。安全相关样本限于已有证据的防御性分析。

## 最少配置走通两种需求

保留内置 dev，新建 `$XDG_CONFIG_HOME/agent/profiles/review/profile.toml`（未设 XDG 时在 `~/.config` 下）：

```toml
instructions = "只核对获准材料，逐项列出来源、版本、结论与未知项。"
tools = ["read"]
```

```sh
nextty agent --profile dev '修复空行解析，保留整数输入行为，并运行回归测试'
nextty agent --profile review '核对 NOTICE 与给定组件清单，缺少版本时明确标记未知'
```

这是两个**新会话**。只有用户的 `dev` 目录不存在时才会得到内置 dev。同样工具、同样数据去向的不同报告，先在 review 下放独立的 `skills/<name>/SKILL.md`，使用名称与描述索引，正文按需读。需要始终以某种标准交付或改变可用工具时再独立成 profile。想让开发会话内固定由 review 复核，参考[完整父子配置](../profiles.md#choose-worker-profiles)：自定义 dev 是**整体替换**，仅写 `delegates` 并不会继承内置值。确定性步骤用受信、可单独测试的普通脚本，不能把手册当强制执行的钩子。

| 时刻 | 宿主检查什么 | 反例 |
|---|---|---|
| 新建 | [装载配置](../../../agent-core/src/profile.rs)：[CLI](../../../src/main.rs) 依次用 `--profile`、`agent_profile`、`dev`。未知字段、重复工具或角色、无 read 的手册、缺失配置报错 | 拼错 review 不应悄悄得到有写入能力的 dev |
| 构造工具 | [Session::schema](../../../agent-core/src/session.rs) 所有根模型都有 `blocked`。本地 `read` 派生 `monitor` 和 `delegate`；另加选定的 MCP 和允许的工作区工具，重名报错 | CLI 的 `tools = ["read"]` 不是“只有一个工具”；空角色表也不代表禁委派。面板还可能有额外的 pane 能力 |
| 委派 | 具名角色取父、角色、单次任务的工具交集；只给指定输入与角色手册，不启动子角色 MCP 或下级委派 | 根可以读某路径，不等于子角色可以读它的同目录文件。通用只读子任务与具名角色约束不同 |
| 重开 | 沿用原角色而非新默认值。核对工作区身份、协议、新会话的模型端点、profile、根手册索引与已读版本、选定服务 schema、具名角色配置及其手册版本 | 未读根手册正文改变而索引不变，不保证被发现。服务在核对 schema 前就可能启动；schema 一样不证明可执行文件相同 |
| SSH | 远端面板只暴露路由到该 daemon 的工具，不启动本地角色、手册或 MCP | 本地 pane 前台程序名为 ssh 不会改变文件工具所在主机 |

**手册和工具目录的边界。** [Agent Skills 规范](https://agentskills.io/specification.md#progressive-disclosure)将名称、描述、正文和附属材料分层加载，`allowed-tools` 仍是实验字段。[nextty 的装载器](../../../agent-core/src/profile.rs#L296)从头部提取名称、描述；工具由 profile 决定。在只读 review 的合成手册中写入 `allowed-tools: Edit`，首个请求只有索引，主动读后才看到正文，随后的编辑请求仍被拒绝。不要把外部手册头部翻译成授权。

[MCP 2025-11-25 工具规范](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)允许分页枚举和目录变更通知；[stdio](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports#stdio)要求标准输出只放协议消息。nextty 在[装载时](../../../agent-core/src/profile.rs#L192)列出工具，只选明确声明且唯一匹配的名字，重开时比对已选 schema。协议允许目录变化，并不授予新出现的工具。引入外部进程前，先判断原生读取或一份手册能否完成同一件事。

**权限不靠提示词。** 根工具列表不是文件系统沙箱，工作目录不是隔离根；发给模型的材料可能留在提供方和本地日志。即使只读，也须事先确认输入能送往所选服务。不能满足时停止上传，改用获准的脱敏副本或独立受控环境。切换用途时只交接范围、来源及版本、已执行动作及回执、结论、缺口和待核项；接收方重新验证材料和权限，不复制完整会话、终端控制权或密钥。

**切换前先检查三件事。**

1. **工具是否相同？** 无 MCP 的 review 在 CLI 实际有 `read / monitor / delegate / blocked`。本地面板按 read 额外给 `terminal_read / read_file / search_files`，按 edit 给 `edit_file`，按 run 给 `shell / input / open_terminal`。[SSH 分支](../../../agent-core/src/session.rs)不应用本地 review 的能力筛选，不能据此承诺远端只读。
2. **历史要发到哪里？** [模型路由](../../../agent-core/src/model.rs)中环境变量 `LLMUX_BASE_URL` 优先于配置。新会话保存规范化端点的摘要，重开时先核对协议和地址；早期日志没有地址摘要，只能核对协议。模型、路由、计费不是 profile 字段。更换接收方或资料范围时须先核实发送许可；必要时另开会话，只传最小交接材料。
3. **哪些状态会跟过去？** 新会话另建日志，不会替你隔离 PTY 和文件。追加沿用当前任务键，回退继承被替换输入的键。答复后再提要求会换键，但没有清空历史；切换工作域时仍应另开会话。

**两条命令的复测。** 在临时工作区按上文参数调用 release CLI，模型由本机夹具代替。dev 的合成导入器直接把每行交给 `int`，先确认空行会使测试失败，再读文件、按版本编辑、执行指定检查，独立核对整数和负数仍能解析、空行和纯空格行被跳过。review 只读合成的 NOTICE，外部确认没有编辑能力。两次分别发出四个和两个请求。这是接口与产物验证，不是模型能力比较。

**改前的双端口实验。** 在临时 XDG 配置中装上本文 review 和一份 `sources` 手册。夹具要求读取虚构的 NOTICE 和手册，随后故意要求 `edit`，验证工具拒绝且无新文件。将默认配置改成 dev，再用同协议的第二个本机端口带新消息恢复，实际收到的仍是 review 的四项能力和旧 NOTICE 内容。显式换 profile、修改已读手册正文、重复工具或缺失 profile 均在发请求前被拒绝。首个端口共收到 4 次请求，第二个端口只收到 1 次。两端只接触合成数据，回答由夹具给出，不代表模型真的能判断许可。

**改后复测。** 新建同样的会话，第一端口先收到 4 次请求。切到第二端口恢复时，客户端提示使用原地址或新会话，第二端口收到 0 次恢复请求。切回第一端口后只发出 1 次请求，仍有原 review 的四项能力、手册与旧 NOTICE。单独的新会话能在第二端口得到回复，排除了服务不可达。只读 review 的 `/check` 也在发请求前被拒绝。另见[协议与等价地址回归](../../../tools/swarm_eval.py)。

**具体交接：开发 → 出处复核。** 开发会话交出「目录和组件范围、锁文件与 NOTICE 的版本、已核对条目、待确认的缺项」。在获准接收这些材料的环境新建 review，重读两份材料，若版本不符先标记旧结论失效。要求返回每项声明对应的文件位置及未知项，必要的修改回原开发会话完成。若只是同一工作域内核对一个子问题，可由 dev 以具名只读 worker 分派，避免新建第二个长期会话。

## 为什么不用合并配置或常驻工作流引擎？

[Hermes 的存储契约](https://github.com/NousResearch/hermes-agent/blob/9ec9c1c49ebb172cbb1e837f26de5dc3c83e09e9/website/docs/developer-guide/session-storage.md) 以 profile 组织数据库和网关；nextty 的独占写入范围是会话。把目录名当安全域会夸大隔离能力。[Claude 动态工作流](https://code.claude.com/docs/en/workflows.md) 由脚本控制分支，失败点之后已完成的工作可能重跑；它与按需手册解决的不是同一问题。[Codex App Server](https://developers.openai.com/codex/app-server.md) 的历史分叉也不是跨授权域交接协议。

验收时用两个临时配置和一份同名手册：只改已读手册正文后恢复，必须拒绝；改为新会话则应看到新版本。让子角色访问手册旁的未分派文件、让父给只读角色分配写入，均不得成功。再在集成树上核对输出与输入版本。读完手册、成功返回一段文本都不能证明报告覆盖完整。参见[本轮验证](../development.zh-CN.md)和[协作边界](teams.zh-CN.md)。
