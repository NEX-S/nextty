# nextty agent architecture

The first user message is the goal. Explaining a function may need only an answer; editing a file requires acceptance evidence for its current version. A goal does not imply a separate mode, a fixed number of turns or mandatory delegation. The workspace is a starting directory, not a sandbox. Run only in trusted workspaces.

```text
nextty agent ───────────────────────┐
GUI / ANSI panel → owner → harness ─┴→ Session → Responses or Messages
                            ↑             ├→ profile: Skills / MCP
                   pane calls and results ←┤
                                          ├→ local files, commands, waits
                                          └→ SQLite and original logs
```

[Session](../../agent-core/src/session.rs) is the only owner of the root decision loop. The [model client](../../agent-core/src/model.rs) decodes the explicitly selected provider protocol; only a complete reply may dispatch tools. For an action, commit its intent, dispatch, commit the result under the same call ID, then notify observers. A child receipt is committed before the parent publishes that child's progress. Neither a frontend nor a profile advances the journal. A stopped observation is not a stopped command; see the [terminal contract](../agent-design.md) for pane identity, input conflicts and SSH.

## Where work runs

- The [headless CLI](../../agent-core/src/lib.rs) runs Tokio with two executor threads. In a panel, the [harness](../../src/agent/harness.rs) gives each conversation a dedicated thread with a current-thread runtime. The [workspace owner](../../src/agent/owner.rs) services pane requests and notifications through its existing poll/eventfd loop. Model requests and waits do not run on the frontend input thread.
- Up to two worker model requests overlap as futures on the session runtime and charge the same budget. Local filesystem reads, hashing and private staging use blocking tasks. A local `run` owns a subprocess group with no terminal stdin. Visible PTYs belong to the daemon; the agent must name the pane and use the observed input state before writing there. Dropping a model request cannot revoke input already queued in a PTY.
- The [store](../../agent-core/src/store.rs) gives each open session one blocking SQLite connection on its own thread. Its queue holds eight pending jobs. Ordinary history reconstruction excludes private `WorkerResult` rows; only recovery of the active delegate looks up receipts by call and task slot. This keeps whole candidate files out of every turn's history scan without adding another database.

## What counts as done?

Local `read` returns an excerpt and content version. An `edit` requires a read baseline and records the new version on success. The root task can verify with `run(check=true)`; the panel can use the result of the corresponding `shell(check=true)` command. When a verification tool is available, a zero-exit check must follow the last registered change. A model's claim cannot substitute. The core allows one chance to supply missing evidence and rechecks versions of core-edited files before delivery. Without a verification tool, the result is explicitly unverified. Whether the command covers the requirement still takes judgment. Only a daemon `edit_file` receipt produces a panel diff; shell writes and manual edits do not count as such changes.

## Context and write ownership

A local [profile](profiles.md) selects tools, instructions, Skills and optional named workers. The same Session can answer directly, dispatch a single review, or expand a discovered list into 1–32 assignments per call. At most two workers run at once. The parent receives that batch's evidence before choosing another; there is no background graph executor. `final=true` can return a complete read-only result by key without another model call. A partial result is not a complete answer, and having every key does not prove the conclusions true.

The root is trusted: a profile tool list is not a filesystem sandbox, and model-visible tool output goes to the selected provider. Use sanitized records for incident review and bounded source or license evidence for provenance. Root `inspect` runs `readelf -hSW -- <path>` on an owned ELF; it reads headers and sections without executing the sample. A worker needing that evidence gets a text excerpt, not authority to run the sample, use a pane or start an MCP service.

Parent and children share a model budget. The host reserves the serialized request byte count plus the output allowance before sending and settles against reported usage. The reservation is a conservative proxy, not a tokenizer or a price quote. Compare pass counts first, then total usage across all attempts divided by passes. With no passes, there is no savings claim. The [prototype comparison](research/token-efficiency.md) explains why short tasks favor one agent over automatic routing or fixed role pipelines.

## Local coding workers

1. **Assign.** The parent names distinct delivery keys and questions, each with `files: [{path, base}]`. If the profile declares delegates, each task must select a listed role. Optional `writes` grants a subset of those paths, disjoint across the batch; `check` grants one exact argv. Both parent and role must allow the corresponding tool. An SSH session cannot dispatch local workers.
2. **Work privately.** Nextty stages the named regular UTF-8 files from the working tree, not HEAD (1 MiB total per worker, normalized relative paths, no symlinks). A missing write target may be created. A granted check runs in Linux bubblewrap with user, PID and network namespaces, a read-only staged tree and system tools, a clean environment and writable `/tmp`. Missing bubblewrap or disabled user namespaces fails the check; there is no unrestricted fallback. Checks that need the entire project, network or a writable build tree belong with the parent.
3. **Return evidence.** The host reads the staged files to derive versioned replacements or creations. There are no worker deletes, renames or automatic merges. A granted check must exit zero after the child's last edit. A completed batch returns `deliveries`. A partial one returns `completed`, `failed` keys and the error, never a successful join. Sources are checked before showing an answer and again at join. Each worker's answer or error stays on the same expandable tool row.
4. **Integrate.** The parent may reassign just the failed keys. On conflict, read the new base rather than overwriting it. The parent applies accepted candidates with its regular `edit` and checks the actual workspace. Private checks do not verify the integrated tree.

Use ordinary scripts for recurring deterministic batches. See the [interruption and stale-input experiment](research/workflow-eval.md) and the [release acceptance checks](development.md#local-workers-and-effort).

## Waiting and cancellation

Local `monitor(path, base)` waits for **one change in content or existence**. It subscribes to the parent directory, rereads the file and compares it with the baseline. Rewriting identical content is not a new event; a wait records only one result. A change that was reverted during downtime cannot be recovered. Waiting does not poll the model. For a terminal command, the panel uses `terminal_read` to wait for a known pane and command to exit or reach its deadline. A timeout does not imply exit or kill the process. Neither wait is the CPU and memory system monitor.

CLI cancellation cleans up job groups it starts, without rolling back writes. Stopping the panel does not send Ctrl+C to the user's original foreground program. Detaching a frontend does not terminate the owner or workspace. A command still in its original PTY can be checked there; restoring logs does not recreate PTYs.

## What survives a crash?

A session stores SQLite and long outputs in `$XDG_STATE_HOME/agent/sessions/<id>/` (default: `~/.local/state/agent/sessions/<id>/`). A single connection holds an exclusive lock so two clients cannot take turns owning the session between transactions. Root events reconstruct inputs, model responses, tool intents and results in commit order. Rewinding neither erases usage nor undoes file changes. Resume checks the workspace and pinned profile and skill identities, and restores the last selected model and reasoning effort.

- **Complete response, no intent:** The action was not dispatched. Do not start it if new input has made it obsolete.
- **Intent, no result:** Dispatch and external side effects are not one transaction. A command may have written data; unknown is not unexecuted. Check the artifacts first. A file monitor may wait again against its original baseline.
- **Private delegate interrupted before join:** Each worker outcome is committed under its original call and slot before the panel or CLI announces it. Resume checks saved sources, reuses valid receipts, retains recorded errors, and restarts only slots without a receipt. A stale receipt fails its key; the parent needs a new assignment with fresh versions. An earlier release's delegate intent without private recovery metadata remains unknown. A rewind never imports discarded-branch receipts.
- **Result recorded:** Reuse it for the original call without rerunning. A stale version cannot verify a new delivery. If the service bills before the local response commit, cross-system exactly-once behavior cannot be promised.

[Development checks](development.md) · [Research index](research/README.md)
