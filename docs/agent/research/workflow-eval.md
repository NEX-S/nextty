# Does a saved workflow earn its runtime?

**Decision: support dynamic orchestration in the existing Session, not a second workflow interpreter.** Keep a single agent for direct tasks. Let the parent discover work, assign named workers and choose its next step from version-checked results. For recurring deterministic jobs use an ordinary script. Two different experiments motivated this boundary.

## Fixed migration experiment

Run `python3 tools/workflow_eval.py` from the project root on Linux. The [driver](../../../tools/workflow_eval.py) creates a new temporary directory for every trial. Four independent Python modules A-D need the same pricing migration. A and C depend on one fee rule, B and D on another. Each worker reads its inputs and writes an actual candidate module. The coordinator executes its function on three quantities against the current rule, then releases an ordered manifest of the four accepted modules. The driver checks that the manifest matches the files on disk.

Three schedules use the same worker code: one worker at a time, two at a time, or two at a time with a saved result per module. The saved script keys each result on content hashes of the source, shared rule, script and candidate. A process writes its receipt file by replacement after each wave. We compare an uninterrupted batch, a coordinator killed with `SIGKILL` after A and B finish, and the same interruption with A/C's shared fee changed before restart. The last case first runs A's already-written candidate against the new fee and requires it to fail. No other inputs change. No run treats a partially finished batch as a completed join.

## Results

Linux, Python 3.14.10, 2026-12-04. Five repetitions per scenario per schedule, rotating schedule order. All **45/45** batches produced four verified modules; all **15/15** changed-rule trials rejected A's stale candidate before recovery. Times are median wall milliseconds, measured from dispatch through final join (including interruption, process relaunch and, when applicable, the stale-result probe). The three figures on each line are **sequential / two workers / saved script**.

- **Clean:** 4 / 4 / 4 candidate writes; **224 / 145 / 147 ms**. Saving receipts removed no work.
- **Restart, unchanged inputs:** 6 / 6 / 4 writes; **357 / 239 / 189 ms**. The first two schedules reran A and B. The saved script reused both accepted candidates.
- **Restart, changed shared input:** 6 / 6 / 5 writes; **403 / 280 / 283 ms**. The saved script reran A, kept B and computed C and D against current rules. It saved one write but showed no timing advantage over two workers on this small batch.

This measures Linux process scheduling and process-loss recovery on a fixed, deterministic coding task. The parent and workers are **stand-ins**, not model calls or nextty sessions. There is no injected network delay and there are zero inference tokens; subprocess startup is a material part of the timings. For sampled live-model pass rates and costs see the [separate collaboration experiments](token-efficiency.md). No user files, credentials or external services are involved.

The experiment stops **between completed waves** and uses reproducible, private file writes. A kill between an external side effect and a receipt still has an unknown outcome; this is not an exactly-once protocol. The sequential and two-worker controls deliberately keep no per-shard receipts; this is not a claim that nextty discards journaled tool results. It did not test variable fan-out, a data-dependent second round or a crash before a batch completes.

## Integrated profile experiment

On 2026-12-05 (Asia/Shanghai), we compared the previous release with the new CLI using a temporary HOME, a real workspace, SQLite and a scripted Responses provider on loopback. The [driver](../../../tools/profile_workflow_eval.py) reads the list from a manifest via the root agent's actual file tool. The number of tasks is not in the prompt. Only a worker who reads the marked file returns the signal for a second review. No account, network service, external profile integration or real model was used.

```sh
python3 tools/profile_workflow_eval.py --baseline /path/to/previous/nextty
python3 tools/profile_workflow_eval.py target/release/nextty
```

- **Discover and branch.** With 1, 2 and 3 items, the old binary rejected 1 and 3 before starting a worker and joined 2. The new binary joined all three inputs. On the three-item input A, B and C each ran once, with at most two in flight. Only C requested follow-up: precisely one additional worker ran, for C.
- **Crash inside a batch.** The driver killed the CLI after A's answer was visible and while B was still in a model request; no root batch result existed. The old release reported unknown and could not finish the batch. The new release joined after resume: **A started once, B twice** across both processes. Changing A's source before resume rejected its saved answer and preserved the user's change. A fresh assignment is needed for the new version.
- **Private failure vs. external effect.** When read-only B attempted an edit, A remained in `completed`; B was identified in `failed` and the batch had no `deliveries`. Retrying just B under the same key let the parent finish, without rerunning A or emitting B alone as the whole answer. In a different trial a real root command appended a line and killed the CLI before its receipt. On both releases resume reported unknown; the file still contained exactly one line.
- **Role and swarm constraints.** A parent with edit permission could not grant a read-only role a write or bypass the role list by omitting its name. The worker could read its own pinned manual but not a neighboring file. A single successful worker did not satisfy explicit swarm; two distinct keys across separate rounds did. For private edits, tests and the two wire protocols see the [worker acceptance checks](../development.md#local-workers-and-effort).

The five baseline cases characterize the old behavior; the fourteen candidate cases check the new contract, including expected refusals. They are not model-quality pass rates. In particular, they do not measure whether a live model chooses the right specialist, follows a Skill, needs fewer tokens or runs faster.

## Why this boundary

A fixed pair cannot represent even a single independent review without making up work. A saved script can represent this branching too, but would have to encode each decision in advance or ask a model and recover its answers. The existing conversation already has model decisions, tool permissions, a budget and a journal. Giving its delegate variable batches and durable branch outcomes supplies the missing operations without a second owner of execution state.

The [official Claude Workflows guide](https://code.claude.com/docs/en/workflows) ([snapshot](../../../references/agents/material/claude/workflows.md)) describes a genuinely different choice: an isolated JavaScript environment with `agent`, `pipeline` and `parallel`, script approval, private intermediate variables and ordered replay. A failed middle agent can cause later successful agents to rerun. That model is useful when a saved program, not a conversation, must own branching and intermediate data. Nextty does not run generated JavaScript, promise deterministic replay of prose Skills or offer an unattended workflow service. Revisit that choice if an actual workload needs reusable model-aware programs or intermediate data too large for the shared conversation budget. See the [five profile use cases](profiles.md#native-composition-across-five-profiles).
