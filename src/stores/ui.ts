import { create } from 'zustand'
import type { View } from '../lib/types'

export type ToastKind = 'info' | 'success' | 'error'
export type Theme = 'dark' | 'light' | 'system'
/** HUD 特效强度：full=全部，lite=仅静态描边，off=关闭装饰。 */
export type FxLevel = 'full' | 'lite' | 'off'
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

const FX_KEY = 'foru-hud-fx'
function readFx(): FxLevel {
  try {
    const value = localStorage.getItem(FX_KEY)
    if (value === 'full' || value === 'lite' || value === 'off') return value
  } catch {
    /* 非浏览器环境忽略 */
  }
  return 'full'
}

function applyFx(level: FxLevel) {
  try {
    document.documentElement.setAttribute('data-fx', level)
    localStorage.setItem(FX_KEY, level)
  } catch {
    /* 非浏览器环境（如测试）忽略 */
  }
}

let currentFx: FxLevel = readFx()
applyFx(currentFx)

/** 代码块配色：只覆盖代码区与语法着色，不影响整体界面。 */
export type CodeTheme = 'graphite' | 'midnight' | 'forest' | 'sand' | 'plum' | 'frost'

export const CODE_THEMES: Array<{ id: CodeTheme; label: string; desc: string }> = [
  { id: 'graphite', label: '石墨', desc: '中性黑灰，长时间阅读最稳' },
  { id: 'midnight', label: '深空蓝', desc: '蓝灰底，关键字高亮清晰' },
  { id: 'forest', label: '森林', desc: '冷绿灰底，对比柔和' },
  { id: 'sand', label: '暖沙', desc: '暖褐底，经典复古配色' },
  { id: 'plum', label: '葡萄紫', desc: '紫调底色，强调色更跳' },
  { id: 'frost', label: '霜白', desc: '浅色代码块，截图分享清晰' },
]

const CODE_THEME_KEY = 'foru-code-theme'

function readCodeTheme(): CodeTheme {
  try {
    const value = localStorage.getItem(CODE_THEME_KEY)
    if (CODE_THEMES.some((item) => item.id === value)) return value as CodeTheme
  } catch {
    /* 非浏览器环境忽略 */
  }
  return 'graphite'
}

function applyCodeTheme(theme: CodeTheme) {
  try {
    document.documentElement.setAttribute('data-code-theme', theme)
    localStorage.setItem(CODE_THEME_KEY, theme)
  } catch {
    /* 非浏览器环境（如测试）忽略 */
  }
}

applyCodeTheme(readCodeTheme())

interface UiState {
  view: View
  sidebarOpen: boolean
  rightOpen: boolean
  onboardingOpen: boolean
  theme: Theme
  fxLevel: FxLevel
  codeTheme: CodeTheme
  setCodeTheme: (theme: CodeTheme) => void
  /** 只改变装饰层，不触发任何对话/推理相关组件重渲染。 */
  setFxLevel: (level: FxLevel) => void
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
  /** 悬浮侧栏正在播放退出动画；此期间仍需挂载侧栏，动画结束才真正卸载。 */
  sidebarClosing: boolean
  /** 退出动画结束（或被新一次悬浮打断）后收尾：真正卸载 / 取消关闭。 */
  finishSidebarClose: () => void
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
  /** 会话内消息搜索面板：与侧栏「搜索会话」不同，这里在当前会话消息正文里定位。 */
  messageSearchOpen: boolean
  setMessageSearchOpen: (open: boolean) => void
  /** 递增计数：面板用它聚焦输入框；与 focusSearch 分家，避免抢侧栏会话搜索的焦点。 */
  messageSearchFocusTick: number
  focusMessageSearch: () => void
  toasts: Toast[]
  /** 当前页面可注册离开确认；返回 false 时阻止视图切换。 */
  viewGuard: (() => boolean) | null
  setViewGuard: (guard: (() => boolean) | null) => void
  setView: (view: View) => void
  focusSearch: () => void
  toggleSidebar: () => void
  toggleRight: () => void
  closeRight: () => void
  openRight: () => void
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
/** 退出动画兜底定时器：动画事件未触发时也能收尾卸载，避免侧栏卡在关闭态。 */
let sidebarExitTimer: ReturnType<typeof setTimeout> | null = null

/** 清掉退出动画兜底定时器。 */
const clearSidebarExitTimer = () => {
  if (sidebarExitTimer) { clearTimeout(sidebarExitTimer); sidebarExitTimer = null }
}

export const useUiStore = create<UiState>((set, get) => ({
  view: 'chat',
  sidebarOpen: true,
  rightOpen: false,
  onboardingOpen: false,
  theme: currentPreference,
  fxLevel: currentFx,
  codeTheme: readCodeTheme(),
  setCodeTheme: (theme) => {
    applyCodeTheme(theme)
    set({ codeTheme: theme })
  },
  composerAction: null,
  searchFocusTick: 0,
  modelPickerOpen: false,
  setModelPickerOpen: (open) => set({ modelPickerOpen: open }),
  requestModelPicker: () => set({ modelPickerOpen: true }),
  sidebarHover: false,
  sidebarClosing: false,
  setSidebarHover: (open) => {
    if (sidebarCloseTimer) { clearTimeout(sidebarCloseTimer); sidebarCloseTimer = null }
    clearSidebarExitTimer()
    // 重新悬浮时取消进行中的退出动画，直接恢复常驻/进场态
    set({ sidebarHover: open, sidebarClosing: false })
  },
  selectMode: false,
  setSelectMode: (value) => set({ selectMode: value }),
  scheduleSidebarClose: () => {
    if (sidebarCloseTimer) clearTimeout(sidebarCloseTimer)
    sidebarCloseTimer = setTimeout(() => {
      sidebarCloseTimer = null
      // 先进入「关闭中」：侧栏继续挂载并播放退出动画，动画结束再卸载
      set({ sidebarClosing: true })
      clearSidebarExitTimer()
      sidebarExitTimer = setTimeout(() => get().finishSidebarClose(), 420)
    }, 380)
  },
  cancelSidebarClose: () => {
    if (sidebarCloseTimer) { clearTimeout(sidebarCloseTimer); sidebarCloseTimer = null }
  },
  finishSidebarClose: () => {
    clearSidebarExitTimer()
    set({ sidebarHover: false, sidebarClosing: false })
  },
  jumpTarget: null,
  requestJump: (id) => set((state) => ({
    jumpTarget: { id, seq: (state.jumpTarget?.seq ?? 0) + 1 },
  })),
  clearJumpTarget: () => set({ jumpTarget: null }),
  messageSearchOpen: false,
  setMessageSearchOpen: (open) => set({ messageSearchOpen: open }),
  messageSearchFocusTick: 0,
  focusMessageSearch: () => set((state) => ({
    messageSearchOpen: true,
    messageSearchFocusTick: state.messageSearchFocusTick + 1,
  })),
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
    clearSidebarExitTimer()
    set((state) => ({ sidebarOpen: !state.sidebarOpen, sidebarHover: false, sidebarClosing: false }))
  },
  toggleRight: () => set((state) => ({ rightOpen: !state.rightOpen })),
  closeRight: () => set({ rightOpen: false }),
  /** 明确打开右栏：Composer 的「自定义」入口跳转右栏设置时使用。 */
  openRight: () => set({ rightOpen: true }),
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
  setFxLevel: (level) => {
    currentFx = level
    applyFx(level)
    set({ fxLevel: level })
  },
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
