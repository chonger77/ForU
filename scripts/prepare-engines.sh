#!/usr/bin/env bash
# 准备内置推理引擎运行时（打包前调用）。
#
# llama.cpp release 的 macOS 二进制用 @rpath 动态库，不能只拷 llama-server，
# 必须把同目录的依赖 dylib 一起放进资源目录。这里下载官方 release 并抽取
# llama-server + 全部 *.dylib + LICENSE（约 76MB）。
#
# Apple Silicon 额外内置 MLX 运行时：uv 管理的独立 Python，直接把固定版本的
# mlx-lm / mlx-vlm 装进它的 site-packages。不用 venv：Tauri 复制资源时会把
# venv 的 python 软链解引用成实体文件，导致 stdlib 定位失败；独立 Python 目录
# 天然可重定位，wrapper 用 `python/bin/python -m mlx_lm server` 启动。
#
# 产物目录：src-tauri/resources/engine/{llama,mlx}/
# 这些目录已在 src-tauri/.gitignore 中忽略（二进制不进版本库），
# CI / 打包前必须运行本脚本。
set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ENGINE_ROOT="$PROJECT_ROOT/src-tauri/resources/engine"
RESOURCES="$ENGINE_ROOT/llama"
LLAMA_BIN="$RESOURCES/llama-server"
# qwen4 分词器需 >= b12973（Mac arm64），过低会让 Qwen4 等新模型加载失败。
LLAMA_TAG="${LLAMA_CPP_TAG:-b13358}"
OS="$(uname -s)"
ARCH="$(uname -m)"

MLX_LM_VERSION="${MLX_LM_VERSION:-0.32.2}"
MLX_VLM_VERSION="${MLX_VLM_VERSION:-0.8.4}"
MLX_PYTHON_VERSION="${MLX_PYTHON_VERSION:-3.12}"

mirror_to_dev_target() {
  local dev_target="$HOME/.foru/build-target/debug/engine"
  if [[ -d "$HOME/.foru/build-target/debug" ]]; then
    mkdir -p "$dev_target"
    cp -R "$ENGINE_ROOT"/. "$dev_target"/
    echo "==> 已镜像内置引擎到 dev 运行目录：$dev_target"
  fi
}

# 从 llama-server --version 输出提取构建号（形如 "build 13358" → b13358）。
# @rpath 依赖同目录 dylib，故二进制必须在原位执行；探测失败返回空串。
detect_llama_build() {
  local bin="$1"
  local version_out
  # llama-server 把 --version 写到 stderr（不是 stdout），必须一起捕获。
  version_out="$("$bin" --version 2>&1)" || return 0
  local build
  build="$(printf '%s\n' "$version_out" | sed -nE 's/.*build[[:space:]]+([0-9]+).*/\1/p' | head -1)"
  if [[ -n "$build" ]]; then
    printf 'b%s\n' "$build"
  fi
}

