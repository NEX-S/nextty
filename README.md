# nextty

Linux 终端工作区，带文件编辑器和编码 Agent。Wayland/Vulkan 桌面前端和 ANSI 前端都能在本地或通过 SSH 连接同一组运行中的终端。也可以用 `nextty agent` 在命令行单独交代任务，不启动窗口或终端守护进程。

继续在熟悉的终端中使用 Shell、调试器和 CLI 工具。需要检查输出、修改文件，或执行并验证任务时，再打开 Agent 面板。nextty 提供终端事实和工具，由 Agent 决定如何使用。

![桌面分屏视图](docs/assets/workspace.png)

<sub>开发过程中截取的桌面分屏视图。</sub>

## 功能

- **桌面终端：** Vulkan 渲染、分数缩放、输入法预编辑、剪贴板与主选择区、鼠标选择和回滚历史。
- **工作区：** 标签页、嵌套分屏、可拖动分隔条、命名会话、分离与重新连接，以及多个查看端。最近连接的前端控制输入和尺寸，之前的连接保持只读。
- **SSH 会话：** 通过系统 OpenSSH 使用同一套工作区界面。认证、主机密钥、别名和跳板机沿用 SSH 配置，远端无需显示服务器或额外监听端口。
- **感知命令边界的输出：** Bash/Zsh 集成记录提示符、命令输出和退出状态。可在提示符之间跳转、复制某条命令的输出，或搜索保留的历史，而不会把搜索文字发送给 Shell。
- **Agent 面板：** 提供终端上下文、直接读取/搜索/编辑文件、执行 Shell 命令、与前台程序交互，以及在单独的可见终端中验证结果。独立对话显示工具进度和 Markdown 回复，支持嵌套的无序/有序列表和对齐表格，并在前端分离后继续运行。
- **本地工具：** 支持模糊搜索、居中编辑和拖入 Agent 草稿引用的异步文件浏览器，以及 CPU、内存、网络、进程和存储监控。

## 构建

桌面端当前面向 **GNOME 50 / Wayland**，要求 **Vulkan 1.3、动态渲染和 mailbox 呈现模式**。合成器必须提供 seat v10、text-input-v3、cursor-shape、primary-selection、fractional-scale 和 viewporter。PTY 后端使用 Linux `eventfd` 和 `pidfd`，要求 Linux 5.3 或更高版本。

安装当前稳定版 Rust 工具链、C11 编译器、`ar`、`pkg-config` 和开发库。在 Fedora 上：

```sh
sudo dnf install gcc pkgconf-pkg-config cairo-devel fontconfig-devel \
  harfbuzz-devel fribidi-devel utf8proc-devel \
  vulkan-headers vulkan-loader-devel glslang wayland-devel libxkbcommon-devel sqlite-devel

git clone https://github.com/NEX-S/nextty.git
cd nextty
cargo build --release --locked
./target/release/nextty --gui
```

默认字体为 **CodeNewRoman Nerd Font Mono**，字号为 17 逻辑像素。请安装该字体，或在配置中选择已安装的字体：

```toml
font_family = "monospace"
```

桌面构建使用 `glslangValidator` 将着色器编译为 SPIR-V，并用 `wayland-scanner`（Fedora 的 `wayland-devel` 包）从仓库中的 XML 生成协议绑定。GUI 构建链接系统 Fontconfig、HarfBuzz、FriBidi、Cairo/FreeType、utf8proc、Wayland、xkbcommon 和 Vulkan；所有构建都需要 SQLite 开发库。

### 前端构建

ANSI 前端始终编译；默认 feature 为 `gui`，启用 Wayland 窗口、字体后端和 Vulkan 渲染器。Agent 支持、工作区服务、系统统计和文件导航始终包含在内。

```sh
# 桌面和 ANSI 前端
cargo build --release --locked
# ANSI 前端和远程工作区服务端，不依赖图形库
cargo build --release --locked --no-default-features --target-dir target/headless
./target/headless/release/nextty
```

### 安装到系统

构建完成后，将可执行文件安装到 `/usr/local/bin`。通过重命名替换文件，也适用于旧版程序仍在运行的情况：

