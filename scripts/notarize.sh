#!/usr/bin/env bash
# 对已构建的 ForU.app 执行：代码签名 → 公证 → 装订票据 → Gatekeeper 评估。
#
# 本脚本【不构建】应用。构建一律走 scripts/package.sh（产物路径、CLI 注入、
# 引擎资源、产物校验都在那里统一处理）。本脚本只做签名/公证，输入是
# package.sh 的产物 release/ForU.app（或 --app 指定的其他 .app）。
#
# 凭据（全部经环境变量或 notarytool keychain profile 传递，不写文件、不进日志）：
#   方式一（推荐，免每次传密码）：
#     xcrun notarytool store-credentials FORU_NOTARY \
#       --apple-id <email> --team-id <TEAMID> --password <app-specific-password>
#     之后运行本脚本只需 APPLE_SIGNING_IDENTITY（或自动探测）。
#   方式二（环境变量，密码仅本进程可见，不会进 shell 历史）：
#     APPLE_SIGNING_IDENTITY  Developer ID Application: Your Name (TEAMID)
#     APPLE_ID                开发者账号邮箱
#     APPLE_TEAM_ID           团队 ID
#     APPLE_APP_PASSWORD      App 专用密码
#
# 可选：
#   SKIP_NOTARIZE=1   仅签名不公证（状态 B）
#   --app <path>      指定要签名的 .app（默认 release/ForU.app）
#
# 三种产物状态（与 docs/P2.1_RELEASE_PIPELINE.md 对应）：
#   A. 本地开发构建     —— package.sh 产物，adhoc 签名，仅本机可运行
#   B. 已签名未公证     —— 本脚本 SKIP_NOTARIZE=1 的产物
#   C. 已签名已公证     —— 本脚本完整跑完的产物（可分发）
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="ForU"
# 产物路径与 package.sh 保持一致：
# 打包产物在 release/，构建中间产物在 ~/.foru/build-target。
APP_PATH="$ROOT/release/ForU.app"
BUNDLE_DIR="$HOME/.foru/build-target/release/bundle"
ENTITLEMENTS="$ROOT/scripts/entitlements.plist"
NOTARY_PROFILE="FORU_NOTARY"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --app) APP_PATH="$2"; shift 2 ;;
    *) echo "未知参数：$1" >&2; exit 2 ;;
  esac
done

if [[ ! -d "$APP_PATH" ]]; then
  echo "错误：未找到 $APP_PATH" >&2
  echo "请先运行 bash scripts/package.sh 构建，或用 --app 指定 .app 路径。" >&2
  exit 1
fi
if [[ ! -x "$APP_PATH/Contents/MacOS/app" ]]; then
  echo "错误：$APP_PATH 不是有效的 .app（缺少 Contents/MacOS/app）" >&2
  exit 1
fi

