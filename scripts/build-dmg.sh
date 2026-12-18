#!/usr/bin/env bash
# 生成一个「可直接拖入 Applications」的 macOS 安装镜像。
#
# 与直接 `hdiutil create -srcfolder ForU.app` 的区别：
#   - 卷内附带指向 /Applications 的符号链接（Finder 里显示为 Applications 文件夹）
#   - 带背景图与提示文字，图标按「左 ForU / 右 Applications」排列
#   - 用户打开 DMG 后拖一下即完成安装，符合常见 macOS 应用的安装体验
#
# 用法：
#   bash scripts/build-dmg.sh <ForU.app 路径> <输出 dmg 路径> [卷名] [背景 png]
#
# 实现说明：
#   1. 先用 staging 目录 + hdiutil 生成可读写 UDRW 镜像（此时已含 Applications 链接与背景图）。
#   2. 挂载镜像，用 Finder AppleScript 写入 .DS_Store（背景、图标位置、窗口大小）。
#   3. 卸载后 convert 成 UDZO 压缩只读镜像。
#   4. 若当前环境没有 GUI 会话（如 CI/SSH），第 2 步会失败，此时降级：
#      镜像仍含 Applications 链接，用户打开后依然可以拖动安装，只是没有背景布局。
#      降级会打印明确提示，不会静默产出「只有一个图标」的 DMG。
set -euo pipefail

usage() {
  echo "用法: bash scripts/build-dmg.sh <ForU.app 路径> <输出 dmg 路径> [卷名] [背景 png]" >&2
  exit 2
}

[[ $# -ge 2 ]] || usage
APP_PATH="$1"
OUTPUT_DMG="$2"
VOLNAME="${3:-ForU}"
BACKGROUND_PNG="${4:-}"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if [[ -z "$BACKGROUND_PNG" ]]; then
  BACKGROUND_PNG="$ROOT/src-tauri/icons/dmg-background.png"
fi

if [[ ! -d "$APP_PATH" ]]; then
  echo "错误：找不到 .app：$APP_PATH" >&2
  exit 1
fi
if [[ ! -f "$BACKGROUND_PNG" ]]; then
  echo "错误：找不到 DMG 背景图：$BACKGROUND_PNG" >&2
  echo "可用 swift scripts/generate-dmg-background.swift <路径> 重新生成。" >&2
  exit 1
fi

APP_BASENAME="$(basename "$APP_PATH")"
TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/foru-dmg.XXXXXX")"
STAGING="$TMP_ROOT/staging"
RDM_DMG="$TMP_ROOT/${VOLNAME}-rw.dmg"
MOUNT_POINT="$TMP_ROOT/mount"
cleanup() {
  # 先确保镜像已卸载，否则临时目录删不掉、也占着 /dev 设备。
  if [[ -d "$MOUNT_POINT" ]] && /usr/bin/hdiutil info 2>/dev/null | grep -q "$MOUNT_POINT"; then
    /usr/bin/hdiutil detach "$MOUNT_POINT" -force >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

echo "==> 准备 DMG 内容（$APP_BASENAME + Applications 链接 + 背景图）"
mkdir -p "$STAGING/.background"
cp -R "$APP_PATH" "$STAGING/$APP_BASENAME"
# 关键：符号链接指向系统 Applications，Finder 会显示为可拖入的文件夹。
ln -s /Applications "$STAGING/Applications"
cp "$BACKGROUND_PNG" "$STAGING/.background/background.png"

echo "==> 生成可读写镜像"
/usr/bin/hdiutil create -volname "$VOLNAME" -srcfolder "$STAGING" -ov -format UDRW "$RDM_DMG" >/dev/null

echo "==> 挂载镜像并设置 Finder 视图"
mkdir -p "$MOUNT_POINT"
if ! /usr/bin/hdiutil attach "$RDM_DMG" -mountpoint "$MOUNT_POINT" -nobrowse -noautoopen >/dev/null; then
  echo "错误：无法挂载临时 DMG 镜像" >&2
  exit 1
fi

# 用 osascript 给卷写入 Finder 视图设置（.DS_Store）。
# 注意：tell disk 用卷名定位，position 是图标「左上角」在内容区的坐标。
# 图标大小 128：ForU {100,200}、Applications {460,200}，中心约 (164,264)/(524,264)，
# 与背景图箭头 y=264 对齐；窗口 bounds 是 {左,上,右,下}，高 450 对应内容区约 420。
LAYOUT_SCRIPT=$(cat <<APPLESCRIPT
on run argv
  set volumeName to item 1 of argv
  set appName to item 2 of argv
  tell application "Finder"
    tell disk volumeName
      open
      delay 1
      set current view of container window to icon view
      set toolbar visible of container window to false
      set statusbar visible of container window to false
      set the bounds of container window to {100, 100, 760, 550}
      set viewOptions to the icon view options of container window
      set arrangement of viewOptions to not arranged
      set icon size of viewOptions to 128
      set shows icon preview of viewOptions to true
      try
        set background picture of viewOptions to file ".background:background.png"
      end try
      delay 0.5
      try
        set position of item appName of container window to {100, 200}
        set position of item "Applications" of container window to {460, 200}
      end try
      close
      update without registering applications
      delay 1
    end tell
  end tell
end run
APPLESCRIPT
)

LAYOUT_OK=1
# 只捕获 stderr 用于诊断；stdout 丢弃，避免 Finder 的日志污染打包输出。
LAYOUT_ERR="$(/usr/bin/osascript - "$VOLNAME" "$APP_BASENAME" <<<"$LAYOUT_SCRIPT" 2>&1 >/dev/null)" || LAYOUT_OK=0

echo "==> 卸载并压缩为最终镜像"
if ! /usr/bin/hdiutil detach "$MOUNT_POINT" -force >/dev/null 2>&1; then
  echo "错误：无法卸载临时 DMG 镜像" >&2
  exit 1
fi

mkdir -p "$(dirname "$OUTPUT_DMG")"
# 覆盖已有产物前先备份（与 package.sh 的策略一致），方便用户直接重跑本脚本刷新布局。
if [[ -f "$OUTPUT_DMG" ]]; then
  OUT_DIR="$(dirname "$OUTPUT_DMG")"
  mkdir -p "$OUT_DIR/.previous"
  mv "$OUTPUT_DMG" "$OUT_DIR/.previous/$(basename "$OUTPUT_DMG").bak-$(date +%Y%m%d-%H%M%S)"
fi
if ! /usr/bin/hdiutil convert "$RDM_DMG" -format UDZO -o "$OUTPUT_DMG" >/dev/null; then
  echo "错误：DMG 压缩失败" >&2
  exit 1
fi

if [[ ! -s "$OUTPUT_DMG" ]] || ! /usr/bin/hdiutil imageinfo "$OUTPUT_DMG" >/dev/null 2>&1; then
  echo "错误：最终 DMG 校验失败" >&2
  exit 1
fi

if [[ "$LAYOUT_OK" == "1" ]]; then
  echo "    DMG 布局已设置：背景图 + ForU / Applications 图标位置"
else
  echo "    注意：当前环境无法驱动 Finder 写入背景布局（常见于无 GUI 会话/CI）。" >&2
  if [[ -n "${LAYOUT_ERR:-}" ]]; then
    echo "    原因：$(printf '%s' "$LAYOUT_ERR" | head -n 1)" >&2
  fi
  echo "    DMG 内已包含 Applications 链接，拖入安装仍可用，只是没有背景图。" >&2
  echo "    在桌面会话中重新运行本脚本即可获得完整布局。" >&2
fi
echo "    DMG 已生成：$OUTPUT_DMG"
