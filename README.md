<div align="center">

<img src="src-tauri/icons/icon.png" alt="ForU" width="96" />

# ForU

**你的本地大模型桌面工作台 · 终端与 API 一体**

[![Version](https://img.shields.io/badge/version-1.0.0-blue.svg)](https://github.com/chonger77/foru/releases)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey.svg)](#支持的平台)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Tauri](https://img.shields.io/badge/Tauri-2.x-orange.svg?logo=tauri)](https://tauri.app)
[![React](https://img.shields.io/badge/React-19-61dafb.svg?logo=react)](https://react.dev)

简体中文 | [English](README_EN.md)

</div>

---

ForU 是一款面向个人与小团队的**本地大模型桌面工作台**：在一处管理本机模型、发起流式对话、处理附件检索、连接外部服务，并把同一套引擎暴露为 OpenAI 兼容 API 和终端 CLI。默认使用本机推理时，**对话正文、附件与会话数据全部留在你的设备上**。

> 🔒 **隐私优先**：使用本地推理服务时，聊天内容不上传任何云端。仅在你主动搜索/下载模型、准备运行时，或配置了远程 OpenAI 兼容服务时才需要联网，后者会按你的配置把对话发送到对应地址。

## ✨ 核心特性

- 💬 **本地对话**：流式输出、思考过程可视化、随时停止、消息编辑/重发/删除、会话派生；会话内全文搜索（`⌘/Ctrl+F` 在正文与思考中定位并跳转）；Markdown 渲染与代码高亮开箱即用。
- 📦 **模型管理**：扫描导入本地 GGUF / MLX 模型，统一纳管 Ollama、LM Studio、llama.cpp 与自定义 OpenAI 兼容服务；在线搜索模型目录、下载并校验完整性。
- 📎 **附件与本地检索**：粘贴图片、拖入文件或文件夹，基于本地内容进行 RAG 检索，让模型读懂你的资料。
- 🔧 **多运行时引擎**：内置 llama.cpp、MLX、MLX-VLM、mistral.rs、ONNX 等运行时，自动做硬件探测与最优引擎选择。
- 🌐 **网络与换源**：统一管理 GitHub 加速、Git 代理、Homebrew 与开发语言镜像，支持网关测速优选与一键回滚。
- 🩺 **可观测与排障**：服务健康结论、脱敏请求记录、日志与自检报告，出问题能快速定位。
- ⌨️ **终端 CLI**：`foru run` 直接对话、`foru serve` 起 API 服务、`foru launch <agent>` 把主流 AI Agent 指向本机模型——对齐 `ollama run / serve / launch` 的心智模型。
- 🔌 **Agent 网关**：为 Codex、Claude Code、Gemini CLI 等 12+ Agent 提供 Responses / Anthropic / Gemini 协议转换，本地模型也能驱动 Agent 循环。
- 🧠 **本地工作区智能体**：按会话授权项目目录，模型可自行浏览、搜索、编辑真实文件；带工具审批、自动备份与撤销、工作区检查点时间线（整盘回退）、任务计划、自动诊断和提交前检查。

## 📸 界面预览

> 应用内含对话、模型库、运行时中心、网络换源、诊断中心与偏好设置等视图，均围绕「数据留在本地」设计。

<!-- 若有截图，建议放到 docs/screenshots/ 后取消下方注释：
![ForU 主界面](docs/screenshots/main.png)
-->

## 🚀 快速开始

### 安装

从 [Releases](https://github.com/chonger77/foru/releases) 下载对应平台安装包即可。首次启动会引导你完成最小配置（选择模型来源与推理引擎）。

### 从源码构建

前置环境：

- Node.js `20.19+` 或 `22.12+`
- [pnpm](https://pnpm.io)
- Rust `1.90+`
- macOS 下需安装 Xcode Command Line Tools

```bash
git clone https://github.com/chonger77/foru.git
cd foru
pnpm install
pnpm tauri dev          # 启动完整桌面开发环境（桌面窗口；dev 不拷贝引擎资源，运行时直接读 src-tauri/resources）
```

前端单独开发（无 Tauri 原生能力，不能替代桌面应用）：

```bash
pnpm dev
```

## 🧰 命令行工具（CLI）

打包后的应用内含 `foru` 命令行二进制，安装到 PATH 后即可使用：

```bash
bash scripts/install-cli.sh          # 默认安装到 ~/.local/bin
export PATH="$HOME/.local/bin:$PATH"
foru help
```

### 终端直接跑模型（ollama run 风格）

```bash
foru run 1                           # 用第 1 个模型进入终端对话
foru run local:qwen3:8b              # 按模型 ID 指定
foru run                             # 弹出选择菜单 / 沿用当前模型
foru run --no-think                  # 不显示思考过程
```

进入对话后支持流式输出、多轮上下文与行编辑（方向键、`Ctrl+A/E/U/K/W`），`Ctrl+D` 或 `/bye` 退出但服务保持常驻。常用斜杠命令：`/help`、`/models`、`/use <模型>`、`/think on|off`、`/status`、`/unload`、`/stop`、`/clear`。

### 启动 OpenAI 兼容 API 服务

```bash
foru models                          # 列出本机模型
foru use 1                           # 选择模型（序号 / 模型 ID / .gguf 路径）
foru serve                           # 用设置页的端口/Key 启动，Ctrl+C 停止
foru serve --model 1 --port 13300    # 一步完成选模型 + 启动服务
foru status                          # 查看服务实际加载的模型
foru unload                          # 仅卸载模型，保留服务
foru stop                            # 停止服务并卸载模型
```

服务只监听 `127.0.0.1`，兼容以下端点：

| 端点 | 协议 |
| --- | --- |
| `/v1/chat/completions` | OpenAI Chat Completions |
| `/v1/models` | OpenAI 模型列表 |
| `/v1/messages` | Anthropic Messages |
| `/v1/responses` | OpenAI Responses |
| `/v1beta/models/{m}:generateContent` | Gemini generateContent |
| `/health` | 健康检查（含模型加载进度） |
| `/foru/use`、`/foru/ready`、`/foru/unload`、`/foru/stop` | ForU 控制端点（需 Bearer Key） |

### 一键启动 AI Agent

```bash
foru agents                                     # 查看支持的 Agent
foru launch codex                               # 选择模型后启动 Codex
foru launch claude --model 1                    # 指定模型启动 Claude Code
foru launch opencode --config-only              # 只写配置不启动
foru launch hermes -- --tui                     # 透传参数给 Agent
```

`foru launch` 会自动读取端口/Key、写入 Agent 的 provider 配置、按需拉起服务并等待模型加载完成后再启动 Agent。

| Agent | 接入方式 | Agent | 接入方式 |
| --- | --- | --- | --- |
| OpenAI Codex CLI | Responses 网关 | Claude Code | Anthropic 网关 |
| Gemini CLI | Gemini 网关 | Qwen Code | 原生直连 |
| OpenCode | 原生直连 | MiMo Code | 原生直连 |
| Kimi / Grok / Pi | 原生直连 | Muse Code | Responses 网关 |
| Hermes Agent | 原生直连 | Goose | 原生直连 |

> ✅ Agent 循环不再依赖模型原生 tool calling：应用内置了文本工具协议，任何能遵循指令、上下文 ≥ 32K 的本地模型都能驱动完整工具链。原生 tool calling 模型仍走原生路径，无需改动。

## 🧠 本地工作区智能体（Agent Mode）

桌面端不只是「把代码贴进对话框」：在右栏 **智能体与工作区** 里为当前会话选择一个项目文件夹后，模型可以直接读取真实文件、多轮调用工具完成任务。

### 使用流程

1. **选择工作区**：每个会话独立授权目录；智能体只能访问该目录内的文件，符号链接越界会被拒绝。首次使用可一键生成 `AGENTS.md` 规则模板，项目约定会自动注入模型。
2. **选权限档位**：`只读` 只能浏览/搜索；`可改写` 允许新建和修改文件（覆盖前自动备份）；`可执行` 额外允许运行构建、测试等命令。输入框的「模式」胶囊可快速切换 问询 / 编辑 / 全自动。
3. **下发任务**：直接描述需求，或在正文里输入 `@路径` 点名文件（支持 `@src/a.ts:10-25` 行号片段、`@git:diff`、`@git:status`）。模型会先列计划、读代码、最小改动，再自行验证。定位代码时除全文搜索外，还可用**符号引用查找**（按词边界精确找全某函数/变量的所有调用点，区分定义与调用），改签名、重命名前不会漏改。
4. **审批与回滚**：未开启自动批准时，写盘与命令执行会弹出确认（`允许` / `本会话允许 20 次` / `拒绝`）。「本会话允许」发放的是 20 次额度而非永久授权，用完会重新询问。每轮改动可按文件撤销，撤销使用操作前的本机备份，不依赖模型记忆。更彻底的是**工作区检查点时间线**：每个含写操作的回合开始前自动对整个工作区文本快照一次，在右栏「检查点时间线」可一键回退到任意回合之前——这覆盖 shell 命令、MCP 工具等拿不到单文件备份的写入，也不要求仓库是 Git 项目。快照存本机、每会话最多保留 12 个，可在设置里关闭。时间线里的「对比」可任选两个检查点（或检查点与「当前工作区」），用统一 / 并排视图逐行审阅改动，字符级高亮真正变化的片段；整个对比不依赖 Git。智能体读过的文件会记下指纹，写入前若发现你用编辑器改过它，会拒绝覆盖并要求重新读取。跨会话有用的约定与决策会由智能体写入 `.foru/MEMORY.md`，每轮自动注入；右栏「项目记忆」可直接查看、添加与删除。
5. **验证与提交**：写操作后自动运行项目诊断（tsc / cargo / eslint），新增错误会注入下一轮让模型修复；「提交前检查」可逐 hunk 审阅、运行测试、暂存与提交 Git 改动。

### 内置工具（由模型自动选择）

- **定位与阅读**：`list_files`、`code_index`（符号大纲与定义）、`find_references`（按词边界精确找引用）、`read_file`、`read_many_files`（一次最多读 16 个文件，省去多轮推理）、`git_status` / `git_diff` / `git_log`。
- **改写与结构调整**：`edit_file`（多处替换）、`apply_patch`（跨文件事务化补丁）、`write_file`、`delete_file`，以及 `move_file` / `copy_file` / `make_dir`（移动、复制、建目录；覆盖前自动备份）。
- **验证与规划**：`run_command`（构建/测试）、`update_plan`（步骤清单）、`delegate_task`（把大范围只读调查交给子智能体）。
- **联网**（开启搜索时）：`web_search` 取摘要，`web_fetch` 读网页正文；后者拒绝内网地址、localhost 与非 http 协议。
- **防空谈与防空转**：用户要求「帮我改 / 修 / 建 / 跑」而模型只给操作建议时，自动补一条执行要求再给一轮；连续重复同一只读检索会先提示换策略，仍不收敛则强制收尾。

### 内置工具调用（无需外部端点）

设置 → 智能体 → **内置工具调用**（默认开启）决定没有原生 tool calling 的模型如何调用工具：

- 开启时，应用把当前权限下的工具目录写进 system，要求模型输出 `<tool_call>{"name":"read_file","arguments":{"path":"src/a.ts"}}</tool_call>`。应用在本地解析成与原生 `tool_calls` 完全相同的结构，复用同一套白名单、审批、备份、自动诊断、结果回灌与工具卡片。
- 工具结果以 `<tool_results>` 用户消息回灌，不使用后端可能不支持的 `role=tool`；历史会话也按同一口径重建，避免严格后端报 400。
- 模型幻觉工具名、漏填必填参数或只说不做时，错误信息与「立即执行」提示会回灌给模型自我纠正；不会静默执行未知工具。
- 关闭时恢复旧行为：没有原生工具能力的模型只能看工作区清单，不能改文件。支持原生 tool calling 的模型不受该开关影响。

这意味着不需要任何 API Key 或第三方端点：先用应用内置 llama.cpp 下载一个 ≥ 32K 上下文的 GGUF（如 Qwen2.5 7B），打开智能体就能直接读写、诊断、修复代码。

### MCP 第三方工具（stdio）

设置 → 智能体 → **MCP 工具** 里添加本机 stdio 工具服务（名称 + 启动命令 + 参数），保存后立即握手并拉取工具清单。工具以 `mcp__服务器__工具` 的名字与内置工具一起出现；只读性优先取服务端 `readOnlyHint`，否则按保守规则推断，写能力调用会弹窗确认。配置保存在 `~/.foru/mcp_servers.json`，只有用户能增删服务器，模型无法自行接入。连接失败不阻塞应用启动，可在面板里点「重新连接」重试；单次调用有 60 秒超时与 24K 字输出上限。

已用真实第三方服务验证握手、工具发现与实际调用：`FORU_SMOKE_MCP_COMMAND=npx FORU_SMOKE_MCP_ARGS='-y @modelcontextprotocol/server-filesystem /tmp' cargo test --lib smoke_real_mcp_server_if_configured -- --nocapture`。

### 工具链实测

`./scripts/smoke-toolchain.sh --network` 会一次性验证：原生 tool calling 的两轮回灌、真实网页 `web_fetch` 抓取与 SSRF 拒绝、跨文件 `apply_patch` → 结构化诊断注入 → 修复 → 诊断清零。默认使用脚本化模型，无需 API Key；设置 `FORU_SMOKE_BASE_URL` / `FORU_SMOKE_API_KEY` / `FORU_SMOKE_MODEL` 后，同一命令会用真实模型验证原生工具调用（需支持 tool calling）。

### 安全边界

- 工作区路径由用户显式选择，模型给出的路径必须是工作区内的相对路径；绝对路径、`..` 与符号链接越界会被拒绝。
- 覆盖或修改文件前自动备份到本机数据目录；命令执行受权限档位、危险命令拦截与超时限制约束。
- 工具轮次有上限；触顶后可用「继续执行」带着当前上下文接着做，不必重新描述需求。子智能体可选另一个本地模型承担调查任务。
- 内置**循环空转防护**：若检测到连续多轮用完全相同的参数做同样的检索，会先提示模型换策略，仍不收敛则强制它基于已有信息收尾，避免本地小模型卡在重复调用里空耗轮次。

> 💡 本地模型的指令遵循与上下文长度决定编码体验：建议 ≥ 32K 上下文（Qwen2.5 7B/14B 等）；有原生 tool calling 会自动走原生路径，没有则由内置文本协议接管。复杂仓库任务优先 `可改写` + 手动审批，稳定后再切 `全自动`。

## 🏗️ 技术栈

| 层 | 技术 |
| --- | --- |
| 桌面壳 | Tauri 2（Rust） |
| 前端 | React 19 + TypeScript + Vite 7 |
| 样式 | Tailwind CSS 4 + 自定义设计令牌 |
| 状态管理 | Zustand |
| 后端 | Rust（axum、rusqlite、tokio、reqwest） |
| 数据 | SQLite（会话、消息、配置与请求记录均存本机） |

## 📁 目录结构

```text
src/                       前端 React 源码
  components/chat/         对话、消息、输入框
  components/layout/       侧栏、顶栏、检查器
  components/ui/           通用基础组件与图标
  views/                   模型库、诊断、设置、运行时、换源等视图
  stores/                  前端全局状态（Zustand）
  lib/                     类型、IPC 封装、工具函数
src-tauri/                 Tauri + Rust 后端
  src/commands/            暴露给前端的 Tauri 命令
  src/engine/              模型引擎、服务与请求适配
  src/infra/               数据库、附件、下载等基础设施
  src/api_server/          OpenAI 兼容网关与协议转换
  src/cli/                 foru 命令行实现
scripts/                   开发、打包、发布辅助脚本
```

## 🛠️ 开发与构建

| 命令 | 用途 |
| --- | --- |
| `pnpm install` | 安装前端依赖 |
| `pnpm tauri dev` | 启动完整桌面开发环境（桌面窗口；dev 不拷贝引擎资源，运行时直接读 src-tauri/resources） |
| `pnpm dev` | 仅启动前端 Vite |
| `pnpm lint` | 前端 ESLint 检查 |
| `pnpm exec vitest run` | 前端单元测试 |
| `pnpm build` | TypeScript 检查并构建 `dist/` |
| `cargo check --manifest-path src-tauri/Cargo.toml` | Rust 静态检查 |
| `cargo test --manifest-path src-tauri/Cargo.toml` | Rust 测试 |
| `pnpm build:app` | 构建 macOS 安装包（`.app` 与 `.dmg`） |

### 清理可再生的构建产物

以下路径全部是构建或下载产物（均已被 `.gitignore` 忽略），删除后可由对应命令重新生成，**不要**把它们提交进仓库：

| 路径 | 大小量级 | 重新生成方式 |
| --- | --- | --- |
| `src-tauri/target/` | 数 GB（`tauri dev` 的 debug 缓存） | `pnpm tauri dev` / `cargo` 自动重建 |
| `~/.foru/build-target/` | 数 GB（`package.sh` 的 release 缓存，项目目录之外） | `pnpm build:app` 自动重建 |
| `release/` | 约 1.3G（打包出的 `.app` 与 `.dmg`） | `pnpm build:app` |
| `dist/` | 前端构建输出 | `pnpm build` |
| `src-tauri/gen/schemas/` | Tauri 能力与 ACL Schema | `pnpm tauri dev` / `cargo` 自动重建 |

```bash
rm -rf src-tauri/target "$HOME/.foru/build-target" release dist src-tauri/gen/schemas
```

> ⚠️ `src-tauri/resources/engine/` 里的 `llama/`、`mlx/` 也未进 Git，但由 `scripts/prepare-engines.sh` 下载/重建（需联网，MLX 还需 `uv`），删之前请确认愿意重新下载；`resources/engine/onnx/onnx_bridge.py` 是源码，**不可删**。`~/.foru/models/` 与 `~/.foru/runtime/` 是用户模型与运行时数据，**不可删**。

## 🖥️ 支持的平台

| 平台 | 状态 |
| --- | --- |
| macOS (Apple Silicon / Intel) | ✅ 主要开发与打包平台 |
| Windows | ⚠️ 源码可构建，未做完整打包验证 |
| Linux | ⚠️ 源码可构建，未做完整打包验证 |

## 🤝 贡献

欢迎通过 Issue 反馈问题、提交功能建议或 Pull Request 改进代码。提交前请确保：

1. `pnpm lint` 与 `pnpm build` 通过；
2. `cargo check --manifest-path src-tauri/Cargo.toml` 通过；
3. 新增功能附上简要说明与必要的测试。

## 📄 许可证

本项目基于 [MIT License](LICENSE) 开源。

---

<div align="center">

Made with ❤️ for local AI enthusiasts · [English version](README_EN.md)

</div>

### 长会话可靠性（本次强化）

- **推理槽位与工具执行解耦**：本地引擎仍是单推理槽位，但只在真正调用模型时占用；跑测试、网络检索、子智能体调查期间释放，别的会话可继续推理，不再被一个慢任务堵死。
- **历史工具输出保真**：跨轮回灌时 `stdout` / `stderr` / `diff` 保留头尾并折叠中段，编译错误与测试失败栈不会再被裁掉；字段上限放宽到 2400 字。
- **结构化上下文摘要**：压缩摘要改为「目标 / 关键事实 / 已改动 / 已验证 / 未决 / 关键路径」六节，保留具体路径与错误文本；后台自动压缩不抢用户消息的推理槽位。
- **可续跑的 Agent**：工具轮次耗尽或手动停止时，即使正文为空，工具轨迹也会落库；点「继续执行」会从已有结果续跑，不重复读文件/跑命令。
- **记忆按需注入**：`.foru/MEMORY.md` 按当前任务相关性筛选后注入，不再每轮全量塞 40 条；写入时自动把 `.foru/` 加入工作区的 `.git/info/exclude`，不污染仓库共享的 `.gitignore`。
- **数据库维护**：会话列表支持分页（不再写死 300 条）；`db_vacuum` 可回收删除与历史累积留下的空间。
