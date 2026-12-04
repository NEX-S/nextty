# Token efficiency: when to add a worker

**First-version choice: one Responses client, GLM-5.4 by default, one agent receiving relevant evidence.** Delegate to two workers of the same model only when two results can be accepted separately and a single worker is likely to miss something. The parent preserves shared contracts, merges by key and runs acceptance without a model call merely to merge. No permanent team, cross-model router or separate blackboard. “Best” means **passing behavioral acceptance first, then spending fewer logical tokens at equal quality**, not a universally optimal model.

## Compare three aliases on one protocol

On 2026-12-02 real requests used the user's VPS llmux and the model identities and usage actually returned. Each of three repair tasks was submitted three times independently to one agent with relevant inputs only. All used Responses, maximum 1,024 output tokens per request:

- **glm-5.4:** 9/9 passed; 6,805 tokens, 756 tokens/success, median 7.96 seconds.
- **kimi-k3.1-pro:** 9/9 passed; 7,371 tokens, 819 tokens/success, median 13.20 seconds.
- **deepseek-flash:** 7/9 passed; 7,697 tokens, 1,100 tokens/success, median 4.99 seconds. Fastest here, but latency alone is not the target.

GLM is a local starting point, not a brand ranking. Kimi returned HTTP 400 twice on Chat Completions (with and without explicit sampling parameters); the same alias worked in Responses and Anthropic Messages probes. In a more CLI-like test **all three completed a stateless Responses exchange: request lookup, return the synthetic value using the original call_id, produce the correct final answer.** Two requests per model made one complete round trip. This did not test streaming arguments, interruption, long contexts or consecutive tools and did not establish CLI implementation.

Protocol differences matter. GLM passed the same nine focused solo tasks over Chat for 2,822 tokens and Responses for 6,805. The service reported **2,187 input tokens on both**, but **635 vs 4,618 output tokens**. The routes were not synchronized controlled calls to the same backend; the protocol alone cannot be blamed for the difference. Do not use Chat cost to predict Responses billing. Responses was chosen as one interface for all three, not the cheapest in every setting.

## Separate input selection from adding a worker

The main experiment covered a single pagination fix, two independent order fixes, and a read/write fix requiring one numbering contract. Team comparisons use only the latter two problems, each repeated three times: **the same six attempts per strategy per model**. Solo requests allowed 1,024 output tokens; teams ran two concurrent requests at 512 each. Model, task and acceptance stayed fixed. Full included all material. Focus supplied assigned locations and necessary contracts; solo focus took the union without duplicate shared files. Allocation was known in advance and local code handled dispatch and assembly: no invisible free parent model. DeepSeek/GLM main trials used Chat; Kimi used Responses. **Compare strategies within a model only.**

- **GLM: trim first.** Solo full and focus both passed 6/6, with total usage falling from **2,913 to 1,949**, down 33.1%. Team focus also scored 6/6 but used **3,071**, 57.6% more than solo focus; median wall times **2.68 vs 2.66 seconds** showed no visible latency benefit. Team full scored **2/6**, using **4,662**; four failed attempts violated JSON or delivery-key contracts. No answers were salvaged afterwards.
- **DeepSeek: concurrent calls do not double the budget.** Solo focus: **5/6, 1,181 tokens/success**; team focus: **3/6, 2,202 tokens/success**; team full: **0/6**. Each failed team-focus attempt had at least one child end due to length.
- **Kimi: splitting fragments the reasoning budget.** Solo focus: **6/6, 941 tokens/success**; team focus: **2/6, 3,967 tokens/success**; team full: **2/6, 5,203 tokens/success**. All four team-focus failures had incomplete child responses. This cautions against evenly splitting a **fixed total task output cap**, not against larger child budgets. Inputs were intentionally not equalized: broadcasts and repeated prefixes are part of the cost.

**Preserve the contract.** Across models, team focus on the read/write task passed 6/9 with the shared numbering contract and **0/9** after removing only that contract. Numbering origin and the meaning of negative time values could not be deduced from the two functions alone. A shorter input is no benefit when it makes the question unanswerable.

**A mechanical merge needs no model.** For independent tasks, five pairs of children finished normally with all contracted keys. Compare programmatic merging against an extra “merge exactly as given” model request on each pair. Patches and acceptance were unchanged in 5/5; the latter cost **969 extra tokens**. This paired comparison on **identical complete deliveries** does not exclude incomplete teams from main experiment costs. It does not apply to resolving semantic conflicts.

## Holdout: let the parent select inputs and charge for planning

A new synthetic order-processing codebase required tracing independent dispatch and settlement paths to return values for 11 boundary inputs. Eight files held implementation, configuration and minor irrelevant notes. The planner saw only the problem, two delivery keys and filenames, **not a hand-selected dependency list**. Both sets of answers had to match exactly. Each strategy had a 1,536 total output cap: direct gave it all to one model; planning reserved 512, leaving 1,024 for one solver or two workers. Each of the three plans was actually requested once, then fully charged to each dependent strategy. No extra grading model.

- **GLM direct, whole repository: 0/3**, 1,544 tokens, median 3.00 seconds. One run missed a shipping fee of 6 on a discounted amount of 43; another miscalculated a pause interval boundary. The format was not rejected.
- **GLM selects files, one GLM solves: 1/3**, 2,149 tokens/success, median 8.06 seconds. **Same plans, two GLM workers: 2/3**, 1,173 tokens/success, median 6.33 seconds. One planner hit its output cap without a file list. That failure and its 681 tokens count in all three planning strategies; it started no children.
- **Replace only the settlement worker with Kimi: 2/3**, 1,403 tokens/success, median 9.49 seconds. Same pass count as two GLMs, 19.6% more known logical tokens. This is one mixed routing comparison, not a survey of all model pairs.

This positive case for delegation does not overturn the small-repair default. On repairs, extra calls largely repeated contracts; on tracing, separate verification of two calculations avoided some omissions. There was only one holdout and the plans shared a failure. A 2/3 result is not a production success estimate. A single agent reading and editing over multiple turns, other budget allocations and stronger tools were not tested. Those open alternatives are a reason not to ship automatic routing.

## Accounting and review

Three repair tasks produced **99** root trials (including contract removal), **144** base requests and **91,276** logical tokens: 43,965 input, 47,311 output. Including 5 extra merges, 18 same-protocol supplementary checks, 16 physical holdout requests and 6 requests for three complete tool round trips, the archive covers **189 requests and 115,032 logical tokens**, **excluding preliminary connectivity probes**. Every formal request reported a total; truncated and failed attempts were retained. Service usage is not a bill; input caching and output reasoning are subsets, not additional tokens. Main-trial input cache hits were 2,880/43,965. Cache warmth, gateway load and reasoning mode were uncontrolled; latency does not establish intrinsic model speed.

Compare pass counts first, then **total tokens including failures / passes**, undefined at zero passes. Wall time is elapsed task time, not summed parallel child durations. Three repeats sample variation on the same problem, not three new problems. Routes used default sampling; the seed shuffled only execution order. See [primary readings](coordination-reading.md) on communication pruning, context caching and routing.

**Two-step decision:** If existing evidence suffices in one context for a small change, do it directly. For two independent verifiable questions that one solver could miss, establish owners, shared contract and acceptance before starting at most two workers. Plan once, merge mechanically when possible, and leave truncated or incomplete work unresolved. Apply the same accounting to real regressions before promoting this synthetic result to a general rule. [Current architecture](../architecture.md)
