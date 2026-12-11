<div align="center">

<img src="src-tauri/icons/icon.png" alt="ForU" width="96" />

# ForU

**Your local LLM desktop workspace — terminal and API in one**

[![Version](https://img.shields.io/badge/version-1.0.0-blue.svg)](https://github.com/chonger77/foru/releases)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey.svg)](#supported-platforms)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Tauri](https://img.shields.io/badge/Tauri-2.x-orange.svg?logo=tauri)](https://tauri.app)
[![React](https://img.shields.io/badge/React-19-61dafb.svg?logo=react)](https://react.dev)

[简体中文](README.md) | English

</div>

---

ForU is a **local LLM desktop workspace** for individuals and small teams: manage local models, hold streaming conversations, retrieve over your attachments, connect external services, and expose the same engine as an OpenAI-compatible API and a terminal CLI — all in one place. With local inference, **your conversations, attachments, and session data never leave your machine**.

> 🔒 **Privacy first**: when using a local inference service, chat content is never uploaded to the cloud. Network access is only needed when you actively search/download models, prepare a runtime, or configure a remote OpenAI-compatible service — in the last case, conversations are sent to that address per your configuration.

## ✨ Features

- 💬 **Local chat**: streaming output, visualized reasoning, stop generation, message edit/retry/delete, conversation forking; Markdown rendering and code highlighting out of the box.
- 📦 **Model management**: scan and import local GGUF / MLX models, manage Ollama, LM Studio, llama.cpp and custom OpenAI-compatible services; search online model catalogs, download with integrity checks.
- 📎 **Attachments & local retrieval**: paste images, drop files or folders, and run RAG over your local content so the model can read your material.
- 🔧 **Multiple runtimes**: built-in llama.cpp, MLX, MLX-VLM, mistral.rs, ONNX and more, with automatic hardware probing and engine selection.
- 🌐 **Network & mirrors**: unified management of GitHub acceleration, Git proxies, Homebrew and language package mirrors, with gateway speed testing and one-click rollback.
- 🩺 **Observability**: service health conclusions, redacted request traces, logs and self-check reports for fast troubleshooting.
- ⌨️ **Terminal CLI**: `foru run` for chat, `foru serve` for an API server, `foru launch <agent>` to point popular AI agents at your local models — following the `ollama run / serve / launch` mental model.
- 🔌 **Agent gateway**: Responses / Anthropic / Gemini protocol bridging for 12+ agents (Codex, Claude Code, Gemini CLI, …), so local models can drive agent loops.

## 📸 Screenshots

> The app ships views for chat, model library, runtime center, network & mirrors, diagnostics and preferences — all designed around keeping data local.

<!-- To add screenshots, place them in docs/screenshots/ and uncomment below:
![ForU main window](docs/screenshots/main.png)
-->

## 🚀 Quick start

### Install

Download the installer for your platform from [Releases](https://github.com/chonger77/foru/releases). The first launch walks you through a minimal setup (choose a model source and inference engine).

### Build from source

Prerequisites:

- Node.js `20.19+` or `22.12+`
- [pnpm](https://pnpm.io)
- Rust `1.90+`
- Xcode Command Line Tools on macOS

```bash
git clone https://github.com/chonger77/foru.git
cd foru
pnpm install
pnpm tauri dev          # start the full desktop dev environment
```

Frontend-only development (no Tauri native capabilities; not a replacement for the desktop app):

```bash
pnpm dev
```

## 🧰 Command-line tool (CLI)

The packaged app includes the `foru` binary. Install it on your PATH:

```bash
bash scripts/install-cli.sh          # installs to ~/.local/bin by default
export PATH="$HOME/.local/bin:$PATH"
foru help
```

### Chat in the terminal (ollama run style)

```bash
foru run 1                           # enter chat with model #1
foru run local:qwen3:8b              # specify by model ID
foru run                             # pick from a menu / reuse current model
foru run --no-think                  # hide reasoning output
```

In-chat: streaming output, multi-turn context and line editing (arrow keys, `Ctrl+A/E/U/K/W`). `Ctrl+D` or `/bye` exits while the service stays resident. Common slash commands: `/help`, `/models`, `/use <model>`, `/think on|off`, `/status`, `/unload`, `/stop`, `/clear`.

### Start an OpenAI-compatible API service

```bash
foru models                          # list local models
foru use 1                           # select a model (index / ID / .gguf path)
foru serve                           # start with settings port/key; Ctrl+C to stop
foru serve --model 1 --port 13300    # select + start in one step
foru status                          # show the actually loaded model
foru unload                          # unload the model, keep the service
foru stop                            # stop the service and unload
```

The service listens on `127.0.0.1` only and supports:

| Endpoint | Protocol |
| --- | --- |
| `/v1/chat/completions` | OpenAI Chat Completions |
| `/v1/models` | OpenAI model list |
| `/v1/messages` | Anthropic Messages |
| `/v1/responses` | OpenAI Responses |
| `/v1beta/models/{m}:generateContent` | Gemini generateContent |
| `/health` | Health check (with model loading progress) |
| `/foru/use`, `/foru/ready`, `/foru/unload`, `/foru/stop` | ForU control endpoints (Bearer key required) |

### Launch an AI agent in one command

```bash
foru agents                                     # list supported agents
foru launch codex                               # pick a model, then launch Codex
foru launch claude --model 1                    # launch Claude Code with a model
foru launch opencode --config-only              # write config only
foru launch hermes -- --tui                     # forward args to the agent
```

`foru launch` reads the port/key, writes the agent's provider config, starts the service if needed, waits for the model to load, and then launches the agent.

| Agent | Integration | Agent | Integration |
| --- | --- | --- | --- |
| OpenAI Codex CLI | Responses gateway | Claude Code | Anthropic gateway |
| Gemini CLI | Gemini gateway | Qwen Code | Native |
| OpenCode | Native | MiMo Code | Native |
| Kimi / Grok / Pi | Native | Muse Code | Responses gateway |
| Hermes Agent | Native | Goose | Native |

> ⚠️ Agent loops depend on the model's **function-calling** ability. Prefer local models with native tool calling and a context window of at least 32K.

## 🏗️ Tech stack

| Layer | Technology |
| --- | --- |
| Desktop shell | Tauri 2 (Rust) |
| Frontend | React 19 + TypeScript + Vite 7 |
| Styling | Tailwind CSS 4 + custom design tokens |
| State | Zustand |
| Backend | Rust (axum, rusqlite, tokio, reqwest) |
| Data | SQLite (sessions, messages, settings and request traces all stored locally) |

## 📁 Project structure

```text
src/                       Frontend React source
  components/chat/         chat, messages, composer
  components/layout/       sidebar, headers, inspector
  components/ui/           shared UI primitives and icons
  views/                   models, diagnostics, settings, runtimes, mirrors
  stores/                  global state (Zustand)
  lib/                     types, IPC wrappers, utilities
src-tauri/                 Tauri + Rust backend
  src/commands/            Tauri commands exposed to the frontend
  src/engine/              model engines, services, request adapters
  src/infra/               database, attachments, downloads, etc.
  src/api_server/          OpenAI-compatible gateway and protocol bridging
  src/cli/                 foru CLI implementation
scripts/                   dev, packaging and release helpers
```

## 🛠️ Development & build

| Command | Purpose |
| --- | --- |
| `pnpm install` | Install frontend dependencies |
| `pnpm tauri dev` | Start the full desktop dev environment |
| `pnpm dev` | Frontend Vite only |
| `pnpm lint` | ESLint check |
| `pnpm exec vitest run` | Frontend unit tests |
| `pnpm build` | Type-check and build `dist/` |
| `cargo check --manifest-path src-tauri/Cargo.toml` | Rust static check |
| `cargo test --manifest-path src-tauri/Cargo.toml` | Rust tests |
| `pnpm build:app` | Build macOS installer (`.app` and `.dmg`) |

## 🖥️ Supported platforms

| Platform | Status |
| --- | --- |
| macOS (Apple Silicon / Intel) | ✅ Primary development and packaging platform |
| Windows | ⚠️ Source builds; full packaging not verified |
| Linux | ⚠️ Source builds; full packaging not verified |

## 🤝 Contributing

Issues, feature suggestions and pull requests are all welcome. Before submitting, please ensure:

1. `pnpm lint` and `pnpm build` pass;
2. `cargo check --manifest-path src-tauri/Cargo.toml` passes;
3. New features include a brief description and necessary tests.

## 📄 License

This project is open source under the [MIT License](LICENSE).

---

<div align="center">

Made with ❤️ for local AI enthusiasts · [简体中文版](README.md)

</div>
