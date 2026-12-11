import { create } from 'zustand'
import type { View } from '../lib/types'

export type ToastKind = 'info' | 'success' | 'error'
export type Theme = 'dark' | 'light' | 'system'
export type ComposerAction = 'image' | 'quick'

export interface Toast {
  id: string
  kind: ToastKind
  message: string
}

const THEME_KEY = 'foru-theme'
const LEGACY_THEME_KEY = 'local-llm-theme'

const media =
  typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia('(prefers-color-scheme: dark)')
    : null

function readPreference(): Theme {
  try {
    const value = localStorage.getItem(THEME_KEY) ?? localStorage.getItem(LEGACY_THEME_KEY)
    if (value === 'light' || value === 'dark' || value === 'system') return value
  } catch {
    /* 非浏览器环境忽略 */
  }
  return 'system'
}

function resolvedTheme(pref: Theme): 'dark' | 'light' {
  if (pref === 'system') return media?.matches ? 'dark' : 'light'
  return pref
}

function applyTheme(pref: Theme) {
  try {
    document.documentElement.setAttribute('data-theme', resolvedTheme(pref))
    localStorage.setItem(THEME_KEY, pref)
  } catch {
    /* 非浏览器环境（如测试）忽略 */
  }
}

let currentPreference: Theme = readPreference()
if (media) {
  media.addEventListener('change', () => {
    if (currentPreference === 'system') applyTheme('system')
  })
}
applyTheme(currentPreference)

interface UiState {
  view: View
  sidebarOpen: boolean
  rightOpen: boolean
  onboardingOpen: boolean
  theme: Theme
  /** 由侧栏快捷入口发起、由输入框消费的一次性动作。 */
  composerAction: ComposerAction | null
  /** 递增计数：Sidebar 监听它以聚焦会话搜索框。 */
  searchFocusTick: number
  /** 顶部模型胶囊的展开状态：右栏「切换模型」也走这里，避免出现第二套选择器。 */
  modelPickerOpen: boolean
  setModelPickerOpen: (open: boolean) => void
  requestModelPicker: () => void
  /** 侧栏收起时，悬浮展开按钮显示的临时侧栏。 */
  sidebarHover: boolean
  setSidebarHover: (open: boolean) => void
  /** 会话多选模式：由对话区标题栏开关、侧栏批量操作条共享。 */
  selectMode: boolean
  setSelectMode: (value: boolean) => void
  /** 延迟关闭悬浮侧栏：给鼠标从按钮滑入侧栏留出时间。 */
  scheduleSidebarClose: () => void
  /** 取消待执行的悬浮关闭（鼠标已进入侧栏）。 */
  cancelSidebarClose: () => void
  /** 对话记录时间线请求跳转到某条消息（seq 保证重复点击也触发）。 */
  jumpTarget: { id: string; seq: number } | null
  requestJump: (id: string) => void
  /** 跳转已被列表消费：必须清除，否则发送新消息时 effect 会因 messageIds 变化重放，滚回旧消息。 */
  clearJumpTarget: () => void
  toasts: Toast[]
  /** 当前页面可注册离开确认；返回 false 时阻止视图切换。 */
  viewGuard: (() => boolean) | null
  setViewGuard: (guard: (() => boolean) | null) => void
  setView: (view: View) => void
  focusSearch: () => void
  toggleSidebar: () => void
  toggleRight: () => void
  closeRight: () => void
  setTheme: (theme: Theme) => void
  cycleTheme: () => void
  toggleTheme: () => void
  requestComposerAction: (action: ComposerAction) => void
  clearComposerAction: () => void
  openOnboarding: () => void
  closeOnboarding: () => void
  toast: (kind: ToastKind, message: string) => void
  dismissToast: (id: string) => void
}

/** 悬浮关闭定时器：鼠标离开触发展开按钮后延迟收起，便于滑入侧栏。 */
let sidebarCloseTimer: ReturnType<typeof setTimeout> | null = null

export const useUiStore = create<UiState>((set, get) => ({
  view: 'chat',
  sidebarOpen: true,
  rightOpen: false,
  onboardingOpen: false,
  theme: currentPreference,
  composerAction: null,
  searchFocusTick: 0,
  modelPickerOpen: false,
  setModelPickerOpen: (open) => set({ modelPickerOpen: open }),
  requestModelPicker: () => set({ modelPickerOpen: true }),
  sidebarHover: false,
  setSidebarHover: (open) => {
    if (sidebarCloseTimer) { clearTimeout(sidebarCloseTimer); sidebarCloseTimer = null }
    set({ sidebarHover: open })
  },
  selectMode: false,
  setSelectMode: (value) => set({ selectMode: value }),
  scheduleSidebarClose: () => {
    if (sidebarCloseTimer) clearTimeout(sidebarCloseTimer)
    sidebarCloseTimer = setTimeout(() => {
      sidebarCloseTimer = null
      set({ sidebarHover: false })
    }, 380)
  },
  cancelSidebarClose: () => {
    if (sidebarCloseTimer) { clearTimeout(sidebarCloseTimer); sidebarCloseTimer = null }
  },
  jumpTarget: null,
  requestJump: (id) => set((state) => ({
    jumpTarget: { id, seq: (state.jumpTarget?.seq ?? 0) + 1 },
  })),
  clearJumpTarget: () => set({ jumpTarget: null }),
  toasts: [],
  viewGuard: null,
  setViewGuard: (guard) => set({ viewGuard: guard }),
  setView: (view) => {
    const guard = get().viewGuard
    if (guard && get().view !== view && !guard()) return
    set({ view })
  },
  focusSearch: () => set((state) => ({ searchFocusTick: state.searchFocusTick + 1 })),
  toggleSidebar: () => {
    if (sidebarCloseTimer) { clearTimeout(sidebarCloseTimer); sidebarCloseTimer = null }
    set((state) => ({ sidebarOpen: !state.sidebarOpen, sidebarHover: false }))
  },
  toggleRight: () => set((state) => ({ rightOpen: !state.rightOpen })),
  closeRight: () => set({ rightOpen: false }),
  setTheme: (theme) => {
    currentPreference = theme
    applyTheme(theme)
    set({ theme })
  },
  cycleTheme: () => {
    const order: Theme[] = ['system', 'dark', 'light']
    const next = order[(order.indexOf(get().theme) + 1) % order.length]
    currentPreference = next
    applyTheme(next)
    set({ theme: next })
  },
  toggleTheme: () => get().cycleTheme(),
  requestComposerAction: (action) => set({ composerAction: action }),
  clearComposerAction: () => set({ composerAction: null }),
  openOnboarding: () => set({ onboardingOpen: true }),
  closeOnboarding: () => set({ onboardingOpen: false }),
  toast: (kind, message) => {
    const id = crypto.randomUUID()
    set((state) => ({ toasts: [...state.toasts, { id, kind, message }] }))
    window.setTimeout(() => {
      if (get().toasts.some((t) => t.id === id)) {
        set((state) => ({ toasts: state.toasts.filter((t) => t.id !== id) }))
      }
    }, kind === 'error' ? 7000 : 3800)
  },
  dismissToast: (id) => set((state) => ({ toasts: state.toasts.filter((t) => t.id !== id) })),
}))
