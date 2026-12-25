#!/usr/bin/env bash
# 打包 ForU，产出 .app 与 .dmg，并放到项目目录 release/。
#
# 用法：
#   bash scripts/package.sh            # 完整打包（默认）
#   bash scripts/package.sh --no-dmg   # 只产 .app，跳过 dmg
#   SKIP_ENGINE_PREPARE=1 bash scripts/package.sh   # 跳过内置引擎准备（资源已就绪时提速）
#
# Rust 编译目录统一放在 ~/.foru/build-target（由本脚本 export CARGO_TARGET_DIR 指定），
# 与其他 ForU 数据集中管理。
#
# 产物签名状态说明：本脚本产出的 .app 是 adhoc 签名（仅本机可运行，状态 A）。
# 正式分发需 Developer ID 签名 + 公证，见 scripts/notarize.sh。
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

# 仅当 rustup 生成了 env 文件时加载；cargo/rustc 通常已在 PATH 中。
if [[ -f "$HOME/.cargo/env" ]]; then
  source "$HOME/.cargo/env" || true
fi
cd "$PROJECT_ROOT"

# 显式指定构建目录；strip 策略已在 Cargo.toml 用 [profile.release] strip = false 关闭。
export CARGO_TARGET_DIR="$TARGET_DIR"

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
pnpm tauri build --config src-tauri/tauri.release.conf.json --bundles app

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

# 最小预检：避免把明显残缺的 .app 拷进 release/；
# 引擎资源、签名、Gatekeeper 等完整校验统一由 scripts/verify-artifact.sh 负责。
echo "==> [3/5] 校验 .app 关键文件"
for required in \
  "$BUILT_APP/Contents/MacOS/app" \
  "$BUILT_APP/Contents/MacOS/foru" \
  "$BUILT_APP/Contents/Info.plist"; do
  if [[ ! -e "$required" ]]; then
    echo "错误：产物缺失 $required" >&2
    exit 1
  fi
done
plutil -lint "$BUILT_APP/Contents/Info.plist" >/dev/null
echo "    主程序 / CLI / Info.plist 校验通过"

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
  # build-dmg.sh 已做非空与 hdiutil imageinfo 校验，失败会直接退出。
  if [[ ! -s "$OUT_DIR/$DMG_NAME" ]]; then
    echo "错误：dmg 生成失败" >&2
    exit 1
  fi
  echo "    dmg 已放到 $OUT_DIR/$DMG_NAME"
fi

# 生成校验和，供分发前核对（shasum -c 可验证）。
echo "==> 生成校验和"
( cd "$OUT_DIR" && shasum -a 256 ForU.app/Contents/MacOS/app ForU.app/Contents/MacOS/foru \
    $([[ "$MADE_DMG" == "1" ]] && echo "$DMG_NAME") > "SHA256SUMS-${VERSION}-${ARCH}.txt" )
echo "    校验和：$OUT_DIR/SHA256SUMS-${VERSION}-${ARCH}.txt"

# 打包成功后轮转 release/.previous 旧 .app/.dmg 备份，默认只保留最近 1 个，
# 避免每次打包都留一份 ~700MB 的 DMG 备份无限堆积；保留最近 1 个仍可回滚上一版。
# 注意：不触碰 src-tauri/target，那是本地 tauri dev 的构建缓存。
# 调整：PACKAGE_KEEP_PREVIOUS=1 保留全部；PREVIOUS_KEEP=N 保留最近 N 个（0 = 全删）。
cleanup_after_build() {
  echo "==> 打包后清理"

  if [[ "${PACKAGE_KEEP_PREVIOUS:-0}" == "1" ]]; then
    echo "    PACKAGE_KEEP_PREVIOUS=1，保留 release/.previous 全部备份"
  elif [[ -d "$OUT_DIR/.previous" ]]; then
    local keep="${PREVIOUS_KEEP:-1}"
    [[ "$keep" =~ ^[0-9]+$ ]] || keep=1
    local count=0 pruned=0
    # 按修改时间从新到旧遍历（备份名由本脚本生成，无空格）；用 find 避免空目录
    # 时 glob 展开失败（zsh 下 nomatch 会直接报错，bash 下会把字面 * 传给 ls）。
    while IFS= read -r entry; do
      [[ -n "$entry" ]] || continue
      count=$((count + 1))
      if [[ "$count" -gt "$keep" ]]; then
        if rm -rf "$entry"; then
          pruned=$((pruned + 1))
        else
          echo "    警告：无法删除旧备份 $entry" >&2
        fi
      fi
    done < <(find "$OUT_DIR/.previous" -mindepth 1 -maxdepth 1 -print0 2>/dev/null \
              | xargs -0 stat -f '%m %N' 2>/dev/null | sort -rn | cut -d' ' -f2-)
    if [[ "$pruned" -gt 0 ]]; then
      echo "    release/.previous 已轮转清理：删除 $pruned 个旧备份，保留最近 $keep 个"
    else
      echo "    release/.previous 无需清理（现有 $count 个，保留上限 $keep）"
    fi
  fi
}
cleanup_after_build

# 产物签名状态：单次判定即可，完整的 A/B/C 状态与 Gatekeeper 评估见 scripts/verify-artifact.sh。
sig_raw="$(codesign -dv "$OUT_DIR/ForU.app" 2>&1 || true)"
if [[ "$sig_raw" == *"Authority=Developer ID Application"* ]]; then
  SIG_STATE="已用 Developer ID 签名"
else
  SIG_STATE="adhoc（仅本机可运行，状态 A）"
fi
echo ""
echo "==> 全部完成"
echo "    .app : $OUT_DIR/ForU.app"
[[ "$MADE_DMG" == "1" ]] && echo "    .dmg : $OUT_DIR/$DMG_NAME"
echo "    版本 : $VERSION ($ARCH)"
echo "    签名 : $SIG_STATE"
if [[ "$SIG_STATE" == adhoc* ]]; then
  echo "    提示 : 该产物不可直接分发给其他用户（Gatekeeper 会拦截）。"
  echo "           正式分发请运行 scripts/notarize.sh（需 Apple Developer 凭据）。"
fi