#!/usr/bin/env bash
# 验证 ForU 构建产物的完整性、结构与签名状态。
# 只读脚本：不修改任何文件，不触碰用户数据与钥匙串。
#
# 用法：
#   bash scripts/verify-artifact.sh                 # 验证 release/ForU.app（+ 同目录 dmg）
#   bash scripts/verify-artifact.sh --app <path>    # 验证指定 .app
#
# 输出产物状态判定：
#   A = adhoc/未签名（仅本机可运行）
#   B = Developer ID 签名，未公证
#   C = Developer ID 签名 + 公证票据已装订
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_PATH="$ROOT/release/ForU.app"
FAIL=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --app) APP_PATH="$2"; shift 2 ;;
    *) echo "未知参数：$1" >&2; exit 2 ;;
  esac
done

check() { # check <描述> <命令...>
  local desc="$1"; shift
  if "$@" >/dev/null 2>&1; then
    echo "  ✅ $desc"
  else
    echo "  ❌ $desc"
    FAIL=1
  fi
}

echo "==> 验证产物：$APP_PATH"
[[ -d "$APP_PATH" ]] || { echo "错误：$APP_PATH 不存在。先运行 scripts/package.sh" >&2; exit 1; }

echo "==> [1] 目录结构"
check "主程序 Contents/MacOS/app"        test -x "$APP_PATH/Contents/MacOS/app"
check "CLI   Contents/MacOS/foru"        test -x "$APP_PATH/Contents/MacOS/foru"
check "Info.plist"                       test -f "$APP_PATH/Contents/Info.plist"
check "图标 icon.icns"                   test -f "$APP_PATH/Contents/Resources/icon.icns"
check "ONNX 桥接脚本"                    test -f "$APP_PATH/Contents/Resources/resources/engine/onnx/onnx_bridge.py"

echo "==> [2] Info.plist 关键字段"
plutil -lint "$APP_PATH/Contents/Info.plist" >/dev/null 2>&1 && echo "  ✅ plist 合法" || { echo "  ❌ plist 非法"; FAIL=1; }
for key in CFBundleIdentifier CFBundleShortVersionString CFBundleExecutable LSMinimumSystemVersion; do
  val="$(plutil -extract "$key" raw "$APP_PATH/Contents/Info.plist" 2>/dev/null || true)"
  if [[ -n "$val" ]]; then
    echo "  ✅ $key = $val"
  else
    echo "  ❌ 缺少 $key"
    FAIL=1
  fi
done

echo "==> [3] 内置引擎资源"
LLAMA_DIR="$APP_PATH/Contents/Resources/resources/engine/llama"
if [[ -x "$LLAMA_DIR/llama-server" ]]; then
  echo "  ✅ llama-server 存在且可执行"
  # 逐个核对 @rpath 依赖是否都在同目录（不依赖 dylib 数量的魔法数字）。
  declared=0
  missing=0
  while IFS= read -r dep; do
    [[ -n "$dep" ]] || continue
    declared=$((declared + 1))
    if [[ ! -f "$LLAMA_DIR/$(basename "$dep")" ]]; then
      echo "  ❌ 缺少 @rpath 依赖：$(basename "$dep")"
      missing=1
    fi
  done < <(otool -L "$LLAMA_DIR/llama-server" 2>/dev/null | awk '/@rpath/ {print $1}')
  if [[ "$missing" == "1" ]]; then
    FAIL=1
  elif [[ "$declared" -gt 0 ]]; then
    echo "  ✅ @rpath 依赖完整（$declared 个，均与资源目录配套）"
  else
    echo "  ⚠️  未读到 @rpath 依赖（otool 不可用或二进制无 @rpath 依赖）"
  fi
else
  echo "  ⚠️  未内置 llama-server（构建时引擎资源缺失；app 仍可用但无法本地推理）"
fi

MLX_DIR="$APP_PATH/Contents/Resources/resources/engine/mlx"
if [[ -f "$MLX_DIR/version.txt" && -x "$MLX_DIR/python/bin/python" ]]; then
  echo "  ✅ 内置 MLX 运行时存在"
  check "MLX server 入口"  test -f "$MLX_DIR/python/bin/mlx_lm.server"
  check "MLX-VLM server 入口" test -f "$MLX_DIR/python/bin/mlx_vlm.server"
  mlx_versions="$(cat "$MLX_DIR/version.txt" | tr '\n' ' ')"
  echo "  版本标记：$mlx_versions"
  if "$MLX_DIR/python/bin/python" -c \
      'import importlib.metadata as m; m.version("mlx-lm"); m.version("mlx-vlm")' >/dev/null 2>&1; then
    echo "  ✅ 内置独立 Python 可导入 mlx-lm / mlx-vlm"
  else
    echo "  ❌ 内置独立 Python 无法导入 MLX 包"
    FAIL=1
  fi
elif [[ "$(uname -m)" == "arm64" ]]; then
  echo "  ❌ Apple Silicon 产物缺少内置 MLX 运行时"
  FAIL=1
else
  echo "  ⚠️  非 Apple Silicon，跳过 MLX 运行时校验"
fi

