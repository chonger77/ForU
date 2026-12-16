#!/usr/bin/env bash
# 准备内置推理引擎运行时（打包前调用）。
#
# llama.cpp release 的 macOS 二进制用 @rpath 动态库，不能只拷 llama-server，
# 必须把同目录的依赖 dylib 一起放进资源目录。这里下载官方 release 并抽取
# llama-server + 全部 *.dylib + LICENSE（约 42MB）。
#
# 产物目录：src-tauri/resources/engine/llama/
# 该目录已加入 .gitignore（二进制不进版本库），CI / 打包前必须运行本脚本。
set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RESOURCES="$PROJECT_ROOT/src-tauri/resources/engine/llama"
LLAMA_BIN="$RESOURCES/llama-server"
# qwen4 分词器需 >= b12973（Mac arm64），过低会让 Qwen4 等新模型加载失败。
LLAMA_TAG="${LLAMA_CPP_TAG:-b13358}"
OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS:$ARCH" in
  Darwin:arm64)  PKG="llama-${LLAMA_TAG}-bin-macos-arm64.tar.gz" ;;
  Darwin:x86_64) PKG="llama-${LLAMA_TAG}-bin-macos-x64.tar.gz" ;;
  *)
    echo "跳过：当前平台 $OS/$ARCH 暂无内置引擎包（可设 LOCAL_LLM_LLAMA_SERVER 手动指定）" >&2
    exit 0
    ;;
esac

mirror_to_dev_target() {
  local dev_target="$HOME/.foru/build-target/debug/engine/llama"
  if [[ -d "$HOME/.foru/build-target/debug" ]]; then
    mkdir -p "$dev_target"
    cp -R "$RESOURCES"/. "$dev_target"/
    echo "==> 已镜像到 dev 运行目录：$dev_target"
  fi
}

if [[ -x "$LLAMA_BIN" ]] && compgen -G "$RESOURCES/libggml*.dylib" >/dev/null; then
  echo "==> 内置 llama-server 已就绪：$RESOURCES"
  mirror_to_dev_target
  exit 0
fi

URL="https://github.com/ggml-org/llama.cpp/releases/download/${LLAMA_TAG}/${PKG}"
echo "==> 下载 llama.cpp 运行时：$URL"
mkdir -p "$RESOURCES"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
curl -fL --http1.1 --retry 5 --retry-all-errors --max-time 300 -o "$TMP/llama.tar.gz" "$URL"
tar -xzf "$TMP/llama.tar.gz" -C "$TMP"
SRC="$TMP/llama-${LLAMA_TAG}"

# llama-server（主程序）+ 所有 @rpath 依赖 + LICENSE。
cp "$SRC/llama-server" "$RESOURCES/"
cp "$SRC"/*.dylib "$RESOURCES/"
[[ -f "$SRC/LICENSE" ]] && cp "$SRC/LICENSE" "$RESOURCES/"
chmod +x "$LLAMA_BIN"

# dev 模式兜底镜像（resource_dir 行为因 Tauri 版本而异）。
mirror_to_dev_target

echo "==> 内置 llama-server 就绪：$RESOURCES ($(du -sh "$RESOURCES" | cut -f1))"
"$LLAMA_BIN" --version 2>&1 | head -2 || true
