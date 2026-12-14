# nextty UI: a minimal terminal workspace

**Make it obvious where the next keystroke goes, on which host, and whether it took effect.** Keep the monospace grid, graphite surfaces, straight dividers and applications' own ANSI colors. Spend the existing top and bottom rows on identity and action, not another toolbar.

## Current design review · 2026-12-14

**Selected after the review:** keep the working tree's existing close dialog, not the proposal below. The installed build and the worktree showed different dialogs for the same unsaved file. For Monitor, the implemented layout uses a vertical active marker, current readings on the left and trends on the right. Dragging above six rows reveals details, including per-core bars. See the [actual compact and expanded views](../../docs/tui-comparison.html).

The observations here are from the working tree's ANSI frontend in a private tmux session; the Agent example is the offline replay. The original sketches are proposals, not screenshots: close dialog at [80 columns](../../docs/assets/tui-comparison/close-after-80.webp) and [50 columns](../../docs/assets/tui-comparison/close-after-50.webp); Monitor at [80 columns](../../docs/assets/tui-comparison/monitor-after-80.webp) and [50 columns](../../docs/assets/tui-comparison/monitor-after-50.webp). The [desktop comparison](../../docs/monitor-preview.html) shows the earlier move to a six-row monitor. The findings dated December 12 below are historical, not a list of still-open bugs.

### 1. Close: name what will happen

With a dirty `limits.rs`, `Alt+q` showed a 67×6 dialog at 80×24. Three equal-width fills competed with the title. At 50×18 the same dialog used 38×10 cells, with an empty row between each choice. In both sizes the footer still showed CPU, RAM, disk and swap behind the modal. A second session running `sleep` gave a **different** dialog: “Close tab? / Processes will stop.” It did not identify the tab.

Size the dialog to its content. Use a square outline, one left edge for reading, and a literal focus marker. Only the focused action needs a filled background. Keep the file name (or count for several) next to the consequence:

```text
  Detach from workspace?
  limits.rs has unsaved edits. Processes keep running.

  > Keep editing    Save & detach    Discard & detach
```

