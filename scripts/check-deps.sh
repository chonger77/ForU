#!/usr/bin/env bash
# 开发环境自检：只读检查，不安装任何东西。
set -uo pipefail

pass=0
warn=0

ok() { echo "  ✓ $1"; pass=$((pass + 1)); }
miss() { echo "  ✗ $1"; }
opt() { echo "  - $1"; warn=$((warn + 1)); }

echo "macOS 版本"
sw_vers | sed 's/^/  /'

echo "架构"
ARCH="$(uname -m)"
[[ "$ARCH" == "arm64" ]] && ok "Apple Silicon (arm64)" || opt "Intel ($ARCH)：只能用 GGUF，MLX 不可用"

echo "Xcode Command Line Tools"
if xcode-select -p >/dev/null 2>&1; then ok "$(xcode-select -p)"; else miss "未安装：xcode-select --install"; fi

echo "Rust"
if command -v rustc >/dev/null 2>&1; then
  ok "rustc $(rustc --version | awk '{print $2}')"
else
  miss "未安装 Rust：curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
fi

echo "Node / pnpm"
command -v node >/dev/null 2>&1 && ok "node $(node -v)" || miss "未安装 Node 20+"
command -v pnpm >/dev/null 2>&1 && ok "pnpm $(pnpm -v)" || miss "未安装 pnpm：npm i -g pnpm"

echo "Tauri CLI"
if [[ -x "$PWD/node_modules/.bin/tauri" ]]; then ok "项目内 @tauri-apps/cli"; else miss "缺少依赖：pnpm install"; fi

echo "本地推理后端（任选其一即可）"
if curl -s --max-time 1 http://127.0.0.1:11434/api/tags >/dev/null 2>&1; then
  ok "Ollama 正在运行（127.0.0.1:11434）"
else
  command -v ollama >/dev/null 2>&1 && opt "已安装 Ollama，但未运行（ollama serve）" || opt "未检测到 Ollama"
fi

if curl -s --max-time 1 http://127.0.0.1:1234/v1/models >/dev/null 2>&1; then
  ok "LM Studio 正在运行（127.0.0.1:1234）"
else
  opt "未检测到 LM Studio 服务"
fi

command -v llama-server >/dev/null 2>&1 && ok "llama-server 在 PATH" || opt "未找到 llama-server（可在设置 LOCAL_LLM_LLAMA_SERVER 指向）"
command -v mlx_lm.server >/dev/null 2>&1 && ok "mlx_lm.server 在 PATH" || opt "未找到 mlx_lm.server（可创建 .venv-mlx 或设置 LOCAL_LLM_MLX_SERVER）"

echo
echo "通过 $pass 项，需关注 $warn 项（多数为可选后端）。"
