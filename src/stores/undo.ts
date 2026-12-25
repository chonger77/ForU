import { create } from 'zustand'

/**
 * 全站文件撤销状态：工具卡单步撤销、本轮一键撤销、逐文件撤销共享同一份记录。
 * 任一入口撤销成功后，其余入口立即同步为「已撤销」，避免对同一文件重复发 IPC。
 * 键为 `${sessionId}\0${path}`，切换会话互不干扰。
 */
export function undoKey(sessionId: string, path: string): string {
  return `${sessionId}\u0000${path}`
}

interface UndoState {
  undone: Record<string, boolean>
  busy: Record<string, boolean>
  markUndone: (sessionId: string, paths: string[]) => void
  setBusy: (sessionId: string, paths: string[], busy: boolean) => void
}

export const useUndoStore = create<UndoState>((set) => ({
  undone: {},
  busy: {},
  markUndone: (sessionId, paths) => set((state) => {
    const next = { ...state.undone }
    for (const path of paths) next[undoKey(sessionId, path)] = true
    return { undone: next }
  }),
  setBusy: (sessionId, paths, busy) => set((state) => {
    const next = { ...state.busy }
    for (const path of paths) {
      const key = undoKey(sessionId, path)
      if (busy) next[key] = true
      else delete next[key]
    }
    return { busy: next }
  }),
}))