prepare_llama() {
  local pkg
  case "$OS:$ARCH" in
    Darwin:arm64)  pkg="llama-${LLAMA_TAG}-bin-macos-arm64.tar.gz" ;;
    Darwin:x86_64) pkg="llama-${LLAMA_TAG}-bin-macos-x64.tar.gz" ;;
    *)
      # 非 macOS 平台没有内置引擎包。打包场景下静默跳过会产出"无引擎的包"却
      # 报告成功（P2.1 审计问题 #12），因此：显式 ALLOW_MISSING_ENGINE=1 才允许
      # 跳过（用于 CI 编译验证等不需要引擎的场景），否则报错退出。
      if [[ "${ALLOW_MISSING_ENGINE:-0}" == "1" ]]; then
        echo "警告：当前平台 $OS/$ARCH 无内置引擎包，ALLOW_MISSING_ENGINE=1 已允许跳过。" >&2
        echo "      此平台打包出的应用将无法本地推理 GGUF 模型。" >&2
        return 0
      fi
      echo "错误：当前平台 $OS/$ARCH 暂无内置引擎包。" >&2
      echo "      打包需要引擎资源时请设 ALLOW_MISSING_ENGINE=1 明确接受无引擎产物，" >&2
      echo "      或设 LOCAL_LLM_LLAMA_SERVER 手动指定 llama-server 路径。" >&2
      exit 1
      ;;
  esac

  # 关键：不仅要看文件是否在，还要核对二进制真实版本。历史 bug 是只要
  # llama-server + dylib 存在就跳过，导致内置 b12728 二进制配着 b13358 的
  # version.txt 被当成"已就绪"，Qwen4 加载时仍报 unknown pre-tokenizer。
  # version.txt 只是给人看的标记，唯一可信来源是 llama-server --version。
  if [[ -x "$LLAMA_BIN" ]] && compgen -G "$RESOURCES/libggml*.dylib" >/dev/null; then
    local actual_tag
    actual_tag="$(detect_llama_build "$LLAMA_BIN")"
    if [[ "$actual_tag" == "$LLAMA_TAG" ]]; then
      # 二进制与目标版本一致，同步标记（修正谎写/缺失的 version.txt）。
      printf '%s\n' "$LLAMA_TAG" > "$RESOURCES/version.txt"
      echo "==> 内置 llama-server 已就绪：$RESOURCES (build $actual_tag)"
      return 0
    fi
    echo "==> 内置 llama-server 版本不符（实际 ${actual_tag:-未知}，期望 $LLAMA_TAG），重新下载…" >&2
  fi

  local url="https://github.com/ggml-org/llama.cpp/releases/download/${LLAMA_TAG}/${pkg}"
  echo "==> 下载 llama.cpp 运行时：$url"
  mkdir -p "$RESOURCES"
  local tmp
  tmp="$(mktemp -d)"
  trap 'rm -rf "${tmp:-}"' RETURN
  curl -fL --http1.1 --retry 5 --retry-all-errors --max-time 300 -o "$tmp/llama.tar.gz" "$url"
  tar -xzf "$tmp/llama.tar.gz" -C "$tmp"
  local src="$tmp/llama-${LLAMA_TAG}"

  # llama-server（主程序）+ 所有 @rpath 依赖 + LICENSE。
  cp "$src/llama-server" "$RESOURCES/"
  cp "$src"/*.dylib "$RESOURCES/"
  if [[ -f "$src/LICENSE" ]]; then
    cp "$src/LICENSE" "$RESOURCES/"
  fi
  chmod +x "$LLAMA_BIN"

  # 版本标记：运行时中心从内置资源目录读它，避免显示「版本未知」。
  printf '%s\n' "$LLAMA_TAG" > "$RESOURCES/version.txt"

  echo "==> 内置 llama-server 就绪：$RESOURCES ($(du -sh "$RESOURCES" | cut -f1))"
  "$LLAMA_BIN" --version 2>&1 | head -2 || true
}

prepare_mlx() {
  # MLX 是 Apple Silicon 专属；Intel Mac 与 Windows 跳过，打包仍可继续。
  if [[ "$OS:$ARCH" != "Darwin:arm64" ]]; then
    echo "==> 非 Apple Silicon，跳过内置 MLX 运行时（${OS}/${ARCH}）"
    return 0
  fi
  if ! command -v uv >/dev/null 2>&1; then
    echo "错误：内置 MLX 运行时需要 uv；请先安装 uv 后重试。" >&2
    exit 1
  fi

  local mlx_dir="$ENGINE_ROOT/mlx"
  local python_dir="$mlx_dir/python"
  local version_file="$mlx_dir/version.txt"
  if [[ -x "$python_dir/bin/python" && -f "$python_dir/bin/mlx_lm.server" && -f "$python_dir/bin/mlx_vlm.server" && -f "$version_file" ]]; then
    echo "==> 内置 MLX 运行时已就绪：$mlx_dir ($(du -sh "$mlx_dir" | cut -f1))"
    return 0
  fi

  echo "==> 准备内置 MLX 运行时（Python ${MLX_PYTHON_VERSION} / mlx-lm ${MLX_LM_VERSION} / mlx-vlm ${MLX_VLM_VERSION}）"
  uv python install "$MLX_PYTHON_VERSION"

  local found_py
  found_py="$(uv python find "$MLX_PYTHON_VERSION")"
  local source_root
  source_root="$(cd "$(dirname "$(dirname "$found_py")")" && pwd -P)"

  # 重建目录：旧版 venv 布局含绝对路径，不能复用。
  rm -rf "$mlx_dir"
  mkdir -p "$mlx_dir"
  cp -R "$source_root" "$python_dir"

  # 独立 Python 是 uv 管理的，带 EXTERNALLY-MANAGED 标记；这里我们明确要把它
  # 当内置运行时目录使用，直接装进它的 site-packages，故显式放行。
  uv pip install --python "$python_dir/bin/python" --break-system-packages \
    "mlx-lm==$MLX_LM_VERSION" \
    "mlx-vlm==$MLX_VLM_VERSION"

  # 这两个入口由 Rust 直接 spawn；用相对 Python 的 wrapper 代替 pip 生成的
  # 绝对 shebang，保证 .app 被拖到任意路径后仍能启动。
  cat > "$python_dir/bin/mlx_lm.server" <<'SH'
#!/bin/sh
set -e
DIR="$(cd "$(dirname "$0")" && pwd)"
exec "$DIR/python" -m mlx_lm server "$@"
SH
  cat > "$python_dir/bin/mlx_vlm.server" <<'SH'
#!/bin/sh
set -e
DIR="$(cd "$(dirname "$0")" && pwd)"
exec "$DIR/python" -m mlx_vlm server "$@"
SH
  chmod +x "$python_dir/bin/mlx_lm.server" "$python_dir/bin/mlx_vlm.server"

  # 版本标记供运行时中心读取；无需启动 Python 子进程探测。
  {
    printf 'mlx-lm=%s\n' "$MLX_LM_VERSION"
    printf 'mlx-vlm=%s\n' "$MLX_VLM_VERSION"
    printf 'python=%s\n' "$MLX_PYTHON_VERSION"
  } > "$version_file"

  # 清掉可重建缓存，减少包体。
  find "$python_dir" -type d -name __pycache__ -prune -exec rm -rf {} + 2>/dev/null || true
  find "$python_dir" -type f -name '*.pyc' -delete 2>/dev/null || true

  echo "==> 内置 MLX 运行时就绪：$mlx_dir ($(du -sh "$mlx_dir" | cut -f1))"
}

prepare_llama
prepare_mlx
mirror_to_dev_target
