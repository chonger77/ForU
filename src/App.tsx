import { Component, Suspense, lazy, useEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react'
import { listen } from '@tauri-apps/api/event'
import type { Capabilities, EngineStatus } from './lib/types'
import { errorMessage, ipc, startTopBarDrag } from './lib/ipc'
import { createNewSession } from './lib/newSession'
import { ChatView } from './components/chat/ChatView'
import { Sidebar } from './components/layout/Sidebar'
import { RightPanel } from './components/layout/RightPanel'
import { ChatHeader } from './components/chat/ChatHeader'
import { ConversationTimeline } from './components/chat/ConversationTimeline'
import { Toasts } from './components/ui/Toasts'
import { Resizer } from './components/ui/Resizer'
import { ShortcutsHelp } from './components/ui/ShortcutsHelp'
import { TooltipProvider } from './components/ui/Tooltip'
import { AlertIcon } from './components/ui/icons'
import { Button, LoadingState } from './components/ui/primitives'
import { useChatStore } from './stores/chat'
import { useGithubAccelStore } from './stores/githubAccel'
import { useModelsStore } from './stores/models'
import { useRuntimeStore } from './stores/runtime'
import { useSettingsStore } from './stores/settings'
import { dispatchEsc, RIGHT_PANEL_WIDTH, SIDEBAR_WIDTH, useUiStore } from './stores/ui'
import { OnboardingView } from './views/OnboardingView'

// 非对话视图按需加载：这些页面首屏用不到，拆成独立 chunk 后首屏主包明显变小。
// 各视图用具名导出，这里映射成 lazy 需要的 default 形态。
const TasksView = lazy(() => import('./views/TasksView').then((m) => ({ default: m.TasksView })))
const ModelsView = lazy(() => import('./views/ModelsView').then((m) => ({ default: m.ModelsView })))
const SettingsView = lazy(() => import('./views/SettingsView').then((m) => ({ default: m.SettingsView })))
const DiagnosticsView = lazy(() => import('./views/DiagnosticsView').then((m) => ({ default: m.DiagnosticsView })))
const RuntimesView = lazy(() => import('./views/RuntimesView').then((m) => ({ default: m.RuntimesView })))
const MirrorsView = lazy(() => import('./views/MirrorsView').then((m) => ({ default: m.MirrorsView })))

/** 后台服务状态轮询间隔：有服务在跑时 5s，空闲时 30s。 */
const POLL_ACTIVE_MS = 5000
const POLL_IDLE_MS = 30000

/** 懒加载视图的加载文案（与各页 PageFrame 的标题一致）。 */
const VIEW_LABELS: Record<string, string> = {
  tasks: 'Agent 任务',
  models: '模型库',
  settings: '偏好设置',
  diagnostics: '诊断中心',
  runtimes: '运行时中心',
  mirrors: '网络与换源',
}

/** 懒加载视图的兜底：沿用共享加载骨架，避免切页时白屏。 */
function ViewLoading({ label }: { label: string }) {
  return <LoadingState label={`${label}加载中…`} compact />
}

/** 读取最近一次渲染异常的组件栈（componentDidCatch 落盘），供错误页展示。 */
function sessionSafeStack(): string {
  try {
    const raw = sessionStorage.getItem('foru:last-render-error')
    if (!raw) return ''
    const parsed = JSON.parse(raw) as { componentStack?: string }
    return parsed.componentStack ?? ''
  } catch {
    return ''
  }
}

/** 防止单个组件渲染异常导致整窗白屏；数据仍在 SQLite，重载安全。 */
class ErrorBoundary extends Component<{ children: ReactNode }, { error: Error | null }> {
  state: { error: Error | null } = { error: null }

  static getDerivedStateFromError(error: Error) {
    return { error }
  }

  componentDidCatch(error: Error, info: { componentStack?: string | null }) {
    console.error('[App] 界面渲染异常', error)
    // 把完整组件栈落到本地日志，便于从「重新加载界面」后仍可追溯定位。
    console.error('[App] 组件栈', info.componentStack ?? '(无)')
    try {
      sessionStorage.setItem(
        'foru:last-render-error',
        JSON.stringify({
          at: new Date().toISOString(),
          message: error.message,
          stack: error.stack ?? '',
          componentStack: info.componentStack ?? '',
        }),
      )
    } catch {
      /* 隐私模式下 sessionStorage 不可用：忽略，上面 console 仍有完整信息 */
    }
  }

  render() {
    if (this.state.error) {
      const detail = [
        this.state.error.stack,
        sessionSafeStack(),
      ].filter(Boolean).join('\n\n')
      return (
        <div className="app-error">
          <AlertIcon size={20} />
          <div className="app-error__title">界面遇到意外错误</div>
          <div className="app-error__desc">{this.state.error.message || '未知错误'}</div>
          <details className="app-error__details">
            <summary>错误详情（可复制，用于反馈定位）</summary>
            <pre>{detail}</pre>
          </details>
          <div className="app-error__desc">
            对话与设置保存在本机数据库中，不会因此丢失。可重新加载界面继续。
          </div>
          <Button variant="primary" onClick={() => window.location.reload()}>
            重新加载界面
          </Button>
        </div>
      )
    }
    return this.props.children
  }
}

export default function App() {
  const view = useUiStore((s) => s.view)
  const setView = useUiStore((s) => s.setView)
  const sidebarOpen = useUiStore((s) => s.sidebarOpen)
  const shortcutsOpen = useUiStore((s) => s.shortcutsOpen)
  const setShortcutsOpen = useUiStore((s) => s.setShortcutsOpen)
  const sidebarHover = useUiStore((s) => s.sidebarHover)
  const rightOpen = useUiStore((s) => s.rightOpen)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const scheduleSidebarClose = useUiStore((s) => s.scheduleSidebarClose)
  const onboardingOpen = useUiStore((s) => s.onboardingOpen)
  const openOnboarding = useUiStore((s) => s.openOnboarding)
  const toast = useUiStore((s) => s.toast)

  const stop = useChatStore((s) => s.stop)
  const streaming = useChatStore((s) => s.streaming)
  const setEngine = useModelsStore((s) => s.setEngine)

  const initialized = useRef(false)

  useEffect(() => {
    let disposed = false
    const unlisten: Array<() => void> = []
    let serviceRefreshTimer: number | null = null
    const subscribe = <T,>(event: string, handler: (payload: T) => void) => {
      void listen<T>(event, (notification) => handler(notification.payload)).then((off) => {
        if (disposed) off()
        else unlisten.push(off)
      }).catch((error) => console.warn(`订阅 ${event} 失败`, error))
    }
    const refreshServices = (thorough = false) => {
      void useModelsStore.getState().syncAllServices(thorough).catch((error) => {
        console.warn('同步服务状态失败', error)
      })
    }
    /** 是否有服务/引擎正在运行：决定后台轮询走快还是走慢。 */
    const hasRunningService = () => {
      const state = useModelsStore.getState()
      if (state.engine.state === 'ready' || state.engine.state === 'loading') return true
      if (state.services.ollama?.running || state.services.lmstudio?.running) return true
      return Object.values(state.providerStatusById).some((status) => status?.running)
    }
    const scheduleServiceRefresh = () => {
      if (serviceRefreshTimer !== null) return
      serviceRefreshTimer = window.setTimeout(() => {
        serviceRefreshTimer = null
        refreshServices(true)
      }, 120)
    }
    const onFocus = () => refreshServices()
    const onVisibility = () => {
      if (document.visibilityState === 'visible') refreshServices()
    }

    subscribe<EngineStatus>('engine:status', (payload) => {
      setEngine(payload)
      // 模型就绪后自动补发加载窗口期缓冲的输入；drainQueue 自带
      // streaming/串行守卫，ensure_ready 触发的 ready 不会重复出队。
      if (payload.state === 'ready') void useChatStore.getState().drainQueue()
    })
    subscribe<Capabilities>('engine:capabilities', (payload) => {
      useModelsStore.setState((state) => ({
        engine: { ...state.engine, capabilities: payload },
      }))
    })
    subscribe<{ kind: string; phase: string; running?: boolean }>('service:status', scheduleServiceRefresh)
    subscribe<{ retries: number; message?: string }>('engine:crashed', (event) => {
      toast('error', event.message ?? `内置引擎反复退出（重试 ${event.retries} 次）`)
    })
    subscribe<unknown>('engine:restarting', () => {
      toast('info', '内置引擎意外退出，正在自动重启…')
    })
    subscribe<{ minutes: number }>('engine:idle-unloaded', (event) => {
      toast('info', `引擎已空闲 ${event.minutes} 分钟，已自动卸载以节省内存`)
    })
    subscribe<{ sessionId: string; title: string }>('session:title-updated', (event) => {
      useChatStore.getState().applyGeneratedTitle(event.sessionId, event.title)
    })

    // 后台轮询改成自调度超时：有服务/引擎在跑时保持 5s（状态要跟得上），
    // 全部空闲时降到 30s，避免应用闲着也一直发 IPC。
    let pollTimer: number | null = null
    const scheduleNextPoll = () => {
      const delay = hasRunningService() ? POLL_ACTIVE_MS : POLL_IDLE_MS
      pollTimer = window.setTimeout(() => {
        pollTimer = null
        refreshServices()
        scheduleNextPoll()
      }, delay)
    }
    scheduleNextPoll()
    window.addEventListener('focus', onFocus)
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      disposed = true
      if (serviceRefreshTimer !== null) window.clearTimeout(serviceRefreshTimer)
      if (pollTimer !== null) window.clearTimeout(pollTimer)
      window.removeEventListener('focus', onFocus)
      document.removeEventListener('visibilitychange', onVisibility)
      unlisten.forEach((off) => off())
    }
  }, [setEngine, toast])

  useEffect(() => {
    if (initialized.current) return
    initialized.current = true
    void (async () => {
      const settings = useSettingsStore.getState()
      const chat = useChatStore.getState()
      const models = useModelsStore.getState()
      const settingsReady = settings.load()
      await Promise.allSettled([
        settingsReady,
        chat.loadSessions(),
        // 启动时做一次扫描：顺带清理历史 mmproj 记录、整理主模型 + 投影目录。
        models.syncAndRefreshLocal(),
        models.refreshExternal(),
        models.loadProviders(),
        useRuntimeStore.getState().load(),
        useGithubAccelStore.getState().load(),
      ])
      await models.syncAllServices(true).catch(() => undefined)
      await settingsReady
      // 重启后自动续传上次未完成的下载（设置里可关闭）：任务元数据来自本地快照，
      // 真实字节由后端读 .part/.seg 断点续传，不会从头下载。
      if (useSettingsStore.getState().settings.downloadAutoResume) {
        void useModelsStore.getState().autoResumeDownloads()
      }
      await models.loadCatalog(useSettingsStore.getState().settings.autoRecommend)
      const catalogSource = useSettingsStore.getState().settings.catalogSource
      if (catalogSource) useModelsStore.getState().setOnlineSource(catalogSource)

      try {
        const boot = await ipc.bootState()
        // 崩溃恢复后静默确认标志，不再弹出提示卡；会话与草稿的恢复在下方照常执行。
        if (boot.crashRecovered) void ipc.ackCrash().catch(() => undefined)
        if (!boot.onboardingDone) openOnboarding()

        const latest = useChatStore.getState()
        let targetId = boot.openSessionId ?? latest.currentId
        if (targetId && latest.sessions.some((s) => s.id === targetId)) {
          await latest.selectSession(targetId)
        } else if (latest.sessions.length > 0) {
          await latest.selectSession(latest.sessions[0].id)
        } else if (boot.onboardingDone) {
          targetId = await latest.createSession()
        }
        if (boot.recoveredDraft) useChatStore.getState().setDraft(boot.recoveredDraft)

        const engine = await ipc.engineStatus()
        // 只同步状态用于展示，不在启动时自动加载模型。
        // 大模型常驻内存会浪费资源，旧逻辑还会让用户一进程序就被迫加载上次
        // 的默认小模型（0.5B）。改为按需加载：用户点选模型时加载，或在首次
        // 发送消息时由后端 ensure_ready() 用上次目标自动恢复。
        useModelsStore.getState().setEngine(engine)
      } catch (error) {
        toast('error', `初始化失败：${errorMessage(error)}`)
      }
    })()
  }, [openOnboarding, toast])

  // 切换视图时把内容区与外壳滚回顶部，避免从长对话切到模型库/设置时
  // 停留在旧滚动位置，导致视图导航条被顶出视口。
  const contentRef = useRef<HTMLDivElement>(null)
  const shellRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (contentRef.current) contentRef.current.scrollTop = 0
    if (shellRef.current) shellRef.current.scrollTop = 0
  }, [view])

  // 收起的左窄轨悬浮在对话内容之上，滚轮落在窄轨上时事件被它吞掉，
  // 下方消息列表收不到，表现为「左侧区域无法滚动对话」。
  // 由 MessageList 注册真实滚动容器，这里直接转发，不再按类名查询 DOM；
  // 侧栏展开或悬浮展开时它自身可滚动，不转发。
  const onDockWheel = (event: React.WheelEvent<HTMLDivElement>) => {
    if (sidebarOpen || view !== 'chat') return
    if (event.target instanceof Element && event.target.closest('.rail')) return
    const list = useUiStore.getState().dockScrollTarget
    if (!list || list.scrollHeight <= list.clientHeight) return
    const before = list.scrollTop
    const delta = event.deltaMode === 1 ? event.deltaY * 16 : event.deltaY
    list.scrollTop += delta
    if (list.scrollTop !== before) event.preventDefault()
  }

  // 从宽屏缩到 <1180px 时，若两个抽屉同时处于打开态，收起左栏保留主动打开的检查器。
  useEffect(() => {
    const enforceExclusiveDrawers = () => {
      if (window.innerWidth >= 1180) return
      const state = useUiStore.getState()
      if (state.sidebarOpen && state.rightOpen) state.toggleSidebar()
    }
    enforceExclusiveDrawers()
    window.addEventListener('resize', enforceExclusiveDrawers)
    return () => window.removeEventListener('resize', enforceExclusiveDrawers)
  }, [])

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const meta = event.metaKey || event.ctrlKey
      if (meta && event.key.toLowerCase() === 'n') {
        event.preventDefault(); setView('chat'); void createNewSession()
      } else if (meta && event.key === ',') {
        event.preventDefault(); setView('settings')
      } else if (meta && event.key.toLowerCase() === 'k') {
        event.preventDefault(); setView('chat'); useUiStore.getState().focusSearch()
      } else if (meta && event.key.toLowerCase() === 'b') {
        event.preventDefault(); toggleSidebar()
      } else if (meta && (event.key === '?' || (event.shiftKey && event.key === '/'))) {
        event.preventDefault(); useUiStore.getState().setShortcutsOpen(true)
      } else if (meta && event.key.toLowerCase() === 'f') {
        // 在当前会话消息里查找（区别于 Cmd+K 的会话列表搜索）。
        // 仅对话视图生效，避免抢走其它视图输入框的浏览器默认查找。
        if (view === 'chat') {
          event.preventDefault()
          useUiStore.getState().focusMessageSearch()
        }
      } else if (event.key === 'Escape' && !event.defaultPrevented) {
        // Esc 栈按打开顺序派发，最顶层浮层优先消费；只有无人消费时才停止生成。
        if (dispatchEsc(event)) return
        // 仅对未注册 Esc 栈的 dialog 做防御性兜底，避免误停生成；
        // 浮层自身的状态关闭统一由 Esc 栈负责，不再按类名查询 DOM。
        const target = event.target
        const inDialog = target instanceof Element && !!target.closest('[role="dialog"]')
        // 只停「当前会话」的生成：别的会话在后台续写时，Esc 不应误杀它。
        const chat = useChatStore.getState()
        if (streaming && !inDialog && chat.streamSessionId === chat.currentId) void stop()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [setView, stop, streaming, toggleSidebar, view])

  // 三栏并排；悬浮只在「展开按钮」上触发，鼠标可自然滑入浮层侧栏，
  // 移开整个 dock 后自动退场。
  const sidebarClosing = useUiStore((s) => s.sidebarClosing)
  const finishSidebarClose = useUiStore((s) => s.finishSidebarClose)
  // 退出动画期间 sidebarHover 仍为 true（由 sidebarClosing 标记），侧栏保持挂载，
  // 等 fly-out 播放结束再真正卸载，避免「瞬间消失」没有推出动画。
  const flyout = !sidebarOpen && sidebarHover
  const showInspector = view === 'chat' && rightOpen
  const panelWidths = useUiStore((s) => s.panelWidths)
  const setPanelWidth = useUiStore((s) => s.setPanelWidth)
  const resetPanelWidth = useUiStore((s) => s.resetPanelWidth)
  const [resizing, setResizing] = useState(false)
  // 用户拖拽的宽度存为 *-user 变量，由 CSS 中等宽断点决定最终宽度；
  // 直接内联 --sidebar-width 会盖掉媒体查询，导致窄屏时无法压缩或转抽屉。
  const shellStyle = {
    '--sidebar-width-user': `${panelWidths.sidebar}px`,
    '--rightpanel-width-user': `${panelWidths.right}px`,
  } as CSSProperties

  return (
    <ErrorBoundary>
      <TooltipProvider>
      <div
        ref={shellRef}
        style={shellStyle}
        onMouseDown={startTopBarDrag}
        className={`fu-shell${sidebarOpen ? ' fu-shell--sessions-docked' : ' fu-shell--no-sessions'}${
          showInspector ? ' fu-shell--inspector-open' : ' fu-shell--no-inspector'
        }${resizing ? ' fu-shell--resizing' : ''}`}
      >
        {/* 窄屏抽屉态的可点击遮罩：一次只关闭当前打开的抽屉，不连带收起常驻侧栏。 */}
        <div
          className="fu-drawer-scrim"
          data-no-drag
          aria-hidden="true"
          onClick={() => {
            if (rightOpen) useUiStore.getState().closeRight()
            else if (sidebarOpen) toggleSidebar()
          }}
        />
        {/* 收起态鼠标滑到左边缘即展开浮层侧栏，移开后延迟退场；
            dock 内已经包含浮层，鼠标可以自然滑进侧栏继续操作。 */}
        <div
          className={`sb-dock${sidebarOpen ? ' sb-dock--docked' : ''}${flyout ? ' sb-dock--flyout' : ''}`}
          onMouseEnter={() => { if (!sidebarOpen) useUiStore.getState().setSidebarHover(true) }}
          onMouseLeave={() => { if (!sidebarOpen) scheduleSidebarClose() }}
          onWheel={onDockWheel}
        >
          {sidebarOpen ? (
            <Sidebar />
          ) : flyout ? (
            <Sidebar
              flyout
              closing={sidebarClosing}
              onExitEnd={finishSidebarClose}
            />
          ) : null}
          {/* 折叠态窄轨已删除：边缘滑出改由 .sb-dock 上的透明热区承担（见 CSS），
              不占布局宽度，主对话区贴左全宽。 */}
        </div>
        {/* 收起态展开入口统一由各页面顶栏左上角的「展开侧栏」按钮承担，
            同时保留鼠标贴左缘呼出浮层侧栏；不再额外挂边缘悬浮小方块。 */}
        {sidebarOpen && !flyout ? (
          <Resizer
            label="调整侧栏宽度"
            side="left"
            value={panelWidths.sidebar}
            min={SIDEBAR_WIDTH.min}
            max={SIDEBAR_WIDTH.max}
            onResize={(width) => setPanelWidth('sidebar', width)}
            onReset={() => resetPanelWidth('sidebar')}
            onDragChange={setResizing}
          />
        ) : null}

        <main className="fu-main">
          {/* 非对话页自带 PageFrame（单层标题栏），这里不再叠一层 ViewHeader。 */}
          {view === 'chat' ? <ChatHeader /> : null}
          <div className="fu-content" ref={contentRef}>
            {view === 'chat' ? <ChatView /> : null}
            <Suspense fallback={<ViewLoading label={VIEW_LABELS[view] ?? '页面'} />}>
              {view === 'tasks' ? <TasksView /> : null}
              {view === 'models' ? <ModelsView /> : null}
              {view === 'settings' ? <SettingsView /> : null}
              {view === 'diagnostics' ? <DiagnosticsView /> : null}
              {view === 'runtimes' ? <RuntimesView /> : null}
              {view === 'mirrors' ? <MirrorsView /> : null}
            </Suspense>
          </div>

          {view === 'chat' ? <ConversationTimeline /> : null}
        </main>

        {showInspector ? (
          <Resizer
            label="调整检查器宽度"
            side="right"
            value={panelWidths.right}
            min={RIGHT_PANEL_WIDTH.min}
            max={RIGHT_PANEL_WIDTH.max}
            onResize={(width) => setPanelWidth('right', width)}
            onReset={() => resetPanelWidth('right')}
            onDragChange={setResizing}
          />
        ) : null}
        {/* 检查器保持挂载：收起只用 hidden 隐藏，保留 tab / 工作区扫描 / 磁盘缓存等本地状态。 */}
        {view === 'chat' ? <RightPanel visible={rightOpen} /> : null}
      </div>

      {onboardingOpen ? <OnboardingView /> : null}
      <ShortcutsHelp open={shortcutsOpen} onOpenChange={setShortcutsOpen} />
      <Toasts />
      </TooltipProvider>
    </ErrorBoundary>
  )
}
