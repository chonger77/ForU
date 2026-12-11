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

- 💬 **本地对话**：流式输出、思考过程可视化、随时停止、消息编辑/重发/删除、会话派生；Markdown 渲染与代码高亮开箱即用。
- 📦 **模型管理**：扫描导入本地 GGUF / MLX 模型，统一纳管 Ollama、LM Studio、llama.cpp 与自定义 OpenAI 兼容服务；在线搜索模型目录、下载并校验完整性。
- 📎 **附件与本地检索**：粘贴图片、拖入文件或文件夹，基于本地内容进行 RAG 检索，让模型读懂你的资料。
- 🔧 **多运行时引擎**：内置 llama.cpp、MLX、MLX-VLM、mistral.rs、ONNX 等运行时，自动做硬件探测与最优引擎选择。
- 🌐 **网络与换源**：统一管理 GitHub 加速、Git 代理、Homebrew 与开发语言镜像，支持网关测速优选与一键回滚。
- 🩺 **可观测与排障**：服务健康结论、脱敏请求记录、日志与自检报告，出问题能快速定位。
- ⌨️ **终端 CLI**：`foru run` 直接对话、`foru serve` 起 API 服务、`foru launch <agent>` 把主流 AI Agent 指向本机模型——对齐 `ollama run / serve / launch` 的心智模型。
- 🔌 **Agent 网关**：为 Codex、Claude Code、Gemini CLI 等 12+ Agent 提供 Responses / Anthropic / Gemini 协议转换，本地模型也能驱动 Agent 循环。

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
pnpm tauri dev          # 启动完整桌面开发环境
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

> ⚠️ Agent 循环依赖模型的**工具调用（function calling）能力**。请优先选择支持原生 tool calling、上下文 ≥ 32K 的本地模型。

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
| `pnpm tauri dev` | 启动完整桌面开发环境 |
| `pnpm dev` | 仅启动前端 Vite |
| `pnpm lint` | 前端 ESLint 检查 |
| `pnpm exec vitest run` | 前端单元测试 |
| `pnpm build` | TypeScript 检查并构建 `dist/` |
| `cargo check --manifest-path src-tauri/Cargo.toml` | Rust 静态检查 |
| `cargo test --manifest-path src-tauri/Cargo.toml` | Rust 测试 |
| `pnpm build:app` | 构建 macOS 安装包（`.app` 与 `.dmg`） |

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
