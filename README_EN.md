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

- 💬 **Local chat**: streaming output, visualized reasoning, stop generation, message edit/retry/delete, conversation forking; in-conversation full-text search (`⌘/Ctrl+F` across replies and reasoning with jump-to-hit); Markdown rendering and code highlighting out of the box.
- 📦 **Model management**: scan and import local GGUF / MLX models, manage Ollama, LM Studio, llama.cpp and custom OpenAI-compatible services; search online model catalogs, download with integrity checks.
- 📎 **Attachments & local retrieval**: paste images, drop files or folders, and run RAG over your local content so the model can read your material.
- 🔧 **Multiple runtimes**: built-in llama.cpp, MLX, MLX-VLM, mistral.rs, ONNX and more, with automatic hardware probing and engine selection.
- 🌐 **Network & mirrors**: unified management of GitHub acceleration, Git proxies, Homebrew and language package mirrors, with gateway speed testing and one-click rollback.
- 🩺 **Observability**: service health conclusions, redacted request traces, logs and self-check reports for fast troubleshooting.
- ⌨️ **Terminal CLI**: `foru run` for chat, `foru serve` for an API server, `foru launch <agent>` to point popular AI agents at your local models — following the `ollama run / serve / launch` mental model.
- 🔌 **Agent gateway**: Responses / Anthropic / Gemini protocol bridging for 12+ agents (Codex, Claude Code, Gemini CLI, …), so local models can drive agent loops.
- 🧠 **Local workspace agent**: authorize a project folder per session; the model browses, searches and edits real files with tool approvals, automatic backups and undo, a workspace checkpoint timeline (whole-workspace rewind), task plans, diagnostics and pre-commit checks.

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

> ✅ Agent loops no longer require native function calling: the app ships a built-in text tool protocol, so any instruction-following local model with ≥ 32K context can drive the full toolchain. Models with native tool calling still use the native path automatically.

## 🧠 Local workspace agent (Agent Mode)

The desktop app is more than "paste code into a chat". In the right panel, choose a project folder for the current session and the model can read real files and call tools across multiple rounds to finish a task.

### Workflow

1. **Pick a workspace**: authorization is per session; the agent can only access files inside that directory (symlink escapes are rejected). Generate a starter `AGENTS.md` with one click — project rules are injected into the model automatically.
2. **Choose a permission tier**: `Read` allows browsing/searching only; `Edit` allows creating and modifying files (with backups before overwrite); `Full` additionally allows build/test commands. The mode chip next to the composer switches between Ask / Edit / Auto instantly.
3. **Give the task**: describe what you want, or name files with `@path` (line ranges such as `@src/a.ts:10-25`, plus `@git:diff` and `@git:status`). The model plans first, reads the code, makes minimal edits and verifies its work. Besides full-text search, it can use **symbol reference lookup** to find every call site of a function/variable with exact word boundaries (definitions vs. references) — so signature changes and renames never miss a spot.
4. **Approve and roll back**: with auto-approve off, writes and commands prompt for confirmation (`Allow` / `Allow 20 times this session` / `Deny`). "Allow for session" grants a budget of 20 operations rather than permanent authorization; you'll be asked again once it runs out. Each round can be undone per file from the pre-change backup — no reliance on model memory. For a full reset, the **workspace checkpoint timeline** snapshots the whole workspace before the first write in each turn. Use "Checkpoint timeline" in the right panel to roll the entire workspace back to any earlier turn — this also covers shell and MCP writes that have no per-file backup, and needs no Git repository. Snapshots stay on your machine (12 per session max) and can be disabled in settings. The timeline's "Compare" button diffs any two checkpoints (or a checkpoint against the current workspace) in unified or side-by-side view, with character-level highlighting of the changed fragment — no Git required. Files the agent has read are fingerprinted: if you edit one in your editor, the next write is rejected until the agent re-reads it, so your changes are never silently overwritten. Long-lived conventions and decisions are saved to `.foru/MEMORY.md`, injected into every later session, and manageable from the Project Memory panel.
5. **Verify and commit**: diagnostics (tsc / cargo / eslint) run after writes; new errors are fed into the next round for repair. The pre-commit panel supports hunk-by-hunk review, tests, staging and committing.

### Built-in tools (chosen by the model)

- **Locate and read**: `list_files`, `code_index` (symbol outline and definitions), `find_references` (exact word-boundary references), `read_file`, `read_many_files` (up to 16 files in one round), `git_status` / `git_diff` / `git_log`.
- **Edit and restructure**: `edit_file` (batched replacements), `apply_patch` (transactional multi-file patches), `write_file`, `delete_file`, plus `move_file` / `copy_file` / `make_dir` — all with backups before overwriting.
- **Verify and plan**: `run_command` (build/test), `update_plan` (checklist), `delegate_task` (read-only investigation in a sub-agent).
- **Web** (when search is enabled): `web_search` for summaries and `web_fetch` for page text; the latter rejects internal networks, localhost and non-http protocols.
- **No idle talk, no loops**: if the user asks the agent to fix/build/run something but it only prints instructions, it gets one explicit nudge to use tools. Repeated identical read-only searches first trigger a change-of-strategy hint, then a forced wrap-up.

### Built-in tool calling (no external endpoint)