```sh
sudo install -Dm755 target/release/nextty /usr/local/bin/.nextty-new
sudo mv -fT /usr/local/bin/.nextty-new /usr/local/bin/nextty
/usr/local/bin/nextty --version
command -v nextty
```

如果 `command -v nextty` 指向 `PATH` 中顺序更靠前的旧副本，请更新该副本，或将其替换为指向 `/usr/local/bin/nextty` 的符号链接。

已运行的前端和守护进程会继续使用其加载的构建版本。要使用新的守护进程，请先完成并结束现有工作区，再用已安装的程序启动新工作区。

## 使用

以下示例假定 `nextty` 已加入 `PATH`。在源码目录中运行时，请改用 `./target/release/nextty`。

```sh
nextty                         # 在当前终端中新建编号会话
nextty --gui                   # 在桌面窗口中新建编号会话
nextty new dev                 # 新建命名工作区
nextty list
nextty attach dev --gui
nextty terminate dev
nextty agent '检查当前项目的测试并解释失败原因'

nextty --working-directory /path/to/project
nextty --gui -e /bin/bash --noprofile --norc
```

`nextty` 默认使用当前终端，`--gui` 打开桌面窗口，`--tui` 显式选择当前终端。nextty 的选项应放在 `-e` 之前，之后的所有内容都属于子命令。显式指定的 `-e` 命令按原样运行；只有默认启动的交互式 Bash/Zsh 会自动安装 Shell 集成。

配置中可设置 `tab_style = "angled"`（默认）或 `tab_style = "flat"`。标签页圆点以橙色表示程序运行中，绿色表示成功结束，红色表示失败，灰色表示空闲或状态未知。关闭仍有程序运行或状态未知的标签页时，会要求确认。

底栏显示当前聚焦文件浏览器的目录；若未聚焦文件浏览器，则显示当前终端的目录，以及该本地目录的 Git 分支。远程目录按远程终端提供的内容显示，不会为它推断本地 Git 分支。

点击底栏的 CPU、内存、磁盘或交换空间计数器，可打开对应监控页面。监控器还提供总览、网络、进程和任务页面，支持资源趋势、进程筛选，以及 `60s`、`5m`、`15m` 和 `1h` 历史范围。任务页面显示每个窗格最后已知的命令状态，按 Enter 或 `l` 可跳转到相应终端。命令时长来自守护进程所在主机上 Shell 集成记录的单调时钟起止标记；缺失命令文本或计时信息时会明确显示，不作推断。进程详情按 CPU/内存、身份、状态、目录和命令分组。网络图表覆盖由硬件支持的接口。文件系统容量随当前聚焦目录变化，与物理磁盘 I/O 分开显示。资源计数器描述的是运行本地前端的机器。

`Alt+q` 分离前端而不终止工作区。关闭桌面窗口时，可选择 **Keep running（继续运行）** 或 **End session（结束会话）**。会话状态保存在守护进程中，前端退出或断开连接后仍会保留，但无法跨重启或守护进程崩溃恢复。

### 通过 SSH 使用

```sh
nextty new devbox dev
nextty attach devbox dev --gui
nextty list devbox
nextty terminate devbox dev

nextty attach user@host:2222 0
nextty new ssh://devbox
```

`HOST NAME` 选择远程工作区。单个普通名称选择本地工作区；未指定会话名称时，使用 `ssh://alias` 选择 SSH 别名。远程会话从远程 `HOME` 启动，相对工作目录也在该目录下解析。

两端需安装匹配的 nextty 构建，且远程可执行文件必须位于非交互式 Shell 的 `PATH` 中。OpenSSH 通过 stdin/stdout 传输分帧协议，不为桥接分配远程 PTY。应用程序的 PTY 由远程机器上的守护进程创建。

远程会话支持标签页、分屏、历史、选择和剪贴板传输。文件浏览器仅支持本地。标记为 **Local** 的资源计数器描述前端所在机器。连接断开后需要显式重新连接，不提供自动重连或预测性的本地回显。

### 常用按键

在系统监控器中，j/k 选择控件，l 进入所选控件，h 返回控件选择。

