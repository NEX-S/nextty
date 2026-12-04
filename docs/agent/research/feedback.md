# Send harness issues to the developer's inbox

A failing test in a user project is not necessarily an agent defect. If the runner identifies the failure but the CLI cuts off the diagnostic without giving a location for the original log, that is a reportable harness problem. It can arise during ordinary work; reporting should not require switching profiles first.

**One local stdio MCP service, one tool.** The installed binary exposes `report_harness_issue(observed, expected, reproduce)`. A fixed startup argument selects its destination independently of the current workspace. The model chooses whether a failure belongs to nextty; the host neither infers bugs from terminal text nor files them automatically.

## Configuration and submission

Create a private directory in the development checkout (`install -d -m 700 .feedback`). Add this block to the chosen local [profile](../profiles.md) and replace the example paths. The parent directory must exist and be writable. SQLite creates the database on the first valid submission; merely starting the tool writes no report. The checkout ignores `.feedback/`.

```toml
[mcp.feedback]
command = ["/usr/local/bin/nextty", "feedback-mcp", "/absolute/path/to/nextty/.feedback/inbox.db"]
tools = ["report_harness_issue"]
```

The model supplies three sanitized facts, each 1–4096 UTF-8 bytes after trimming. For example: “The failure location was missing from truncated output”; “Return the location or a reference to the original log”; “Fail the first of two synthetic tests and print a long second result.” The service has no model, does not collect transcripts, and does not redact the submitted text. The parent can report from an ordinary local session without switching tasks. Workers and SSH panes do not launch this local service. No profile declaration means no inbox.

## Receipts, errors and regression tests

Committing all three fields as one SQLite record returns a local ID, e.g. `feedback:1`. An identical triple in the same database returns the same receipt; differently worded reports are not guessed to be duplicates. Database open/commit failure or an empty field returns a tool error and no successful receipt. A receipt does not mean reproduced, fixed or user task complete, and does not wake a monitor.

The developer can query `SELECT id, observed, expected, reproduce FROM feedback ORDER BY id;`. Reproduce with synthetic input first, then apply the same check before and after fixing. Unreproduced reports are leads only. This draws on [building evaluations from observed failures](sources.md) without automatically creating tasks, editing code, opening issues or uploading telemetry.

**Release verification:** Two CLI processes in different workspaces submitted identical facts through a loopback provider and received the same ID for one committed row. The real TUI and workspace owner displayed a receipt verified against the developer database. An empty field, missing parent or reader blocking commit produced no successful receipt.

The installed CLI also ran against an authorized llmux Responses route with its default `deepseek-flash`. The model reported an observed defect: an earlier build had acknowledged an insert before SQLite could commit. Repeating the exact report returned `feedback:1` to the user with no extra row or workspace database. This required preserving the provider's reasoning items across the tool round; dropping them had produced HTTP 400 after the write.
