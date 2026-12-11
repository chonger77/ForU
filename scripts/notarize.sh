#!/usr/bin/env bash
# 构建、签名、公证并装订 macOS 应用。
# 依赖环境变量（不要在命令行里传密码）：
#   APPLE_SIGNING_IDENTITY  Developer ID Application: Your Name (TEAMID)
#   APPLE_ID                开发者账号邮箱
#   APPLE_TEAM_ID           团队 ID
#   APPLE_APP_PASSWORD      App 专用密码（appleid.apple.com 生成）
# 可选：
#   SKIP_NOTARIZE=1         仅签名不公证
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="ForU"
BUNDLE_DIR="$ROOT/src-tauri/target/release/bundle"
ENTITLEMENTS="$ROOT/scripts/entitlements.plist"

need() {
  if [[ -z "${!1:-}" ]]; then
    echo "缺少环境变量 $1。$2" >&2
    exit 1
  fi
}

if [[ -z "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  echo "缺少 APPLE_SIGNING_IDENTITY。可先运行: security find-identity -v -p codesigning" >&2
  exit 1
fi

echo "==> 构建发布包（会先执行 pnpm build）"
cd "$ROOT"
pnpm tauri build

APP_PATH="$(find "$BUNDLE_DIR/macos" -maxdepth 1 -name "*.app" -print -quit)"
if [[ -z "$APP_PATH" ]]; then
  echo "未找到 .app，检查 $BUNDLE_DIR/macos" >&2
  exit 1
fi

echo "==> 签名 $APP_PATH"
# 先签内部可执行文件与框架，再签应用本体；--deep 作为兜底。
find "$APP_PATH/Contents" \( -name "*.dylib" -o -name "*.so" -o -name "*.node" \) -print0 |
  while IFS= read -r -d '' lib; do
    codesign --force --timestamp --options runtime --entitlements "$ENTITLEMENTS" --sign "$APPLE_SIGNING_IDENTITY" "$lib"
  done

find "$APP_PATH/Contents/MacOS" -maxdepth 1 -type f -perm -111 -print0 |
  while IFS= read -r -d '' bin; do
    if [[ "$bin" != "$APP_PATH/Contents/MacOS/$APP_NAME" ]]; then
      codesign --force --timestamp --options runtime --entitlements "$ENTITLEMENTS" --sign "$APPLE_SIGNING_IDENTITY" "$bin"
    fi
  done

codesign --force --deep --timestamp --options runtime --entitlements "$ENTITLEMENTS" \
  --sign "$APPLE_SIGNING_IDENTITY" "$APP_PATH"
codesign --verify --deep --strict --verbose=2 "$APP_PATH"

if [[ "${SKIP_NOTARIZE:-0}" == "1" ]]; then
  echo "SKIP_NOTARIZE=1，跳过公证。"
  exit 0
fi

need APPLE_ID "公证需要开发者账号邮箱。"
need APPLE_TEAM_ID "公证需要团队 ID。"
need APPLE_APP_PASSWORD "公证需要 App 专用密码。"

ZIP_PATH="$BUNDLE_DIR/$APP_NAME.zip"
rm -f "$ZIP_PATH"
echo "==> 打包上传公证"
ditto -c -k --keepParent "$APP_PATH" "$ZIP_PATH"

xcrun notarytool submit "$ZIP_PATH" \
  --apple-id "$APPLE_ID" \
  --team-id "$APPLE_TEAM_ID" \
  --password "$APPLE_APP_PASSWORD" \
  --wait

echo "==> 装订公证票据"
xcrun stapler staple "$APP_PATH"
spctl --assess --type execute --verbose=4 "$APP_PATH"

echo "完成：$APP_PATH"
echo "可分发包：$BUNDLE_DIR/dmg/ 或 $ZIP_PATH"