- `Alt+Enter`：新建标签页。`Alt+,` / `Alt+.`：上一个/下一个标签页。
- `Alt+v` / `Alt+s`：左右/上下分屏。`Alt+h/j/k/l`：切换聚焦窗格。
- `Alt+q`：分离前端。
- `Alt+/`：搜索当前窗格保留的输出。Enter / Shift+Enter：下一个/上一个匹配。Esc：恢复原先的选择和阅读位置。
- `Alt+p` / `Alt+n`：上一个/下一个提示符。`Alt+c`：复制命令输出。
- `Alt+a`、`Alt+m`、`Alt+f`：Agent、监控器和文件浏览器。

两种前端的鼠标操作相同：拖动选择；双击高亮对象通过 `xdg-open` 打开，否则选择单词；三击选择整行；右键优先复制选区，没有选区时才复制指针下的高亮对象或高亮命令输出块。应用捕获鼠标时，按住 Alt 可在本地选择或滚动。悬停时只高亮链接、文件路径和 IP 地址。桌面前端用 `Ctrl+Shift+C/V` 复制/粘贴，鼠标中键粘贴主选择区，右键在没有可复制内容时粘贴，复制后左下角状态栏显示 Copied。ANSI 前端通过 OSC 52 导出剪贴板文本（包括程序经 OSC 52 写入的内容），粘贴由宿主终端处理。

`Alt+f` 打开本地文件树；点击普通文件或用 `l` 打开它。文件显示在中间，原先的终端在下方继续运行；点击终端仍能给同一个进程输入。目录用 `h` / `l` 折叠或展开，`/` 搜索。中间的 UTF-8 文本可以直接编辑，`Ctrl+S` 保存；若 Agent 或其他程序已改过文件，保存会报冲突，不覆盖新版。切换文件会保留草稿；草稿只在当前前端，带着未保存的改动退出时会要求确认。二进制不能编辑，被截断的文本只读。

`Alt+a` 打开右侧 Agent。把文件从树拖到面板会在当前草稿光标处插入 `@` 路径；含空格的路径自动加引号。拖放不会发送消息、把路径粘进 shell 或上传文件。继续写要求，按 Enter 才发送；Agent 按需要读取该路径的磁盘内容。

## Agent

[核心架构](docs/agent/architecture.md) · [Profile、Skills 和 MCP](docs/agent/profiles.md) · [设计调研与实验](docs/agent/research/README.md)

原生 TUI 预览：在 UTF-8 终端运行 `python3 examples/tui_preview.py`。默认打开 C（细修），按 `Tab` 依次看 B（上一版）、A（正式界面），再回到 C。切换保留对话、草稿和选中的指标。回放只写临时工作区，不执行画面里的命令，不发送草稿，也不连接模型。

点已完成的 `● write +18 -17`，中间显示这一次写入的 diff。C 版会标出对应的工具记录；横向查看时，行号和加减号留在原位。滚轮或方向键浏览，`Esc` 返回源码。`Alt+r` 重播工具状态和流式回复。`Alt+m` 开关 Monitor，点 CPU、内存、磁盘、网络或用 `←` / `→` 切换本机指标。`Ctrl+C` 退出。

终端截图：Agent [C](docs/assets/tui-native/agent-refined.png) / [B](docs/assets/tui-native/review-proposal.png) / [A](docs/assets/tui-native/review-current.png)；Monitor [C](docs/assets/tui-native/monitor-refined.png) / [B](docs/assets/tui-native/monitor-tabs.png) / [A](docs/assets/tui-native/monitor-current.png)。

右侧面板与 `nextty agent` 使用同一套 [Agent 核心](agent-core/src/session.rs)。打开终端、浏览或编辑文件不需要模型。使用 Agent 时，在启动 **nextty 的环境**中设置 `LLMUX_BASE_URL`（Responses API 基址，如 `https://gateway.example/v1`）和 `LLMUX_API_KEY`；可选 `LLMUX_MODEL`，默认 `glm-5.4`。不要把密钥写入仓库或命令参数。环境里的地址和模型优先于配置文件里的 `agent_base_url`、`agent_model`。旧的 `base_url`、`model` 和 Anthropic 凭据不会被用来发送 Responses 请求。

```sh
nextty agent '修复这个项目的测试并运行验证'
nextty agent --profile review '检查当前工作区，给出只读结论'
nextty agent resume SESSION_ID '继续检查'
```

