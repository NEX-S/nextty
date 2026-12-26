<h1 align="center"><img src="assets/nextty.svg" width="44" align="middle" alt=""> nextty</h1>

<p align="center">
  <strong>Linux 终端工作区，支持断开重连，内置可选的编程助手。</strong>
</p>
<p align="center">
  <a href="README.md" lang="en">English</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#快捷键">快捷键</a> ·
  <a href="#通过-ssh-连接">SSH</a> ·
  <a href="#编程助手">编程助手</a> ·
  <a href="#配置">配置</a>
</p>

在 nextty 里启动编译，关掉窗口，稍后从 Wayland 桌面重新接入。编译输出还在原来的窗格里，旁边的调试器仍停在断点上。本机和 SSH 服务器上的工作区都可以这样用。

测试失败时，按 <kbd>Alt</kbd> + <kbd>a</kbd> 打开助手。它可以直接读这次测试的输出，在同一目录另开标签页复测。你可以留在调试器里，随时点开助手写过的文件看差异。

<picture>
  <source media="(max-width: 640px)" srcset="docs/assets/retry-detail.gif">
  <img src="docs/assets/retry-demo.gif" alt="重试上限是三次，程序却允许第四次尝试。面板展示边界条件的修改，原先失败的测试复测通过。">
</picture>

<p align="center"><sub>离线回放：修复重试次数的边界错误 · <a href="docs/assets/retry-demo.gif">完整画面</a> · <a href="#离线演示">在自己的终端里试用</a></sub></p>

## 快速开始

终端版在兼容 xterm 的 UTF-8 终端中运行。标签页、分屏、历史搜索、文件预览和系统监视器都不需要模型或 API 密钥。

