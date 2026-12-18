#!/usr/bin/env bash
# 打包 ForU，产出 .app 与 .dmg，并放到项目目录 release/。
#
# 用法：
#   bash scripts/package.sh            # 完整打包（默认）
#   bash scripts/package.sh --no-dmg   # 只产 .app，跳过 dmg
#   SKIP_ENGINE_PREPARE=1 bash scripts/package.sh   # 跳过内置引擎准备（资源已就绪时提速）
#
# Rust 编译目录统一放在 ~/.foru/build-target（由本脚本 export CARGO_TARGET_DIR 指定），
# 与其他 ForU 数据集中管理。历史曾因 release strip 损坏 proc-macro .dylib 而外置 /tmp，
# 根因已由 Cargo.toml 的 strip=false 根治；脚本仍自检 dylib，发现损坏自动清空重建。
#
# 产物签名状态说明：本脚本产出的 .app 是 adhoc 签名（仅本机可运行，状态 A）。
# 正式分发需 Developer ID 签名 + 公证，见 scripts/notarize.sh 与
# docs/P2.1_RELEASE_PIPELINE.md。脚本会在结束时明确打印当前状态。
set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="$HOME/.foru/build-target"
BUILT_APP="$TARGET_DIR/release/bundle/macos/ForU.app"
OUT_DIR="$PROJECT_ROOT/release"
VERSION="$(node -p "require('$PROJECT_ROOT/package.json').version" 2>/dev/null || true)"
if [[ -z "$VERSION" ]]; then
  echo "错误：无法从 package.json 读取版本号（node 不在 PATH 或 package.json 缺失）" >&2
  exit 1
fi
ARCH="$(uname -m)"
DMG_NAME="ForU_${VERSION}_${ARCH}.dmg"
MADE_DMG=1
for arg in "$@"; do
  case "$arg" in
    --no-dmg) MADE_DMG=0 ;;
    *) echo "未知参数：$arg" >&2; exit 2 ;;
  esac
done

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
if [[ "${SKIP_ENGINE_PREPARE:-0}" == "1" ]]; then
  echo "==> SKIP_ENGINE_PREPARE=1，跳过内置引擎准备"
  if [[ ! -x "$PROJECT_ROOT/src-tauri/resources/engine/llama/llama-server" ]]; then
    echo "错误：引擎资源不存在且已跳过准备（src-tauri/resources/engine/llama/）" >&2
    exit 1
  fi
else
  echo "==> 准备内置 llama-server 运行时"
  bash "$PROJECT_ROOT/scripts/prepare-engines.sh"
fi

# Tauri 只打 .app。它的 dmg 打包脚本 bundle_dmg.sh 用 grep -E 查找中间镜像，
# 在新版 macOS / 某些 shell 环境（如 WorkBuddy 沙箱的 toybox grep）下会报
# "brackets not balanced" 而失败，故 dmg 改由 scripts/build-dmg.sh 生成：
# 内部用 hdiutil + Finder 布局，产出带 Applications 快捷方式与背景图的安装镜像。
echo "==> [1/5] 构建 ForU.app（含前端 tsc+vite 与 Rust release）"
pnpm tauri build --bundles app

if [[ ! -d "$BUILT_APP" ]]; then
  echo "错误：未找到构建产物 $BUILT_APP" >&2
  exit 1
fi

# CLI 二进制（`foru serve` / `foru launch`）：Tauri 默认只构建 GUI 目标，
# 这里显式构建 CLI 并放进 .app/Contents/MacOS/，使其与 GUI 共享
# Contents/Resources 下的内置引擎。notarize.sh 的签名循环会自动覆盖它。
echo "==> [2/5] 构建 CLI 二进制 foru"
cargo build --manifest-path "$PROJECT_ROOT/src-tauri/Cargo.toml" --release --bin foru
CLI_SRC="$TARGET_DIR/release/foru"
if [[ ! -f "$CLI_SRC" ]]; then
  echo "错误：未找到 CLI 构建产物 $CLI_SRC" >&2
  exit 1
