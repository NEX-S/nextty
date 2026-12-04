# Which coordination costs can be removed?

These papers and official protocols were checked on 2026-12-02. Their numbers belong to the original experiments, not our llmux service. Compare success, total tokens per success and latency on identical tasks and acceptance conditions before choosing a default.

## Start with a single-agent baseline

[AgentDropout, ACL 2025, Tables 1 and 2](https://aclanthology.org/2025.acl-long.1170.pdf) provides an easily missed comparison. In the Llama3-8B-Instruct HumanEval column, pruning participants and communication reduced multi-round MAS prompt tokens from **2.6 million to 1.1 million** and completion tokens from **492,000 to 359,000**; scores rose from **49.17 to 55.84**. But the plain single model used **91,000 / 25,000 tokens and scored 53.33**. These are column totals, not per-question costs. Comparing only against full-team discussion mistakes a cheaper team for the cheapest solution.

**Design choice:** Keep the single-agent control. When outputs are independent and mechanically composable, send each child its own inputs, merge in the host and grade with the same test, without a summary call. Both need any shared cross-module contract; do not split by file count. The paper evaluated preset roles, benchmark questions and learned communication graphs; it does not establish a need for training or graph scheduling here.

## Read less history without losing evidence

[The Complexity Trap, arXiv:2508.21433v3, §§3.1, 4.2, Table 1 and §6](https://arxiv.org/html/2508.21433v3) compares full history, masking old tool observations and model summarization with SWE-agent / SWE-bench Verified. With Qwen3-Coder 480B, masking reduced cost per instance from **$1.29 to $0.61** and the repair-rate estimate moved from **53.4% to 54.8%**. Gemini 2.5 Flash (thinking) went from **$0.56 to $0.24** but also from **40.4% to 36.4%**. These are costs calculated at the authors' rates, not halved token counts. Small point-estimate changes need not be significant.

**Design choice:** Give workers the current goal, relevant code and necessary contracts. Keep old long outputs addressable instead of forwarding them by default. Shared contracts, the latest failure and unfinished items need more than a vague summary. Results from tasks with long tool outputs do not justify summarizing every short task or guarantee that a fixed window preserves quality.

## Cache discounts are not token efficiency

[DeepSeek Context Caching, Cache Persistence and Hit Rules / Checking Cache Hit Status](https://api-docs.deepseek.com/guides/kv_cache) and [Chat Completion response usage](https://api-docs.deepseek.com/api/create-chat-completion) are rolling documents as of the sample date. A matching prefix must already be persisted; hits are best effort. Identical introductions do not guarantee a hit. Put stable instructions before variable task packets, but do not send irrelevant sibling content to chase hit rate.

In the direct DeepSeek interface, `prompt_tokens = prompt_cache_hit_tokens + prompt_cache_miss_tokens`; `prompt_tokens_details.cached_tokens` aliases the hit count. `total_tokens = prompt_tokens + completion_tokens`; `completion_tokens_details.reasoning_tokens` is part of output, **not an additional count**. Retain raw usage and combine only fields with equivalent semantics. Divide logical tokens across all calls by passing tasks; zero passes is undefined. Include failed attempts, parent, children and summaries. Missing usage is unknown, not zero. Calculate money separately from actual route pricing, hit/miss counts and output, or do not report cost if prices are unknown. Tokenizers, aliases, caching and reasoning accounting vary; these equations do not prove a gateway forwards those fields.

## Do not assign experts by model name

[RouteLLM, arXiv:2406.18665v4, §§3.2, 5.1, 5.4](https://arxiv.org/html/2406.18665v4) separates the fraction of strong-model calls from the fraction of the strong/weak performance gap recovered. In Table 1 (MT Bench), a matrix-factorization router trained with additional grading data recovered **50% of the gap using 13.40% strong-model calls**; this is not 50% accuracy. With Arena preference data alone, the authors report near-random routing on MMLU. Preference routing gains do not rank repairs by our three models.

**Design choice:** Give each alias the same behavior-graded local tasks; select the simplest strategy with acceptable cost and pass rate. Fix categories, hold out cases not used for selection and count escalation calls. Without enough holdout data, report in-sample results rather than shipping an automatic best-model rule.
