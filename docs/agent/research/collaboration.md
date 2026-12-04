# When is multi-agent delegation worthwhile?

**Split by acceptance contract, not by file count.** Two agents can edit disjoint parser and renderer files yet disagree on whether line numbers start at zero. Specify the numbering rule at the split; verify a round trip using a nonzero origin in the integrated tree. In the [historical model trials](token-efficiency.md), giving both workers the shared numbering contract produced 6/9 accepted repairs versus 0/9 without it. On five *already complete* pairs, an extra model summary used 969 more logical tokens and changed neither the patches nor acceptance. These are small samples, not a rule that two workers are always better. If child results cannot be checked more cheaply than redoing the task, keep it with the parent.

## Which Cairn?

The “Cairn blackboard” description makes **oritera/Cairn a plausible candidate**, but the name is not conclusive. Three easily confused sources cover different ground:

- **oritera/Cairn: search state.** Its [architecture](https://github.com/oritera/Cairn/blob/8e7e0ea67552383851dfcabfba0c4e9c8d007878/README.md) describes a fact–intent graph: Fact is a confirmed finding, Intent a direction not yet explored, Hint a human judgment. Separate intended actions from established facts. This is an author's architecture description, not proof of concurrent commit, recovery or fact-validation semantics.
- **echo-toolkit/cairn: shared short records.** In the [source](https://github.com/echo-toolkit/cairn/blob/5666bd292856f1882906af43f732920cb60bdac8/cairn/blackboard.py), `append` writes a trace; `digest` defaults to the last 20 entries and at most 1200 characters. Workers need not receive all the text. But `_load` reads the file only during construction, ignoring malformed lines. Construct A and B for one path, then write via A: B's in-memory digest will not update automatically. This illustrates a digest interface, not cross-process consistency or reliable recovery.
- **omp-cairn-blackboard: a separate extension.** The [author](https://github.com/duhd/omp-cairn-blackboard/blob/d061e85fb9c309db58e32fb15f90719200450618/README.md) explicitly credits oritera's ideas but includes **none of its code**. Its tool count, leases and graph do not establish how the original works.

## What to share

**Parent-child messages** fit one assignment and one return. Send a question, readable scope, input version and acceptance conditions. Return a conclusion, a verifiable location and unresolved claims. For example, let A read a CSV importer and B a JSON importer at the same commit. Each returns a file location and example explaining conversion differences. Do not broadcast sibling histories or treat source text as instructions. The parent checks examples; agreement between reviewers is not acceptance.

**A minimal blackboard** makes sense when multiple tasks genuinely reuse a finding. Point two reviewers to the same versioned input specification; if tests disagree with it, record both conclusions and sources. If results are already archived by task, expose relevant records instead of creating another fact database. A short digest can point to strong evidence. Keep contradictory records until the parent checks them. A blackboard does not lock files, authorize actions, schedule work or arbitrate.

**Fixed dependencies** fit explicit prerequisites: build an artifact, then run independent checks; join only when both finish. These ordered operations do not need a general DAG engine. Diagnosis, editing and regression verification depend on previous results: one agent can do them sequentially. Do not precompile an unknown path into a DAG just to visualize it.

## Closing a task

- **Ownership:** A generic read-only worker can request additional reads; its initial file list seeds context. A named profile worker reads its assigned files and pinned role manuals. A [coding worker](../architecture.md#local-coding-workers) gets private write targets and an exact check only when explicitly granted. The host rejects overlapping write assignments. For a candidate path, a parent core edit away from the recorded base clears its outstanding merge marker; the parent can reconcile the change rather than copying the candidate byte for byte. The subsequent zero-exit check proves only the behavior it exercises. These are different facts from worker agreement or a clean child test.
- **Lost contact is not failure:** Do not redispatch work on one wait timeout. Check the original handle and committed artifacts. If the run ended with uncertain side effects, inspect the workspace or ask a person rather than automatically replaying. Revalidate results based on another commit.
- **Completion:** A child finishing means a result was delivered. The parent compares input versions and acceptance conditions and marks missing evidence unresolved. On user cancellation stop new dispatch, notify running children and reap processes. Preserve evidence; cancellation does not revert files.

## Evidence for parallelism

[Kim et al.](https://arxiv.org/abs/2512.08296v3) compared six benchmarks, 260 configurations and five architectures. Relative to one agent, changes ranged from +80.8% on decomposable financial reasoning to −70.0% on sequential planning. These are benchmark-specific relative changes, not projected CLI gains. Their opposing signs argue against a single parallel default.

[MAST](https://arxiv.org/abs/2503.13657v3) reports that six experts manually analyzed 150 initial traces to develop a 14-mode taxonomy, including inter-agent misalignment and task-verification failures. The larger automatically labeled collection is not another set of expert reviews. This supports checking contracts and outcomes, not a particular message protocol. [Anthropic's retrospective](https://www.anthropic.com/engineering/multi-agent-research-system) also recommends explicit child goals, outputs and limits. Its roughly 15× token figure is relative to ordinary chat, not one coding agent.

The [ACL 2025 AgentDropout paper](https://aclanthology.org/2025.acl-long.1170/) evaluates removing agents or communication links in a multi-agent system. It makes redundant communication a testable cost, not a reason for nextty to train a pruning policy. The [local comparison](token-efficiency.md) measures the simpler choice directly: single agent, relevant subsets vs. broadcast, and mechanical join vs. an extra model summary.
