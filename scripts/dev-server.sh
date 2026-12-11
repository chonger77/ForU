#!/usr/bin/env bash
# ForU 开发服务器启动器。
# Vite 配置 strictPort: true（必须与 tauri.conf.json 的 devUrl 端口一致），
# 因此端口残留会让 beforeDevCommand 直接失败。这里在启动前清理本项目遗留的
# Vite 进程；若端口被外部进程占用，则给出明确提示而不误杀。
set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PORT=1420

pids="$(lsof -nP -iTCP:"$PORT" -sTCP:LISTEN -t 2>/dev/null || true)"

if [[ -n "$pids" ]]; then
  for pid in $pids; do
    cwd="$(lsof -p "$pid" -a -d cwd -Fn 2>/dev/null | sed -n 's/^n//p' | head -1 || true)"
    if [[ "$cwd" == "$PROJECT_ROOT" ]]; then
      echo "==> 清理占用端口 $PORT 的本项目残留 Vite 进程 (PID $pid)"
      kill "$pid" 2>/dev/null || true
    else
      echo "错误：端口 $PORT 被外部进程 PID $pid (工作目录: ${cwd:-未知}) 占用。" >&2
      echo "未自动清理。请手动停止该进程，或确认是否已有另一个 tauri dev 正在运行。" >&2
      exit 1
    fi
  done

  for _ in $(seq 1 30); do
    if [[ -z "$(lsof -nP -iTCP:"$PORT" -sTCP:LISTEN -t 2>/dev/null || true)" ]]; then
      break
    fi
    sleep 0.2
  done

  if [[ -n "$(lsof -nP -iTCP:"$PORT" -sTCP:LISTEN -t 2>/dev/null || true)" ]]; then
    echo "错误：端口 $PORT 清理后仍被占用，请手动检查。" >&2
    exit 1
  fi
fi

cd "$PROJECT_ROOT"
exec pnpm dev