fi
cp "$CLI_SRC" "$BUILT_APP/Contents/MacOS/foru"
chmod +x "$BUILT_APP/Contents/MacOS/foru"
echo "    CLI 已放入 $BUILT_APP/Contents/MacOS/foru"

# 产物完整性预检：主程序、CLI、Info.plist、内置引擎缺一不可。
echo "==> [3/5] 校验 .app 产物完整性"
for required in \
  "$BUILT_APP/Contents/MacOS/app" \
  "$BUILT_APP/Contents/MacOS/foru" \
  "$BUILT_APP/Contents/Info.plist" \
  "$BUILT_APP/Contents/Resources/resources/engine/onnx/onnx_bridge.py"; do
  if [[ ! -e "$required" ]]; then
    echo "错误：产物缺失 $required" >&2
    exit 1
  fi
done
if [[ -x "$PROJECT_ROOT/src-tauri/resources/engine/llama/llama-server" ]]; then
  # 引擎就绪时 .app 内必须有对应资源（tauri resources 拷贝结果）。
  if [[ ! -e "$BUILT_APP/Contents/Resources/resources/engine/llama/llama-server" ]]; then
    echo "错误：.app 内未包含内置 llama-server（tauri resources 拷贝异常）" >&2
    exit 1
  fi
fi
if [[ -f "$PROJECT_ROOT/src-tauri/resources/engine/mlx/version.txt" ]]; then
  for required in \
    "$BUILT_APP/Contents/Resources/resources/engine/mlx/version.txt" \
    "$BUILT_APP/Contents/Resources/resources/engine/mlx/python/bin/python" \
    "$BUILT_APP/Contents/Resources/resources/engine/mlx/python/bin/mlx_lm.server" \
    "$BUILT_APP/Contents/Resources/resources/engine/mlx/python/bin/mlx_vlm.server"; do
    if [[ ! -e "$required" ]]; then
      echo "错误：.app 内未包含内置 MLX 运行时：$required" >&2
      exit 1
    fi
  done
fi
plutil -lint "$BUILT_APP/Contents/Info.plist" >/dev/null
echo "    主程序 / CLI / Info.plist / 引擎资源 校验通过"

# 拷贝到 release/。旧版本 .app 先移到带时间戳的备份目录，不直接覆盖删除：
# 用户可能已把旧 .app 拖去使用或分发，静默 rm -rf 会毁掉参照物。
echo "==> [4/5] 拷贝产物到 release/"
mkdir -p "$OUT_DIR"
if [[ -d "$OUT_DIR/ForU.app" ]]; then
  BACKUP_DIR="$OUT_DIR/.previous/ForU_${VERSION}_$(date +%Y%m%d-%H%M%S).app"
  mkdir -p "$OUT_DIR/.previous"
  echo "    已有旧版 ForU.app，备份到 $BACKUP_DIR"
  mv "$OUT_DIR/ForU.app" "$BACKUP_DIR"
fi
cp -R "$BUILT_APP" "$OUT_DIR/ForU.app"
echo "    .app 已放到 $OUT_DIR/ForU.app"