On a narrow display, wrap the consequence and stack the actions without interleaved blank rows. Keep the existing safe initial selection, Esc and axis-aware arrows. For closing a running or unknown tab, use its actual identity, e.g. “Close tab 2: build?” / “Processes in this tab will stop.” / `> Cancel    Close tab`. Don't offer to terminate the workspace in the detach dialog or add a prompt to clean detach. [Yazi's confirm prompts](https://github.com/sxyazi/yazi/blob/7edd4cc24198dca17c6aae3562c106909e32943a/yazi-config/preset/yazi-default.toml#L223-L247) name the affected objects and distinguish trash from permanent deletion; the [GNOME dialog guidelines](https://developer.gnome.org/hig/patterns/feedback/dialogs.html) explain safe defaults and Esc.

### 2. Monitor: put the reading before the scale

At 80×24 the CPU page put “CPU utilization” and the **100% axis label** on row one, the actual **4.3%** on row two and five time ticks on row three. Load, I/O wait, pressure, thread counts and the first per-core row then filled the rest. At 120×36 more cores fitted, but the reading still came second. The panel already has six rows and a left selector; it does not need new tabs, cards or height.

Keep the selector stationary. Give each metric page a predictable reading position and one compact trend. Put the range selector beside the trend, once. Reserve a few fixed positions for facts; keep per-core and per-device details in the existing scroll area. Keep Processes a sortable, filterable table, not a graph. Example compact CPU view; sampled values, illustrative trend:

```text
> CPU       Local CPU       4.3%                 [60s]  5m  15m  1h
  MEM       ▁▂▂▃▂▂▁▁▂▃▂▂▁▁▂▂
  SWAP      -60s         now
  DISK      Cores             16
  NETWORK   Load 1m         2.43
  PROCESS   I/O wait          0%                         ↓ Details
```

If width runs out, shorten the range control to its active value, keeping the other ranges keyboard-accessible. Do not fill missing samples with zero; leave gaps and label the waiting state. This borrows the priority of [bottom's basic mode](https://github.com/ClementTsang/bottom/blob/8ebc8521b03a554d04a7360548320f9e71f40d07/docs/content/usage/basic-mode.md), not its fullscreen layout.

### 3. Three smaller changes

- **Tabs:** use the existing flat style instead of angled caps. Idle, unknown and success currently share the same green dot. Reserve a single cell: blank for idle, `?` unknown, `…` running, `✓` finished and `!` failed. The underline marks the active tab, not the outcome. [Helix](https://github.com/helix-editor/helix/blob/ffcec2edeb996a0169ca50e5d3e707cf1a1fb4b4/helix-term/src/ui/statusline.rs#L164-L211) reserves space for changing state so adjacent text stays still.
- **Footer:** when a modal owns the keyboard, keep host/access if relevant and replace the four resource icons with the one useful hint, e.g. `Esc Back`. In the ordinary workspace prefer readable CPU/MEM labels to unlabeled icon percentages when space allows; drop optional readings first. [Lazygit](https://github.com/jesseduffield/lazygit/blob/dcafa66bef5e35e21c92a984364e50b859038f3d/pkg/gui/options_map.go#L36-L82) derives the bottom actions from the current context.
- **Agent prose:** at 80×24 the replay wrapped “through” as `thro` / `ugh` and “passed.” as `passe` / `d.`. Prefer word boundaries in natural-language replies, falling back to display-cell wrapping for long tokens and CJK. Do not reflow PTY output, code blocks or diffs.

**Acceptance checks for a redesign:** At 50×18, navigate the whole unsaved dialog without color or a mouse; bare Enter keeps the draft, and the destructive choice is spelled out. At 80×24, read the metric, value and time window from the first monitor row, then reach the last core without increasing panel height. At 120×36, switching pages or going from 9% to 10% should not move the selector or unit columns. These are proposed checks, not claims of implemented behavior.

## December 12 baseline

## P0 · Input and authority

**Focus without a cursor.** In a real workspace, split with `Alt+v` and run `tput civis; read mark; tput cnorm` on both sides in the same directory. Switching with `Alt+h/l` produced identical color captures in tmux and identical desktop frames on the test run. Typed markers landed in different panes. The [TUI divider](../../src/tui.rs#L1132) and [GUI divider](../../src/workspace_view.rs#L1232) carry no focus signal. With files and Agent open, a retained file selection and an inactive terminal cursor can coexist with the draft caret.

Use one directional notch in the nearest existing gutter, pointing into the active pane. In the footer, name the actual [input target](../../src/ui.rs#L850), not just the last active pane. Distinguish file list, file editor, Agent draft, transcript, search and modal controls. Keep selections neutral. Never unhide a program's cursor. Check a nested split without color or mouse; a single terminal needs no extra row.

**SSH and read-only.** In an 80-column loopback SSH session, a second attach put `Read-only` at both ends of the first viewer. Searching showed `2/2 read-only` above and `Read-only · Local` below. “Local” describes the [resource counters](../../src/monitor.rs#L376), not the shell. The [TUI](../../src/tui.rs#L992) omitted the destination; the [desktop bar](../../src/workspace_view/render.rs#L27) uses `SSH` without a host.

Keep the [connection label](../../src/workspace.rs#L547) and access state together, once, even during search or an error. Label local metrics inside the monitor. A narrow width should cost a counter or path segment before it costs the host or read-only flag. Example footer states, not more rows:

```text
SSH prod-02  RO   Search 2/2     /srv/api
SSH prod-02       Terminal 2     /srv/api                  Alt+m Monitor
Edit *            src/limits.rs  12:7                      Ctrl+S Save
Diff              src/limits.rs  +18 -17                   Esc Back
Agent draft       Running · draft not sent
```

**Unsent drafts.** Type a normal draft while the offline run is busy and press Enter. The screen does not change; the draft remains after completion. [Send](../../src/agent/panel.rs#L2053) neither submits nor queues it. Show `Running · draft not sent` on that action and keep the draft editable. In the real Agent panel, [Ctrl+C](../../src/agent/panel.rs#L2794) means `Clear draft` with text and `Stop generation` when empty and busy. Name the applicable action; neither implies a terminal process exited.

## P1 · Space and navigation

**Fit the work, not a percentage.** The [ANSI layout](../../src/tui.rs#L338) gives Agent about half the width, then the [tree](../../src/file_panel.rs#L34) takes about a third of the remainder. The [desktop](../../src/workspace_view.rs#L737) starts from a different, draggable width. Use the same content priorities, not identical percentages.

| Offline replay | Tree / center / Agent, including boundaries | What was visible |
| --- | ---: | --- |
| 60×18 | 12 / 18 / 30 | Even the test command wrapped |
| 80×24 | 13 / 27 / 40 | `l…ts.rs`, `FAI` then `LED` |
| 100×30 | 16 / 34 / 50 | Full test result, clipped function signature |
| 120×40 | 20 / 40 / 60 | Signature still ended at `-> bo` |
| 160×48 | 26 / 54 / 80 | Full sample signature |

Try a 40-column center minimum for ordinary editing. At 80 columns with the draft active, hide the inactive tree and try **44 / 36**: 44 leaves room for the initial 43-cell function signature and one inset. At 120 try **20 / 52 / 48**. At 60, give the explicitly opened task the full width instead of shrinking all three. Restore the tree when requested; never hide the input target. The [existing diff rule](../../src/ui.rs#L439) already measures 40 text columns **after** its gutter. Keep that distinction. Check 80 → 120 → 80 with a Chinese draft, file selection, scroll anchor and cursor intact.

**Identify before opening.** At 80 columns, searching `connection` in `src/services/api/{client,server,worker}/shared/connection_manager.rs` produced three identical `src/service…n_manager.rs` rows. The [list](../../src/file_panel.rs#L89) clips the entire [relative path](../../src/files.rs#L402). Keep the distinguishing directory and extension, e.g. `server/…/conn…manager.rs`. Show the selected path in the existing footer. Trim indentation before names in the tree. For duplicate terminal titles, keep a short tab number visible through overflow; six tabs in one directory were all named `workspace`.

**One target per visible action.** Clicking `write +18 -17` in replay opened a single-write diff. From the draft after completion, Tab seven times then Enter expanded the tool, duplicating `src/limits.rs`; the eighth stop opened that diff. [Keyboard targets](../../src/agent/panel.rs#L1468) and [painted actions](../../src/agent/panel.rs#L535) disagree. Keep one primary action for a recorded write, retaining distinct tool details only when separately visible. Use `▸` / `▾` for in-place disclosure and `→` for a diff. Preserve exit codes, stopped-tracking, timeout and truncation notices. A folded result is not missing evidence.

Keep the terminal below the diff and [Esc returning to the source](../../src/ui.rs#L1233). The previous “Open this edit diff” [hint](../../src/agent/panel.rs#L2312) lingered inside the open diff. Derive the action from current focus, separate from [timed notices](../../src/ui.rs#L1558). Keep the [reading anchor](../../src/agent/panel.rs#L2163) during streaming. For similar changed lines, emphasize only the changed spans inside the [existing unified diff](../../src/file_panel.rs#L344), retaining line numbers and `+/-`.

**Follow the button layout.** With an unsaved file, `Alt+q` at 50×18 [stacked the choices](../../src/ui.rs#L385). Down did nothing; Right selected the next row. Match [arrow navigation](../../src/ui.rs#L897) to the axis. Retain Tab, Shift+Tab and safe default “Keep editing”. Mark the keyboard choice with a leading `>`, separate from hover. Check that Esc returns to the draft and that detaching is distinct from ending a session.

## P2 · Visual language

- **Top:** Use the existing [`tab_style = "flat"` underline](../../src/ui.rs#L1747) to match [Agent tabs](../../src/agent/panel.rs#L866). Today [idle, unknown and success share the same green dot](../../src/ui.rs#L30). Give idle no mark, unknown `?`, running `…`, success `✓`, failure `!`; reserve a fixed cell so tabs never shift. Use `*` for unsaved files, not another green dot.
- **Body:** Use the [current palette](../../src/panel.rs#L7). Keep `#202020` surfaces, `#303030` rules, `#cccccc` text and `#969696` secondary text. Align numbers and units. Use sage for the active location, amber for attention and red for failure or destructive actions. Avoid card borders, gradients and animated decoration. Color supplements shape.
- **Bottom:** The [four private-use icons](../../src/system_stats.rs#L257) mean CPU, memory, disk and **swap**, not network. Leave detailed metrics in the existing `Alt+m` monitor. Budget host/access, target and error before [path and branch](../../src/ui.rs#L1564), then one relevant action. Use short text if a symbol is essential. No extra row or shell key interception.
- **Contrast:** On the default opaque TUI backgrounds the body text measures 10.15:1. The idle [new-tab plus](../../src/ui.rs#L1751) is `#606060` on `#1c1c1c` (2.71:1); reusing `#969696` gives 5.76:1. Raise the control contrast, not every decorative line. Check desktop transparency separately.

## Basis and reproduction

2026-12-12, working tree based on `a88c14121c43` including local edits. This revisits the 2026-12-04 review. Real ANSI sessions ran in isolated tmux with a temporary HOME; SSH used a private loopback server. Desktop observations used a virtual 1440×900 Mutter 50.6 display. Run [`python3 examples/tui_preview.py`](../../examples/tui_preview.py) for the offline Agent sequence, `Alt+r` to replay and Ctrl+C to quit. Use real `nextty --tui` or `--gui` for shell splits and file dialogs. Measurements describe current behavior; proposed widths and symbols are design choices, not user-study results.

[GNOME HIG](https://developer.gnome.org/hig/principles.html) and [NN/g](https://www.nngroup.com/articles/ten-usability-heuristics/) support progressive disclosure and visible feedback. [WAI keyboard guidance](https://www.w3.org/WAI/ARIA/apg/practices/keyboard-interface/) separates focus from selection. [Carbon](https://carbondesignsystem.com/patterns/status-indicator-pattern/) and [W3C](https://www.w3.org/WAI/WCAG22/Understanding/use-of-color.html) pair color with other cues. Use [visible focus](https://www.w3.org/WAI/WCAG22/Understanding/focus-visible.html), [3:1 for essential non-text cues](https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast.html) and [4.5:1 for ordinary text](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html) as design checks, not a claim of WCAG conformance.

## Local reference sources

The directories below are ignored shallow clones, not dependencies or submodules. We read upstream sources and documentation without installing or running the projects. The pinned links also work without the local copies.

- [Helix](helix/) · [focused mode and stable widths, ffcec2e](https://github.com/helix-editor/helix/blob/ffcec2edeb996a0169ca50e5d3e707cf1a1fb4b4/helix-term/src/ui/statusline.rs#L164-L211): distinguish focus, reserve changing fields and avoid a jumping status line.
- [fzf](fzf/) · [preview threshold, 6307f4d](https://github.com/junegunn/fzf/blob/6307f4dd36e7dcc942df3e51749c198259a2c9c7/src/terminal.go#L3073-L3086): adapt to the computed preview width, not the nominal window size.
- [K9s](k9s/) · [context and access, 7cf34d8](https://github.com/derailed/k9s/blob/7cf34d821129210edb3def43a6b610ec71fd42d7/internal/view/cluster_info.go#L113-L125): place authority next to the target. Prefer plain text to a lock glyph in nextty.
- [Crush](crush/) · [follow vs. reading, 566aef0](https://github.com/charmbracelet/crush/blob/566aef0689e6a0395a93372d53822a6248275d67/internal/ui/model/chat.go#L603-L626) and [in-place disclosure](https://github.com/charmbracelet/crush/blob/566aef0689e6a0395a93372d53822a6248275d67/internal/ui/model/chat.go#L933-L944): respect the reader's position as content changes.
- [delta](delta/) · [within-line edits, ea1c37e](https://github.com/dandavison/delta/blob/ea1c37e713d97e2a8f8d45d0b917284864e7a2e5/src/edits.rs#L115-L151): distinguish the changed tokens from the surrounding line without requiring a side-by-side view.
- [Zellij](zellij/) · [one-line status bar width budget, 99adc27](https://github.com/zellij-org/zellij/blob/99adc278b831e680c9581f48fbd587c406b3aa27/default-plugins/bars/src/status_bar/one_line_ui.rs#L560-L578): try a short hint if the full hint does not fit, then omit it. Borrow the priority order, not the mode bar.
- [Yazi](yazi/) · [filename elision, 7edd4cc](https://github.com/sxyazi/yazi/blob/7edd4cc24198dca17c6aae3562c106909e32943a/yazi-plugin/preset/components/entity.lua#L124-L134): preserve extensions at narrow widths rather than truncating every row as an undifferentiated string.
- [Lazygit](lazygit/) · [context-specific actions, dcafa66](https://github.com/jesseduffield/lazygit/blob/dcafa66bef5e35e21c92a984364e50b859038f3d/pkg/gui/options_map.go#L36-L82): prefer local bindings, filter unavailable actions and emphasize only what currently matters.
- [bottom](bottom/) · [basic layout, 8ebc852](https://github.com/ClementTsang/bottom/blob/8ebc8521b03a554d04a7360548320f9e71f40d07/docs/content/usage/basic-mode.md#L3-L31): compact mode omits trend graphs and shows one table category at a time. Detailed readings remain available.
- [Pi](pi/) · [folding and truncating Bash output, 1901df0](https://github.com/earendil-works/pi/blob/1901df0ad8221e85eb9694b3383c0d478267d28f/packages/coding-agent/src/modes/interactive/components/bash-execution.ts#L183-L211): state how many more lines can expand; indicate actual truncation separately.
