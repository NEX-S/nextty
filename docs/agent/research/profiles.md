# 四套既有工作流提供了哪些设计依据

本文保留对四个本地仓库的取样，不定义它们的兼容格式。对外发布配置请使用[原生 profile 契约](../profiles.md)；下面的名字是使用场景，不是宿主内置的四种角色。

## 从本机仓库实际看到了什么

以下是 2026-12-02 对 本地工作区中的四个目录的只读取样。dev 和 ba 的 README、部分模板有未提交改动；下文描述**当时的工作树**，不能用 HEAD 代替。没有执行安装器、加载 hooks，或读取凭据、流量和历史数据库。

- **claude-dev**：`README.md` 区分了三种宿主接入：Claude 用独立配置根，Codex 用 profile，Grok 注入规则。`templates/agents/review.md` 把只读审查与实施分开，`templates/skills/develop/SKILL.md` 是按需路线。根规则、一个明确的委派问题、验收标准值得保留；三个安装目标、每种客户端的 agent 格式以及原有宽权限启动参数不用迁入。基线 HEAD `1b3b2d446040`；工作树 README 的 SHA-256 为 `f2aca101ab4ec2a9bed18c158b89d27a9db4f9b1a0bbff299c6d1cc92c5fd006`。
- **claude-rt**：固定树 `af6e3c674e03` 中，`.claude/agents/`、`.claude/skills/`、`hooks/`、`.mcp.json` 和 `records.ts` 共存。这足以区分静态指导材料、可执行集成和运行数据，无需打开任何秘密或导入工具。新 `rt` 只处理**用户已有的脱敏记录、告警分诊和防护缺口**。不移植攻击能力、外部连接、自动 hook、旧数据库或凭据；名称沿用，能力不是旧配置的超集。
- **claude-ba**：`README.md` 的「程序数据面」把不可变 snapshot、绑定 snapshot 的 overlay 和可追到原行的有界查询分开，并指出截断不表示不存在。这比把反汇编全文塞入 prompt 更有用。迁入的是“样本摘要、位置、证据、未证实项”这种交付习惯；分析器及其缓存留在原项目。首版只查自有 ELF 元数据和已有离线报告，不运行样本。HEAD `68b4ca397416`；工作树 README 的 SHA-256 为 `be9081585b4deb0314beaecd8dbca1dc747393f678d2f1fb1685bea7ebfd91f5`。
- **claude-oa**：取样目录无 Git 元数据。`README.md` 说明三份技能分别处理 resume、claim、record；`facts.ts` 列出 `component, claim, fact` 三个字段。这种“声明与终局观察分开”的习惯适合开源依赖审计；但终局记录不能恢复正在执行的命令，不宜兼任会话日志。首版输出组件版本、声明和出处，不另建 facts 服务，也不覆写原 JSONL。工作树 README 的 SHA-256 为 `9d2b2925d2765897e9b84f9464789d2363ef69d40b7f014613b1e444f17533fc`。

## 对原生设计的影响

开发任务需要改文件、跑回归，而告警分诊和许可证核对都可以只读；二者的差别在交付标准，不一定在工具数量。长手册和可调用的外部工具解决不同问题，应分别进入 Skill 与 MCP。取样不代表自动迁移承诺，也不需要给这四套工作流造四个执行器。