if [[ "$MADE_DMG" == "1" ]]; then
  echo "==> [5/5] 生成 dmg（含 Applications 快捷方式与背景图，${DMG_NAME}）"
  # 旧 dmg 同样备份而非覆盖。
  if ls "$OUT_DIR"/*.dmg >/dev/null 2>&1; then
    mkdir -p "$OUT_DIR/.previous"
    for old in "$OUT_DIR"/*.dmg; do
      mv "$old" "$OUT_DIR/.previous/$(basename "$old").bak-$(date +%Y%m%d-%H%M%S)"
    done
  fi
  bash "$PROJECT_ROOT/scripts/build-dmg.sh" \
    "$OUT_DIR/ForU.app" "$OUT_DIR/$DMG_NAME" "ForU" \
    "$PROJECT_ROOT/src-tauri/icons/dmg-background.png"
  if [[ ! -f "$OUT_DIR/$DMG_NAME" ]]; then
    echo "错误：dmg 生成失败" >&2
    exit 1
  fi
  # dmg 完整性：hdiutil 退出码为 0 且文件非空；再用 imageinfo 验证可挂载描述。
  if [[ ! -s "$OUT_DIR/$DMG_NAME" ]] || ! /usr/bin/hdiutil imageinfo "$OUT_DIR/$DMG_NAME" >/dev/null 2>&1; then
    echo "错误：dmg 校验失败（文件为空或不可读）" >&2
    exit 1
  fi
  echo "    dmg 已放到 $OUT_DIR/$DMG_NAME"
fi

# 生成校验和，供分发前核对（shasum -c 可验证）。
echo "==> 生成校验和"
( cd "$OUT_DIR" && shasum -a 256 ForU.app/Contents/MacOS/app ForU.app/Contents/MacOS/foru \
    $([[ "$MADE_DMG" == "1" ]] && echo "$DMG_NAME") > "SHA256SUMS-${VERSION}-${ARCH}.txt" )
echo "    校验和：$OUT_DIR/SHA256SUMS-${VERSION}-${ARCH}.txt"

# 只清理本脚本确定无用的中间产物：
# - src-tauri/target：早期未通过环境变量外置 target 时的遗留目录，正常构建不会写入。
# 不再删除 $TARGET_DIR/debug —— 那是共享构建目录，其他工作区/主仓库的 tauri dev
# 依赖它，删掉会导致并行开发全量重编（P2.1 审计问题 #5）。
echo "==> 清理遗留目录"
if [[ -d "$PROJECT_ROOT/src-tauri/target" ]]; then
  # 该目录可能包含上万文件；批量删除需要显式人工确认，打包脚本不再自动清理。
  echo "    警告：$PROJECT_ROOT/src-tauri/target 是旧构建遗留目录，已跳过自动清理。"
  echo "           确认无用后请手动删除，避免误删占用空间的其他产物。"
fi

# 产物签名状态：如实打印，避免把状态 A 误当可分发。
# 判定依据 codesign -dv 的 Signature 字段：adhoc = 仅本机；
# Developer ID 签名的输出含 Authority=Developer ID Application。
# 打包刚结束时 codesign 偶发读不到签名字段（实测出现，原因未完全定位，
# 疑为签名缓存/文件系统时延），故重试 3 次；仍失败则回退看 CodeDirectory
# 的 flags 字段（adhoc,linker-signed 同样可判定），最后才报未知。
sig_raw="$(codesign -dv "$OUT_DIR/ForU.app" 2>&1 || true)"
for _ in 1 2 3; do
  [[ "$sig_raw" == *"Signature=adhoc"* || "$sig_raw" == *"Authority=Developer ID"* ]] && break
  sleep 1
  sig_raw="$(codesign -dv "$OUT_DIR/ForU.app" 2>&1 || true)"
done
if [[ "$sig_raw" == *"Signature=adhoc"* ]]; then
  SIG_STATE="adhoc（仅本机可运行）"
elif [[ "$sig_raw" == *"Authority=Developer ID Application"* ]]; then
  SIG_STATE="已用 Developer ID 签名"
elif [[ "$sig_raw" == *"adhoc,linker-signed"* ]]; then
  SIG_STATE="adhoc（仅本机可运行，flags 回退判定）"
else
  SIG_STATE="未知签名状态"
fi
echo ""
echo "==> 全部完成"
echo "    .app : $OUT_DIR/ForU.app"
[[ "$MADE_DMG" == "1" ]] && echo "    .dmg : $OUT_DIR/$DMG_NAME"
echo "    版本 : $VERSION ($ARCH)"
echo "    签名 : $SIG_STATE"
if [[ "$SIG_STATE" == adhoc* ]]; then
  echo "    提示 : 该产物不可直接分发给其他用户（Gatekeeper 会拦截）。"
  echo "           正式分发请运行 scripts/notarize.sh（需 Apple Developer 凭据），"
  echo "           流程见 docs/P2.1_RELEASE_PIPELINE.md。"
fi