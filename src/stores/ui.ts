import { create } from 'zustand'
import { readSeasonalPreference, writeSeasonalPreference, type SeasonalPreference } from '../lib/seasonalTheme'
import type { View } from '../lib/types'

export type ToastKind = 'info' | 'success' | 'error'
export type Theme = 'dark' | 'light' | 'system'
/** HUD 特效强度：full=全部，lite=仅静态描边，off=关闭装饰。 */
export type FxLevel = 'full' | 'lite' | 'off'
export type ComposerAction = 'image'

export interface Toast {
  id: string
  kind: ToastKind
  message: string
  /** 相同消息在存活期内的合并次数；>1 时展示 ×N 徽标。 */
  count?: number
  /** 可重试/可跟进的错误提示：在提示条内提供一次直接动作。 */
  action?: { label: string; onClick: () => void }
}

/** 同屏最多保留的 toast 条数：再多会淹没对话区右上角，反而不及无提示。 */
const MAX_TOASTS = 5
/** 每条 toast 的自动消失定时器：去重/超限移除时同步清掉，避免空跑回调。 */
const toastTimers = new Map<string, ReturnType<typeof setTimeout>>()

function clearToastTimer(id: string) {
  const timer = toastTimers.get(id)
  if (timer !== undefined) {
    clearTimeout(timer)
    toastTimers.delete(id)
  }
}

/** 安排一条 toast 的自动消失；回调里读最新 state，故不必向 create 闭包传 set/get。 */
function scheduleToastDismiss(id: string, kind: ToastKind) {
  clearToastTimer(id)
  const timer = setTimeout(() => {
    toastTimers.delete(id)
    if (useUiStore.getState().toasts.some((t) => t.id === id)) {
      useUiStore.setState((state) => ({ toasts: state.toasts.filter((t) => t.id !== id) }))
    }
  }, kind === 'error' ? 12000 : 3800)
  toastTimers.set(id, timer)
}

const THEME_KEY = 'foru-theme'
const LEGACY_THEME_KEY = 'local-llm-theme'
/** Agent 任务页绑定的工作目录与最近选择：跨视图切换保留，不依赖当前会话。 */
const TASKS_WORKSPACE_KEY = 'foru-tasks-workspace'
const TASKS_RECENT_KEY = 'foru-tasks-workspaces'
const TASKS_RECENT_LIMIT = 6

/** 可拖拽面板宽度：与 rebuild.css / tokens.css 的默认宽度保持一致。 */
const PANEL_WIDTHS_KEY = 'foru-panel-widths'
/** 最小宽度保证底部 6 个 Dock 图标（含偏好设置）完整显示，不被裁切。 */
export const SIDEBAR_WIDTH = { min: 248, max: 420, default: 252 } as const
export const RIGHT_PANEL_WIDTH = { min: 260, max: 520, default: 300 } as const

export interface PanelWidths {
  sidebar: number
  right: number
}

function readPanelWidths(): PanelWidths {
  const fallback: PanelWidths = { sidebar: SIDEBAR_WIDTH.default, right: RIGHT_PANEL_WIDTH.default }
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(PANEL_WIDTHS_KEY) ?? 'null')
    if (!parsed || typeof parsed !== 'object') return fallback
    const { sidebar, right } = parsed as Record<string, unknown>
    return {
      sidebar: typeof sidebar === 'number' && Number.isFinite(sidebar)
        ? Math.round(Math.max(SIDEBAR_WIDTH.min, Math.min(SIDEBAR_WIDTH.max, sidebar)))
        : fallback.sidebar,
      right: typeof right === 'number' && Number.isFinite(right)
        ? Math.round(Math.max(RIGHT_PANEL_WIDTH.min, Math.min(RIGHT_PANEL_WIDTH.max, right)))
        : fallback.right,
    }
  } catch {
    return fallback
  }
}

function persistPanelWidths(widths: PanelWidths) {
  try { localStorage.setItem(PANEL_WIDTHS_KEY, JSON.stringify(widths)) } catch { /* 隐私模式忽略 */ }
}

/** 会话多选态：跨侧栏收起/展开与重启保留，避免误关侧栏丢失已勾选项。 */
const SESSION_SELECTION_KEY = 'foru-session-selection'
interface SessionSelection {
  selectMode: boolean
  ids: string[]
}

