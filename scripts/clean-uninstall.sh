#!/usr/bin/env bash
# 干净卸载：停止进程并移除应用数据（含模型文件、日志、数据库）。
# 默认只打印将要删除的路径；加 --yes 才真正执行。
set -euo pipefail

BUNDLE_ID="com.foru.desktop"
LEGACY_BUNDLE_ID="com.localllm.desktop"
# ForU 自 v-next 起把数据放在 ~/.foru（对齐 ~/.ollama、~/.lmstudio）。
DATA_DIR="$HOME/.foru"
# 历史数据目录（升级后旧目录会改名为 .migrated 备份，一并清理）。
LEGACY_DATA_DIR="$HOME/Library/Application Support/$LEGACY_BUNDLE_ID"
LEGACY_DATA_BACKUP="$HOME/Library/Application Support/com.localllm.migrated"
CACHE_DIR="$HOME/Library/Caches/$BUNDLE_ID"
LEGACY_CACHE_DIR="$HOME/Library/Caches/$LEGACY_BUNDLE_ID"
LOG_DIR="$HOME/Library/Logs/$BUNDLE_ID"
LEGACY_LOG_DIR="$HOME/Library/Logs/$LEGACY_BUNDLE_ID"
WEBKIT_DIR="$HOME/Library/WebKit/$BUNDLE_ID"
LEGACY_WEBKIT_DIR="$HOME/Library/WebKit/$LEGACY_BUNDLE_ID"
PREFS="$HOME/Library/Preferences/$BUNDLE_ID.plist"
LEGACY_PREFS="$HOME/Library/Preferences/$LEGACY_BUNDLE_ID.plist"
SAVED="$HOME/Library/Saved Application State/$BUNDLE_ID.savedState"
LEGACY_SAVED="$HOME/Library/Saved Application State/$LEGACY_BUNDLE_ID.savedState"
AGENT="$HOME/Library/LaunchAgents/$BUNDLE_ID.autostart.plist"
LEGACY_AGENT="$HOME/Library/LaunchAgents/$LEGACY_BUNDLE_ID.autostart.plist"
PID_FILE="$DATA_DIR/engine.pid"

TARGETS=(
  "$DATA_DIR" "$LEGACY_DATA_DIR" "$LEGACY_DATA_BACKUP"
  "$CACHE_DIR" "$LEGACY_CACHE_DIR" "$LOG_DIR" "$LEGACY_LOG_DIR"
  "$WEBKIT_DIR" "$LEGACY_WEBKIT_DIR" "$PREFS" "$LEGACY_PREFS"
  "$SAVED" "$LEGACY_SAVED" "$AGENT" "$LEGACY_AGENT"
)

echo "以下内容将被移除："
for target in "${TARGETS[@]}"; do
  [[ -e "$target" ]] && echo "  - $target"
done

if [[ ! -e "$DATA_DIR" && ! -e "$LEGACY_DATA_DIR" && ! -e "$LEGACY_DATA_BACKUP" ]]; then
  echo "未发现该应用的数据目录。"
  exit 0
fi

if [[ "${1:-}" != "--yes" ]]; then
  echo
  echo "这是预演。确认要彻底删除请运行："
  echo "  $0 --yes"
  exit 0
fi

echo "==> 停止应用与推理子进程"
pkill -x "ForU" 2>/dev/null || true
pkill -x "本地模型" 2>/dev/null || true
if [[ -f "$PID_FILE" ]]; then
  PID="$(cat "$PID_FILE" 2>/dev/null || true)"
  if [[ -n "${PID:-}" ]] && kill -0 "$PID" 2>/dev/null; then
    kill -TERM "$PID" 2>/dev/null || true
    sleep 1
    kill -KILL "$PID" 2>/dev/null || true
  fi
fi

# 先卸载自启项
launchctl unload -w "$AGENT" 2>/dev/null || true
launchctl unload -w "$LEGACY_AGENT" 2>/dev/null || true

for target in "${TARGETS[@]}"; do
  if [[ -e "$target" ]]; then
    echo "  rm -rf $target"
    rm -rf "$target"
  fi
done

echo "卸载完成。应用本体请将「ForU.app」拖到废纸篓。"
