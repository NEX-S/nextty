# nextty

A Linux terminal workspace with a file editor and a coding agent. The Wayland/Vulkan desktop and ANSI frontends can connect to the same running terminals locally or over SSH. Use `nextty agent` to give the agent a task from the command line without starting a window or a terminal daemon.

Keep using your shell, debugger and CLI tools as usual. Open the agent panel when you need to inspect output, change files, or run and verify a task. nextty supplies terminal facts and tools; the agent decides how to use them.

![Desktop split view](docs/assets/workspace.png)

<sub>Desktop split view captured during development.</sub>

## Features

- **Desktop terminal:** Vulkan rendering, fractional scaling, input method preedit, clipboard and primary selection, mouse selection and scrollback.
- **Workspaces:** Tabs, nested splits, draggable dividers, named sessions, detach and reattach, and multiple viewers. The most recently attached frontend controls input and size; earlier connections remain read-only.
- **SSH sessions:** The same workspace UI over system OpenSSH. Authentication, host keys, aliases and jump hosts follow your SSH configuration. The remote host needs no display server or additional listening port.
- **Command-aware output:** Bash/Zsh integration records prompts, command output and exit status. Jump between prompts, copy one command's output or search retained history without sending the query to the shell.
- **Agent panel:** Read terminal context, search and edit files, execute shell commands, interact with foreground programs and verify results in a separate visible terminal. Conversations show tool progress and Markdown replies, including nested ordered and unordered lists and aligned tables. Runs continue after the frontend detaches.
- **Local tools:** An asynchronous file browser with fuzzy search, a central editor, drag-and-drop file references for agent drafts, and system monitoring for CPU, memory, storage, network and processes.

## Build

The desktop currently targets **GNOME 50 / Wayland** and requires **Vulkan 1.3, dynamic rendering and mailbox presentation mode**. The compositor must provide seat v10, text-input-v3, cursor-shape, primary-selection, fractional-scale and viewporter. The PTY backend uses Linux `eventfd` and `pidfd` and requires Linux 5.3 or newer.

Install the current stable Rust toolchain, a C11 compiler, `ar`, `pkg-config` and the development libraries. On Fedora:

```sh
sudo dnf install gcc pkgconf-pkg-config cairo-devel fontconfig-devel \
  harfbuzz-devel fribidi-devel utf8proc-devel \
  vulkan-headers vulkan-loader-devel glslang wayland-devel libxkbcommon-devel sqlite-devel

git clone https://github.com/NEX-S/nextty.git
cd nextty
cargo build --release --locked
./target/release/nextty --gui
```

The default font is **CodeNewRoman Nerd Font Mono** at 17 logical pixels. Install the font or select an installed family in your configuration:

```toml
font_family = "monospace"
```

