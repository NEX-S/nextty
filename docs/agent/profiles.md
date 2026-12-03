# 原生 profile：一个目录，一套工作方式

profile 只回答三件事：这项工作按什么标准交付、有哪些工具可用、哪些操作手册值得在需要时读。一次会话选一套；模型、默认 goal、monitor、委派和总预算仍由同一个宿主管，不在 profile 里重写。

## 最小入口

`nextty agent --profile review "哪些文件还没提交？"` 读取 `$XDG_CONFIG_HOME/agent/profiles/review/profile.toml`；未设置 XDG 时用 `~/.config/agent/profiles/`。名字就是目录名，不另写注册表。新会话省略 `--profile` 时先看 nextty 的 `agent_profile`，未设置则选 `dev`：没有用户版就用内置的开发配置，有则整套替换，不做字段合并。点名不存在的 profile 或提供了坏配置就报错，不退回 dev。不扫描项目里的其他客户端配置。

一个只看离线材料的 profile 只需这个文件：

```toml
instructions = "核对锁文件与随附许可证。每项结论都附组件版本和文件位置。"
tools = ["read"]
```

两项必填。`instructions` 是当前任务常驻的短说明；`tools` 是要提供给模型的内置工具名（`read`、`edit`、`run`、`inspect`）。内置 dev 只选前三个，不带 MCP 或 Skills。未知字段、未知工具或重复名称报配置错误，不忽略、不自动补全。没有 Skills 或外部工具，就不用创建其他文件。没有继承链，也不用为换一段工作方法另起一个 agent 进程。

## 需要长步骤：加一个 Skill

每个 `skills/<name>/SKILL.md` 对应一份手册，使用 [Agent Skills 的目录与 frontmatter 约定](https://agentskills.io/specification)。只枚举**当前 profile** 下一级的技能目录。YAML 头的 `name` 与目录名一致，`description` 说明何时适用。初始上下文只有名字、描述和位置；匹配任务时才用已有的 `read` 取正文，读取手册中引用的相对路径时，以手册目录为基准拼出路径。声明了技能却没提供 `read` 是配置错误，不暗中添工具。读手册不自动执行脚本，也不改变任务目标。

## 需要外部工具：声明 MCP 服务

下面是可追加到只读 profile 的配置：

```toml
[mcp.git]
command = ["mcp-server-git", "--repository", "."]
tools = ["git_status"]
```

可选的 `[mcp.git]` 是本 profile 内名为 `git` 的服务。`command` 是非空 argv 数组，第一项是可执行文件，其余是参数，不经过 shell。裸命令从 PATH 查找，带相对路径的可执行文件相对于 profile 目录解析；**服务的工作目录是当前工作区**，所以示例中的 `--repository .` 指向要检查的仓库，不是配置目录。该示例需要本机有 [mcp-server-git](https://github.com/modelcontextprotocol/servers/tree/main/src/git)；CLI 不自动安装它。

首版只接本地 [MCP stdio](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) 的 [tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)。激活 profile 后，宿主只启动它声明的服务，完成初始化，再读完 `tools/list` 的分页。每个服务的 `tools` 必须显式列出要用的原始工具名；只把这些工具的名称、描述和输入 schema 交给模型，调用按名称发回对应服务的 `tools/call`。内置工具及所选外部工具共用一个名称空间。重名、工具缺失、服务启动失败都报出来源并停止加载，不静默换工具。命令参数只用于启动，不放凭据；进程随会话清理。profile 是工作约定，不是权限隔离。

[反馈 MCP 原型](research/feedback.md)展示了另一种用法，不是 nextty 内置服务。

## 委派与恢复

- 根任务固定当前 profile。有 `read` 时，宿主另提供 `monitor` 和 `delegate`。子任务只拿自己的问题、指定文件和短规则，可以补读缺少的材料；没有写工具、MCP 或二次委派。兄弟任务的消息与手册不会自动转发。
- 会话记录选中的 profile、实际生效的配置、技能索引和选用的工具 schema 摘要。已读手册记路径与内容摘要；不为留档就把所有正文都读一遍。`resume` 核对这些输入，变更时会指出配置文件、手册或工具并停止；可还原原版本恢复，或另开会话使用新版本。重连服务不重放结果未知的调用。

SSH 面板不加载本机 profile 的工具、Skills 或 MCP；远端终端及文件由工作区守护进程访问。

**外部仓库的交付边界**就是这个目录。把自己的短规则放进 `profile.toml`，把长工作方法放进 `skills/`，只为确实需要的外部工具声明服务，即可发布给这个 agent。无需修改宿主去识别 `claude-x` 的目录、hooks 或安装器。
