# nextty TUI: input focus and narrow layouts

**Show where the next keystroke goes, then give columns back to the active task.** The existing dark gray background, monospace text, straight dividers and terminal programs' own ANSI colors already suit the interface. The main issues are ambiguous focus after splitting and too many simultaneous regions on a narrow screen.

On 2026-12-04 we inspected the local working tree based on `3061352be8b0`, including uncommitted UI changes. The ANSI frontend and [official offline replay](../../examples/tui_preview.py) ran in isolated tmux and a temporary HOME at 80×24 and 120×40. Agent records came from replay, not a live model. Upstream source and docs were read, not installed or run. This is an interaction walkthrough, not a user study or GUI evaluation.

## Priorities

### 1. Indicate input focus independently of the cursor

In a real workspace split with `Alt+v`, run `tput civis && read -r mark && tput cnorm` on both sides. After switching with `Alt+h/l`, color screen captures were identical, but typed markers went to different panes. The [divider](../../src/tui.rs#L1113) did not consult focus; the [host cursor](../../src/tui.rs#L592) correctly respected the foreground application's request to hide it.

**Recommendation:** For multiple panes add a directional mark to the existing divider. State the input destination in the existing status line, e.g. `Terminal 2`, `File editor` or `Agent draft`. Indicate read-only viewers without suggesting they can type. Do not wrap every panel in a bright frame or force a hidden application cursor visible.

**Acceptance:** With two panes in the same directory, no mouse, no cursor and no color, switching still identifies where the next key goes. A single pane consumes no extra row.

### 2. Yield space based on the remaining content width

With tree, editor and agent open, the measured 80×24 widths including boundaries were **13 / 27 / 40 columns**: `limits.rs` became `l…ts.rs` and code ended at `pub fn allows(self, at`. At 120×40 widths were **20 / 40 / 60**. The [agent took roughly half](../../src/tui.rs#L331), then the [tree took about a third of the remainder](../../src/file_panel.rs#L34); this was not a font issue.

**Recommendation:** Try a **40-column editor minimum** for normal editing. At 80 columns with focus in the agent draft, temporarily hide the unfocused tree, leaving 40 columns each for editor and agent. Make room for the tree when returning to it without silently redirecting input. Retain all three at 120 columns. Compress indentation and leading space before truncating names. Keep filenames and extensions recognizable (see Yazi).

**Acceptance:** Resizing 80→120→80 retains selected file, unsent draft and scroll position. The [diff's 40 content columns **after line numbers**](../../src/ui.rs#L445) are precedent, not evidence that ordinary editing already did this. In replay, clicking `write +18 -17` cleared both sides, kept the terminal below and let Esc return to the source record. Preserve that path.

### 3. Use the status bar for the current action

Even an idle shell showed four permanent icons and percentages: CPU, memory, current filesystem capacity and swap. The final double arrow was not network speed. The [summary used private-use glyphs](../../src/system_stats.rs#L248) unavailable in some host fonts. The [status bar](../../src/ui.rs#L1561) put status or path in the space left by resource values. Agent controls had a [Tab navigation hint](../../src/agent/panel.rs#L2103), but it was transient.

**Recommendation:** Keep a single row. Prioritize read-only state, errors and input target, then the directory and relevant action: `Ctrl+S Save` in the editor, `Esc Back` in a diff, `Alt+m Monitor` in a shell. Leave resource details in the monitor and add named metrics only when space permits. Keep the local source visible over SSH. Borrow Lazygit's contextual hints, Zellij's shorter fallback and bottom's on-demand graphs without adding a mode or consuming ordinary shell keys.

**Acceptance:** At 80 columns without a Nerd Font, status, input target and the monitor entry remain recognizable. `Alt+m` opens existing details and returns.

### 4. Reduce color without losing meaning

- **Tabs:** The [renderer](../../src/ui.rs#L1740) always drew `•` and [idle, unknown and success shared a color](../../src/ui.rs#L30). Try `· / ? / RUN / OK / !` to distinguish idle, unknown, running, success and failure. Keep existing light green for focus and reserve amber/red for alerts. Try the existing `tab_style = "flat"` rather than adding a theme.
- **Control contrast:** The unhovered [new-tab plus](../../src/ui.rs#L1751) used `#606060` on `#1c1c1c`, about **2.71:1** by sRGB relative luminance. Brighten actionable marks without brightening decorative dividers. Use [W3C 3:1 for non-text controls](https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast.html) and [4.5:1 for ordinary text](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html) as design references, not a terminal WCAG conformance claim.
- **Agent records:** In replay, expanding `● read` showed `src/limits.rs`; `write +18 -17` opened a single-write diff. [These rows had different actions](../../src/agent/panel.rs#L458) and should not look like identical disclosure buttons. Try `▸ / ▾` for ordinary disclosures and a focused “View diff” hint on writes. Preserve `exit 101`, stopped-tracking status and truncation notices. Do not expand every tool by default or confuse collapsed with lost.

With color off, distinguish unknown from success, find the new-tab button and tell expansion from opening a diff. This draws on [NN/g's visibility of status, recognition over recall and minimalist design](https://www.nngroup.com/articles/ten-usability-heuristics/) and [W3C's use of color](https://www.w3.org/WAI/WCAG22/Understanding/use-of-color.html), not a requirement to keep all actions on screen.

## Local reference sources

Product links open local shallow clones; adjacent links identify exact commits and entry points. The main repository ignores these clones; they are neither dependencies nor submodules.

- [Zellij](zellij/) · [one-line status bar width budget, 99adc27](https://github.com/zellij-org/zellij/blob/99adc278b831e680c9581f48fbd587c406b3aa27/default-plugins/bars/src/status_bar/one_line_ui.rs#L560-L578): try a short hint if the full hint does not fit, then omit it. Borrow the priority order, not the mode bar.
- [Yazi](yazi/) · [filename elision, 7edd4cc](https://github.com/sxyazi/yazi/blob/7edd4cc24198dca17c6aae3562c106909e32943a/yazi-plugin/preset/components/entity.lua#L124-L134): preserve extensions at narrow widths rather than truncating every row as an undifferentiated string.
- [Lazygit](lazygit/) · [context-specific actions, dcafa66](https://github.com/jesseduffield/lazygit/blob/dcafa66bef5e35e21c92a984364e50b859038f3d/pkg/gui/options_map.go#L36-L82): prefer local bindings, filter unavailable actions and emphasize only what currently matters.
- [bottom](bottom/) · [basic layout, 8ebc852](https://github.com/ClementTsang/bottom/blob/8ebc8521b03a554d04a7360548320f9e71f40d07/docs/content/usage/basic-mode.md#L3-L31): compact mode omits trend graphs and shows one table category at a time. Detailed readings remain available.
- [Pi](pi/) · [folding and truncating Bash output, 1901df0](https://github.com/earendil-works/pi/blob/1901df0ad8221e85eb9694b3383c0d478267d28f/packages/coding-agent/src/modes/interactive/components/bash-execution.ts#L183-L211): state how many more lines can expand; indicate actual truncation separately.

From the project root run `python3 examples/tui_preview.py` to revisit editing, agent and diff. Resize to the two sizes above, click a write row, press Esc to return and Ctrl+C to exit. Split focus needs real `nextty --tui`; the offline replay has no real shell.