Desktop builds compile shaders to SPIR-V with `glslangValidator` and generate protocol bindings from the bundled XML with `wayland-scanner` (Fedora's `wayland-devel` package). GUI builds link against system Fontconfig, HarfBuzz, FriBidi, Cairo/FreeType, utf8proc, Wayland, xkbcommon and Vulkan. All builds need SQLite development libraries.

### Frontend builds

The ANSI frontend is always built. The default `gui` feature enables the Wayland window, font backend and Vulkan renderer. Agent support, the workspace service, system statistics and file navigation are always included.

```sh
# Desktop and ANSI frontends
cargo build --release --locked
# ANSI frontend and remote workspace server, without graphics libraries
cargo build --release --locked --no-default-features --target-dir target/headless
./target/headless/release/nextty
```

### System installation

After building, install the executable in `/usr/local/bin`. Replacing it by rename also works when the previous binary is still running:

```sh
sudo install -Dm755 target/release/nextty /usr/local/bin/.nextty-new
sudo mv -fT /usr/local/bin/.nextty-new /usr/local/bin/nextty
/usr/local/bin/nextty --version
command -v nextty
```

If `command -v nextty` points to an older copy earlier in your `PATH`, update that copy or replace it with a symlink to `/usr/local/bin/nextty`.

Running frontends and daemons continue to use the build they loaded. To use a new daemon, finish and terminate existing workspaces before starting a new one with the installed binary.

## Usage

These examples assume `nextty` is on your `PATH`. When running from the source tree, use `./target/release/nextty` instead.

```sh
nextty                         # New numbered session in the current terminal
nextty --gui                   # New numbered session in a desktop window
nextty new dev                 # New named workspace
nextty list
nextty attach dev --gui
nextty terminate dev
nextty agent 'Check the project tests and explain any failures'

nextty --working-directory /path/to/project
nextty --gui -e /bin/bash --noprofile --norc
```

`nextty` uses the current terminal by default. Use `--gui` for a desktop window or `--tui` to select the current terminal explicitly. Put nextty options before `-e`; everything after it belongs to the child command. Explicit `-e` commands run as supplied. Only the default interactive Bash/Zsh gets automatic shell integration.

Set `tab_style = "angled"` (default) or `tab_style = "flat"` in the configuration. A tab's dot is orange while a program is running, green for success, red for failure and gray when idle or unknown. Closing a tab with a running program or unknown state asks for confirmation.

The status bar shows the focused file browser's directory, or the active terminal's directory and its local Git branch. Remote directory names come from the remote terminal; nextty does not infer a local branch for them.

Press `Alt+m` or click a resource reading on the status bar to open the monitor. Click a mode on the left or use the arrow keys to switch between **CPU**, **MEM**, **SWAP**, **DISK**, **NETWORK** and **PROCESS**. CPU pairs its overall trend with a grid of per-core percentages. MEM shows physical memory; SWAP shows occupancy and page-in/page-out rates, or indicates that swap is disabled. DISK lists throughput per device and capacity on the current directory's filesystem. NETWORK separates receive and transmit counters by interface. On PROCESS, 100% CPU represents one core. Press `/` to filter, click a numeric heading to sort, or select a process to inspect its directory and command.

Trend ranges are `60s`, `5m`, `15m` and `1h`. The monitor opens at six rows by default, one per mode. Drag its top edge to resize, or scroll through details while the modes stay in place. In very short windows the monitor temporarily covers the workspace. Press `Esc` to close it and restore input focus.

With no unsaved files, `Alt+q` detaches immediately and leaves the terminals running. Closing a desktop window lets you close just the window or end the session. With unsaved edits, closing the window or last tab prompts first: Enter or Esc returns to editing. Saving and closing or discarding and closing only detaches. Files are saved one at a time; a conflict stops at that file and leaves it marked as changed on disk. Earlier saves are not rolled back. Workspaces live in the daemon and do not survive a restart or daemon crash.

### Over SSH

```sh
nextty new devbox dev
nextty attach devbox dev --gui
nextty list devbox
nextty terminate devbox dev

nextty attach user@host:2222 0
nextty new ssh://devbox
```

`HOST NAME` selects a remote workspace. A single plain name selects a local workspace. To use an SSH alias without naming a session, use `ssh://alias`. Remote sessions start in the remote `HOME`, which is also the base for relative working directories.

Install matching nextty builds on both ends and put the remote executable on the noninteractive shell's `PATH`. OpenSSH carries the framed protocol over stdin/stdout without allocating a remote PTY for the bridge. The daemon on the remote machine creates application PTYs.

Remote sessions support tabs, splits, history, selection and clipboard transfer. The file browser is local only. In an SSH workspace, the monitor marks readings as **local**: resources are always measured on the machine running the frontend. A lost connection requires an explicit reattach; there is no automatic reconnect or speculative local echo.

### Key bindings

In the system monitor, use `j/k` to select a control, `l` to enter it and `h` to return to control selection.

- `Alt+Enter`: new tab. `Alt+,` / `Alt+.`: previous/next tab.
- `Alt+v` / `Alt+s`: split left/right or top/bottom. `Alt+h/j/k/l`: focus another pane.
- `Alt+q`: detach the frontend.
- `Alt+/`: search retained output in the current pane. Enter / Shift+Enter: next/previous match. Esc: restore the original selection and reading position.
- `Alt+p` / `Alt+n`: previous/next prompt. `Alt+c`: copy command output.
- `Alt+a`, `Alt+m`, `Alt+f`: agent, monitor and file browser.

Mouse gestures are shared by both frontends. Drag to select; double-click a highlighted object to open it with `xdg-open`, or double-click other text to select a word. Triple-click selects a line. Right-click copies the selection first, then the highlighted object or command-output block under the pointer. Hold Alt to select or scroll locally when an application captures the mouse. Hover highlights only links, file paths and IP addresses. In the desktop frontend, `Ctrl+Shift+C/V` copies/pastes, middle-click pastes the primary selection, and right-click pastes if there is nothing to copy. A successful copy shows “Copied” in the lower-left status bar. The ANSI frontend exports clipboard text through OSC 52, including application OSC 52 writes; the host terminal handles paste.

`Alt+f` opens the local file tree. Click, press Enter or press `l` to open a file or expand a directory; `h` collapses a directory and `/` searches. Edit UTF-8 text in the center and save with `Ctrl+S`. Switching files preserves drafts. Binary files and truncated text are read-only. Your original terminal remains below. Press `Shift+Enter` in the tree to insert the selected path without executing it (the host terminal must distinguish Shift+Enter from Enter).

`Alt+a` opens the agent on the right. Dragging a file into the panel highlights the input prompt (`>`). Dropping it inserts an `@` path at the draft cursor and quotes paths containing spaces. Dropping a file does not send a message, paste into the shell or upload anything. Enter sends the message; the agent reads the file from disk if needed.

## Agent

[Core architecture](docs/agent/architecture.md) · [Profiles, Skills and MCP](docs/agent/profiles.md) · [Research and experiments](docs/agent/research/README.md)

Run `nextty new dev --tui` in a project directory for the terminal frontend or `nextty new dev --gui` for the desktop. Press `Alt+a` and type after ` > `. Replies and tool calls share one chronological conversation. A yellow `○` indicates a pending call, a green `●` success and a red dot failure (with the exit code when available). Shell rows show the command and known elapsed time. Stopping observation does not mean a command has exited. Click a `monitor` row to inspect the command observation. Each delegation appears as one `agent` row at its call site. Expand it to see the assignments and each worker's answer, sources or error as it arrives.

Click a row such as `● write +18 -17` to inspect that write in the center. The summary shows file and write counts first; expand it for cumulative line counts or click a path for its edit history. Restoring a line to its original contents still counts as two writes, not an outstanding Git diff. On narrow screens the side panels temporarily collapse, keeping the terminal below. Esc returns to the row that opened the record and preserves the file's draft.

For an offline walkthrough, run `python3 examples/tui_preview.py`. It uses the production TUI in a temporary directory. Expand a call, edit a previous message in place, or open the system monitor. Sending changes only the sample transcript; no model request is made and the example commands do not run. `Alt+r` replays; `Ctrl+C` quits. Historical [agent](docs/assets/tui-native/agent-refined.png) and [monitor](docs/assets/tui-native/monitor-refined.png) screenshots are available; commit `3061352` contains the interactive A/B/C comparison.

The panel and `nextty agent` use the same [agent core](agent-core/src/session.rs). Both default to `deepseek-flash`. Choose your llmux route with `agent_base_url` or `LLMUX_BASE_URL`: for example `https://gateway.example/anthropic` for Messages or `https://gateway.example/openai` for Responses. The client uses that protocol without probing others. `LLMUX_MODEL` and `LLMUX_BASE_URL` override model and URL configuration. Supply the gateway credential via `LLMUX_API_KEY`, or set `agent_key_file` to the absolute path of a private (0600) file containing only the key. The latter works for desktop launches without a shell and only with the configured base URL. Keep keys out of command arguments and version control.

**Developer feedback:** enable the [bundled feedback MCP](docs/agent/research/feedback.md) in a local profile to let the agent file a nextty bug from the CLI or panel. It records only the observed behavior, expected behavior and sanitized reproduction steps in your development checkout. It does not upload reports or open GitHub issues.

Use `/model MODEL_ID` to switch models in the panel, or `/model` to see the current settings. Set `/effort auto|swarm|low|medium|high|xhigh|max`, or cycle with bare `/effort`. New sessions start at **auto**: Messages requests adaptive thinking; Responses omits `reasoning.effort` so the provider uses its own default. If the route rejects a setting, nextty shows the upstream error without retrying at another level. There is no extra model call to rate task difficulty. A successful response cannot prove a third-party gateway honored a parameter.

`/effort swarm` requires at least two distinct successful worker deliveries per user turn. They can come from the same batch or successive rounds. It is a **local collaboration setting**, not an upstream reasoning level; the model uses its own default. For just one task, say “Use multiple agents to implement this”; the selected reasoning level stays in effect. `max` by itself does not require multiple agents. Send slash commands on their own line between turns; they change settings without sending the draft or its attachments.

```sh
nextty agent 'Fix the project tests and run them'
nextty agent --effort swarm 'Implement and test the two independent parsers'
nextty agent --profile review 'Inspect the workspace and report findings without making changes'
nextty agent resume SESSION_ID 'Continue the investigation'
```

The CLI runs in the current directory. The final answer goes to stdout; the session ID and progress go to stderr. The first request is the goal. Local sessions share the standalone agent's `$XDG_STATE_HOME/agent/sessions/`. Resume from the original project directory. Writes with unknown outcomes are not replayed automatically, and only one writer can own a session. The background workspace owner maintains the panel when the frontend detaches. Restoring agent records does not restore PTY processes.

- **Local workflow:** The default `dev` profile provides versioned file tools, commands, file monitoring and delegation. The parent can ask for one review, split a discovered list into assignments, or branch on a result. Coding workers edit assigned files in a private copy and can run an assigned test in Linux bubblewrap (`/usr/bin/bwrap`, with user namespaces). Only the parent applies and checks changes in the real workspace. User profiles live in `$XDG_CONFIG_HOME/agent/profiles/NAME/` (default: `~/.config/agent/profiles/`). Set `agent_profile` in the panel or `--profile NAME` on the CLI. See the [profile example](docs/agent/profiles.md#choose-worker-profiles) for named delegates, Skills and tool permissions.
- **Workspace panel:** Each send includes the selected pane's live screen and the workspace inventory. Depending on the local profile, the model can use `terminal_read`, `shell`, `input`, `open_terminal` and daemon file tools. Terminal operations identify panes explicitly and check for intervening user input. Observation does not move your viewport. Click a daemon `edit_file` record to inspect its diff. Shell, editor and other writes are not presented as such records. The conversation stays bound to the directory used for the first send.
- **SSH workspace:** The model connection stays local. Only the workspace daemon can access remote terminals and files. Local tools, Skills and MCP do not run. File browsing, editing in the central editor and drag-and-drop currently require a local workspace.
- **Panel controls:** Enter sends; Shift+Enter inserts a newline. Ctrl+C clears the draft or, if it is empty, interrupts the agent. Click the rewind control on an earlier user message to edit it in place, or press Esc twice to edit the latest user message. Esc cancels; Shift+Enter inserts a newline; Enter rewinds and resends the edited message. The bottom draft stays separate. Rewinding or stopping neither undoes file writes nor sends Ctrl+C to the foreground process in your terminal.

**Use the agent only in trusted projects.** Commands and edits run with your user permissions without per-action approval. Instructions, terminal context and retrieved tool output may be sent to the configured model service. See [Agent design](docs/agent-design.md) for tool, host and session responsibilities.

## Configuration

Configuration is read from `$XDG_CONFIG_HOME/nextty/config.toml` or `~/.config/nextty/config.toml`. Select another file with `--config PATH`. Use one `key = value` assignment per line. Strings use single or double quotes, without escapes or multiline values. Blank lines and `#` comments (including trailing comments) are supported. Decimal numbers may contain underscores. All fields are optional:

```toml
font_family = "CodeNewRoman Nerd Font Mono"
font_size_px = 17.0
foreground = "#cccccc"
background = "#202020"
background_opacity = 1.0
tab_bar_opacity = 0.7
tab_style = "angled"
history_limit_bytes = 1_073_741_824
agent_base_url = ""
# agent_key_file = "/absolute/path/to/private/llmux.key"
agent_model = ""
agent_profile = ""
```

See [nextty.example.toml](nextty.example.toml). Colors use `#RRGGBB`. Opacity ranges from 0 to 1; terminal and tab bar backgrounds are configured separately. Text and explicit ANSI backgrounds remain opaque. Tab bar opacity affects only the GUI.

Configuration is loaded at startup. An absent default file uses built-in settings; a missing explicitly specified file or invalid configuration reports an error. `list` and `terminate` skip the default configuration but check an explicitly supplied `--config` file. The history budget is fixed when a workspace is created and does not change on attach. Versioned workspace sockets live under `$XDG_RUNTIME_DIR/nextty/`.

## Scope and limitations

nextty is an early **0.1.0** release. The desktop targets GNOME 50/Wayland; other compositors are not supported. The ANSI frontend requires a UTF-8, xterm-compatible host terminal. Clipboard support depends on the host's OSC 52 policy.

Terminal state and workspace panels live in memory and do not survive restarts. Local agent task records persist separately in SQLite. History is bounded and old output is evicted. Searches and previews can therefore be incomplete. SSH requires matching protocol versions; remote file browsing is not implemented. Unicode grid positions follow scalar widths; grapheme shaping does not replace the grid with a separate sequence-width model.

## License

[Apache-2.0](LICENSE). The bundled [Wayland protocols](native/protocols/README.md), [Unicode data](tools/unicode/README.md) and [test fonts](tests/fonts/OFL.txt) retain their upstream licenses.
