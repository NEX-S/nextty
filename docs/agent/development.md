# Verify the agent, not the transcript

Run from the nextty repository root:

```sh
cargo test --locked --workspace
cargo build --release --locked
./target/release/nextty agent --help
python3 -B references/agents/receipt_probe.py
python3 -B tools/agent_steer_eval.py
```

The [receipt probe](../../references/agents/receipt_probe.py) compares the real file and required command with the recorded answer. An exit code of zero alone is not a pass. The [steering probe](../../tools/agent_steer_eval.py) drives a real PTY against a loopback provider. It checks input during a file monitor, a model stream and a terminal wait, including journal boundaries and obsolete writes.

## Where to make a change

- **A different deliverable or procedure:** start with a [profile and a Skill](profiles.md). Add stdio MCP when a tool lives outside nextty. A procedure that must run exactly as written belongs in an ordinary checked-in script with an acceptance command, not in a prose Skill.
- **A native local tool:** keep its wire schema and execution together in [tools.rs](../../agent-core/src/tools.rs); name it in the [profile's built-in selection](../../agent-core/src/profile.rs) if configurable. Decide explicitly whether a private worker can use it. Do not inherit the root's shell or pane permissions. Exercise the tool through `nextty agent`, not only its parser.
- **A terminal fact:** implement it at the daemon or [workspace owner](../../src/agent/owner.rs) with explicit pane and command identity. The [harness](../../src/agent/harness.rs) projects results into the session and UI. Do not parse presentation text for exit status, infer the active host from a prompt, or move application policy into a screen reader.
- **A new side effect or join:** identify who owns the resulting artifact, where its receipt commits and what a crash between dispatch and commit means. Use [Session](../../agent-core/src/session.rs) and the [existing store](../../agent-core/src/store.rs). Test one interrupted or stale artifact against its real postcondition, not a “done” message.

## Acceptance scenarios

Use a temporary workspace and separate HOME and XDG state directories. The scenarios below are test criteria, not claims that every release has passed them. The [latency tool](../../tools/latency.py) measures terminal input response. The [model evaluation tool](../../tools/agent_eval.py) sends synthetic material to a configured live service and incurs usage. Report offline mechanism checks separately from live model quality.

1. **Single task.** Give the agent a parser that handles integer lines but not blanks. Preserve the existing case and add a blank-line case. Inspect the files and actual exit status of both cases, not the agent's claim. If a response ends inside a tool argument, the workspace must not change. Long stdout/stderr must mark truncation and identify readable ranges of the original output.
2. **Delegation and cost.** Give independent CSV and JSON input modules a shared contract. Each child delivers its own evidence. Check rejection of missing keys, stale file versions and unrelated tools; a mechanical merge must not need a model summary. Compare one worker with all material, one with relevant material, and both team strategies. Use the same task budget and count failed requests, parent planning and actual usage across all three participants. Do not add concurrent child durations to wall time.
3. **Recovery and cancellation.** Interrupt a command that appends one line before intent, between intent and result, and after result commit. Resuming must not append twice. Try opening the same session concurrently and changing the workspace, a previously read manual or an MCP schema; inspect the actual errors. After process-group cancellation, check that children in the group stop writing. Panel cancellation must not kill a real user's PTY command.
4. **Waiting.** Use a temporary file to cover change before subscription, duplicate notifications, identical rewrites, and restart with an unchanged baseline. There must be zero model requests during a wait. Command exit, a file wakeup and acceptance of the user goal are three different facts.
5. **Workspace.** In both GUI and ANSI, open a local file, edit, save and drag it to the agent input. Dropping alone must not send. Type in the terminal during foreground work: agent requests and conditional waits must not block it. Report real SSH checks of remote files and PTY identity separately from offline local simulations.

## Local workers and effort

After building release, run `python3 tools/swarm_eval.py`. A loopback provider drives the actual CLI; no account or user project is involved. The fixture observes concurrent child requests, private file edits, actual test subprocesses and the parent workspace before and after applying the returned replacements. Solo prose is not a successful swarm and private tests do not verify the integrated tree. The Rust worker test also checks that an unassigned sibling and the real parent tree are not visible inside the child check. Linux [bubblewrap](https://github.com/containers/bubblewrap/blob/9ca3b05ec787acfb4b17bed37db5719fa777834f/README.md#sandbox-security) with working user namespaces is required for this part.

For a Claude-compatible route, `auto` requests [adaptive thinking](https://platform.claude.com/docs/en/build-with-claude/adaptive-thinking); a manual level sets [output effort](https://platform.claude.com/docs/en/build-with-claude/effort). These are different API controls. On Responses, `auto` omits the reasoning field. The llmux route for `deepseek-flash` returned HTTP 422 for the literal value `auto`. Pass through rejection without a fallback request. The [offline fixture](../../tools/swarm_eval.py) measures request fields and dispatch, not the reasoning of Kimi, DeepSeek, GLM or another provider. Without a configured service no new live quality, latency or cost result is claimed.

`python3 tools/workflow_eval.py` separately evaluates what an external workflow script buys at a join or after process loss. Its [methods and results](research/workflow-eval.md) do not depend on a model.

**Native profile release, 2026-12-05.** `python3 tools/profile_workflow_eval.py target/release/nextty` passed fourteen cases, including a data-dependent follow-up, partial success, a real process kill and role grants. The old binary was characterized separately on five of the same inputs. See the [dispatch counts and recovery results](research/workflow-eval.md#integrated-profile-experiment). All 264 workspace tests passed. The effort and swarm fixture also verified a named coding role editing and checking two private modules before parent integration.

On an authorized llmux Responses route, the installed agent read and repaired a broken Python function, then ran the unchanged test; an independent invocation passed all three cases. The model also completed a [feedback round trip](research/feedback.md#receipts-errors-and-regression-tests) with the default local configuration and no shell credential or model overrides. These are functional checks of `deepseek-flash`, not a model benchmark; live runs also encountered intermittent connection timeouts.

For a separate static-inspection check, we compiled a harmless ELF whose `main` creates a marker, gave the root only `tools = ["inspect"]`, and used a loopback provider to request the metadata. The release CLI advertised only `inspect`, returned `readelf` exit 0, the ELF header and `.text` in the section table; no marker appeared. This checks the actual tool boundary, not the quality of a model's binary analysis.

In the release TUI, expanding one delegate row showed the fast review and its source while the second request was still pending. After that request returned HTTP 503, both outcomes stayed on the same row; collapsing it hid the details. Switching model and effort and rewinding a turn also passed. On the same release, `python3 tools/latency.py agent` measured p50 0.19 ms, p95 0.31 ms and p99 0.71 ms across 80 local PTY input probes during a pending loopback request. This measures input delivery, not rendering or model reasoning.

**Release results, 2026-12-04.** All 262 workspace tests passed. On both loopback protocols, the CLI sent the expected effort; a rejected adaptive request produced one HTTP request, no fallback and no key in the error shown to the user. Two staged workers reached a rendezvous concurrently. A user edit during dispatch, a failed private check and a missing parent merge each prevented acceptance. Both explicit swarm and a one-turn request retaining `high` passed after parent integration. A separate native stream probe preserved signed blocks through a tool round; cutting the stream before `message_stop` made no file change.

In the real TUI, `/model` and `/effort` settings made no model request. Changing from `high` to `swarm` rejected two consecutive solo answers. Rewinding that turn with `low` kept the preceding conversation and dropped the obsolete swarm correction. During a pending request, 80 terminal input probes measured p50 0.17 ms, p95 0.34 ms and p99 4.31 ms; this was a local smoke run alongside other checks, not an isolated performance comparison.

## Integrated baseline

On 2026-12-04, `python3 tools/latency.py agent` exercised the existing 10,761,280-byte Linux release binary in a temporary HOME with a loopback Responses fixture holding a request open. Across 80 input probes from the outer PTY through the frontend and daemon to the child's raw read, **p50 0.24 ms, p95 0.43 ms, p99 0.52 ms**. It did not measure rendering, model latency, worker throughput or SSH. Reuse the same fixture, binary build settings and workload for a before/after comparison; one run is not a service-level guarantee.

Keep the current ownership split unless measurement identifies the bottleneck: one async session loop per panel conversation, the poll/eventfd owner for pane I/O, one blocking SQLite writer per open session, and owned subprocesses for commands. Two child model requests can overlap on the same runtime.

A [session](../../agent-core/src/session.rs) reuses the state of a successful drive. After an interruption, rewind or reopen it reconstructs that state from committed events. Compare the next request with and without reopening on both protocols. Cancel while a usage receipt is queued and check that exactly one receipt matches its reservation in the journal. Measure long-session latency and peak RSS separately from [input latency during streaming](../../src/agent/harness.rs), task acceptance and total tokens.

[Current architecture](architecture.md) · [Research methods and limitations](research/README.md)
