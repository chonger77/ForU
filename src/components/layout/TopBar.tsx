import { useEffect, useRef, useState } from 'react'
import { startWindowDrag } from '../../lib/ipc'
import { shortModelName } from '../../lib/utils'
import { phaseLabel } from '../../lib/servicePhase'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useUiStore } from '../../stores/ui'
import {
  BoxIcon,
  CheckIcon,
  ChevronDownIcon,
  MoonIcon,
  PanelRightIcon,
  PlayIcon,
  RefreshIcon,
  SearchIcon,
  SidebarIcon,
  StopIcon,
  SunIcon,
} from '../ui/icons'
import { IconButton } from '../ui/primitives'
import { Tooltip } from '../ui/Tooltip'

/** 后端标识的可读名称。 */
const BACKEND_LABEL: Record<string, string> = {
  ollama: 'Ollama',
  lmstudio: 'LM Studio',
  llamacpp: 'llama.cpp',
  'llama.cpp': 'llama.cpp',
  mlx: 'MLX',
  'mlx-vlm': 'MLX-VLM',
  vllm: 'vLLM',
  localai: 'LocalAI',
  jan: 'Jan',
  gpt4all: 'GPT4All',
}

function readableBackend(backend: string | null): string {
  if (!backend) return '未连接服务'
  if (backend.startsWith('provider:')) return backend.slice('provider:'.length)
  return BACKEND_LABEL[backend] ?? backend
}

function titleForView(view: string): string {
  return { chat: '新对话', models: '模型库', settings: '设置', diagnostics: '诊断' }[view] ?? '对话'
}