echo "==> [4] 二进制架构"
arch_main="$(lipo -archs "$APP_PATH/Contents/MacOS/app" 2>/dev/null || echo unknown)"
arch_host="$(uname -m)"
echo "  主程序架构：${arch_main}（本机 ${arch_host}）"
[[ "$arch_main" == "$arch_host" || "$arch_main" == *" $arch_host"* || "$arch_main" == "$arch_host "* ]] \
  && echo "  ✅ 架构匹配" || { echo "  ❌ 架构不匹配"; FAIL=1; }

echo "==> [5] 代码签名状态"
sig_info="$(codesign -dv "$APP_PATH" 2>&1 || true)"
echo "$sig_info" | sed 's/^/  /'
if echo "$sig_info" | grep -q 'Signature=adhoc'; then
  STATE="A"
  echo "  状态 A：adhoc 签名，仅本机可运行，不可分发"
elif echo "$sig_info" | grep -q 'Authority=Developer ID Application'; then
  if xcrun stapler validate "$APP_PATH" >/dev/null 2>&1; then
    STATE="C"
    echo "  状态 C：Developer ID 签名 + 公证票据已装订，可分发"
  else
    STATE="B"
    echo "  状态 B：Developer ID 签名，未公证（或票据未装订）"
  fi
else
  STATE="A"
  echo "  状态 A：无有效 Developer ID 签名"
fi

echo "==> [6] Gatekeeper 评估（spctl）"
if spctl --assess --type execute "$APP_PATH" >/dev/null 2>&1; then
  echo "  ✅ spctl 通过（与状态 $STATE 一致时可分发）"
else
  if [[ "$STATE" == "C" ]]; then
    echo "  ❌ 状态 C 但 spctl 失败——异常，请检查装订结果"
    FAIL=1
  else
    echo "  ⚠️  spctl 不通过（状态 $STATE 下属预期：未签名/未公证产物本机外会被拦截）"
  fi
fi

echo "==> [7] dmg 校验（如存在）"
DMG_DIR="$(dirname "$APP_PATH")"
shopt -s nullglob
dmgs=("$DMG_DIR"/*.dmg)
shopt -u nullglob
if [[ ${#dmgs[@]} -gt 0 ]]; then
  for dmg in "${dmgs[@]}"; do
    if /usr/bin/hdiutil imageinfo "$dmg" >/dev/null 2>&1 && [[ -s "$dmg" ]]; then
      echo "  ✅ $(basename "$dmg")（$(du -h "$dmg" | cut -f1)）可读"
    else
      echo "  ❌ $(basename "$dmg") 损坏或为空"
      FAIL=1
      continue
    fi
    # 安装体验检查：Applications 快捷方式 + 背景图 + Finder 布局。
    DMG_MOUNT="$(mktemp -d "${TMPDIR:-/tmp}/foru-verify.XXXXXX")"
    if /usr/bin/hdiutil attach "$dmg" -mountpoint "$DMG_MOUNT" -nobrowse -noautoopen >/dev/null 2>&1; then
      if [[ -L "$DMG_MOUNT/Applications" ]] && [[ "$(readlink "$DMG_MOUNT/Applications")" == "/Applications" ]]; then
        echo "  ✅ Applications 拖入入口存在（指向 /Applications）"
      else
        echo "  ❌ 缺少 Applications 快捷方式（请用 scripts/build-dmg.sh 重新生成）"
        FAIL=1
      fi
      if [[ -f "$DMG_MOUNT/.background/background.png" ]]; then
        echo "  ✅ DMG 背景图存在"
      else
        echo "  ❌ DMG 背景图缺失"
        FAIL=1
      fi
      if [[ -f "$DMG_MOUNT/.DS_Store" ]]; then
        echo "  ✅ Finder 布局已写入（.DS_Store）"
      else
        echo "  ⚠️  无 Finder 布局（构建环境没有 GUI 会话；拖入安装仍可用）"
      fi
      /usr/bin/hdiutil detach "$DMG_MOUNT" -force >/dev/null 2>&1 || true
    else
      echo "  ⚠️  无法挂载 DMG 检查内部结构（仅完成可读性校验）"
    fi
    rm -rf "$DMG_MOUNT"
  done
  sums=("$DMG_DIR"/SHA256SUMS-*.txt)
  if [[ -f "${sums[0]:-}" ]]; then
    if ( cd "$DMG_DIR" && shasum -a 256 -c "${sums[0]#"$DMG_DIR"/}" >/dev/null 2>&1 ); then
      echo "  ✅ 校验和核对通过（${sums[0]##*/}）"
    else
      echo "  ❌ 校验和核对失败"
      FAIL=1
    fi
  else
    echo "  ⚠️  无 SHA256SUMS 文件（旧版 package.sh 产物）"
  fi
else
  echo "  （无 dmg，跳过）"
fi

echo ""
if [[ "$FAIL" == "0" ]]; then
  echo "==> 验证通过。产物状态：$STATE"
  if [[ "$STATE" == "A" ]]; then
    echo "    提示：状态 A 仅供本机使用。分发请走 scripts/notarize.sh。"
  fi
  exit 0
else
  echo "==> 验证失败：存在上述 ❌ 项"
  exit 1
fi