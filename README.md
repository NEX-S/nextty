<h1 align="center"><img src="assets/nextty.svg" width="44" align="middle" alt=""> nextty</h1>

<p align="center">
  <strong>A Linux terminal with persistent workspaces and an optional coding agent.</strong>
</p>
<p align="center">
  <a href="README.zh-CN.md" lang="zh-CN">简体中文</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#key-bindings">Shortcuts</a> ·
  <a href="#over-ssh">SSH</a> ·
  <a href="#agent">Agent</a> ·
  <a href="#configuration">Configuration</a>
</p>

Start a build in nextty, detach, then reconnect from a Wayland window. The build output is in the same pane, and your debugger is still at the breakpoint in the next one. You can do this locally or over SSH.

When a test fails, press <kbd>Alt</kbd> + <kbd>a</kbd>. The agent can read the output and open a new tab in the same directory to rerun the test. You can stay in the debugger and review the diff as the agent works.

<picture>
  <source media="(max-width: 640px)" srcset="docs/assets/retry-detail.gif">
  <img src="docs/assets/retry-demo.gif" alt="A retry policy allows a fourth attempt despite a limit of three. The panel shows the change to the boundary condition and the passing test.">
</picture>

<p align="center"><sub>Offline replay: fixing an off-by-one error in a retry policy · <a href="docs/assets/retry-demo.gif">Full workspace</a> · <a href="#replay-the-demo">Try it in your terminal</a></sub></p>

## Quick start

The terminal build runs inside an xterm-compatible UTF-8 terminal. Tabs, splits, history search, file previews and the system monitor all work without a model or API key.

You'll need **Linux 5.3 or later**, [stable Rust](https://rustup.rs/), Git, a C toolchain and `pkg-config`. SQLite is bundled. On Fedora, install the system packages with `sudo dnf install git gcc binutils pkgconf-pkg-config`.

```sh
git clone https://github.com/NEX-S/nextty.git
cd nextty
cargo build --release --locked --no-default-features
export PATH="$PWD/target/release:$PATH"
nextty new dev
```

Run `echo $$` inside the workspace and note the shell's process ID. Press <kbd>Alt</kbd> + <kbd>q</kbd> to detach. Back in the outer terminal, run:

```sh
nextty list
nextty attach dev
```

Run `echo $$` again. You should see the same process ID. A daemon keeps your shells running after you close a window or lose a connection. They don't survive a reboot or the loss of the daemon.

### Replay the demo

With Python 3 and the build prerequisites above, run this from the repository root:

```sh
python3 examples/tui_preview.py
```

When `write +18 -17` appears, click it to inspect the diff. Press `Esc` to go back, `Alt+r` to replay or `Ctrl+C` to quit. The [demo](src/tui/preview.rs) uses a temporary directory and a scripted conversation. It neither executes the commands on screen nor contacts a model.

<details>
<summary><strong>Build the desktop app (GNOME 50 on Wayland)</strong></summary>

The default build includes both interfaces. Detach from `dev` with `Alt+q` first. On Fedora, install these additional packages, then build from the repository root:

```sh
sudo dnf install cairo-devel fontconfig-devel harfbuzz-devel fribidi-devel \
  utf8proc-devel vulkan-headers vulkan-loader-devel glslang \
  wayland-devel libxkbcommon-devel
cargo build --release --locked
./target/release/nextty attach dev --gui
```

