<h1 align="center"><img src="assets/nextty.svg" width="48" align="middle" alt=""> nextty</h1>

<p align="center">
  <strong>你和 AI 编程助手，共用一个 Linux 终端。</strong><br>
  <a href="README.md">English</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#通过-ssh-连接">SSH</a> ·
  <a href="#编程助手">编程助手</a> ·
  <a href="#快捷键">快捷键</a>
</p>

测试刚报错，按 <kbd>Alt</kbd> + <kbd>a</kbd> 就能问：**“明明最多试三次，怎么跑了第四次？”** [编程助手](#编程助手)能直接读这个窗格里的输出，顺着报错查代码、改文件、重跑测试。你不用把日志复制到聊天框里。

<picture>
  <source media="(max-width: 640px)" srcset="docs/assets/retry-detail.gif">
  <img src="docs/assets/retry-demo.gif" alt="重试次数的边界测试失败，助手把小于等于改为小于，终端里复测通过。">
</picture>

<p align="center"><sub>终端离线回放 · <a href="docs/assets/retry-demo.gif">查看完整工作区</a> · <a href="#体验图中的演示">免 API Key 试用</a></sub></p>

## 为什么用 nextty

- **调试不用中断。** 你可以让调试器停在断点上，助手在同一目录另开标签页跑测试。新标签看得见，但不会抢走焦点。你翻到的那行日志、选中的那段文字也都留着。
- **换个窗口，接着干活。** 从普通终端启动，再用 Wayland 桌面窗口接回来，还是那几个进程。通过 SSH 也能这样用。最后接入的客户端负责输入和调整大小，其他客户端可以继续旁观。
- **不配模型也能用。** 标签页、嵌套分屏、历史搜索、只读文件预览和系统监视器都能独立使用。用 Bash 或 Zsh 时，还能跳到上一条命令，一次复制它的输出。

## 快速开始

需要 **Linux 5.3+**、兼容 xterm 的 UTF-8 终端、[稳定版 Rust](https://rustup.rs/)、Git、C 工具链和 `pkg-config`。Fedora 上可用 `sudo dnf install git gcc binutils pkgconf-pkg-config` 安装系统依赖。SQLite 随程序构建。

```sh
git clone https://github.com/NEX-S/nextty.git
cd nextty
cargo build --release --locked --no-default-features
./target/release/nextty new dev
```

在新工作区的 Bash 或 Zsh 里运行 `echo $$`，记下进程号。按 <kbd>Alt</kbd> + <kbd>q</kbd> 离开工作区，回到外层终端执行：

```sh
./target/release/nextty list
./target/release/nextty attach dev
```

再运行一次 `echo $$`。**进程号没变，你接回了原来那个 Shell。** 工作区由后台进程维持，关闭界面不影响它。机器重启或后台进程崩溃后，原来的终端进程就无法恢复了。

**屏幕上写着 `PASS`，命令就成功了吗？** 在刚接回来的 Shell 里试试：

```sh
sh -c 'echo PASS; exit 1'
```

标签页上的圆点会变红。虽然屏幕上写着 `PASS`，但 Bash 或 Zsh 报告的退出码是 `1`。nextty 把输出和退出码都交给助手，由助手判断原因。[了解终端如何提供这些信息](docs/agent-design.md#observation-model)

### 体验图中的演示

装好[构建依赖](#快速开始)和 Python 3 后，在普通终端进入仓库根目录，运行下面的命令。无需图形桌面，也不用配置模型。

```sh
python3 examples/tui_preview.py
```

等 `write +18 -17` 出现后，点开这一行查看改动，按 `Esc` 返回。`Alt+r` 重播，`Ctrl+C` 退出。[演示程序](src/tui/preview.rs) 在临时目录中回放预设对话，不会执行画面里的命令，也不会向模型发请求。

<details>
<summary><strong>构建桌面版 · GNOME 50、Wayland 和 Vulkan</strong></summary>

默认构建同时包含桌面版和终端版。请先离开 `dev` 工作区。Fedora 用户在上面的依赖基础上再安装这些包：

```sh
sudo dnf install cairo-devel fontconfig-devel harfbuzz-devel fribidi-devel \
  utf8proc-devel vulkan-headers vulkan-loader-devel glslang \
  wayland-devel libxkbcommon-devel
cargo build --release --locked
./target/release/nextty attach dev --gui
```

想新建工作区，运行 `./target/release/nextty --gui`。桌面版支持分数缩放、输入法预编辑、剪贴板和主选择区。默认字体为 **CodeNewRoman Nerd Font Mono**，字号为 17 个逻辑像素。可以安装该字体，也可以在[配置文件](#配置)中设置 `font_family = "monospace"`。两种界面都按 Unicode 标量宽度确定网格位置。

目前支持的桌面环境为 GNOME 50 / Wayland。需要支持动态渲染和 mailbox 呈现模式的 Vulkan 1.3，以及 seat v10、text-input-v3、cursor-shape、primary-selection、fractional-scale 和 viewporter。构建用到 C11、`ar`、用于编译 SPIR-V 的 `glslangValidator` 和从内置协议 XML 生成绑定的 `wayland-scanner`。链接系统的 Fontconfig、HarfBuzz、FriBidi、Cairo/FreeType、utf8proc、Wayland、xkbcommon 和 Vulkan。

若想为远程主机单独保留一份无图形依赖的构建，运行 `cargo build --release --locked --no-default-features --target-dir target/headless`。可执行文件在 `target/headless/release/nextty`。

</details>

<details>
<summary><strong>安装到 PATH 或更新已有版本</strong></summary>

选择需要的构建版本。先安装为临时文件，再重命名替换，即使旧版还在运行也能更新。

```sh
sudo install -Dm755 target/release/nextty /usr/local/bin/.nextty-new
sudo mv -fT /usr/local/bin/.nextty-new /usr/local/bin/nextty
command -v nextty
nextty --version
```

检查 `PATH` 中是否有优先级更高的旧版本。已经启动的客户端和后台进程仍然使用原版本。等手头的任务完成后，结束已有工作区，再启动新版后台进程。

</details>

## 日常使用

下面假设 `nextty` 已在 `PATH` 中。如果还没安装，在仓库根目录把它换成 `./target/release/nextty` 即可。

| 想做什么 | 命令 |
| --- | --- |
| 在当前终端新建自动编号的工作区 | `nextty` |
| 在桌面窗口新建具名工作区 | `nextty new project --gui` |
| 列出工作区，或重新接入 | `nextty list` · `nextty attach project` |
| 从指定目录启动 | `nextty --working-directory /path/to/project` |
| 启动指定程序 | `nextty -e /bin/bash --noprofile --norc` |
| 结束工作区及其中的程序 | `nextty terminate project` |

`--tui` 明确指定使用当前终端。`-e` 后面的所有参数都会传给子程序。只有默认启动的交互式 Bash 或 Zsh 会自动记录命令的输出范围、退出状态和耗时。

### 通过 SSH 连接

两端安装版本匹配的 nextty，确保远程非交互式 Shell 能从 `PATH` 找到它。服务器上只要终端版即可。认证、主机密钥、别名和跳板机沿用系统 OpenSSH 的配置，无需远程桌面或额外监听端口。

```sh
nextty new devbox dev
# 按 Alt+q 离开，再用带桌面支持的版本接入：
nextty list devbox
nextty attach devbox dev --gui
```

这里的 `devbox` 是 SSH 别名。`主机名 工作区名` 表示远程工作区，例如 `nextty attach user@host:2222 0`。单独一个普通名称指本地工作区；`nextty new ssh://devbox` 则在远程新建自动编号的工作区。`--working-directory` 的相对路径从远程主目录算起。断线后需手动接回。要结束远程工作区，执行 `nextty terminate devbox dev`。

| 在远程主机上 | 在客户端上 |
| --- | --- |
| Shell、应用进程、终端历史、助手对工作区文件的操作 | 界面显示、模型连接、标有 `local` 的系统监视器读数 |

远程工作区支持标签页、分屏、选择和剪贴板传输。文件树、文件预览和拖放目前只支持本地工作区。SSH 工作区不会启动本地工具、子助手、Skills 或 MCP 服务。在**本地窗格里手动运行 `ssh`**，不会把文件工具切换到远程主机。

## 编程助手

> [!WARNING]
> 只在可信项目中使用助手。它能以你的用户权限执行命令和修改文件，**不会逐次征求确认**。你的指令、所选窗格的实时画面、工作区信息和工具输出都可能发送给配置的模型服务。

在启动环境里设置 `LLMUX_BASE_URL` 和 `LLMUX_API_KEY`，也可以为桌面启动配置私有密钥文件。用 `LLMUX_MODEL` 指定网关提供的模型，默认是 `deepseek-flash`。以下是 `~/.config/nextty/config.toml` 的配置示例：

```toml
agent_base_url = "https://gateway.example/openai"
agent_key_file = "/absolute/path/to/private/llmux.key"
agent_model = "deepseek-flash"
agent_max_retries = 3
agent_auto_compact_tokens = 800_000
```

请替换示例地址和路径。密钥文件只放密钥本身，设置为仅本人可读写（`chmod 600`），只对配置中的服务地址生效。环境变量优先。别把密钥写进命令参数或提交到版本库。使用 Responses 的基础地址，或以 `/anthropic` 结尾的 Messages 基础地址，也可直接指定 `/responses` 或 `/messages` 端点。nextty 按指定协议连接，不会自动切换。

**在工作区里**，按 `Alt+a`，直接问刚才那条命令。每次发送时，面板会附上所选窗格的实时画面和工作区的窗格列表。助手可以翻看之前的输出，也能看正在刷新的屏幕。如果你在它读过的窗格里又敲了字，nextty 会拒绝助手基于旧画面发来的输入。该看哪里、怎么验证，由助手判断。

面板和命令行都会继续执行，直到给出答复、需要你补充信息或被停止。`agent_auto_compact_tokens` 是**当前上下文**的自动压缩阈值，默认 800,000 个 token。使用窗口更小的模型时，请把它调低，给工具结果和回复留出空间。达到阈值时，Nextty 会从下一次请求中移除较早的完整交互，保留当前任务的全部用户指令、未确认操作和最近一轮交互。本地日志不变。

这个阈值不限制整项任务的累计用量。长任务和重试会继续产生费用，可通过服务商设置消费限额。

面板和命令行遇到临时断线、限流或服务繁忙时，只重试当前模型请求，不自动重放命令或写文件。每次请求默认最多额外尝试 3 次，`agent_max_retries` 可设为 0 到 10，0 表示关闭。明确因输出 token 达到上限而截断时，会在同一重试次数内逐步提高输出上限，最高 16,384 个 token。服务商明确报告上下文过长时，会在还能压缩的前提下缩短历史并重发。认证、其他参数或计费额度错误会直接报告。

**在命令行里**，可以直接用同一套[助手核心](docs/agent/architecture.zh-CN.md)处理当前目录中的任务。它不需要窗口或工作区后台进程，也不会接入已有窗格。

```sh
nextty agent '运行项目测试，解释失败原因'
nextty agent resume SESSION_ID '再检查一次失败的测试'
```

最终回答写到标准输出，进度和会话 ID 写到标准错误。把 `SESSION_ID` 换成上一次的会话 ID，在原项目目录中、用原模型服务地址恢复会话。面板会话只能由原工作区继续，CLI 可以查看已记录的结果。SQLite 日志保留已完成的工具调用结果，不能复活原来的 Shell。中断时结果不明的写操作不会自动重放。停止、受阻或文件监视到期后，恢复时需附上新消息才能继续；不附消息只会显示已记录的结果。

**指定必须通过的检查。** 在本地助手面板或 CLI 的任务首行写 `/check 命令 参数`，下一行写要求。例如：

```sh
nextty agent '/check cargo test --locked
修复空白行处理，保留现有整数行为'
```

这行要求助手在会话根目录用 `run` 执行这组参数。支持引号，管道或多步检查请放进项目测试脚本。命令必须在最后一次登记修改后退出 0，其他命令的成功不能替代。该要求跟随当前任务的追加、恢复和压缩。需要有本地命令权限的 profile。

<details>
<summary><strong>看执行过程、检查改动、打断或重发</strong></summary>

- **切换会话。** 点击助手面板顶部的当前会话名，或在输入框里按 `Shift+Tab` 再按 `Enter` 展开紧凑下拉列表。实心圆点标出当前会话。点击会话或用 `↑` / `↓` 选择后按 `Enter`，`Esc` 取消。不同会话分别保留输入草稿，点 `+` 新建会话。
- **看执行过程。** 多步任务中，面板会要求模型简短说明进展，模型也可能只调用工具。连续 5 次及以上的成功命令或读取操作默认只显示最近 2 条。点击摘要行，或用 `Tab` 选中后按 `Enter`，即可展开或收起之前的操作。
- **看命令详情。** 黄点、绿点和红点分别表示等待、成功和失败。展开单条命令可查看已知的耗时和退出状态，包括不到一秒的耗时和退出码 0。`monitor` 行计的是这次等待的时间，超时不会终止命令。
- **检查改动。** 点击 `write` 行，或用 `Tab` 聚焦后按 `Enter`，在中央查看那次写入的差异。`Esc` 恢复之前的视图并回到原来的记录。汇总累计统计 `edit_file` 操作，不等于 Git 净差异，也不包含 Shell 命令或手动编辑产生的改动。
- **确认结果。** 助手会在答复前复核已登记的文件版本。有命令执行权限时，还需要在最后一次修改后通过检查。被标记为必须通过的检查，即使没有修改文件也需要通过。退出码为零只能证明这条检查通过了，不能保证它覆盖了你的需求。
- **发送和重发。** `Enter` 发送，`Shift+Enter` 换行。助手忙时按 `Enter` 可给当前任务追加指令，上一批尚未派发的操作会取消。已有一条消息待接收时，输入和附件会留在草稿里。空闲时点击历史消息的回退箭头，或连按两次 `Esc` 编辑最近一条消息。按 `Enter` 重发，`Esc` 取消。回退对话不会清掉当前草稿，也不会撤销文件改动。
- **停止或离开。** 在输入框里，`Ctrl+C` 先清空草稿，草稿为空时停止助手。它不会打断你窗格里的前台程序。离开工作区后，助手仍可继续运行。模型断线后可在原对话中继续，结果不明的操作应先检查再重试。

本地 `run` 工具单独启动非交互进程。`shell` 使用窗格里空闲且已集成的 Shell 和它现有的环境。`input` 用于和正在运行的前台程序交互。另开的标签页只沿用目录，会启动新 Shell，不复制原来的作业和函数。

</details>

<details>
<summary><strong>模型选择、本地多助手协作、Skills 和 MCP</strong></summary>

两轮对话之间，发送 `/model 模型名` 切换模型，例如 `/model deepseek-flash` 或 `/model provider/name`。单独发送 `/model` 查看当前模型和推理强度。模型和推理强度设置只影响当前会话，命令本身不会请求模型，附件会留给下一条消息。

用 `/effort` 循环切换，或指定 `/effort auto|swarm|low|medium|high|xhigh|max`。默认 `auto` 在 Messages 下请求自适应思考，在 Responses 下交给服务商决定。上游拒绝设置时会显示错误，不会悄悄降级。

```sh
nextty agent --effort swarm '实现两个独立的解析器并分别测试'
nextty agent --profile review '检查改动，标明相关文件'
```

`swarm` 要求每轮至少有两项不同的子任务成功交付。它是本地协作设置，不是模型推理强度。只想本轮协作时，可以直接要求使用多个助手。展开 `agent` 行，就能看分工、依据和结果。编程子助手在私有副本里修改文件，可通过 Linux bubblewrap（`/usr/bin/bwrap`，需支持用户命名空间）执行指定检查。只有主助手能把改动应用到真实工作区并验证。

内置本地配置名为 `dev`。上面的第二条命令需要先[创建 review 配置](docs/agent/profiles.md#minimal-profile)。配置目录在 `$XDG_CONFIG_HOME/agent/profiles/NAME/`，默认为 `~/.config/agent/profiles/NAME/`。通过 `agent_profile` 或 `--profile NAME` 选择。另见 [Skills 和 MCP](docs/agent/profiles.md) 及可选的[本地反馈收件箱](docs/agent/research/feedback.md)，它不会上传报告或创建 GitHub Issue。

</details>

## 快捷键

| 按键 | 操作 |
| --- | --- |
| `Alt+Enter` · `Alt+,` / `Alt+.` | 新建标签页 · 上一个 / 下一个标签页 |
| `Alt+v` / `Alt+s` | 左右 / 上下分屏，拖动分隔线调整大小 |
| `Alt+h/j/k/l` | 向左 / 下 / 上 / 右切换窗格 |
| `Alt+/` | 搜索留存输出。`Enter` / `Shift+Enter` 切换匹配项，`Esc` 恢复原来的位置和选区 |
| `Alt+p` / `Alt+n` · `Alt+c` | 上一个 / 下一个提示符 · 复制选区或命令输出 |
| `Alt+f` | 开关本地文件浏览器 |
| `Alt+a` · `Alt+m` | 开关助手面板 · 打开系统监视器 |
| `Alt+q` | 离开工作区，保留运行中的程序 |

<details>
<summary><strong>文件、标签页和关闭窗口</strong></summary>

本地文件树里按 `/` 模糊搜索。单击、按 `Enter` 或 `l` 预览文件或展开目录，`h` 收起目录。如果外层终端能区分 `Shift+Enter` 和 `Enter`，按前者可以只插入路径而不执行。

文件在终端上方**只读预览**。用方向键或 `h/j/k/l` 滚动，`Page Up` / `Page Down` 翻页，`Tab` 切换文件列表和预览，`Esc` 关闭预览。最多显示 256 KiB 或 4096 行 UTF-8 文本。在终端里修改文件或让助手修改后，重新打开即可看到新内容。

把文件拖进助手输入框，只会插入带 `@` 的路径，必要时自动加引号。拖放本身不会发送、上传或执行任何内容。发出消息后，助手可按需读取磁盘上的文件。窄窗口会临时隐藏侧栏，`Alt+f` 和 `Alt+a` 可以重新调出，草稿仍在。

标签页显示目录名。橙点表示运行中，红点表示失败。关闭正在运行或状态未知的标签页时会要求确认。分隔线上的标记指向当前窗格。左下角固定显示当前窗格的目录和本地 Git 分支，切换到助手输入框或输出区时也一样。选中的文件路径显示在右侧；远程或只读时另标 SSH 目标或 `RO`。

关闭桌面窗口或按 `Alt+q` 会离开工作区，其中的程序继续运行。

</details>

<details>
<summary><strong>鼠标、剪贴板和系统监视器</strong></summary>

拖动选择文本。双击高亮的链接、路径或 IP 地址会通过 `xdg-open` 打开，双击其他文字选词，三击选行。右键优先复制选区，其次是指针下的高亮对象或命令输出。程序接管鼠标时，按住 `Alt` 仍能在本地选择或滚动。

桌面版用 `Ctrl+Shift+C/V` 复制和粘贴，中键粘贴主选择区，右键在没有可复制内容时粘贴。终端版通过 OSC 52 复制，是否允许由外层终端决定，粘贴也由外层终端处理。

点击资源读数或按 `Alt+m` 打开监视器，左侧竖线标记当前页。默认六行，左边是常用读数，右边是趋势图。向上拖动面板上缘才会展开详情，展开后可滚动查看；拖回六行即收起。用方向键或 `j/k` 选择控件，`l` 进入，`h` 返回，`Esc` 恢复焦点。趋势时间范围有 60 秒、5 分钟、15 分钟和 1 小时。

展开 CPU 页可用横向进度条对比各逻辑核心的负载。横条按窗口宽度分列；滚动详情时，上方读数和趋势图保持可见。交换空间页展开后显示换页速率，磁盘页显示各设备吞吐和文件系统容量，网络页将总流量按接口拆分。

进程页左侧显示统计，右下角用 **Filter** 替换时间范围。点击它或按 `/` 按进程名、PID 或 UID 筛选。点击任意可见列标题排序，再点一次反向，箭头标出当前排序方向。展开面板后可查看选中进程的目录和命令。单个进程的 100% CPU 代表占满一个核心。

</details>

## 配置

编辑 [`~/.config/nextty/config.toml`](nextty.example.toml)（设置了 `$XDG_CONFIG_HOME` 时以它为准），或用 `--config PATH` 指定文件。例如：

```toml
font_family = "monospace"
tab_style = "flat"
history_limit_bytes = 1_073_741_824
```

这会把默认的斜边标签改成平直标签，当前标签带下划线。每个工作区的历史容量默认是 1 GiB，创建时确定。旧输出会被淘汰，所以搜索结果可能不完整。

<details>
<summary><strong>配置格式和默认行为</strong></summary>

所有字段均可选。每行一条 `key = value`，字符串用单引号或双引号，不支持转义和跨行。用 `#` 注释，十进制数字可以加下划线分隔。颜色格式为 `#RRGGBB`，不透明度取 0 到 1。文本和显式 ANSI 背景始终不透明，标签栏透明度只影响桌面版。

启动时读取配置。默认文件不存在时使用内置设置；配置无效或指定文件缺失会报错。`list` 和 `terminate` 跳过默认配置，但仍检查显式指定的路径。工作区套接字位于 `$XDG_RUNTIME_DIR/nextty/`，本地助手记录位于 `$XDG_STATE_HOME/agent/sessions/`，默认为 `~/.local/state/agent/sessions/`。

</details>

## 关于项目

nextty 主要用 Rust 编写，桌面原生后端用 C 实现。当前是早期版本 **0.1.0**。如果切换窗口、搜索输出或使用助手时打断了你的工作，欢迎[提交 Issue](https://github.com/NEX-S/nextty/issues)，注明你用的是终端版还是桌面版、哪种 Shell，以及最短复现步骤。分享输出前请删去敏感信息。

[助手设计](docs/agent-design.md) · [核心架构](docs/agent/architecture.zh-CN.md) · [开发与验证](docs/agent/development.zh-CN.md) · [六项调研](docs/agent/research/README.zh-CN.md) · [参考资料](references/agents/README.md)

采用 [Apache-2.0](LICENSE) 许可证。内置的 [Wayland 协议](native/protocols/README.md)、[Unicode 数据](tools/unicode/README.md) 和[测试字体](tests/fonts/OFL.txt) 保留各自的上游许可。
