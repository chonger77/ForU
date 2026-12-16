#!/usr/bin/env bash
# 打包 ForU，产出 .app 与 .dmg，并放到项目目录 release/。
# Rust 编译目录统一放在 ~/.foru/build-target（见 src-tauri/.cargo/config.toml），
# 与其他 ForU 数据集中管理。历史曾因 release strip 损坏 proc-macro .dylib 而外置 /tmp，
# 根因已由 Cargo.toml 的 strip=false 根治；脚本仍自检 dylib，发现损坏自动清空重建。
set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="$HOME/.foru/build-target"
BUILT_APP="$TARGET_DIR/release/bundle/macos/ForU.app"
OUT_DIR="$PROJECT_ROOT/release"
DMG_NAME="ForU_$(node -p "require('$PROJECT_ROOT/package.json').version")_$(uname -m).dmg"

# 注意：不能裸写 `source "$HOME/.cargo/env" || true`。rustup 未生成 env 文件（本机
# cargo/rustc 由 toolchain 直接提供并在 PATH 里）时，set -e 下即使带 `|| true`，
# bash 也会因 source 文件不存在直接退出整个脚本（ELIFECYCLE exit 1，且无任何输出）。
# 必须先判存在再 source，才能可靠吞掉「文件不存在」这一情况。
if [[ -f "$HOME/.cargo/env" ]]; then
  source "$HOME/.cargo/env" || true
fi
cd "$PROJECT_ROOT"

# 关键：显式指定构建目录与 strip 策略。release 默认 strip=debuginfo 会损坏
# proc-macro .dylib 的 LINKEDIT 段（连锁报 "can't find crate for phf_macros"），
# 用环境变量保证一定生效（Cargo.toml 里也已配置 strip=false 双保险）。
export CARGO_TARGET_DIR="$TARGET_DIR"
export CARGO_PROFILE_RELEASE_STRIP=none

# 用 dlopen 实测所有 proc-macro .dylib 是否可加载。损坏的库会让 cargo 误判
# "Fresh" 并复用，导致 phf_macros/serde 等连锁报错；提前清掉可自愈。
dylibs_ok() {
  /usr/bin/python3 - "$TARGET_DIR" <<'PY'
import ctypes, glob, os, sys
target = sys.argv[1]
libs = glob.glob(os.path.join(target, "release", "deps", "*.dylib"))
for lib in libs:
    # 项目自身的 cdylib（app_lib）不是 proc-macro，且经过 strip 后 dlopen
    # 本就可能失败，不属于此处的自检范围。
    if os.path.basename(lib).startswith("libapp_lib"):
        continue
    try:
        ctypes.CDLL(lib)
    except OSError:
        sys.exit(1)   # 发现损坏的 proc-macro 库
sys.exit(0)
PY
}

if [[ -d "$TARGET_DIR/release/deps" ]] && ! dylibs_ok; then
  echo "==> 检测到损坏的 proc-macro .dylib，清空构建缓存后重建"
  rm -rf "$TARGET_DIR"
fi

# 内置推理引擎：确保资源目录里有 llama-server + 依赖 dylib，否则打包出的
# app 无法加载 GGUF 模型。脚本幂等，已就绪时秒过。
echo "==> 准备内置 llama-server 运行时"
bash "$PROJECT_ROOT/scripts/prepare-engines.sh"

# Tauri 只打 .app。它的 dmg 打包脚本 bundle_dmg.sh 用 grep -E 查找中间镜像，
# 在新版 macOS / 某些 shell 环境（如 WorkBuddy 沙箱的 toybox grep）下会报
# "brackets not balanced" 而失败，故 dmg 改由下方 hdiutil 直接从 .app 生成，
# 一步到位、无中间挂载，任何环境都稳定。
echo "==> 构建 ForU.app"
pnpm tauri build --bundles app

if [[ ! -d "$BUILT_APP" ]]; then
  echo "错误：未找到构建产物 $BUILT_APP" >&2
  exit 1
fi

# CLI 二进制（`foru serve` / `foru launch`）：Tauri 默认只构建 GUI 目标，
# 这里显式构建 CLI 并放进 .app/Contents/MacOS/，使其与 GUI 共享
# Contents/Resources 下的内置引擎。notarize.sh 的签名循环会自动覆盖它。
echo "==> 构建 CLI 二进制 foru"
cargo build --manifest-path "$PROJECT_ROOT/src-tauri/Cargo.toml" --release --bin foru
CLI_SRC="$TARGET_DIR/release/foru"
if [[ ! -f "$CLI_SRC" ]]; then
  echo "错误：未找到 CLI 构建产物 $CLI_SRC" >&2
  exit 1
fi
cp "$CLI_SRC" "$BUILT_APP/Contents/MacOS/foru"
chmod +x "$BUILT_APP/Contents/MacOS/foru"
echo "==> CLI 已放入 $BUILT_APP/Contents/MacOS/foru"

mkdir -p "$OUT_DIR"
rm -rf "$OUT_DIR/ForU.app"
cp -R "$BUILT_APP" "$OUT_DIR/ForU.app"
echo "==> .app 已放到 $OUT_DIR/ForU.app"

echo "==> 用 hdiutil 生成 dmg（${DMG_NAME}）"
rm -f "$OUT_DIR"/*.dmg
/usr/bin/hdiutil create -volname ForU -srcfolder "$OUT_DIR/ForU.app" -ov -format UDZO "$OUT_DIR/$DMG_NAME" >/dev/null 2>&1
if [[ ! -f "$OUT_DIR/$DMG_NAME" ]]; then
  echo "错误：dmg 生成失败" >&2
  exit 1
fi
echo "==> dmg 已放到 $OUT_DIR/$DMG_NAME"

# 打包完成后清理无用构建产物，只保留 release/ 里的最终交付物。
# - ~/.foru/build-target/debug：dev / cargo check 产物，约 1GB，下次 dev 会重建
# - src-tauri/target：早期未外置 target-dir 时遗留的空壳残留
# 不动 release/ 下的编译中间文件（保证下次打包增量编译），只按用户选择清 debug。
echo "==> 清理 debug 构建产物"
if [[ -d "$TARGET_DIR/debug" ]]; then
  rm -rf "$TARGET_DIR/debug"
  echo "    已删除 $TARGET_DIR/debug"
fi
if [[ -d "$PROJECT_ROOT/src-tauri/target" ]]; then
  rm -rf "$PROJECT_ROOT/src-tauri/target"
  echo "    已删除 $PROJECT_ROOT/src-tauri/target"
fi
echo "==> 全部完成：$OUT_DIR/ForU.app 与 $OUT_DIR/$DMG_NAME"