To start a fresh workspace in a window, run `nextty --gui`. The desktop supports fractional scaling, input method preedit, the clipboard and primary selection. The default font is CodeNewRoman Nerd Font Mono at 17 logical pixels. You can set `font_family = "monospace"` in the [configuration](#configuration).

The supported target is GNOME 50. The graphics driver must support Vulkan 1.3, dynamic rendering and mailbox presentation. Required Wayland protocols include seat v10, text-input-v3, cursor-shape, primary-selection, fractional-scale and viewporter. The [build script](build.rs) uses `glslangValidator` to compile shaders and `wayland-scanner` to generate bindings from the bundled XML.

</details>

<details>
<summary><strong>Install or update nextty</strong></summary>

The `export` in the quick start affects only the current shell and its children. To install your chosen build system-wide:

```sh
sudo install -Dm755 target/release/nextty /usr/local/bin/.nextty-new
sudo mv -fT /usr/local/bin/.nextty-new /usr/local/bin/nextty
/usr/local/bin/nextty --version
```

Check `command -v nextty` in a fresh terminal. Running clients and daemons keep their original version after the binary is replaced. Finish your work and close the old workspaces before starting a new daemon.

</details>

## Workspaces

Run `nextty` to open a workspace in the current terminal. Unnamed workspaces get the lowest available number, starting at `0`. Use `--tui` to select the terminal interface explicitly.

| Command | What it does |
| --- | --- |
| `nextty new dev` | Create a workspace named `dev` |
| `nextty new dev --working-directory ~/src` | Start in a specific directory |
| `nextty list` | List workspaces with tab, pane and client counts |
| `nextty attach dev` | Rejoin from the current terminal |
| `nextty attach dev --gui` | Rejoin in a window with the desktop build |
| `nextty terminate dev` | **End the workspace and its programs** |

The latest client controls input and window size. Other clients stay connected as viewers, with `RO` in the status bar. To leave programs running, press `Alt+q` or close the desktop window.

### Key bindings

| Keys | Action |
| --- | --- |
| `Alt+Enter` | Open a tab |
| `Alt+,` / `Alt+.` | Previous / next tab |
| `Alt+v` / `Alt+s` | Split left/right or top/bottom. Split again to nest, drag a divider to resize |
| `Alt+h` / `Alt+j` / `Alt+k` / `Alt+l` | Focus the pane to the left / below / above / right |
| `Alt+/` | Search retained output. `Enter` / `Shift+Enter` moves between matches. `Esc` restores the view and selection |
| `Alt+p` / `Alt+n` | Previous / next shell prompt |
| `Alt+c` | Copy the selection, or the command output if nothing is selected |
| `Alt+f` | Toggle the local file tree |
| `Alt+m` | Open the system monitor |
| `Alt+a` | Toggle the agent panel |
| `Alt+q` | Detach and keep programs running |

When nextty starts Bash or Zsh as your default interactive shell, it tracks command boundaries, elapsed time and exit status. Try `sh -c 'echo PASS; exit 1'`. The terminal prints `PASS`, but the tab dot turns red because the exit code was `1`. An orange dot means a command is running.

Use `nextty -e /bin/bash --noprofile --norc` to start a specific program. Everything after `-e` goes to that program. This bypasses automatic shell integration.

<details>
<summary><strong>Preview files and insert paths</strong></summary>

Press `/` in the local file tree for fuzzy search. Click an entry or use `Enter` or `l` to preview a file or expand a directory. Press `h` to collapse it. If your terminal distinguishes `Shift+Enter` from `Enter`, use `Shift+Enter` to insert the path into the command line without running it.

Files open read-only above the terminal. Use the arrow keys or `h/j/k/l` to scroll, `Page Up` / `Page Down` to page, `Tab` to switch between the list and preview, and `Esc` to close the preview. Previews show up to 256 KiB or 4,096 lines of UTF-8 text. Reopen the file after editing to refresh the preview.

Drop a file into the agent composer to insert an `@` path, quoted when needed. Dropping a file doesn't send a message or upload its contents. On narrow screens, use `Alt+f` and `Alt+a` to bring hidden panels back.

</details>

<details>
<summary><strong>Mouse and clipboard</strong></summary>

Drag to select, double-click to select a word or triple-click to select a line. Dragging past the top or bottom of a pane or transcript scrolls it, and the wheel keeps scrolling while selecting. Double-clicking a highlighted link, path or IP address opens it with `xdg-open`. Right-click copies the selection first, then the highlighted object or command output. Hold `Alt` to select or scroll locally when an application captures the mouse.

On the desktop, `Ctrl+Shift+C` / `Ctrl+Shift+V` copies and pastes. Middle-click pastes the primary selection. Right-click pastes if there's nothing to copy. In the terminal interface, copying uses OSC 52 if the outer terminal allows it. The outer terminal handles paste.

</details>

<details>
<summary><strong>System monitor and process filters</strong></summary>

Press `Alt+m` or click a resource reading in the status bar. The six-row panel shows current readings on the left and trends on the right. Drag the top edge up for details such as per-core CPU usage, paging rates, disk throughput and network traffic by interface. Drag it back down to collapse.

Use the arrow keys or `j/k` to select a control, `l` to enter, `h` to go back and `Esc` to restore focus. The chart can show the last 60 seconds, 5 minutes, 15 minutes or 1 hour.

On the process page, press `/` or click **Filter** to search by name, PID or UID. Click a column heading to sort, then click again to reverse the order. Expand the panel to see the selected process's directory and command. For one process, 100% CPU means one full core.

</details>

## Over SSH

Install the same version of nextty on both hosts. The terminal build is enough on the server. For an SSH alias called `devbox`, first check that the remote noninteractive shell can find the binary:

```sh
ssh devbox 'nextty --version'
nextty new devbox dev
```

After detaching with `Alt+q` or losing the connection, run these on the client:

```sh
nextty list devbox
nextty attach devbox dev
```

Add `--gui` to the `attach` command for a desktop window. System OpenSSH handles authentication, host keys and jump hosts. No additional listening port is needed.

| Operation | Where it runs |
| --- | --- |
| Shells, programs, terminal history and the agent's workspace file operations | Remote host |
| Display, model connection and system monitor readings marked `local` | Local client |

`nextty new devbox` creates a **local** workspace named `devbox`. To create a numbered workspace on the server, use `nextty new ssh://devbox`. You can also specify a user and port, as in `nextty attach user@host:2222 0`. Relative paths for `--working-directory` start at the remote home directory.

Remote workspaces support splits, tabs and clipboard transfer. The file tree, file previews and drag-and-drop are local only. An SSH workspace doesn't launch local agent tools, workers, Skills or MCP services. If you run `ssh` inside a local pane, the workspace and its file tools still operate on the local machine.

## Agent

| Entry point | Use it to |
| --- | --- |
| `Alt+a` in a workspace | Inspect a recent command, read a live screen or run a check in another pane |
| `nextty agent` in a project directory | Give the agent a task without starting a workspace or attaching to existing panes |

> [!WARNING]
> By default the agent can run commands and edit files with your user permissions **without per-action approval**. The configured model service can receive your instructions, tool output, the selected pane's live screen and workspace details. Use it only in trusted projects.

### Connect a model

Set `LLMUX_BASE_URL` and `LLMUX_API_KEY` in the environment that launches nextty. Use `LLMUX_MODEL` to select a model your service offers. Alternatively, set the URL and a private key file in the [configuration](#configuration):

```toml
agent_base_url = "https://gateway.example.com/v1"
agent_key_file = "/absolute/path/to/private/llmux.key"
agent_model = "deepseek-flash"
```

Replace the example URL, path and model name. Store only the key in the file and set its permissions to `600`. Environment variables take precedence. If you override the URL with a different address, supply the corresponding `LLMUX_API_KEY` too. Keep keys out of command arguments and version control.

| URL ending | Request path |
| --- | --- |
| `/v1` | `/v1/responses` (OpenAI Responses) |
| `/anthropic` | `/anthropic/v1/messages` (Anthropic Messages) |
| `/responses` or `/messages` | Use the exact endpoint, without switching protocols |

### Investigate a failure in a pane

After a test fails, try asking: “The limit is three attempts. Why did the fourth one get through? Check the last test run and the boundary condition.”

Each message includes the selected pane's live screen and a list of panes. The agent can read retained command output without moving your viewport. If you type in a pane after the agent reads it, nextty rejects agent input based on the stale state.

At an idle, integrated Bash or Zsh prompt, the agent can run a command in your existing shell environment. A new tab inherits the directory but starts a fresh shell. The agent can also read and edit files while a debugger or another program occupies the pane.

- **Follow the run.** The agent may give short progress updates between actions. Consecutive commands and reads in one turn fold into one row that shows the latest call, including the call currently running; the row also shows how many calls the batch contains. Click the row or use `Tab` and `Enter` to expand or collapse that batch, including in finished history. Failures, writes and messages break the group.
- **Inspect a command.** Yellow, green and red dots indicate running, successful and failed calls. Expand a row for timing and exit status when known, including subsecond durations and exit code `0`. A `monitor` row times the wait. A timeout leaves the program running.
- **Review a change.** Open a `write` row for the diff at the time of the edit. Press `Esc` to return. The summary adds up the agent's `edit_file` operations, excluding manual edits and shell commands. Use Git to see the net changes in your working tree.

<details>
<summary><strong>Switch conversations, steer a task or stop the agent</strong></summary>

Click the conversation name or press `Shift+Tab` then `Enter` in the composer. Use `↑` / `↓` and `Enter` to switch, or `Esc` to cancel. Click `+` to start a conversation. Each conversation keeps its draft.

`Enter` sends and `Shift+Enter` adds a line. Send another instruction while the agent is working to steer the current task. Pending actions in the previous batch are cancelled before dispatch. If an instruction is already queued, additional text and attachments stay in the draft.

When idle, click the rewind arrow on a message or press `Esc` twice to edit your most recent message. Press `Enter` to resend or `Esc` to cancel. Rewinding the conversation leaves previous file changes in place.

In the composer, `Ctrl+C` clears a draft or stops the agent if the draft is empty. Foreground programs in your panes keep running. Detaching with `Alt+q` leaves the agent running too.

</details>

### Run from the command line

```sh
nextty agent 'Run the project tests and explain any failures'
nextty agent resume SESSION_ID 'Recheck the failing test'
```

The answer goes to stdout. Progress and the session ID go to stderr. Replace `SESSION_ID` with that ID and resume in the original project directory with the same model endpoint. After a stop or a blocked task, include a message to continue.

The SQLite journal preserves tool results. It cannot restore a shell that has exited. The CLI can display a recorded panel outcome, but only the original workspace can continue that conversation. If a write or command was interrupted and its outcome is unknown, nextty won't replay it automatically. Check the current state before retrying.

### Require a specific check

Put `/check COMMAND ARG...` on the first line of a local panel or CLI request. Describe the task on the next line:

```sh
nextty agent '/check cargo test --locked --workspace
Fix the failing test without changing the public API.'
```

The agent must run that exact argument list at the session root with the local `run` tool and get exit code `0` after the last tracked edit. The check is required even without edits. A different passing command cannot satisfy it. Quoted arguments work; put pipelines or multiple steps in a project script.

`run` starts a separate process outside the pane's shell environment. `/check` requires local command access and stays in effect when you steer or resume a task. Before answering, the agent rechecks tracked file versions. With command access it also needs a passing check after the latest tracked edit, even if you didn't specify one.

<details>
<summary><strong>Models, workers and tool profiles</strong></summary>

Between turns, send `/model` in the panel to see the current model and reasoning effort. Use `/model MODEL_ID` to switch models. Send `/effort` to cycle, or specify `auto`, `low`, `medium`, `high`, `xhigh` or `max`. The default, `auto`, requests adaptive thinking on Messages and leaves effort to the provider on Responses. Settings apply to the current conversation.

```sh
nextty agent --effort swarm 'Review how the parser and its caller each handle empty input'
nextty agent --profile review 'Review the changes and cite the relevant files'
```

Choose `/effort swarm` in the panel or `--effort swarm` on the CLI to require at least two distinct successful worker assignments per turn. Expand an `agent` row for assignments, sources and results. Workers edit private copies. Running assigned checks requires Linux bubblewrap (`/usr/bin/bwrap`) and user namespaces. The parent applies and verifies changes in the working tree.

The built-in profile is `dev`. Custom profiles live in `$XDG_CONFIG_HOME/agent/profiles/NAME/` or `~/.config/agent/profiles/NAME/`. [Create a review profile](docs/agent/profiles.md#minimal-profile) before running the second command. The [profile guide](docs/agent/profiles.md) covers tool selection, Skills and MCP. See also the optional [local feedback inbox](docs/agent/research/feedback.md).

</details>

## Configuration

At startup nextty reads `$XDG_CONFIG_HOME/nextty/config.toml`, defaulting to `~/.config/nextty/config.toml`. All settings are optional. See [nextty.example.toml](nextty.example.toml) or try it with `nextty --config ./nextty.example.toml`.

```toml
font_family = "monospace"
tab_style = "flat"
history_limit_bytes = 1_073_741_824
```

| Setting | Defaults and behavior |
| --- | --- |
| `font_family` / `font_size_px` | Desktop font: CodeNewRoman Nerd Font Mono at 17 logical pixels |
| `tab_style` | `"angled"` by default. `"flat"` underlines the active tab |
| `foreground` / `background` | `"#cccccc"` / `"#202020"`. Use `#RRGGBB` colors |
| `background_opacity` / `tab_bar_opacity` | Desktop terminal and tab bar opacity. Defaults: `1.0` / `0.7`, each from 0 to 1 |
| `history_limit_bytes` | 1 GiB shared by the workspace, set at creation. Old output is evicted at the limit |
| `agent_model` / `agent_profile` | `"deepseek-flash"` / `"dev"` |
| `agent_max_retries` | Up to 3 extra attempts per model request. Accepts 0–10; 0 disables retries |
| `agent_auto_compact_tokens` | `800_000` estimated tokens in the current context. Lower it for a model with a smaller context window |

Write one `key = value` per line. Use single or double quotes for strings, without escapes or line breaks. A `#` outside quotes starts a comment. A missing default file uses built-in settings. Invalid files and missing paths passed to `--config` are errors. `list` and `terminate` only read a configuration file if you specify one.

<details>
<summary><strong>History, retries and usage</strong></summary>

Workspace sockets live under `$XDG_RUNTIME_DIR/nextty/`. Agent journals live under `$XDG_STATE_HOME/agent/sessions/`, defaulting to `~/.local/state/agent/sessions/`.

For a dropped connection, temporary rate limit or service outage, nextty retries only the current model request. An explicit output cutoff can raise the output allowance to 16,384 tokens within the same retry budget. Authentication and billing quota errors surface immediately.

When compacting context, nextty omits older complete exchanges from the next request. It keeps the active task's instructions, unresolved actions and most recent exchange. If the provider explicitly rejects an oversized context, nextty also retries with a shorter history when possible. The journal remains intact. **The context threshold doesn't cap spending.** Set a budget with your provider if needed.

</details>

## Development

nextty is written in Rust with a native C desktop backend. For terminal-only development, run these from the repository root:

```sh
cargo fmt --all -- --check
cargo test --locked --workspace --no-default-features
```

With the desktop dependencies installed, run `cargo test --locked --workspace` to cover both interfaces. Worker command isolation tests require bubblewrap and working user namespaces.

[Terminal and agent design](docs/agent-design.md) · [Architecture](docs/agent/architecture.md) · [Development checks](docs/agent/development.md) · [Research](docs/agent/research/README.md)

When [reporting an issue](https://github.com/NEX-S/nextty/issues), include `nextty --version`, the interface, your shell and a minimal reproduction. Remove sensitive information from logs and screenshots first.

Licensed under [Apache-2.0](LICENSE). Bundled [Wayland protocols](native/protocols/README.md), [Unicode data](tools/unicode/README.md) and [test fonts](tests/fonts/OFL.txt) retain their upstream licenses.
