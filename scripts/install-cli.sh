#!/usr/bin/env bash
# 把 ForU 命令行工具安装到 PATH，让用户可以直接运行 `foru serve` / `foru launch`。
#
# 用法:
#   bash scripts/install-cli.sh [安装目录]
#
# 默认安装目录：~/.local/bin（macOS/Linux 常见用户级 bin 目录）。
# 脚本会在该目录创建指向 ForU.app/Contents/MacOS/foru 的符号链接。

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/release/ForU.app"
CLI_IN_APP="$APP/Contents/MacOS/foru"
INSTALL_DIR="${1:-$HOME/.local/bin}"
LINK="$INSTALL_DIR/foru"

if [[ ! -x "$CLI_IN_APP" ]]; then
  echo "错误：未找到 CLI 二进制 $CLI_IN_APP" >&2
  echo "请先运行 `pnpm build:app` 生成 release/ForU.app。" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
rm -f "$LINK"
ln -s "$CLI_IN_APP" "$LINK"
chmod +x "$CLI_IN_APP"

echo "已安装: $LINK -> $CLI_IN_APP"

# 提示 PATH 配置。
case ":$PATH:" in
  *":$INSTALL_DIR:"*)
    echo "安装目录已在 PATH 中。现在可以直接运行: foru help"
    ;;
  *)
    echo ""
    echo "请将安装目录加入 PATH（在 ~/.zshrc 中追加）："
    echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
    echo "然后运行: foru help"
    ;;
esac
