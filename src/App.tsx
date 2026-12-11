import { Component, Suspense, lazy, useEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react'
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

/** 防止单个组件渲染异常导致整窗白屏；数据仍在 SQLite，重载安全。 */
class ErrorBoundary extends Component<{ children: ReactNode }, { error: Error | null }> {
  state: { error: Error | null } = { error: null }

  static getDerivedStateFromError(error: Error) {
    return { error }
  }

  componentDidCatch(error: Error) {
    console.error('[App] 界面渲染异常', error)
  }

  render() {
    if (this.state.error) {
      return (
        <div className="app-error">
          <AlertIcon size={20} />
          <div className="app-error__title">界面遇到意外错误</div>
          <div className="app-error__desc">{this.state.error.message || '未知错误'}</div>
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

  const sessions = useChatStore((s) => s.sessions)
  const selectSession = useChatStore((s) => s.selectSession)
  const createSession = useChatStore((s) => s.createSession)
  const stop = useChatStore((s) => s.stop)
  const streaming = useChatStore((s) => s.streaming)
  const setEngine = useModelsStore((s) => s.setEngine)

  const [crash, setCrash] = useState<{ sessionId: string | null; draft: string } | null>(null)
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
      await models.loadCatalog(useSettingsStore.getState().settings.autoRecommend)
      const catalogSource = useSettingsStore.getState().settings.catalogSource
      if (catalogSource) useModelsStore.getState().setOnlineSource(catalogSource)

      try {
        const boot = await ipc.bootState()
        if (boot.crashRecovered) {
          setCrash({ sessionId: boot.openSessionId, draft: boot.recoveredDraft ?? '' })
        }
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
      } else if (event.key === 'Escape' && streaming && !event.defaultPrevented) {
        // Esc 先给弹窗/编辑框等浮层：它们在自己的处理器里 preventDefault，
        // 全局「停止生成」只在没有浮层消费该按键时生效。
        const target = event.target
        const inOverlay = (target instanceof Element && target.closest(
          '[role="dialog"], .composer__model-popover, .message-edit, [data-popover-open]',
        )) || document.querySelector('.composer__model-popover')
        if (!inOverlay) void stop()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [createSession, setView, stop, streaming, toggleSidebar])

  const crashSessionExists = crash?.sessionId
    ? sessions.some((s) => s.id === crash.sessionId)
    : false
  const recoveryDetail = [
    crashSessionExists ? '可继续上次对话' : null,
    crash?.draft ? '未发送的草稿也已还原' : null,
  ].filter(Boolean).join('，')
  const dismissRecovery = () => {
    void ipc.ackCrash().catch(() => undefined)
    setCrash(null)
  }
  const resumeRecovery = async () => {
    const sid = crash?.sessionId
    const recoveredDraft = crash?.draft ?? ''
    if (sid && crashSessionExists) {
      await selectSession(sid)
      // selectSession 会从 KV 读回旧草稿；崩溃恢复的草稿只存在于内存，
      // 必须在切换完成后重新写回 KV 与 store，否则会被 800ms 防抖覆盖成旧内容。
      if (recoveredDraft) {
        await ipc.chatSetDraft(sid, recoveredDraft).catch(() => undefined)
        useChatStore.getState().setDraft(recoveredDraft)
      }
    }
    dismissRecovery()
  }
  // V10：三栏并排；悬浮只在「展开按钮」上触发，鼠标可自然滑入浮层侧栏，
  // 移开整个 dock 后自动退场。对话内容用 translateX 补偿，使三种组合下
  // 都相对「可见区域」居中（收起的窄轨视觉上不算宽度）。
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
        {/* V10：hover 触发只绑定在窄轨的展开按钮上（见 CompactBar），
            dock 自身只负责「离开后延迟退场」，避免鼠标在左边缘晃动就弹出。 */}
        <div
          className={`sb-dock${sidebarOpen ? ' sb-dock--docked' : ''}${flyout ? ' sb-dock--flyout' : ''}`}
          onMouseLeave={() => { if (!sidebarOpen) scheduleSidebarClose() }}
        >
          {sidebarOpen ? (
            <Sidebar />
          ) : (
            <>
              <CompactBar />
              {flyout ? <Sidebar flyout /> : null}
            </>
          )}
        </div>

        <main className="fu-main">
          {view === 'chat' ? <ChatHeader /> : <ViewHeader view={view} />}
          <div className="fu-content" ref={contentRef}>
            {crash ? (
              <div className="recovery-wrap">
                <div className="recovery-card" role="status" aria-live="polite">
                  <div className="recovery-card__icon"><AlertIcon size={15} /></div>
                  <div className="recovery-card__body">
                    <div className="recovery-card__title">已恢复上次会话</div>
                    <p className="recovery-card__text">
                      会话与消息已由本机数据库自动恢复{recoveryDetail ? `，${recoveryDetail}` : ''}。
                    </p>
                  </div>
                  <div className="recovery-card__actions">
                    {crashSessionExists ? (
                      <Button size="sm" variant="outline" onClick={() => void resumeRecovery()}>继续上次对话</Button>
                    ) : null}
                    <Button size="sm" variant="ghost" className="recovery-card__dismiss" onClick={dismissRecovery}>知道了</Button>
                  </div>
                </div>
              </div>
            ) : null}

            {view === 'chat' ? <ChatView /> : null}
            <Suspense fallback={<ViewLoading label={VIEW_LABELS[view] ?? '页面'} />}>
              {view === 'models' ? <ModelsView /> : null}
              {view === 'settings' ? <SettingsView /> : null}
              {view === 'diagnostics' ? <DiagnosticsView /> : null}
              {view === 'runtimes' ? <RuntimesView /> : null}
              {view === 'mirrors' ? <MirrorsView /> : null}
            </Suspense>
          </div>

          {view === 'chat' ? <ConversationTimeline /> : null}
        </main>

        {view === 'chat' ? <RightPanel /> : null}
      </div>

      {onboardingOpen ? <OnboardingView /> : null}
      <Toasts />
      </TooltipProvider>
    </ErrorBoundary>
  )
}