CLI 在当前目录执行，最终答复写到 stdout，会话 ID 和进度写到 stderr。第一条请求就是目标；本地会话沿用独立 Agent 的 `$XDG_STATE_HOME/agent/sessions/`。回到原项目目录才能恢复，结果未知的写操作不自动重放；同一会话只能有一个写入者。面板仍由 nextty 的后台所有者维持，分离前端不结束运行；恢复 Agent 记录不是恢复 PTY 进程。

- **本地工作方式：** 默认 `dev` profile 支持版本化读取、编辑和执行验收命令，另外可以等待文件变化、委派两项独立的只读调查。自定义 profile 继续放在 `$XDG_CONFIG_HOME/agent/profiles/NAME/`（默认 `~/.config/agent/profiles/`）。`profile.toml` 声明 `instructions`、`tools` 和可选的 stdio MCP 服务；`skills/<name>/SKILL.md` 按需读取。面板可用 `agent_profile` 选择，CLI 可用 `--profile NAME` 选择。
- **工作区面板：** 发送时带上选中窗格的实时屏幕和工作区清单。模型可根据本地 profile 能力使用 `terminal_read`、`shell`、`input`、`open_terminal` 和守护进程文件工具。终端操作使用显式窗格 ID，检查中间是否有用户输入；观察不移动你的视口。守护进程的 `edit_file` 记录可点击查看差异；shell、编辑器以及其他工具写入不冒充这种差异记录。当前对话绑定首次发送时的目录。
- **SSH 工作区：** 模型连接留在本机，只有工作区守护进程可以操作远端终端和文件；不运行本机工具、Skills 或 MCP。文件树、编辑器和拖放目前仅支持本地工作区。
- **面板操作：** Enter 发送，Shift+Enter 换行；Ctrl+C 清空草稿，草稿为空时中断 Agent。连续按两次 Esc 选择先前回合并回退。回退和停止都不会撤销已写入的文件，也不会给用户终端的前台进程发 Ctrl+C。

**只在可信项目中使用 Agent。** 命令和编辑以当前用户权限执行，没有逐条审批。发送的指令、终端上下文和工具取回的内容可能传给配置的模型服务。工具、宿主和会话的职责详见 [Agent 设计](docs/agent-design.md)。

## 配置

配置从 `$XDG_CONFIG_HOME/nextty/config.toml` 或 `~/.config/nextty/config.toml` 读取。使用 `--config PATH` 指定其他文件。每行写一个 `key = value` 赋值。字符串使用单引号或双引号，不支持转义或多行值。支持空行和 `#` 注释，包括值后面的注释。十进制数字可包含下划线。所有字段均可省略：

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
agent_model = ""
agent_profile = ""
```

参见 [nextty.example.toml](nextty.example.toml)。颜色使用 `#RRGGBB`。透明度范围为 0 到 1，终端背景和标签栏背景分别设置。文本和显式 ANSI 背景保持不透明。标签栏透明度仅影响 GUI。

配置在启动时加载。默认文件不存在时使用内置配置；显式指定的文件不存在或配置无效时报告错误。`list` 和 `terminate` 命令跳过默认配置文件，但会检查显式指定的 `--config` 文件。历史预算在创建工作区时确定，连接工作区不会改变它。带版本的工作区套接字位于 `$XDG_RUNTIME_DIR/nextty/` 下。

## 范围与限制

nextty 当前是早期的 **0.1.0** 版本。桌面目标为 GNOME 50/Wayland，其他合成器不在支持范围内。ANSI 前端需要支持 UTF-8、兼容 xterm 的宿主终端，其剪贴板能力取决于宿主的 OSC 52 策略。

终端状态和工作区面板驻留在进程中，不跨重启恢复；本地 Agent 的任务记录单独存储在 SQLite 中。历史有容量上限，旧输出会被淘汰。搜索结果和预览可能不完整。SSH 前端要求协议版本匹配，远程文件浏览器尚未实现。Unicode 网格位置遵循标量宽度；对字素塑形不会将该网格替换为独立的序列宽度模型。

## 许可证

[Apache-2.0](LICENSE)。随附的 [Wayland 协议](native/protocols/README.md)、[Unicode 数据](tools/unicode/README.md)和[测试字体](tests/fonts/OFL.txt)保留各自的上游许可证。