function readSessionSelection(): SessionSelection {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(SESSION_SELECTION_KEY) ?? 'null')
    if (!parsed || typeof parsed !== 'object') return { selectMode: false, ids: [] }
    const { selectMode, ids } = parsed as Record<string, unknown>
    return {
      selectMode: selectMode === true,
      ids: Array.isArray(ids) ? [...new Set(ids.filter((id): id is string => typeof id === 'string' && !!id))] : [],
    }
  } catch {
    return { selectMode: false, ids: [] }
  }
}

function persistSessionSelection(selection: SessionSelection) {
  try { localStorage.setItem(SESSION_SELECTION_KEY, JSON.stringify(selection)) } catch { /* 隐私模式忽略 */ }
}

function readTasksWorkspace(): string {
  try { return localStorage.getItem(TASKS_WORKSPACE_KEY) ?? '' } catch { return '' }
}

function readTasksRecent(): string[] {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(TASKS_RECENT_KEY) ?? '[]')
    if (!Array.isArray(parsed)) return []
    return parsed.filter((item): item is string => typeof item === 'string' && !!item).slice(0, TASKS_RECENT_LIMIT)
  } catch { return [] }
}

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
  /** 对话框季节性点缀偏好：auto=跟随日期 / winter=冬季雪霜 / none=关闭。 */
  seasonalDecor: SeasonalPreference
  setSeasonalDecor: (preference: SeasonalPreference) => void
  codeTheme: CodeTheme
  setCodeTheme: (theme: CodeTheme) => void
  /** 只改变装饰层，不触发任何对话/推理相关组件重渲染。 */
  setFxLevel: (level: FxLevel) => void
  /** 由侧栏快捷入口发起、由输入框消费的一次性动作。 */
  composerAction: ComposerAction | null
  /** 递增计数：Sidebar 监听它以聚焦会话搜索框。 */
  searchFocusTick: number
  /** 递增计数：Composer 监听它以聚焦输入框（新建/切换/删除会话、点选建议后）。 */
  focusComposerTick: number
  focusComposer: () => void
  /** 顶部模型胶囊的展开状态：右栏「切换模型」也走这里，避免出现第二套选择器。 */
  modelPickerOpen: boolean
  setModelPickerOpen: (open: boolean) => void
  requestModelPicker: () => void
  /** 侧栏与检查器宽度（可拖拽调整并持久化）。 */
  panelWidths: PanelWidths
  setPanelWidth: (which: keyof PanelWidths, width: number) => void
  resetPanelWidth: (which: keyof PanelWidths) => void
  /** 侧栏收起时，悬浮展开按钮显示的临时侧栏。 */
  sidebarHover: boolean
  setSidebarHover: (open: boolean) => void
  /** 悬浮侧栏正在播放退出动画；此期间仍需挂载侧栏，动画结束才真正卸载。 */
  sidebarClosing: boolean
  /** 退出动画结束（或被新一次悬浮打断）后收尾：真正卸载 / 取消关闭。 */
  finishSidebarClose: () => void
  /** 会话多选模式与已勾选项：由 ui store 统一持有并持久化。 */
  selectMode: boolean
  selectedSessionIds: string[]
  setSelectMode: (value: boolean) => void
  enterSelectMode: () => void
  exitSelectMode: () => void
  toggleSessionSelected: (id: string) => void
  /** 收起态悬浮侧栏把滚轮转发给消息列表；由 MessageList 注册真实滚动容器。 */
  dockScrollTarget: HTMLElement | null
  setDockScrollTarget: (el: HTMLElement | null) => void
  /** Agent 任务页绑定的本地工作目录；切换页面不丢失，创建任务时作为默认值。 */
  tasksWorkspacePath: string
  tasksRecentWorkspaces: string[]
  setTasksWorkspacePath: (path: string) => void
  /** 侧栏 Dock 任务角标：等待审批优先于执行中，由任务页轮询写入。 */
  dockTaskCounts: { running: number; approval: number }
  setDockTaskCounts: (counts: { running: number; approval: number }) => void
  /** 侧栏 Dock 环境异常点：仅异常时点亮，正常状态保持安静。 */
  dockHealth: { runtimes: boolean; mirrors: boolean; diagnostics: boolean }
  setDockHealth: (patch: Partial<{ runtimes: boolean; mirrors: boolean; diagnostics: boolean }>) => void
  /** 延迟关闭悬浮侧栏：给鼠标从按钮滑入侧栏留出时间。 */
  scheduleSidebarClose: () => void
  /** 取消待执行的悬浮关闭（鼠标已进入侧栏）。 */
  cancelSidebarClose: () => void
  /** 对话记录时间线请求跳转到某条消息（seq 保证重复点击也触发）。 */
  jumpTarget: { id: string; seq: number } | null
  requestJump: (id: string) => void
  /** 会话内搜索命中思考内容时展开思考块并高亮关键词（独立于 jumpTarget，不会被列表消费时清除）。 */
  thinkingSearch: { id: string; query: string; seq: number } | null
  requestThinkingSearch: (id: string, query: string) => void
  clearThinkingSearch: () => void
  /** 跳转已被列表消费：必须清除，否则发送新消息时 effect 会因 messageIds 变化重放，滚回旧消息。 */
  clearJumpTarget: () => void
  /** 快捷键总览弹窗（⌘? / 设置页入口）。 */
  shortcutsOpen: boolean
  setShortcutsOpen: (open: boolean) => void
  /** 会话内消息搜索面板：与侧栏「搜索会话」不同，这里在当前会话消息正文里定位。 */
  messageSearchOpen: boolean
  setMessageSearchOpen: (open: boolean) => void
  /** 递增计数：面板用它聚焦输入框；与 focusSearch 分家，避免抢侧栏会话搜索的焦点。 */
  messageSearchFocusTick: number
  focusMessageSearch: () => void
  toasts: Toast[]
  /** 当前页面可注册离开确认；返回 false 时阻止视图切换。 */
  viewGuard: ((view: View) => boolean) | null
  setViewGuard: (guard: ((view: View) => boolean) | null) => void
  /** 被 viewGuard 拦截时返回 false，供调用方决定是否收起飞出侧栏等临时 UI。 */
  setView: (view: View) => boolean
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
  toast: (kind: ToastKind, message: string, action?: Toast['action']) => void
  dismissToast: (id: string) => void
  /** 悬停暂停自动消失；离开后按该级别的时长重新计时。 */
  pauseToast: (id: string) => void
  resumeToast: (id: string, kind: ToastKind) => void
}