准备好 **Linux 5.3 及以上版本**、[稳定版 Rust](https://rustup.rs/)、Git、C 工具链和 `pkg-config`。SQLite 随项目构建。Fedora 上可用 `sudo dnf install git gcc binutils pkgconf-pkg-config` 安装系统依赖。

```sh
git clone https://github.com/NEX-S/nextty.git
cd nextty
cargo build --release --locked --no-default-features
export PATH="$PWD/target/release:$PATH"
nextty new dev
```

在新工作区里运行 `echo $$`，记下 Shell 的进程号。按 <kbd>Alt</kbd> + <kbd>q</kbd> 离开，回到外层终端后执行：

```sh
nextty list
nextty attach dev
```

再运行一次 `echo $$`，进程号应当相同。工作区由后台进程维护，关闭窗口或断开连接后仍会运行。机器重启或后台进程退出后，原来的 Shell 无法恢复。

### 离线演示

在仓库根目录运行以下命令，需要 Python 3 和上面的构建依赖：

```sh
python3 examples/tui_preview.py
```

等 `write +18 -17` 出现后，点这一行查看差异。`Esc` 返回，`Alt+r` 重播，`Ctrl+C` 退出。[演示程序](src/tui/preview.rs) 在临时目录里回放预设对话，画面中的命令不会实际执行，也不会请求模型服务。

<details>
<summary><strong>构建桌面版（GNOME 50 / Wayland）</strong></summary>

默认构建同时包含终端和桌面两种界面。先按 `Alt+q` 离开 `dev`，然后在仓库根目录构建。Fedora 还需要以下开发包：

```sh
sudo dnf install cairo-devel fontconfig-devel harfbuzz-devel fribidi-devel \
  utf8proc-devel vulkan-headers vulkan-loader-devel glslang \
  wayland-devel libxkbcommon-devel
cargo build --release --locked
./target/release/nextty attach dev --gui
```

要新建桌面工作区，运行 `nextty --gui`。桌面版支持分数缩放、输入法预编辑、剪贴板和主选择区。默认使用 17 逻辑像素的 CodeNewRoman Nerd Font Mono，也可以在[配置](#配置)中指定 `font_family = "monospace"`。

目前支持的桌面环境是 GNOME 50。显卡驱动需支持 Vulkan 1.3、动态渲染和 mailbox 呈现模式。Wayland 需要 seat v10、text-input-v3、cursor-shape、主选择区、fractional-scale 和 viewporter 等协议。[构建脚本](build.rs) 使用 `glslangValidator` 编译着色器，用 `wayland-scanner` 从仓库内的 XML 生成绑定。

</details>

<details>
<summary><strong>安装与更新</strong></summary>

快速开始里的 `export` 只在当前 Shell 及其子进程中生效。要安装到系统路径，先选好构建版本，再执行：

```sh
sudo install -Dm755 target/release/nextty /usr/local/bin/.nextty-new
sudo mv -fT /usr/local/bin/.nextty-new /usr/local/bin/nextty
/usr/local/bin/nextty --version
```

在新终端里用 `command -v nextty` 检查实际路径。替换文件后，已启动的客户端和后台进程仍在运行旧版本。等任务完成并保存工作后，结束旧工作区，再用新版本创建工作区。

</details>

## 工作区

运行 `nextty` 会在当前终端创建工作区。未命名的工作区从 `0` 开始，自动取最小可用编号。也可以用 `--tui` 明确指定终端界面。

| 命令 | 用途 |
| --- | --- |
| `nextty new dev` | 创建名为 `dev` 的工作区 |
| `nextty new dev --working-directory ~/src` | 在指定目录启动 |
| `nextty list` | 查看工作区、标签页、窗格和连接数 |
| `nextty attach dev` | 在当前终端接入 |
| `nextty attach dev --gui` | 在桌面窗口接入，需要桌面版 |
| `nextty terminate dev` | **结束工作区及其中的程序** |

最后接入的客户端负责输入和调整尺寸，原来的客户端变为只读，状态栏显示 `RO`。如果只想离开，按 `Alt+q` 或关闭桌面窗口。

### 快捷键

| 按键 | 操作 |
| --- | --- |
| `Alt+Enter` | 新建标签页 |
| `Alt+,` / `Alt+.` | 上一个 / 下一个标签页 |
| `Alt+v` / `Alt+s` | 左右 / 上下分屏，可继续分屏，拖动分隔线调整大小 |
| `Alt+h` / `Alt+j` / `Alt+k` / `Alt+l` | 向左 / 下 / 上 / 右切换窗格 |
| `Alt+/` | 搜索保留的输出。`Enter` / `Shift+Enter` 切换匹配项，`Esc` 恢复原视图和选区 |
| `Alt+p` / `Alt+n` | 跳到上一个 / 下一个 Shell 提示符 |
| `Alt+c` | 复制选区；没有选区时复制命令输出 |
| `Alt+f` | 打开或关闭本地文件树 |
| `Alt+m` | 打开系统监视器 |
| `Alt+a` | 打开或关闭助手面板 |
| `Alt+q` | 离开工作区，保留运行中的程序 |

默认启动的交互式 Bash 和 Zsh 会报告命令的输出范围、耗时和退出状态。例如，运行 `sh -c 'echo PASS; exit 1'`，屏幕上虽然写着 `PASS`，标签页的圆点仍会变红，因为退出码是 `1`。运行中的命令显示橙点。

用 `nextty -e /bin/bash --noprofile --norc` 可以启动指定程序。`-e` 之后的参数全部交给子程序，这种启动方式不注入 Shell 集成脚本。

<details>
<summary><strong>文件预览与路径插入</strong></summary>

在本地文件树按 `/` 模糊搜索。点击、按 `Enter` 或 `l` 打开文件或展开目录，`h` 收起目录。如果外层终端能区分 `Shift+Enter` 和 `Enter`，按 `Shift+Enter` 可以把路径插入命令行，留给你编辑后再执行。

文件在终端上方只读打开。用方向键或 `h/j/k/l` 滚动，`Page Up` / `Page Down` 翻页，`Tab` 切换列表和预览，`Esc` 关闭预览。最多显示 256 KiB 或 4,096 行 UTF-8 文本。文件改动后，重新打开即可看到新内容。

把文件拖进助手输入框会插入带 `@` 的路径，必要时自动加引号。拖放本身不会发送消息或上传文件。窄窗口会临时隐藏侧栏，`Alt+f` 和 `Alt+a` 可以调回相应面板。

</details>

<details>
<summary><strong>鼠标与剪贴板</strong></summary>

拖动选取文本，双击选词，三击选行。拖到窗格或助手记录的顶部或底部之外会自动滚动，选中时也可以用滚轮继续上下滚动。双击已高亮的链接、路径或 IP 地址会调用 `xdg-open`。右键优先复制选区，其次复制指针下的高亮对象或命令输出。应用接管鼠标时，按住 `Alt` 仍能在本地选择或滚动。

桌面版用 `Ctrl+Shift+C` / `Ctrl+Shift+V` 复制和粘贴，中键粘贴主选择区，右键在没有可复制内容时粘贴。终端版通过 OSC 52 复制，是否允许取决于外层终端。粘贴也由外层终端处理。

</details>

<details>
<summary><strong>系统监视器与进程筛选</strong></summary>

按 `Alt+m` 或点击底部的资源读数。默认六行，左边是当前读数，右边是趋势图。向上拖动面板上缘，查看各 CPU 核心的负载、换页速率、各磁盘的吞吐量和各网卡的流量。拖回六行即可收起。

用方向键或 `j/k` 选择控件，`l` 进入，`h` 返回，`Esc` 恢复原来的焦点。趋势图可切换最近 60 秒、5 分钟、15 分钟或 1 小时。

在进程页按 `/` 或点击 **Filter**，按名称、PID 或 UID 筛选。点击列标题排序，再点一次反向。展开后可查看选中进程的目录和命令。单个进程占用 100% CPU 表示用满一个核心。

</details>

## 通过 SSH 连接

两端安装相同版本的 nextty，服务器只需终端版。假设 `devbox` 是 SSH 别名，先确认远端非交互式 Shell 能找到可执行文件：

```sh
ssh devbox 'nextty --version'
nextty new devbox dev
```

按 `Alt+q` 离开，或在连接中断后，从本机重新接入：

```sh
nextty list devbox
nextty attach devbox dev
```

使用桌面窗口时，在 `attach` 命令末尾加 `--gui`。认证、主机密钥和跳板机都沿用系统 OpenSSH 配置，无需额外开放端口。

| 操作 | 在哪里执行 |
| --- | --- |
| Shell、程序、终端历史、助手对工作区文件的读写 | 远程主机 |
| 界面显示、连接模型服务、标有 `local` 的系统监视器 | 本地客户端 |

`nextty new devbox` 会创建名为 `devbox` 的**本地**工作区。要在远端自动编号，用 `nextty new ssh://devbox`。也可以直接指定用户和端口，例如 `nextty attach user@host:2222 0`。远端 `--working-directory` 的相对路径从远端主目录算起。

远程工作区支持分屏、标签页和剪贴板传输。文件树、文件预览和拖放仅限本地，远程助手也不会启动本地工具、子助手、Skills 或 MCP 服务。如果只是在本地窗格里执行 `ssh`，工作区仍在本机，助手的文件工具也仍然读写本机文件。

## 编程助手

| 入口 | 适用场景 |
| --- | --- |
| 工作区内按 `Alt+a` | 查看刚才的命令、读取正在刷新的屏幕，或在另一个窗格里执行检查 |
| 在项目目录运行 `nextty agent` | 直接交给助手一项任务，不连接已有窗格，也不需要启动工作区 |

> [!WARNING]
> 默认配置允许助手以你的用户权限执行命令和修改文件，**不会逐次确认**。指令、工具输出、所选窗格的实时画面和工作区信息可能发送给配置的模型服务。请只在可信项目中使用。

### 连接模型服务

在启动 nextty 的环境里设置 `LLMUX_BASE_URL` 和 `LLMUX_API_KEY`，用 `LLMUX_MODEL` 选择服务提供的模型。也可以在[配置文件](#配置)里指定地址和密钥文件：

```toml
agent_base_url = "https://gateway.example.com/v1"
agent_key_file = "/absolute/path/to/private/llmux.key"
agent_model = "deepseek-flash"
```

替换示例地址、路径和模型名。密钥文件只存密钥本身，权限设为 `600`。环境变量优先；如果用环境变量换了服务地址，还要提供相应的 `LLMUX_API_KEY`。不要把密钥写进命令参数或版本库。

| 服务地址末尾 | 实际请求路径 |
| --- | --- |
| `/v1` | `/v1/responses`（OpenAI Responses） |
| `/anthropic` | `/anthropic/v1/messages`（Anthropic Messages） |
| `/responses` 或 `/messages` | 原样使用指定端点，不自动切换协议 |

### 在窗格里排查问题

例如，测试刚刚失败，可以直接问：“最多允许试三次，第四次为什么还能通过？先查刚才的输出，再看边界条件。”

每次发送时，面板会附上所选窗格的实时画面和工作区的窗格列表。助手可以读取这条命令保留的输出，无需把视图滚回底部。如果你在它读取之后又输入了内容，nextty 会拒绝基于旧状态的输入。

助手在空闲的 Bash 或 Zsh 提示符下运行命令时，可以使用这个 Shell 的现有环境。另开的标签页只沿用目录，使用新的 Shell。前台已有调试器等程序时，助手也能直接读写文件，无须先退出程序。

- **跟进执行。** 多步任务中，助手可能在操作之间简短说明进展。同一轮连续的命令和读取会合并为一行，显示最新的调用（包括正在运行的调用）以及这一批的调用次数。点击这一行或用 `Tab` 选中后按 `Enter` 可以展开或收起这一批调用，完成后查看历史时也可以这样操作。失败、写入和文字回复会打断分组。
- **查看命令。** 黄、绿、红点分别表示进行中、成功和失败。展开命令可以查看已知的耗时和退出码，包括不到一秒的耗时和退出码 `0`。`monitor` 行计的是等待时间，超时不会终止程序。
- **检查改动。** 打开 `write` 行查看当次写入的差异，按 `Esc` 回到原处。汇总按助手的 `edit_file` 写入逐次累计，不包含手动编辑或 Shell 命令产生的修改。要看整个工作树的净变化，请用 Git。

<details>
<summary><strong>切换会话、追加指令与停止</strong></summary>

点击面板顶部的会话名，或在输入框里按 `Shift+Tab` 再按 `Enter`。用 `↑` / `↓` 和 `Enter` 选择会话，`Esc` 取消。点 `+` 新建会话。每个会话单独保存草稿。

`Enter` 发送，`Shift+Enter` 换行。助手工作时，可以再发一条指令调整当前任务。上一批尚未派发的操作会取消。已有一条消息待处理时，新输入和附件留在草稿里。

空闲时，点历史消息的回退箭头，或连按两次 `Esc` 编辑最近一条消息。按 `Enter` 重发，按 `Esc` 取消。回退对话不撤销已写入的文件。

在输入框里按 `Ctrl+C` 会清空草稿，草稿为空时停止助手。窗格里的前台程序继续运行。按 `Alt+q` 离开工作区时，助手也会继续运行。

</details>

### 从命令行运行

```sh
nextty agent '运行项目测试，解释失败原因'
nextty agent resume SESSION_ID '重新检查刚才失败的测试'
```

最终答复写到标准输出，进度和会话 ID 写到标准错误。把 `SESSION_ID` 换成实际 ID，在原项目目录中使用原模型端点恢复会话。停止或受阻后，要附上新消息才能继续。

SQLite 日志记录工具结果，不能恢复已经退出的 Shell。面板会话仍需回到原工作区继续，命令行只能查看已记录的结果。中断时结果不明的写入或命令不会自动重放，重试前请先检查实际状态。

### 指定必须通过的检查

在本地助手面板或命令行请求的第一行写 `/check COMMAND ARG...`，下一行写任务。例如：

```sh
nextty agent '/check cargo test --locked --workspace
修复失败的测试，保留现有的公开接口。'
```

助手必须用本地 `run` 工具在会话根目录执行这条命令，参数必须一致。检查要在最后一次修改后通过，退出码为 `0`。即使没有改动，这条检查也必须通过。其他命令的成功不能替代它。支持引号，管道和多步检查请放到项目脚本里。

`run` 单独启动进程，不沿用窗格里的 Shell 状态。`/check` 需要本地命令权限，追加指令或恢复任务后仍然有效。助手在答复前会复核已登记的文件版本。即便没有指定检查，只要有命令执行权限，助手也需要在最后一次登记的修改后通过一项检查。

<details>
<summary><strong>模型、协作与工具配置</strong></summary>

在面板空闲时发送 `/model` 查看当前模型和推理强度，`/model MODEL_ID` 切换模型。`/effort` 循环切换，也可以指定 `auto`、`low`、`medium`、`high`、`xhigh` 或 `max`。默认 `auto` 在 Messages 下请求自适应思考，在 Responses 下由服务商决定。设置只影响当前会话。

```sh
nextty agent --effort swarm '分别检查解析器和调用方对空输入的处理'
nextty agent --profile review '检查本次修改，标明相关文件'
```

在面板里用 `/effort swarm`，或在命令行用 `--effort swarm`，可以要求每轮至少完成两项不同的子任务。展开 `agent` 行可查看分工、来源和结果。子助手在私有副本中编辑文件，运行指定检查需要 Linux bubblewrap（`/usr/bin/bwrap`）和用户命名空间。主助手负责把改动应用到工作树并复测。

默认使用内置的 `dev` 配置。自定义配置放在 `$XDG_CONFIG_HOME/agent/profiles/NAME/`，默认是 `~/.config/agent/profiles/NAME/`。第二条命令需要先[创建 review 配置](docs/agent/profiles.md#minimal-profile)。[配置指南](docs/agent/profiles.md)介绍如何限定工具、添加 Skills 和接入 MCP。另见可选的[本地反馈收件箱](docs/agent/research/feedback.md)。

</details>

## 配置

启动时读取 `$XDG_CONFIG_HOME/nextty/config.toml`，默认是 `~/.config/nextty/config.toml`。所有配置项均可省略。可以参考 [nextty.example.toml](nextty.example.toml)，或先用 `nextty --config ./nextty.example.toml` 试用。

```toml
font_family = "monospace"
tab_style = "flat"
history_limit_bytes = 1_073_741_824
```

| 配置项 | 默认值与用途 |
| --- | --- |
| `font_family` / `font_size_px` | 桌面版默认使用 CodeNewRoman Nerd Font Mono，字号为 17 个逻辑像素 |
| `tab_style` | 默认 `"angled"`。`"flat"` 使用平直标签和下划线标记当前页 |
| `foreground` / `background` | 默认 `"#cccccc"` / `"#202020"`，颜色使用 `#RRGGBB` |
| `background_opacity` / `tab_bar_opacity` | 桌面版终端背景和标签栏的不透明度，默认 `1.0` / `0.7`，范围为 0 到 1 |
| `history_limit_bytes` | 每个工作区默认共用 1 GiB，创建时确定。达到上限后会淘汰旧输出 |
| `agent_model` / `agent_profile` | 默认 `"deepseek-flash"` / `"dev"` |
| `agent_max_retries` | 单次模型请求默认最多额外尝试 3 次，可设为 0 到 10，0 关闭重试 |
| `agent_auto_compact_tokens` | 默认 `800_000`，按当前上下文的估算 token 数触发，模型窗口较小时应调低 |

每行写一项 `key = value`。字符串使用单引号或双引号，不支持转义或跨行。`#` 引出注释。默认文件缺失时使用内置值；配置有误或 `--config` 指定的文件不存在时会报错。`list` 和 `terminate` 只读取显式指定的配置文件。

<details>
<summary><strong>历史记录、重试与用量</strong></summary>

工作区套接字位于 `$XDG_RUNTIME_DIR/nextty/`。本地助手日志保存在 `$XDG_STATE_HOME/agent/sessions/`，默认是 `~/.local/state/agent/sessions/`。

网络中断、临时限流或服务故障时，助手只重试当前模型请求。达到输出上限时，可在同一重试次数内把上限逐步提高到 16,384 个 token。认证或计费额度错误会直接报告。

压缩上下文时，助手从下一次请求中移除较早的完整对话轮次，保留当前任务的用户指令、未确认的操作和最近一轮交互。服务商明确报告上下文过长时，也会尽可能缩短历史后重试。本地日志保持完整。**压缩阈值不限制累计费用**，如需预算上限，请在服务商处设置。

</details>

## 开发与测试

nextty 使用 Rust 编写，桌面后端使用 C。只开发终端版时，在仓库根目录执行：

```sh
cargo fmt --all -- --check
cargo test --locked --workspace --no-default-features
```

安装桌面依赖后，运行 `cargo test --locked --workspace` 覆盖两种界面。测试子助手的命令隔离需要 bubblewrap 和可用的用户命名空间。

[终端与助手的职责](docs/agent-design.md) · [核心架构](docs/agent/architecture.zh-CN.md) · [开发与验证](docs/agent/development.zh-CN.md) · [调研记录](docs/agent/research/README.zh-CN.md)

[报告问题](https://github.com/NEX-S/nextty/issues)时，请附上 `nextty --version`、所用界面、Shell 和最短复现步骤。分享日志或截图前，请先移除敏感信息。

项目采用 [Apache-2.0](LICENSE) 许可证。内置的 [Wayland 协议](native/protocols/README.md)、[Unicode 数据](tools/unicode/README.md)和[测试字体](tests/fonts/OFL.txt)保留各自的上游许可。
