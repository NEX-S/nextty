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
- A slow observer backpressures the producer. CLI progress queues up to 16 entries; panel updates have one slot. The harness merges adjacent text and suspends new work at 64 events or 64 KiB of tracked text, without blocking cancellation or outstanding receipts. See the [event and output bounds](../agent-design.md#harness-and-implementation).
- Up to two worker model requests overlap as futures on the session runtime and record usage under the same task. Local filesystem reads, hashing and private staging use blocking tasks. A local `run` owns a subprocess group with no terminal stdin. Visible PTYs belong to the daemon; the agent must name the pane and use the observed input state before writing there. Dropping a model request cannot revoke input already queued in a PTY.
- The [store](../../agent-core/src/store.rs) gives each open session one blocking SQLite connection on its own thread. Its queue holds eight pending jobs. Ordinary history reconstruction excludes private `WorkerResult` rows; only recovery of the active delegate looks up receipts by call and task slot. This keeps whole candidate files out of every turn's history scan without adding another database.

## What counts as done?

Local `edit` and daemon `edit_file` record the committed content version. On existing files, local edits require the observed version and a unique literal `old_text` to replace with `text`. Omitting `old_text` is only valid when creating a file with `base: "missing"`. Recheck the version on the original host before delivery. Only a daemon receipt produces a panel diff; shell and manual changes do not count. With execution access the latest edit needs a zero-exit check. Without it the answer remains explicitly unverified, including on resume.

A `run` or `shell` marked `check=true` must pass even without an edit. An unrelated success cannot replace a failure. For a queued shell command only the matching pane and command ID can confirm its exit; a late exit cannot validate a newer edit. The agent decides which tests cover the goal. When missing evidence prevents an answer, the core requests a correction rather than presenting the claim as a result.

A local user can require an exact command on the first line of a task (`/check python3 verify.py`). The core stores its parsed arguments with the input. A matching root `run` must pass on the current edit revision, even without a model-supplied `check` flag. The obligation follows the task through steering, compaction and resume; it does not follow a completed task into a new one. This is a requirement, not an automatic command.

## Context and write ownership

A local [profile](profiles.md) selects tools, instructions, Skills and optional named workers. The same Session can answer directly, dispatch a single review, or expand a discovered list into 1–32 assignments per call. At most two workers run at once. The parent receives that batch's evidence before choosing another; there is no background graph executor. `final=true` can return a complete read-only result by key without another model call. A partial result is not a complete answer, and having every key does not prove the conclusions true.

The root is trusted: a profile tool list is not a filesystem sandbox, and model-visible tool output goes to the selected provider. Use sanitized records for incident review and bounded source or license evidence for provenance. Root `inspect` runs `readelf -hSW -- <path>` on an owned ELF; it reads headers and sections without executing the sample. A worker needing that evidence gets a text excerpt, not authority to run the sample, use a pane or start an MCP service.

Parent, child and retry attempts share one usage journal per conversation. The first input's sequence number identifies the task. Each attempt records serialized request bytes plus the requested output allowance as a reservation and records provider usage separately when available. Missing usage is not zero. Steering, resuming and rewinding preserve those records. Neither the running total nor a reservation is a context size or a price quote.

Both entry points compact a root request at `agent_auto_compact_tokens` (default 800,000). Start with the previous reported input count including cache tokens and estimate additional input at three serialized bytes per token. With no measurement or after changing the window, estimate the entire request. This is a trigger, not a provider tokenizer or a spending cap.

A `Window` event omits older complete exchanges, preserving current instructions, unresolved actions and the latest task exchange. Never split signed or encrypted items from their tool results. If the provider reports a context overflow, retry the model only after reducing history. Surface the error when nothing else can be removed. No history is erased from SQLite.

Model retries use a cancellable exponential delay starting at one second and capped at 30 seconds, or the gateway's `Retry-After` seconds or HTTP date. Waits over five minutes require manual continuation. The default is three retries per model request. Explicit output truncation shares this limit and doubles the requested output from 4,096 up to 16,384, never executing truncated calls. Compare pass counts first, then total usage across all attempts divided by passes. With no passes, there is no savings claim. The [prototype comparison](research/token-efficiency.md) explains why short tasks favor one agent over automatic routing or fixed role pipelines.

## Local coding workers

1. **Assign.** The parent names distinct delivery keys and questions, each with `files: [{path, base}]`. If the profile declares delegates, each task must select a listed role. Optional `writes` grants a subset of those paths, disjoint across the batch; `check` grants one exact argv. Both parent and role must allow the corresponding tool. An SSH session cannot dispatch local workers.
2. **Work privately.** Nextty stages the named regular UTF-8 files from the working tree, not HEAD (1 MiB total per worker, normalized relative paths, no symlinks). A missing write target may be created. A granted check runs in Linux bubblewrap with user, PID and network namespaces, a read-only staged tree and system tools, a clean environment and writable `/tmp`. Missing bubblewrap or disabled user namespaces fails the check; there is no unrestricted fallback. Checks that need the entire project, network or a writable build tree belong with the parent.
3. **Return evidence.** The host reads the staged files to derive versioned replacements or creations. There are no worker deletes, renames or automatic merges. A granted check must exit zero after the child's last edit. A completed batch returns `deliveries`. A partial one returns `completed`, `failed` keys and the error, never a successful join. Sources are checked before showing an answer and again at join. Each worker's answer or error stays on the same expandable tool row.
4. **Integrate.** The parent may reassign just the failed keys. On conflict, read the new base rather than overwriting it. A candidate contains the resulting file, not a command. The parent reads the original, applies the agreed changes using `edit` with a unique match and checks the actual workspace. Private checks do not verify the integrated tree.

Use ordinary scripts for recurring deterministic batches. See the [interruption and stale-input experiment](research/workflow-eval.md) and the [release acceptance checks](development.md#local-workers-and-effort).

## Waiting and cancellation

Local `monitor(path, base)` waits for **one change in content or existence**. It subscribes to the parent directory, rereads the file and compares it with the baseline. Rewriting identical content is not a new event; a wait records only one result. A change that was reverted during downtime cannot be recovered. Waiting does not poll the model. An optional `timeout` specifies the remaining seconds to a deadline, from 1 to 1800. The session journals the expiry before waiting; reopening never resets it. Expiry records a timeout and returns control to the user. For a terminal command, the panel uses `terminal_read` to wait for a known pane and command to exit or reach its deadline. A timeout does not imply exit or kill the process. Neither wait is the CPU and memory system monitor.

While busy the panel can accept one more instruction. Wait for outstanding action receipts, close the remaining calls as superseded, then send the new instruction. Keep checks and worker obligations. Unaccepted drafts stay with the user. CLI cancellation cleans up job groups it starts, without rolling back writes. Stopping the panel does not send Ctrl+C to the user's original foreground program. Detaching a frontend does not terminate the owner or workspace. A command still in its original PTY can be checked there; restoring logs does not recreate PTYs.

## What survives a crash?

A session stores SQLite and long outputs in `$XDG_STATE_HOME/agent/sessions/<id>/` (default: `~/.local/state/agent/sessions/<id>/`). A single connection holds an exclusive lock so two clients cannot take turns owning the session between transactions. One ordered scan reconstructs inputs, model responses, tool intents, results, selected settings and read manual versions. Rewinding neither erases usage nor undoes file changes. Resume checks the workspace, protocol and pinned profile and skill identities, and restores the last selected model and reasoning effort. New sessions pin a digest of the normalized endpoint; older journals without the digest can verify only the protocol for routing. A saved panel journal can report its recorded outcome from the CLI, but cannot grant another owner control of a pane.

- **End recorded:** Only report the saved outcome on reopen. A message after a stop, timeout or a standalone root `blocked(reason, need)` resumes the task. A new request after a completed answer or failed acceptance begins a new task. A blocker and its result are recorded atomically.
- **Complete response, no intent:** The action was not dispatched. Do not start it if new input has made it obsolete.
- **Intent, no result:** Dispatch and external side effects are not one transaction. A command may have written data; unknown is not unexecuted. Check the artifacts first. A file monitor may wait again against its original baseline.
- **Private delegate interrupted before join:** Each worker outcome is committed under its original call and slot before the panel or CLI announces it. Resume checks saved sources, reuses valid receipts, retains recorded errors, and restarts only slots without a receipt. A stale receipt fails its key; the parent needs a new assignment with fresh versions. An earlier release's delegate intent without private recovery metadata remains unknown. A rewind never imports discarded-branch receipts.
- **Result recorded:** Reuse it for the original call without rerunning. A stale version cannot verify a new delivery. If the service bills before the local response commit, cross-system exactly-once behavior cannot be promised.

[Development checks](development.md) · [Research index](research/README.md)