/**
 * 统一 Esc 栈：浮层按打开顺序入栈，最顶层优先消费 Esc；
 * 避免依赖 window 监听器的注册顺序（捕获/冒泡混用）导致「关浮层同时停止生成」。
 * 返回 true 表示已消费，不再向下传递。
 */
type EscHandler = (event: KeyboardEvent) => boolean
const escStack: EscHandler[] = []
export function pushEscHandler(handler: EscHandler): () => void {
  escStack.push(handler)
  return () => {
    const index = escStack.lastIndexOf(handler)
    if (index >= 0) escStack.splice(index, 1)
  }
}
export function dispatchEsc(event: KeyboardEvent): boolean {
  for (let i = escStack.length - 1; i >= 0; i--) {
    if (escStack[i](event)) return true
  }
  return false
}

/** 悬浮关闭定时器：鼠标离开触发展开按钮后延迟收起，便于滑入侧栏。 */
let sidebarCloseTimer: ReturnType<typeof setTimeout> | null = null
/** 退出动画兜底定时器：动画事件未触发时也能收尾卸载，避免侧栏卡在关闭态。 */
let sidebarExitTimer: ReturnType<typeof setTimeout> | null = null

/**
 * 跳转请求序号：必须单调递增，且不能被 clearJumpTarget 复位。
 * 旧实现从 jumpTarget?.seq + 1 派生，跳转一被消费（target 置 null）序号就退回 1，
 * 而 MessageList 的 consumedJumpSeq 是单调的——下一次点击的 seq=1 会被误判成
 * 「上一次的重放」直接 return，表现为「点一下没反应、要点两次」。
 */
let jumpSeq = 0

/** 清掉退出动画兜底定时器。 */
const clearSidebarExitTimer = () => {
  if (sidebarExitTimer) { clearTimeout(sidebarExitTimer); sidebarExitTimer = null }
}

/** 窄屏抽屉互斥断点：与 redesign.css 的 <1180px 断点保持一致。 */
const DRAWER_BREAKPOINT = 1180
function isDrawerViewport(): boolean {
  return typeof window !== 'undefined' && window.innerWidth < DRAWER_BREAKPOINT
}
function stopSidebarTimers() {
  if (sidebarCloseTimer) { clearTimeout(sidebarCloseTimer); sidebarCloseTimer = null }
  clearSidebarExitTimer()
}

