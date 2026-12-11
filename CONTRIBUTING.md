# Contributing to ForU

Thank you for considering a contribution to ForU — a privacy-first local LLM desktop workspace.

## How to contribute

1. Fork the repository and create a branch from `main`.
2. For a bug, open an Issue first (or use the Bug Report template) so the problem and reproduction are clear.
3. For a feature, open an Issue / Feature Request first so the design can be discussed before a large PR.
4. Keep PRs focused: one change per PR, with a clear description and test notes.

## Development setup

Prerequisites:

- Node.js `20.19+` or `22.12+`
- [pnpm](https://pnpm.io)
- Rust `1.90+`
- macOS: Xcode Command Line Tools

```bash
git clone https://github.com/chonger77/ForU.git
cd ForU
pnpm install
pnpm tauri dev          # full desktop dev environment
```

Frontend only (no Tauri native features):

```bash
pnpm dev
```

## Checks before submitting

Please make sure these pass before opening a PR:

```bash
pnpm lint
pnpm build
pnpm exec vitest run
cargo check --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml
```

## Commit and PR guidance

- Write clear commit messages in English or Chinese.
- Describe what changed, why, and how you tested it.
- If you change user-facing behaviour, update the README (and `README_EN.md` if the change is significant).
- Do not commit secrets, API keys, local model files, or personal data. ForU is privacy-first: local chats and attachments stay on the device.

## Code of Conduct

By participating, you agree to follow our [Code of Conduct](CODE_OF_CONDUCT.md). Please be kind and respectful.
