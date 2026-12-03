# 减少协作 token：哪些开销可以删

以下是 2026-12-02 核读的论文和官方协议。论文数字是原实验结果，不是本机 llmux 的成绩。要选择本项目的默认方案，须在同一任务和验收条件下同时比较成功率、每次成功的总 token 及等待时间。

## 先比较单人完成，再比较怎样组队

[AgentDropout，ACL 2025，表 1、2](https://aclanthology.org/2025.acl-long.1170.pdf) 给出了一个容易忽略的对照。在 Llama3-8B-Instruct、HumanEval 这一列，裁掉部分参与者和通信后，prompt token 从多轮 MAS 的 **260 万**降到 **110 万**，completion 从 **49.2 万**降到 **35.9 万**，得分从 **49.17** 升至 **55.84**。但普通单模型的同列是 **9.1 万 / 2.5 万 token，得分 53.33**。token 是该列评测的合计，不是每道题。如果只与全员讨论比较，会把「便宜些的团队」误报成「最便宜的解」。

**设计取舍：**保留单 agent 对照；输出位置独立且可直接拼合时，让每个子任务只收到对应输入，宿主合并后用同一测试判分，不再付一次“总结”调用。有跨模块约定则双方都需要那份约定，不能按文件数量机械均分。论文比较的是预设角色、基准题和学习所得的通信图，未证明本项目要实现训练或图调度。

## 少读旧输出不等于丢掉证据

[The Complexity Trap，arXiv:2508.21433v3，§3.1、§4.2、表 1、§6](https://arxiv.org/html/2508.21433v3)：作者在 SWE-agent / SWE-bench Verified 比较全历史、遮蔽旧工具观察和模型摘要。Qwen3-Coder 480B 的遮蔽方案将每实例费用从 **$1.29 降至 $0.61**，修复率点估计从 **53.4% 到 54.8%**；但 Gemini 2.5 Flash（thinking）从 **$0.56 降至 $0.24** 时，修复率也从 **40.4% 降至 36.4%**。这里是作者按费率算的钱，不是 token 减半；不能把点估计的微小变化当成显著提升。

**设计取舍：**给 worker 当前目标、相关代码和必要契约，旧的长输出保留位置而非默认转发，能重读原文。共享契约、最新失败和未完成项不可只剩一个模糊摘要。论文的优势来自工具输出很长的任务，不能从中推出所有短任务也要做摘要，或采用固定窗口就一定不降质。

## 缓存折扣和 token 效率是两项指标

[DeepSeek Context Caching，Cache Persistence and Hit Rules / Checking Cache Hit Status](https://api-docs.deepseek.com/guides/kv_cache) 和 [Chat Completion，响应 usage](https://api-docs.deepseek.com/api/create-chat-completion) 是滚动文档，以取样日为准。前缀需已持久化且匹配，命中是 best effort；两个请求以相同介绍开头，并不保证后一条命中。首段稳定指令在前、变化的任务包在后，但不为追求命中率把不需要的兄弟任务内容发给每个人。

按 DeepSeek 直接接口，`prompt_tokens = prompt_cache_hit_tokens + prompt_cache_miss_tokens`，`prompt_tokens_details.cached_tokens` 是命中数的别名；`total_tokens = prompt_tokens + completion_tokens`，`completion_tokens_details.reasoning_tokens` 是输出的子项，**不能再加一次**。比较时保留各请求原始 usage，在有同等语义的字段时才汇总：全体请求的逻辑 token 合计 ÷ 通过的任务数；若零通过则不定义。计入失败尝试、父子调用和汇总，缺失用量标为未知，不能当零。货币成本另以各路由真实计价、命中/未命中及输出计算；没有价格则不报费用。不同供应商的 tokenizer、别名、缓存字段及推理计量未必相同，以上等式不能作为网关一定透传的证据。

## 不凭模型名称指定“专家”

[RouteLLM，arXiv:2406.18665v4，§3.2、§5.1、§5.4](https://arxiv.org/html/2406.18665v4) 把“调用强模型的比例”与“收回强弱模型性能差距的比例”分开。表 1 的 MT Bench 上，加入判分数据后的矩阵分解路由器用 **13.40%** 强模型调用收回 **50% 强弱差距**；不是获得了 50% 正确率。只用 Arena 偏好数据训练时，作者报告其路由器在 MMLU 上接近随机选择。偏好题的路由收益不能移植为本机三个模型的修复排名。

**设计取舍：**先让各个别名做同一批有行为判分的本地任务，再选择成本和通过率均能接受的最简单策略。固定任务类别、留出未做选型的样例，记录升级调用也要付出的 token；没有足够留出数据时，给出样本内结果，不上线“自动选最强模型”规则。
