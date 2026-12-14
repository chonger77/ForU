#!/usr/bin/env bash
# Agent 工具链实测：原生 tool calling 轮次 + 内置文本工具协议 + 真实网页抓取 + 跨文件补丁/诊断/修复闭环。
# 默认无需 API Key（脚本化模型），网络抓取需显式加 --network。
# 真实模型：FORU_SMOKE_BASE_URL=https://... FORU_SMOKE_MODEL=... \
#           FORU_SMOKE_API_KEY=... ./scripts/smoke-toolchain.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

network=0
for arg in "$@"; do
  case "$arg" in
    --network) network=1 ;;
    *) echo "未知参数：$arg" >&2; exit 2 ;;
  esac
done

echo "== Agent 工具链实测 =="
if [[ "$network" == "1" ]]; then
  echo "· 真实网页抓取：开启（https://example.com）"
  export FORU_SMOKE_NETWORK=1
else
  echo "· 真实网页抓取：关闭（加 --network 开启）"
fi

if [[ -n "${FORU_SMOKE_BASE_URL:-}" ]]; then
  echo "· 真实模型端点：${FORU_SMOKE_BASE_URL}（模型 ${FORU_SMOKE_MODEL:-smoke-model}）"
else
  echo "· 真实模型端点：未配置，使用本地脚本化模型"
fi

if ! command -v cargo >/dev/null 2>&1; then
  for candidate in "$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin" \
                   "$HOME/.rustup/toolchains/stable-x86_64-apple-darwin/bin"; do
    if [[ -x "$candidate/cargo" ]]; then
      export PATH="$candidate:$PATH"
      break
    fi
  done
fi

cd src-tauri
cargo test --lib builtin_ -- --nocapture
cargo test --lib smoke_ -- --nocapture
echo "== 实测完成 =="