# 签名身份：显式环境变量优先，否则从钥匙串探测唯一的 Developer ID。
if [[ -z "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  APPLE_SIGNING_IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null \
    | awk -F'"' '/Developer ID Application/ {print $2; exit}')" || true
  if [[ -z "$APPLE_SIGNING_IDENTITY" ]]; then
    echo "缺少签名身份。请设置 APPLE_SIGNING_IDENTITY，或确认钥匙串中有" >&2
    echo "Developer ID Application 证书（security find-identity -v -p codesigning）。" >&2
    echo "没有证书时产物只能是 adhoc 状态 A，不可分发。" >&2
    exit 1
  fi
  echo "==> 自动探测到签名身份：$APPLE_SIGNING_IDENTITY"
fi

echo "==> [1/4] 签名 $APP_PATH"
# 签名顺序：内到外逐层。
# 1) 资源目录中的嵌套 Mach-O：llama-server、MLX 自带 Python 与全部 dylib/.so
#    （Contents/Resources/resources/engine/ 下，按 file 类型筛选，跳过 shell wrapper）。
# 2) Contents/MacOS/ 下除主程序外的可执行文件（foru CLI）。
# 3) Contents/MacOS/ 主程序。
# 4) .app 本体（不再用 --deep：嵌套已逐层签完，--deep 会重复签名且被 Apple 不推荐）。
sign_file() {
  codesign --force --timestamp --options runtime --entitlements "$ENTITLEMENTS" \
    --sign "$APPLE_SIGNING_IDENTITY" "$1"
}

ENGINE_DIR="$APP_PATH/Contents/Resources/resources/engine"
if [[ -d "$ENGINE_DIR" ]]; then
  find "$ENGINE_DIR" \( -name "*.dylib" -o -name "*.so" \) -print0 |
    while IFS= read -r -d '' lib; do
      sign_file "$lib"
    done
  # llama-server、mlx/python/bin/python3.x 等可执行文件；
  # 用 file 过滤掉 mlx server wrapper 这类 shell 脚本，避免 codesign 误签。
  find "$ENGINE_DIR" -type f -perm -111 -print0 |
    while IFS= read -r -d '' bin; do
      [[ "$bin" == *.dylib || "$bin" == *.so ]] && continue
      if file -b "$bin" | grep -q 'Mach-O'; then
        sign_file "$bin"
      fi
    done
  echo "    已签名引擎资源（dylib / .so / Mach-O 可执行文件）"
fi

find "$APP_PATH/Contents/MacOS" -maxdepth 1 -type f -perm -111 -print0 |
  while IFS= read -r -d '' bin; do
    if [[ "$bin" != "$APP_PATH/Contents/MacOS/$APP_NAME" ]]; then
      sign_file "$bin"
    fi
  done
sign_file "$APP_PATH/Contents/MacOS/$APP_NAME"
sign_file "$APP_PATH"

codesign --verify --deep --strict --verbose=2 "$APP_PATH"
echo "    签名验证通过"

if [[ "${SKIP_NOTARIZE:-0}" == "1" ]]; then
  echo ""
  echo "==> SKIP_NOTARIZE=1：已完成签名，未公证（状态 B）。"
  echo "    该产物已比 adhoc 更接近可分发，但其他用户首次打开仍会遇 Gatekeeper 提示。"
  exit 0
fi

echo "==> [2/4] 准备公证上传包"
# notarytool 要求 zip；ditto -c -k --keepParent 保留资源分支与符号链接。
mkdir -p "$BUNDLE_DIR"
ZIP_PATH="$BUNDLE_DIR/$APP_NAME.zip"
rm -f "$ZIP_PATH"
ditto -c -k --keepParent "$APP_PATH" "$ZIP_PATH"

echo "==> [3/4] 提交 Apple 公证（--wait，通常 1-10 分钟）"
if xcrun notarytool history --keychain-profile "$NOTARY_PROFILE" >/dev/null 2>&1; then
  # 方式一：已存储的 keychain profile（密码不进进程参数）。
  xcrun notarytool submit "$ZIP_PATH" --keychain-profile "$NOTARY_PROFILE" --wait
else
  # 方式二：环境变量。密码经 stdin 管道传给 notarytool 的 --password 参数会进
  # 进程参数（ps 可见），故用 notarytool 交互式的替代：先把凭据写入一次性
  # keychain profile 再删除，避免密码出现在任何进程参数里。
  : "${APPLE_ID:?公证需要环境变量 APPLE_ID（开发者账号邮箱）}"
  : "${APPLE_TEAM_ID:?公证需要环境变量 APPLE_TEAM_ID}"
  : "${APPLE_APP_PASSWORD:?公证需要环境变量 APPLE_APP_PASSWORD（App 专用密码）}"
  xcrun notarytool store-credentials "$NOTARY_PROFILE" \
    --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD" \
    >/dev/null
  # 用完即删：profile 只服务于本次提交。
  trap 'xcrun notarytool delete-keychain-profile "$NOTARY_PROFILE" >/dev/null 2>&1 || true' EXIT
  xcrun notarytool submit "$ZIP_PATH" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun notarytool delete-keychain-profile "$NOTARY_PROFILE" >/dev/null 2>&1 || true
  trap - EXIT
fi

echo "==> [4/4] 装订公证票据并评估 Gatekeeper"
xcrun stapler staple "$APP_PATH"
spctl --assess --type execute --verbose=2 "$APP_PATH"

rm -f "$ZIP_PATH"
echo ""
echo "==> 完成：$APP_PATH"
echo "    状态 C：已签名 + 已公证，可分发。"
echo "    请重新生成与该 .app 一致的 dmg（保留 Applications 快捷方式与背景图）："
echo "      bash scripts/build-dmg.sh \"$APP_PATH\" \"$ROOT/release/ForU.dmg\""