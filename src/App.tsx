import { Component, Suspense, lazy, useEffect, useRef, type CSSProperties, type ReactNode } from 'react'
import { listen } from '@tauri-apps/api/event'
import type { Capabilities, EngineStatus } from './lib/types'
import { errorMessage, ipc } from './lib/ipc'
import { ChatView } from './components/chat/ChatView'
import { Sidebar } from './components/layout/Sidebar'
import { CompactBar } from './components/layout/CompactBar'
import { RightPanel } from './components/layout/RightPanel'
import { ChatHeader } from './components/chat/ChatHeader'
import { ViewHeader } from './components/layout/ViewHeader'
import { ConversationTimeline } from './components/chat/ConversationTimeline'
import { Toasts } from './components/ui/Toasts'
import { TooltipProvider } from './components/ui/Tooltip'
import { AlertIcon } from './components/ui/icons'
import { Button, Spinner } from './components/ui/primitives'
import { useChatStore } from './stores/chat'
import { useGithubAccelStore } from './stores/githubAccel'
import { useModelsStore } from './stores/models'
import { useRuntimeStore } from './stores/runtime'
import { useSettingsStore } from './stores/settings'
import { useUiStore } from './stores/ui'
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

/** 懒加载视图的加载文案（与 ViewHeader 的标题一致）。 */
const VIEW_LABELS: Record<string, string> = {
  tasks: 'Agent 任务',
  models: '模型库',
  settings: '偏好设置',
  diagnostics: '诊断中心',
  runtimes: '运行时中心',
  mirrors: '网络与换源',
}

/** 懒加载视图的兜底：沿用 empty-state 视觉风格，避免切页时白屏。 */
function ViewLoading({ label }: { label: string }) {
  return (
    <div className="empty-state">
      <div className="empty-state__icon"><Spinner size={18} /></div>
      <div className="empty-state__title">{label}加载中…</div>
    </div>
  )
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
  const sidebarHover = useUiStore((s) => s.sidebarHover)
  const rightOpen = useUiStore((s) => s.rightOpen)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const scheduleSidebarClose = useUiStore((s) => s.scheduleSidebarClose)
  const onboardingOpen = useUiStore((s) => s.onboardingOpen)
  const openOnboarding = useUiStore((s) => s.openOnboarding)
  const toast = useUiStore((s) => s.toast)

  const createSession = useChatStore((s) => s.createSession)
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
      toast('error', event.message ?? `推理引擎反复退出（重试 ${event.retries} 次）`)
    })
    subscribe<unknown>('engine:restarting', () => {
      toast('info', '推理引擎意外退出，正在自动重启…')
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
  // 下方 .message-list 收不到，表现为「左侧区域无法滚动对话」。
  // 这里在窄轨上把滚轮转发给消息列表；侧栏展开时它自身可滚动，不转发。
  const onDockWheel = (event: React.WheelEvent<HTMLDivElement>) => {
    if (sidebarOpen || view !== 'chat') return
    // 悬浮展开的侧栏有自己的滚动容器，滚轮应交由它处理，避免双重滚动。
    if (event.target instanceof Element && event.target.closest('.sidebar')) return
    const list = shellRef.current?.querySelector<HTMLElement>('.message-list')
    if (!list) return
    list.scrollTop += event.deltaY
  }

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const meta = event.metaKey || event.ctrlKey
      if (meta && event.key.toLowerCase() === 'n') {
        event.preventDefault(); setView('chat'); void createSession()
      } else if (meta && event.key === ',') {
        event.preventDefault(); setView('settings')
      } else if (meta && event.key.toLowerCase() === 'k') {
        event.preventDefault(); setView('chat'); useUiStore.getState().focusSearch()
      } else if (meta && event.key.toLowerCase() === 'b') {
        event.preventDefault(); toggleSidebar()
      } else if (meta && event.key.toLowerCase() === 'f') {
        // 在当前会话消息里查找（区别于 Cmd+K 的会话列表搜索）。
        // 仅对话视图生效，避免抢走其它视图输入框的浏览器默认查找。
        if (view === 'chat') {
          event.preventDefault()
          useUiStore.getState().focusMessageSearch()
        }
      } else if (event.key === 'Escape' && streaming && !event.defaultPrevented) {
        // Esc 先给弹窗/编辑框等浮层：它们在自己的处理器里 preventDefault，
        // 全局「停止生成」只在没有浮层消费该按键时生效。
        const target = event.target
        const inOverlay = (target instanceof Element && target.closest(
          '[role="dialog"], .composer__model-popover, .message-edit, [data-popover-open]',
        )) || document.querySelector('.composer__model-popover')
        // 只停「当前会话」的生成：别的会话在后台续写时，Esc 不应误杀它。
        const chat = useChatStore.getState()
        if (!inOverlay && chat.streamSessionId === chat.currentId) void stop()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [createSession, setView, stop, streaming, toggleSidebar, view])

  // V10：三栏并排；悬浮只在「展开按钮」上触发，鼠标可自然滑入浮层侧栏，
  // 移开整个 dock 后自动退场。对话内容用 translateX 补偿，使三种组合下
  // 都相对「可见区域」居中（收起的窄轨视觉上不算宽度）。
  const sidebarClosing = useUiStore((s) => s.sidebarClosing)
  const finishSidebarClose = useUiStore((s) => s.finishSidebarClose)
  // 退出动画期间 sidebarHover 仍为 true（由 sidebarClosing 标记），侧栏保持挂载，
  // 等 v10-fly-out 播放结束再真正卸载，避免「瞬间消失」没有推出动画。
  const flyout = !sidebarOpen && sidebarHover
  const showInspector = view === 'chat' && rightOpen
  const contentShift = (sidebarOpen ? 0 : -84) + (showInspector ? 0 : 22) + 14

  return (
    <ErrorBoundary>
      <TooltipProvider>
      <div
        ref={shellRef}
        className={`fu-shell${sidebarOpen ? ' fu-shell--sessions-docked' : ' fu-shell--no-sessions'}${
          showInspector ? ' fu-shell--inspector-open' : ' fu-shell--no-inspector'
        }`}
        style={{ '--content-shift': `${contentShift}px` } as CSSProperties}
      >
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
          ) : (
            <>
              <CompactBar />
              {flyout ? (
                <Sidebar
                  flyout
                  closing={sidebarClosing}
                  onExitEnd={finishSidebarClose}
                />
              ) : null}
            </>
          )}
        </div>

        <main className="fu-main">
          {/* 柔和玻璃：氛围光斑层（三团低饱和光斑，极慢漂移），
              压在对话内容之下；不接收指针事件、不参与布局。 */}
          <div className="ambient-orbs" aria-hidden="true">
            <i />
            <i />
            <i />
          </div>
          {view === 'chat' ? <ChatHeader /> : <ViewHeader view={view} />}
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

        {/* 检查器收起时不再留窄轨空洞：整个右栏卸载，开合由顶栏检查器按钮接管。 */}
        {view === 'chat' && rightOpen ? <RightPanel /> : null}
      </div>

      {onboardingOpen ? <OnboardingView /> : null}
      <Toasts />
      </TooltipProvider>
    </ErrorBoundary>
  )
}