export function TopBar() {
  const view = useUiStore((s) => s.view)
  const setView = useUiStore((s) => s.setView)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const toggleRight = useUiStore((s) => s.toggleRight)
  const sidebarOpen = useUiStore((s) => s.sidebarOpen)
  const rightOpen = useUiStore((s) => s.rightOpen)
  const theme = useUiStore((s) => s.theme)
  const toggleTheme = useUiStore((s) => s.toggleTheme)
  const focusSearch = useUiStore((s) => s.focusSearch)

  const engine = useModelsStore((s) => s.engine)
  const local = useModelsStore((s) => s.local)
  const external = useModelsStore((s) => s.external)
  const activeId = useModelsStore((s) => s.activeId)
  const busyId = useModelsStore((s) => s.busyId)
  const switchTo = useModelsStore((s) => s.switchTo)
  const providers = useModelsStore((s) => s.providers)
  const providerModelsById = useModelsStore((s) => s.providerModelsById)
  const providerStatusById = useModelsStore((s) => s.providerStatusById)
  const providerBusy = useModelsStore((s) => s.providerBusy)
  const services = useModelsStore((s) => s.services)
  const serviceBusy = useModelsStore((s) => s.serviceBusy)
  const providerStart = useModelsStore((s) => s.providerStart)
  const providerStop = useModelsStore((s) => s.providerStop)
  const switchToProviderModel = useModelsStore((s) => s.switchToProviderModel)
  const startService = useModelsStore((s) => s.startService)
  const stopService = useModelsStore((s) => s.stopService)
  const stopEngine = useModelsStore((s) => s.stopEngine)

  const sessions = useChatStore((s) => s.sessions)
  const currentId = useChatStore((s) => s.currentId)
  const streaming = useChatStore((s) => s.streaming)

  const [menuOpen, setMenuOpen] = useState(false)
  const [refreshing, setRefreshing] = useState(false)
  const menuRef = useRef<HTMLDivElement>(null)

  // 手动刷新服务状态（替代原来的 8 秒轮询 + 聚焦自动探测）。
  const refreshServices = async () => {
    if (refreshing) return
    setRefreshing(true)
    try {
      await useModelsStore.getState().syncAllServices(true)
    } finally {
      setRefreshing(false)
    }
  }

  const current = sessions.find((s) => s.id === currentId)
  // 对话标题：左中右布局中居于顶栏中央，随对话内容自动生成/更新。
  const title = view === 'chat' && current ? current.title : titleForView(view)

  // 引擎状态与可用列表可能不同步：未就绪时不显示上一次的残留模型名。
  const engineLabel =
    engine.state === 'ready' && (engine.modelName || engine.modelId)
      ? engine.modelName ?? engine.modelId ?? ''
      : ''
  const backendLabel = readableBackend(engine.backend)

  // 去重后的模型目录：本地 + 外部引擎 + 自定义服务商，按 id 去重。
  const allModels = (() => {
    const map = new Map<string, { id: string; name: string; source: string; config?: (typeof providers)[number]; record?: import('../../lib/types').ModelRecord }>()
    for (const m of [...local, ...(external?.ollama ?? []), ...(external?.lmstudio ?? [])]) {
      if (!map.has(m.id)) map.set(m.id, { id: m.id, name: m.name, source: m.source, record: m })
    }
    for (const p of providers) {
      for (const m of providerModelsById[p.id] ?? []) {
        if (!map.has(m.id)) map.set(m.id, { id: m.id, name: m.name, source: p.name, config: p, record: m })
      }
    }
    return [...map.values()]
  })()

  // 服务列表：内置 ollama/lmstudio 用 services 状态，其余用 provider 状态。
  // 排序：本地已安装 > 运行中 > 可启动 > 其他，把"本地已有"置顶。
  type ServiceRow = {
    id: string
    name: string
    running: boolean
    installed: boolean
    canStart: boolean
    owned: boolean
    config?: (typeof providers)[number]
    busy: boolean
  }
  const serviceRows: ServiceRow[] = providers.map((p) => {
    const builtin = p.id === 'ollama' || p.id === 'lmstudio'
    const ps = providerStatusById[p.id]
    const bs = builtin ? (p.id === 'ollama' ? services.ollama : services.lmstudio) : null
    const running = bs?.running ?? ps?.running ?? false
    const installed = bs?.installed ?? ps?.installed ?? false
    return {
      id: p.id,
      name: p.name,
      running,
      installed,
      canStart: builtin ? installed : (ps?.canStart ?? !!p.startCmd),
      owned: ps?.owned ?? false,
      config: p,
      busy: builtin ? serviceBusy === p.id : providerBusy === p.id,
    }
  }).filter((row) => {
    // 隐藏「内置预设但本机未安装、也未运行」的服务：没装就不该出现启动按钮。
    // 用户主动添加的自定义服务商（builtin=false）始终保留；运行中的也保留。
    const isPreset = row.config?.builtin === true
    return !isPreset || row.installed || row.running
  }).sort((a, b) => {
    const score = (s: ServiceRow) => (s.running ? 4 : 0) + (s.installed ? 2 : 0) + (s.canStart ? 1 : 0)
    return score(b) - score(a)
  })

  const runningServiceCount = serviceRows.filter((s) => s.running).length

  const toggleService = (row: ServiceRow) => {
    if (!row.config || row.busy) return
    // 点击本地服务启停时保持菜单打开，方便用户连续操作 / 启动后立即选模型。
    // 菜单只在选择模型、点击外部区域、Esc 或前往模型库时关闭。
    if (row.running) {
      // 内置服务走 services 体系（含进程终止），其余走 provider 体系。
      if (row.id === 'ollama' || row.id === 'lmstudio') void stopService(row.id as 'ollama' | 'lmstudio')
      else void providerStop(row.config)
    } else {
      if (row.id === 'ollama' || row.id === 'lmstudio') void startService(row.id as 'ollama' | 'lmstudio')
      else void providerStart(row.config)
    }
  }

  useEffect(() => {
    if (!menuOpen) return
    // 键盘可达：打开后聚焦首个可操作项，↑/↓ 在菜单内循环，Esc 关闭。
    const focusable = () =>
      Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? [])
    const raf = window.requestAnimationFrame(() => focusable()[0]?.focus())
    const onDown = (event: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(event.target as Node)) {
        setMenuOpen(false)
      }
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setMenuOpen(false)
        return
      }
      if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return
      const items = focusable()
      if (items.length === 0) return
      event.preventDefault()
      const current = items.indexOf(document.activeElement as HTMLButtonElement)
      const next = event.key === 'ArrowDown'
        ? (current + 1) % items.length
        : (current <= 0 ? items.length - 1 : current - 1)
      items[next]?.focus()
    }
    window.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey)
    return () => {
      window.cancelAnimationFrame(raf)
      window.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [menuOpen])

  const stateDot = engine.state === 'ready' ? 'ready'
    : engine.state === 'loading' ? 'loading'
    : engine.state === 'error' ? 'error' : 'idle'

  const canStop = engine.state === 'ready' || engine.state === 'loading'
  // 加载中优先展示后端推送的阶段文案（如「正在加载模型权重…」），
  // 比笼统的「加载中」更能让用户知道走到哪一步、有没有卡住。
  const enginePhaseText = engine.state === 'loading' && engine.message
    ? engine.message
    : phaseLabel(engine.phase, engine.state)

  return (
    <header className="topbar" data-tauri-drag-region onMouseDown={startWindowDrag}>
      {/* 左：效率按钮，整条顶栏可拖动；不显示装饰性品牌图标 */}
      <div className="topbar__lead" data-tauri-drag-region>
        <Tooltip label={sidebarOpen ? '收起侧栏 (⌘B)' : '展开侧栏 (⌘B)'}>
          <IconButton label="切换侧栏" onClick={toggleSidebar} active={sidebarOpen}>
            <SidebarIcon size={15} />
          </IconButton>
        </Tooltip>
        <Tooltip label="搜索会话 (⌘K / Ctrl+K)">
          <IconButton
            label="搜索会话"
            onClick={() => {
              setView('chat')
              focusSearch()
            }}
          >
            <SearchIcon size={15} />
          </IconButton>
        </Tooltip>
      </div>

      {/* 中：会话标题（自动生成），左中右三栏的核心信息 */}
      <div className="topbar__center" data-tauri-drag-region>
        <span className="topbar__title truncate" title={title}>{title}</span>
        {view === 'chat' ? (
          <span className="topbar__subtitle" data-tauri-drag-region>
            <span className={`status-dot status-dot--${stateDot}`} title={enginePhaseText} />
            {backendLabel}
            {engineLabel && engine.state === 'ready' ? ` · ${shortModelName(engineLabel)}` : ''}
          </span>
        ) : null}
      </div>

      {/* 右：服务与模型管理（模型选择详情在会话头部胶囊，这里保留跨页面的服务启停） */}
      <div className="topbar__right">
        <div className="model-switcher" ref={menuRef}>
          <button
            type="button"
            className={`model-switcher__trigger${menuOpen ? ' model-switcher__trigger--open' : ''}`}
            onClick={() => setMenuOpen((v) => !v)}
            title={`服务启停与模型选择 · ${enginePhaseText}`}
          >
            <span className={`status-dot status-dot--${stateDot}`} />
            <span className="model-name-full" title={engineLabel ? shortModelName(engineLabel) : '服务启停与模型选择'}>
              {engineLabel ? shortModelName(engineLabel) : '服务与模型'}
            </span>
            {runningServiceCount > 0 ? (
              <span className="model-switcher__count model-switcher__count--service" title={`${runningServiceCount} 个服务运行中`}>
                {runningServiceCount} 服务
              </span>
            ) : null}
            <ChevronDownIcon size={12} />
          </button>
          {menuOpen ? (
            <div className="service-menu">
              <div className="service-menu__head">
                <span>服务与模型</span>
                <span className="muted">{runningServiceCount} 个运行中</span>
              </div>

              {/* 服务区：本地已有置顶，一键启停；刷新为显式操作，不再后台轮询 */}
              <div className="service-menu__section-label service-menu__section-label--with-action">
                <span>本地服务</span>
                <button
                  type="button"
                  className="service-menu__refresh"
                  title="刷新服务状态（检测本机已启动的服务）"
                  disabled={refreshing}
                  onClick={() => void refreshServices()}
                >
                  <RefreshIcon size={12} className={refreshing ? 'spin' : ''} />
                  {refreshing ? '刷新中' : '刷新'}
                </button>
              </div>
              <div className="service-menu__services">
                {serviceRows.length === 0 ? (
                  <div className="service-menu__empty">暂无服务商</div>
                ) : (
                  serviceRows.map((row) => (
                    <div key={row.id} className={`service-row${row.running ? ' service-row--running' : ''}`}>
                      <span className={`status-dot status-dot--${row.running ? 'ready' : 'idle'}`} />
                      <div className="service-row__info">
                        <span className="service-row__name truncate">{row.name}</span>
                        <span className="service-row__meta">
                          {row.running ? (row.owned ? '运行中 · 本应用启动' : '运行中 · 外部启动')
                            : row.installed ? '本地已安装 · 未运行'
                            : row.canStart ? '可一键启动' : '需外部启动'}
                        </span>
                      </div>
                      <button
                        type="button"
                        className={`service-row__action${row.running ? ' service-row__action--stop' : ''}`}
                        disabled={row.busy || (!row.running && !row.canStart)}
                        title={row.running ? '停止并卸载模型' : '启动服务'}
                        onClick={() => toggleService(row)}
                      >
                        {row.busy ? (
                          <RefreshIcon size={13} className="spin" />
                        ) : row.running ? (
                          <StopIcon size={12} />
                        ) : (
                          <PlayIcon size={12} />
                        )}
                      </button>
                    </div>
                  ))
                )}
              </div>

              {/* 当前加载模型：与卸载操作聚合，避免顶栏出现孤立图标 */}
              {canStop ? (
                <div className="service-menu__active">
                  <div className="service-menu__active-info">
                    <span className={`status-dot status-dot--${stateDot}`} title={enginePhaseText} />
                    <div className="service-menu__active-text">
                      <span className="service-menu__active-label">当前加载</span>
                      <span className="service-menu__active-name truncate" title={engineLabel}>
                        {shortModelName(engineLabel) || '运行中模型'}
                      </span>
                    </div>
                  </div>
                  <button
                    type="button"
                    className="service-menu__eject"
                    title="卸载模型并释放内存"
                    onClick={() => void stopEngine()}
                  >
                    <StopIcon size={11} />
                    卸载
                  </button>
                </div>
              ) : null}

              {/* 模型区：当前可用模型 */}
              <div className="service-menu__section-label">
                可用模型 <span className="muted">{allModels.length}</span>
                {streaming ? <span className="muted">· 生成中不可切换</span> : null}
              </div>
              {allModels.length === 0 ? (
                <div className="service-menu__empty">启动上方服务后，模型会自动出现在这里。</div>
              ) : (
                <div className="service-menu__models">
                  {allModels.map((model) => (
                    <button
                      key={model.id}
                      type="button"
                      className={`service-menu__model${model.id === activeId ? ' service-menu__model--active' : ''}`}
                      disabled={busyId !== null || streaming}
                      title={streaming ? '正在生成：本轮结束或停止后才能切换模型' : undefined}
                      onClick={() => {
                        if (streaming) return
                        setMenuOpen(false)
                        if (model.id === activeId) return
                        if (model.config && model.record) {
                          void switchToProviderModel(model.config, model.record)
                        } else if (model.record) {
                          void switchTo(model.record)
                        }
                      }}
                    >
                      <span className="service-menu__model-name truncate">{model.name}</span>
                      <span className="service-menu__model-src">{model.source}</span>
                      {model.id === activeId ? <CheckIcon size={13} /> : null}
                    </button>
                  ))}
                </div>
              )}
              <button
                type="button"
                className="service-menu__footer"
                onClick={() => {
                  setMenuOpen(false)
                  setView('models')
                }}
              >
                <BoxIcon size={12} />
                前往模型库 / 添加服务商
              </button>
            </div>
          ) : null}
        </div>

        <Tooltip label={theme === 'dark' ? '切换到浅色主题' : '切换到深色主题'}>
          <IconButton label="切换主题" onClick={toggleTheme}>
            {theme === 'dark' ? <SunIcon size={16} /> : <MoonIcon size={16} />}
          </IconButton>
        </Tooltip>

        {view === 'chat' ? (
          <Tooltip label={rightOpen ? '隐藏配置面板' : '显示配置面板'}>
            <IconButton label="切换配置面板" onClick={toggleRight} active={rightOpen}>
              <PanelRightIcon size={16} />
            </IconButton>
          </Tooltip>
        ) : null}
      </div>
    </header>
  )
}