const initialSelection = readSessionSelection()

export const useUiStore = create<UiState>((set, get) => ({
  view: 'chat',
  sidebarOpen: true,
  rightOpen: false,
  onboardingOpen: false,
  theme: currentPreference,
  fxLevel: currentFx,
  seasonalDecor: readSeasonalPreference(),
  setSeasonalDecor: (preference) => {
    writeSeasonalPreference(preference)
    set({ seasonalDecor: preference })
  },
  codeTheme: readCodeTheme(),
  setCodeTheme: (theme) => {
    applyCodeTheme(theme)
    set({ codeTheme: theme })
  },
  composerAction: null,
  searchFocusTick: 0,
  focusComposerTick: 0,
  focusComposer: () => set((state) => ({ focusComposerTick: state.focusComposerTick + 1 })),
  modelPickerOpen: false,
  setModelPickerOpen: (open) => set({ modelPickerOpen: open }),
  requestModelPicker: () => set({ modelPickerOpen: true }),
  panelWidths: readPanelWidths(),
  setPanelWidth: (which, width) => {
    const bounds = which === 'sidebar' ? SIDEBAR_WIDTH : RIGHT_PANEL_WIDTH
    const clamped = Math.round(Math.max(bounds.min, Math.min(bounds.max, width)))
    const next = { ...get().panelWidths, [which]: clamped }
    persistPanelWidths(next)
    set({ panelWidths: next })
  },
  resetPanelWidth: (which) => {
    const next = { ...get().panelWidths, [which]: which === 'sidebar' ? SIDEBAR_WIDTH.default : RIGHT_PANEL_WIDTH.default }
    persistPanelWidths(next)
    set({ panelWidths: next })
  },
  sidebarHover: false,
  sidebarClosing: false,
  setSidebarHover: (open) => {
    if (sidebarCloseTimer) { clearTimeout(sidebarCloseTimer); sidebarCloseTimer = null }
    clearSidebarExitTimer()
    // 重新悬浮时取消进行中的退出动画，直接恢复常驻/进场态
    set({ sidebarHover: open, sidebarClosing: false })
  },
  selectMode: initialSelection.selectMode,
  selectedSessionIds: initialSelection.ids,
  setSelectMode: (value) => {
    const selectedSessionIds = value ? get().selectedSessionIds : []
    persistSessionSelection({ selectMode: value, ids: selectedSessionIds })
    set({ selectMode: value, selectedSessionIds })
  },
  enterSelectMode: () => {
    persistSessionSelection({ selectMode: true, ids: [] })
    set({ selectMode: true, selectedSessionIds: [] })
  },
  exitSelectMode: () => {
    persistSessionSelection({ selectMode: false, ids: [] })
    set({ selectMode: false, selectedSessionIds: [] })
  },
  toggleSessionSelected: (id) => {
    const current = get().selectedSessionIds
    const next = current.includes(id) ? current.filter((item) => item !== id) : [...current, id]
    persistSessionSelection({ selectMode: true, ids: next })
    set({ selectMode: true, selectedSessionIds: next })
  },
  dockScrollTarget: null,
  setDockScrollTarget: (el) => set({ dockScrollTarget: el }),
  tasksWorkspacePath: readTasksWorkspace(),
  tasksRecentWorkspaces: readTasksRecent(),
  setTasksWorkspacePath: (path) => {
    const trimmed = path.trim()
    try {
      if (trimmed) localStorage.setItem(TASKS_WORKSPACE_KEY, trimmed)
      else localStorage.removeItem(TASKS_WORKSPACE_KEY)
      const recent = trimmed
        ? [trimmed, ...get().tasksRecentWorkspaces.filter((item) => item !== trimmed)].slice(0, TASKS_RECENT_LIMIT)
        : get().tasksRecentWorkspaces
      localStorage.setItem(TASKS_RECENT_KEY, JSON.stringify(recent))
      set({ tasksWorkspacePath: trimmed, tasksRecentWorkspaces: recent })
    } catch {
      set({ tasksWorkspacePath: trimmed })
    }
  },
  dockTaskCounts: { running: 0, approval: 0 },
  setDockTaskCounts: (counts) => set({ dockTaskCounts: counts }),
  dockHealth: { runtimes: false, mirrors: false, diagnostics: false },
  setDockHealth: (patch) => set((state) => ({ dockHealth: { ...state.dockHealth, ...patch } })),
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
  requestJump: (id) => set(() => ({
    jumpTarget: { id, seq: ++jumpSeq },
  })),
  clearJumpTarget: () => set({ jumpTarget: null }),
  thinkingSearch: null,
  requestThinkingSearch: (id, query) => set(() => ({
    thinkingSearch: { id, query, seq: ++jumpSeq },
  })),
  clearThinkingSearch: () => set({ thinkingSearch: null }),
  shortcutsOpen: false,
  setShortcutsOpen: (open) => set({ shortcutsOpen: open }),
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
    if (guard && get().view !== view && !guard(view)) return false
    set({ view })
    return true
  },
  focusSearch: () =>
    // 侧栏关闭时先打开，否则 tick 被未挂载的 Sidebar 丢弃，⌘K 静默无反应。
    set((state) => ({
      searchFocusTick: state.searchFocusTick + 1,
      sidebarOpen: true,
      sidebarHover: false,
      // 窄屏互斥：打开左栏搜索时收起右抽屉。
      rightOpen: isDrawerViewport() ? false : state.rightOpen,
    })),
  toggleSidebar: () => {
    stopSidebarTimers()
    set((state) => {
      const nextOpen = !state.sidebarOpen
      return {
        sidebarOpen: nextOpen,
        sidebarHover: false,
        sidebarClosing: false,
        // 窄屏左右抽屉互斥，避免两个抽屉同时盖死主对话区。
        rightOpen: nextOpen && isDrawerViewport() ? false : state.rightOpen,
      }
    })
  },
  toggleRight: () => {
    const nextOpen = !get().rightOpen
    if (nextOpen && isDrawerViewport()) stopSidebarTimers()
    set(() => ({
      rightOpen: nextOpen,
      ...(nextOpen && isDrawerViewport()
        ? { sidebarOpen: false, sidebarHover: false, sidebarClosing: false }
        : {}),
    }))
  },
  closeRight: () => set({ rightOpen: false }),
  /** 明确打开右栏：Composer 的「自定义」入口跳转右栏设置时使用。 */
  openRight: () => {
    if (isDrawerViewport()) stopSidebarTimers()
    set(() => ({
      rightOpen: true,
      ...(isDrawerViewport()
        ? { sidebarOpen: false, sidebarHover: false, sidebarClosing: false }
        : {}),
    }))
  },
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
  toast: (kind, message, action) => {
    // 统一中文前缀标点：仅把「中文短语: 空格」规整为全角冒号，不影响 URL / JSON / 时间。
    message = message.replace(/^([\u4e00-\u9fa5]{2,12}):\s+/, '$1：')
    // 相同「级别 + 文案」在存活期内合并为一条：批量导出失败、多服务同步失败
    // 等场景会连续抛同一句错误，去重后只占一行并显示 ×N，不再淹没对话区。
    const existing = get().toasts.find((t) => t.kind === kind && t.message === message)
    if (existing) {
      set((state) => ({
        toasts: state.toasts.map((t) =>
          t.id === existing.id
            ? { ...t, count: (t.count ?? 1) + 1, action: t.action ?? action }
            : t,
        ),
      }))
      // 每次重复都顺延消失时间：错误仍在持续发生时，提示不应在半途消失。
      scheduleToastDismiss(existing.id, kind)
      return
    }
    const id = crypto.randomUUID()
    set((state) => {
      const next = [...state.toasts, { id, kind, message, count: 1, action }]
      // 超过上限先淘汰最早的，连同它的定时器一起清掉。
      const trimmed = next.length > MAX_TOASTS ? next.slice(next.length - MAX_TOASTS) : next
      for (const t of next.slice(0, next.length - trimmed.length)) clearToastTimer(t.id)
      return { toasts: trimmed }
    })
    scheduleToastDismiss(id, kind)
  },
  dismissToast: (id) => {
    clearToastTimer(id)
    set((state) => ({ toasts: state.toasts.filter((t) => t.id !== id) }))
  },
  pauseToast: (id) => clearToastTimer(id),
  resumeToast: (id, kind) => scheduleToastDismiss(id, kind),
}))
