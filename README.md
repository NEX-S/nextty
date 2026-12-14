<h1 align="center"><img src="assets/nextty.svg" width="48" align="middle" alt=""> nextty</h1>

<p align="center">
  <strong>A Linux terminal workspace for you and your coding agent.</strong><br>
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#over-ssh">SSH</a> ·
  <a href="#agent">Agent</a> ·
  <a href="#key-bindings">Shortcuts</a>
</p>

A test just failed. Press <kbd>Alt</kbd> + <kbd>a</kbd> and ask **“The limit is three. Why did it try a fourth time?”** The [coding agent](#agent) can read the output in your pane, fix the code and rerun the test. No need to paste the logs.

<picture>
  <source media="(max-width: 640px)" srcset="docs/assets/retry-detail.gif">
  <img src="docs/assets/retry-demo.gif" alt="A retry test fails. The agent changes &lt;= to &lt; and the test passes on the next run.">
</picture>

<p align="center"><sub>Offline terminal replay · <a href="docs/assets/retry-demo.gif">Full workspace</a> · <a href="#replay-the-demo">Try it without an API key</a></sub></p>

## Why nextty

- **Stay at the breakpoint.** The agent can open a visible tab in the same directory to run tests. Your debugger keeps its pane, and your active tab, scroll position and selection stay put.
- **Switch windows, keep the shell.** Start in an existing terminal and pick up the same running processes in a Wayland window, locally or over SSH. The latest client controls input and size; earlier clients stay connected as read-only viewers.
- **Use it without AI.** Tabs, nested splits, searchable history, a local editor and a system monitor work without a model. In Bash and Zsh you can jump between prompts and copy one command’s output.

## Quick start

Use **Linux 5.3+**, a UTF-8, xterm-compatible terminal, [stable Rust](https://rustup.rs/), Git, a C toolchain, `pkg-config` and SQLite development headers. On Fedora, install the system packages with `sudo dnf install git gcc binutils pkgconf-pkg-config sqlite-devel`.

```sh
git clone https://github.com/NEX-S/nextty.git
cd nextty
cargo build --release --locked --no-default-features
./target/release/nextty new dev
```

Try `echo $$` in Bash or Zsh. Press <kbd>Alt</kbd> + <kbd>q</kbd> to detach, then run these in the original terminal:

```sh
./target/release/nextty list
./target/release/nextty attach dev
```

Run `echo $$` again. **Same process ID, same shell.** The workspace lives in a daemon. It survives closing the frontend, not a reboot or daemon crash.

**Can a command print `PASS` and still fail?** Try this in that same shell:

```sh
sh -c 'echo PASS; exit 1'
```

The tab dot turns red. Bash or Zsh reported exit code `1`, even though the output says `PASS`. nextty gives the agent both facts and leaves the diagnosis to it. [How terminal observation works](docs/agent-design.md#observation-model)

### Replay the demo

With Python 3 and the [build prerequisites](#quick-start) installed, run this from the repository root in your regular terminal. No desktop or model setup required.

```sh
python3 examples/tui_preview.py
```

Once the edit appears, click `write +18 -17` to open the diff, then press `Esc` to go back. `Alt+r` replays and `Ctrl+C` quits. The [sample session](src/tui/preview.rs) uses a temporary directory. It plays a scripted conversation without running the displayed commands or contacting a model.

<details>
<summary><strong>Desktop build · GNOME 50, Wayland and Vulkan</strong></summary>

The default build includes both frontends. Detach from `dev` first. On Fedora, add these packages to the prerequisites above:

```sh
sudo dnf install cairo-devel fontconfig-devel harfbuzz-devel fribidi-devel \
  utf8proc-devel vulkan-headers vulkan-loader-devel glslang \
  wayland-devel libxkbcommon-devel
cargo build --release --locked
./target/release/nextty attach dev --gui
```

Use `./target/release/nextty --gui` for a new workspace. The desktop supports fractional scaling, input method preedit, clipboard and primary selection. Its default font is **CodeNewRoman Nerd Font Mono** at 17 logical pixels. Install it or set `font_family = "monospace"` in the [configuration](#configuration). Both frontends use Unicode scalar widths for grid positions.

The supported target is GNOME 50 on Wayland. It needs Vulkan 1.3 with dynamic rendering and mailbox presentation, plus seat v10, text-input-v3, cursor-shape, primary-selection, fractional-scale and viewporter. The build uses C11, `ar`, `glslangValidator` for SPIR-V and `wayland-scanner` for the bundled protocol XML. It links system Fontconfig, HarfBuzz, FriBidi, Cairo/FreeType, utf8proc, Wayland, xkbcommon and Vulkan.

To keep a separate terminal-only build for a remote host, use `cargo build --release --locked --no-default-features --target-dir target/headless`. Its executable is `target/headless/release/nextty`.

</details>

<details>
<summary><strong>Install on PATH or update an existing binary</strong></summary>

Install the build you chose. Replacing the executable by rename also works while an earlier copy is running.

```sh
sudo install -Dm755 target/release/nextty /usr/local/bin/.nextty-new
sudo mv -fT /usr/local/bin/.nextty-new /usr/local/bin/nextty
command -v nextty
nextty --version
```

Check for an older copy earlier on `PATH`. Running clients and daemons keep their loaded version. Finish your work and terminate existing workspaces before starting a replacement daemon.

</details>

## Usage

These examples assume `nextty` is on your `PATH`. Otherwise use `./target/release/nextty` from the checkout.

| What you want | Command |
| --- | --- |
| Start a numbered session in this terminal | `nextty` |
| Start a named workspace in a window | `nextty new project --gui` |
| List workspaces or rejoin one | `nextty list` · `nextty attach project` |
| Start in another directory | `nextty --working-directory /path/to/project` |
| Run a specific program | `nextty -e /bin/bash --noprofile --norc` |
| End the workspace and its programs | `nextty terminate project` |

`--tui` explicitly selects the current terminal. Everything after `-e` goes to the child command. Only the default interactive Bash or Zsh gets automatic command tracking, including output boundaries, exit status and elapsed time.

### Over SSH

Install matching versions on both hosts. The remote binary must be on the noninteractive shell’s `PATH`. The terminal-only build is enough on the server. System OpenSSH handles authentication, host keys, aliases and jump hosts. No remote display or additional listening port is needed.

```sh
nextty new devbox dev
# Detach with Alt+q, then reconnect from a desktop build:
nextty list devbox
nextty attach devbox dev --gui
```

`devbox` is an SSH alias here. Use `HOST NAME` for a remote workspace, e.g. `nextty attach user@host:2222 0`. A single plain name is local; `nextty new ssh://devbox` creates a numbered remote session. Relative paths for `--working-directory` start at the remote home. Reattach explicitly after a connection loss. To end the remote workspace, use `nextty terminate devbox dev`.

| Runs on the remote host | Stays on the client |
| --- | --- |
| Shells, programs, terminal history and the agent’s workspace file operations | Display, model connection and system monitor readings (marked `local`) |

Tabs, splits, selection and clipboard transfer work over SSH. The file tree, central file editor and drag-and-drop are local-only. SSH workspaces do not start local agent tools, workers, Skills or MCP services. Running `ssh` **inside** a local pane does not redirect file tools to the remote machine.

## Agent

> [!WARNING]
> Use the agent only in trusted projects. It can run commands and edit files with your user permissions **without per-action approval**. The configured model service can receive instructions, the selected pane’s live screen, workspace details and tool output.

Set `LLMUX_BASE_URL` and `LLMUX_API_KEY` in the launch environment, or configure a private key file for desktop use. Choose a model available on your gateway with `LLMUX_MODEL` (default: `deepseek-flash`). For example, in `~/.config/nextty/config.toml`:

```toml
agent_base_url = "https://gateway.example/openai"
agent_key_file = "/absolute/path/to/private/llmux.key"
agent_model = "deepseek-flash"
```

Replace the example URL and path. The key file must be private (`chmod 600`) and contain only the key. nextty uses it only with the configured base URL. Environment variables take precedence. Keep keys out of arguments and version control. Use a Responses base URL or an `/anthropic` base for Messages. Explicit `/responses` and `/messages` endpoints work too. nextty uses the selected protocol without probing another.

**In the workspace**, press `Alt+a` and ask about a command that just ran. Each message you send includes the selected pane’s screen and a list of panes. The agent can read retained output or the live screen. If you type in a pane after the agent reads it, nextty rejects agent input based on the old state. The agent decides what to inspect and how to verify the result.

**From the command line**, use the same [agent core](docs/agent/architecture.md) in the current directory without a window or workspace daemon. It does not attach to your running panes.

```sh
nextty agent 'Run the project tests and explain any failures'
nextty agent resume SESSION_ID 'Recheck the failing test'
```

The answer goes to stdout; progress and the session ID go to stderr. Replace `SESSION_ID` with that ID and resume from the original project directory. The SQLite journal preserves completed tool results, not running shells. Interrupted writes with unknown outcomes are not automatically replayed.

<details>
<summary><strong>Follow a run, review a write or interrupt the agent</strong></summary>

- **Follow a run.** Yellow, green and red dots mark pending, successful and failed calls. Select a tool row to expand it. Shell rows show elapsed time and exit status when known. A `monitor` row times the wait, not the command. A timeout does not stop the program.
- **Review a write.** Click a `write` row or use `Tab` then `Enter`. The center shows the recorded diff without replacing your draft. `Esc` returns to that row. The summary counts cumulative `edit_file` operations, not a net Git diff or changes made by shell commands and manual edits.
- **Check the result.** When a check tool is available, a tracked edit requires a passing check after the latest change. A zero exit code is evidence for that command, not proof that it tested the right thing.
- **Send or rewind.** `Enter` sends; `Shift+Enter` adds a line. While busy, `Enter` leaves the draft unsent. Click the rewind arrow on one of your messages or press `Esc` twice for the latest one. Edit and resend with `Enter`, or cancel with `Esc`. Rewinding leaves the current draft and earlier file writes intact.
- **Stop or leave.** In the composer, `Ctrl+C` clears a draft or stops the agent if empty. It does not interrupt the foreground program in your pane. Detaching leaves the workspace agent running. If the model connection drops, continue in the same conversation and inspect uncertain actions before retrying.

The local `run` tool starts a separate noninteractive process. The panel’s `shell` uses an idle integrated prompt with its live environment. `input` interacts with the foreground program. A new terminal starts a fresh shell in the selected directory, not a copy of its jobs or functions.

</details>

<details>
<summary><strong>Models, local workers, Skills and MCP</strong></summary>

Send `/model` to inspect settings or `/model MODEL_ID` to switch. Use `/effort` to cycle or `/effort auto|swarm|low|medium|high|xhigh|max` between turns. The default `auto` requests adaptive thinking on Messages and leaves effort to the provider on Responses. Rejected settings surface as errors, without a silent downgrade.

```sh
nextty agent --effort swarm 'Implement and test the two independent parsers'
nextty agent --profile review 'Review the changes and cite the relevant files'
```

`swarm` requires two distinct successful worker deliveries per turn. It is local collaboration, not a provider effort level. For one turn, ask to use multiple agents. Expand an `agent` row for assignments, sources and results. Coding workers edit private copies and can run assigned checks with Linux bubblewrap (`/usr/bin/bwrap`, user namespaces). Only the parent applies and verifies changes in the working tree.

The built-in local profile is `dev`. Create [a review profile](docs/agent/profiles.md#minimal-profile) before using the second command. Profiles live in `$XDG_CONFIG_HOME/agent/profiles/NAME/` or `~/.config/agent/profiles/NAME/`. Select one with `agent_profile` or `--profile NAME`. See [Skills and MCP](docs/agent/profiles.md) and the optional [local feedback inbox](docs/agent/research/feedback.md). It does not upload reports or open issues.

</details>

## Key bindings

| Keys | Action |
| --- | --- |
| `Alt+Enter` · `Alt+,` / `Alt+.` | New tab · previous / next tab |
| `Alt+v` / `Alt+s` | Split left/right or top/bottom; drag dividers to resize |
| `Alt+h/j/k/l` | Focus left / down / up / right |
| `Alt+/` | Search retained output. `Enter` / `Shift+Enter` moves between matches; `Esc` restores your view and selection |
| `Alt+p` / `Alt+n` · `Alt+c` | Previous / next prompt · copy selection or command output |
| `Alt+f` · `Ctrl+S` | Open local files · save the current file |
| `Alt+a` · `Alt+m` | Toggle the agent · open the system monitor |
| `Alt+q` | Detach and keep programs running |

<details>
<summary><strong>Files, tabs and closing a window</strong></summary>

In the local file tree, `/` starts fuzzy search. Click, `Enter` or `l` opens a file or expands a directory; `h` collapses it. `Shift+Enter` inserts the selected path without executing it if the host distinguishes that key. Edit UTF-8 text above the terminal. Switching files preserves drafts; binary files and truncated text are read-only.

Drop a file into the agent composer to insert a quoted `@` path where needed. Dropping does not send, upload or execute anything. The agent can read the saved file after you send. On narrow screens, `Alt+f` and `Alt+a` bring hidden panels back without losing drafts.

Tabs are numbered when there are several. A dot turns orange while running and red on failure. Closing a running tab or one with unknown state asks for confirmation. The split divider points toward the active pane. The status bar shows focus, SSH destination, read-only mode (`RO`), directory and local Git branch, selected path or editor position. A tab dot and `Edit *` mark unsaved edits.

Closing the desktop window or pressing `Alt+q` detaches immediately unless there are unsaved files. With edits, either action or closing the last tab asks first. `Enter` or `Esc` returns to editing. Saving or discarding and closing only detaches. Files save one at a time; a conflict stops there without rolling back earlier saves.

</details>

<details>
<summary><strong>Mouse, clipboard and system monitor</strong></summary>

Drag to select. Double-click a highlighted link, path or IP address to open it via `xdg-open`; otherwise select a word. Triple-click selects a line. Right-click copies the selection first, then the highlighted object or command output. Hold `Alt` for local selection or scrolling when an application captures the mouse.

On desktop, `Ctrl+Shift+C/V` copies/pastes, middle-click pastes the primary selection and right-click pastes when there is nothing to copy. The ANSI frontend uses OSC 52 for copies, subject to the host terminal’s policy. The host handles paste.

Click a resource reading or press `Alt+m`. A vertical mark identifies the active page. The six-row panel shows current readings on the left and their trend on the right. Drag the top edge **up** to reveal details, scroll through them, and drag it back down to return to the summary. Use arrows or `j/k` to select controls, `l` to enter and `h` to return. `Esc` restores focus. Trend ranges are 60s, 5m, 15m and 1h.

Expanded CPU shows a horizontal usage bar for each logical core. Bars fit into columns by width; the readings and trend stay visible while you scroll the details. Swap adds paging rates, disk adds per-device throughput and filesystem capacity, and network breaks total traffic down by interface. In the process list, `/` filters and numeric headings sort; the expanded panel shows the selected process's directory and command. For a process, 100% CPU means one core.

</details>

## Configuration

Edit [`~/.config/nextty/config.toml`](nextty.example.toml) (under `$XDG_CONFIG_HOME` when set), or pass `--config PATH`. For example:

```toml
font_family = "monospace"
tab_style = "flat"
history_limit_bytes = 1_073_741_824
```

This switches from angled tabs to flat tabs with an underline on the active tab. The history budget defaults to 1 GiB per workspace and is set at creation. Old output is evicted, so searches can be incomplete.

<details>
<summary><strong>Config format and defaults</strong></summary>

All fields are optional. Use one `key = value` per line, single or double quotes without escapes or multiline strings, `#` comments and optional underscores in decimal numbers. Colors use `#RRGGBB`. Opacity ranges from 0 to 1. Text and explicit ANSI backgrounds stay opaque; tab bar opacity affects only the desktop.

Settings load at startup. Missing default files use built-in settings. Invalid files and missing explicit paths are errors. `list` and `terminate` skip the default config but validate explicit paths. Workspace sockets live under `$XDG_RUNTIME_DIR/nextty/`. Local agent records live under `$XDG_STATE_HOME/agent/sessions/` (default `~/.local/state/agent/sessions/`).

</details>

## Project

nextty is an early **0.1.0** release, written in Rust with a native C desktop backend. If switching views, searching output or using the agent disrupts your session, [open an issue](https://github.com/NEX-S/nextty/issues) with your frontend, shell and a minimal reproduction. Remove secrets from any output first.

[Agent design](docs/agent-design.md) · [Architecture](docs/agent/architecture.md) · [Development checks](docs/agent/development.md) · [Research](docs/agent/research/README.md)

[Apache-2.0](LICENSE). Bundled [Wayland protocols](native/protocols/README.md), [Unicode data](tools/unicode/README.md) and [test fonts](tests/fonts/OFL.txt) retain their upstream licenses.