Settings → Agent → **Built-in tool calling** (on by default) controls how models without native tool calling invoke tools:

- When enabled, the app writes the tool directory for the current permission tier into the system prompt and asks the model to emit `<tool_call>{"name":"read_file","arguments":{"path":"src/a.ts"}}</tool_call>`. The app parses it locally into the same structure as native `tool_calls`, reusing the same allowlist, approvals, backups, diagnostics, result feedback and tool cards.
- Results are fed back as `<tool_results>` user messages instead of `role=tool`, which many local backends reject. Stored conversations are rebuilt the same way, avoiding 400s from strict backends.
- Hallucinated tool names, missing required arguments and "advice only" answers are fed back for self-correction; unknown tools are never executed silently.
- Turn it off for the previous behavior: without native support, a model can only browse the workspace manifest, not edit files. Models with native tool calling are unaffected.

No API key or third-party endpoint is needed: download a ≥ 32K GGUF (for example Qwen2.5 7B) with the bundled llama.cpp runtime, enable Agent Mode, and the model can read, diagnose and repair code directly.

### Third-party MCP tools (stdio)

Settings → Agent → **MCP tools** lets you add local stdio tool servers (name + launch command + arguments). Saving immediately handshakes and refreshes the tool list. Tools appear alongside built-ins as `mcp__server__tool`. Read-only status comes from the server's `readOnlyHint` when available, otherwise from a conservative heuristic; calls with side effects require confirmation. Configuration lives in `~/.foru/mcp_servers.json` and only you can add or remove servers. A failed connection never blocks app startup — use "Reconnect" in the panel. Each call is limited to 60 seconds and 24K characters of output.

Verified against a real third-party server for handshake, tool discovery and an actual call: `FORU_SMOKE_MCP_COMMAND=npx FORU_SMOKE_MCP_ARGS='-y @modelcontextprotocol/server-filesystem /tmp' cargo test --lib smoke_real_mcp_server_if_configured -- --nocapture`.

### Toolchain smoke test

`./scripts/smoke-toolchain.sh --network` verifies the full chain in one run: a two-round native tool-calling round trip, live `web_fetch` plus SSRF rejection, and a cross-file `apply_patch` → structured diagnostics → repair → clean-diagnostics loop. It uses a scripted model by default (no API key needed). Set `FORU_SMOKE_BASE_URL` / `FORU_SMOKE_API_KEY` / `FORU_SMOKE_MODEL` to run the same check against a real model with native tool calling.

### Safety boundaries

- The workspace root is chosen explicitly by you. Model-supplied paths must be relative to it; absolute paths, `..` and symlink escapes are rejected.
- Files are backed up to local app data before modification; command execution is limited by permission tier, dangerous-command filtering and timeouts.
- Tool rounds are capped. Use "Continue" to carry the current context forward instead of restating the task; a sub-agent can run investigation on a second local model.
- Built-in **loop-stall guard**: if the agent keeps making identical read-only calls with identical arguments, it is first nudged to change strategy; if that fails, it is forced to wrap up from the information already gathered — so small local models cannot burn rounds stuck in repetition.

> 💡 Instruction following and context size determine coding quality: prefer ≥ 32K context (Qwen2.5 7B/14B, etc.). Native tool calling is used automatically when available; otherwise the built-in text protocol takes over. For complex repositories, start with `Edit` plus manual approvals, then switch to `Auto` once tool calls prove stable.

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

| Command                                            | Purpose                                   |
| -------------------------------------------------- | ----------------------------------------- |
| `pnpm install`                                     | Install frontend dependencies             |
| `pnpm tauri dev`                                   | Start the full desktop dev environment    |
| `pnpm dev`                                         | Frontend Vite only                        |
| `pnpm lint`                                        | ESLint check                              |
| `pnpm exec vitest run`                             | Frontend unit tests                       |
| `pnpm build`                                       | Type-check and build `dist/`              |
| `cargo check --manifest-path src-tauri/Cargo.toml` | Rust static check                         |
| `cargo test --manifest-path src-tauri/Cargo.toml`  | Rust tests                                |
| `pnpm build:app`                                   | Build macOS installer (`.app` and `.dmg`) |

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

### Long-session reliability (recently hardened)

- **Inference slot decoupled from tool execution**: the local engine still serves one inference at a time, but the slot is held only during actual model calls — shell commands, network fetches and sub-agent investigations release it, so other sessions keep running.
- **Faithful tool-output history**: `stdout` / `stderr` / `diff` keep both head and tail when replayed into later turns, so compiler errors and test failures are no longer clipped away; field budget raised to 2400 chars.
- **Structured context summary**: compression now emits six sections (goal / facts / changed / verified / open / key paths), preserving concrete paths and error text; background compression never steals the inference slot from a user message.
- **Resumable agents**: tool traces are persisted even when a turn is cancelled with empty text; "Continue" resumes from existing results instead of re-reading files or re-running commands.
- **Relevant memory injection**: `.foru/MEMORY.md` is filtered by relevance to the current task instead of injecting all 40 entries every turn; writing it also adds `.foru/` to the workspace's `.git/info/exclude` without touching the shared `.gitignore`.
- **Database maintenance**: session listing supports pagination (no more hard-coded 300 cap); `db_vacuum` reclaims space from deletes and accumulated history.
