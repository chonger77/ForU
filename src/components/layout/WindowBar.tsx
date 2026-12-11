import { useEffect, useRef, useState } from 'react'
import { shortModelName } from '../../lib/utils'
import { phaseLabel } from '../../lib/servicePhase'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useUiStore } from '../../stores/ui'
import {
  BoxIcon,
  CheckIcon,
  ChevronDownIcon,
  MonitorIcon,
  MoonIcon,
  PanelLeftIcon,
  PanelRightIcon,
  PlayIcon,
  RefreshIcon,
  SearchIcon,
  SettingsIcon,
  StopIcon,
  SunIcon,
} from '../ui/icons'
import { IconButton } from '../ui/primitives'
import { Tooltip } from '../ui/Tooltip'

const BACKEND_LABEL: Record<string, string> = {
  ollama: 'Ollama', lmstudio: 'LM Studio', llamacpp: 'llama.cpp',
  'llama.cpp': 'llama.cpp', mlx: 'MLX', 'mlx-vlm': 'MLX-VLM', vllm: 'vLLM', localai: 'LocalAI',
  jan: 'Jan', gpt4all: 'GPT4All',
}
function readableBackend(backend: string | null): string {
  if (!backend) return '未连接服务'
  if (backend.startsWith('provider:')) return backend.slice('provider:'.length)
  return BACKEND_LABEL[backend] ?? backend
}
function titleForView(view: string): string {
  return { chat: '新对话', models: '模型库', settings: '设置', diagnostics: '诊断' }[view] ?? '对话'
}

/**
 * 窗口级标题栏：贯通整窗，左侧为 macOS 红绿灯预留拖拽区，
 * 依次是侧栏 / 搜索 / 检查器工具位、ForU 身份、当前会话标题、
 * 主题与服务模型入口。替代原先主列内部的二次顶栏。
 */
export function WindowBar() {
  const view = useUiStore((s) => s.view)
  const toggleRight = useUiStore((s) => s.toggleRight)
  const rightOpen = useUiStore((s) => s.rightOpen)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const focusSearch = useUiStore((s) => s.focusSearch)
  const theme = useUiStore((s) => s.theme)
  const cycleTheme = useUiStore((s) => s.cycleTheme)
  const setView = useUiStore((s) => s.setView)

  const engine = useModelsStore((s) => s.engine)
  const local = useModelsStore((s) => s.local)
  const external = useModelsStore((s) => s.external)
  const activeId = useModelsStore((s) => s.activeId)
  const busyId = useModelsStore((s) => s.busyId)
  const switchTo = useModelsStore((s) => s.switchTo)
  const providers = useModelsStore((s) => s.providers)
  const providerModelsById = useModelsStore((s) => s.providerModelsById)
  const services = useModelsStore((s) => s.services)
  const serviceBusy = useModelsStore((s) => s.serviceBusy)
  const providerBusy = useModelsStore((s) => s.providerBusy)
  const providerStatusById = useModelsStore((s) => s.providerStatusById)
  const startService = useModelsStore((s) => s.startService)
  const stopService = useModelsStore((s) => s.stopService)
  const startProviderService = useModelsStore((s) => s.providerStart)
  const stopProviderService = useModelsStore((s) => s.providerStop)
  const switchToProviderModel = useModelsStore((s) => s.switchToProviderModel)
  const stopEngine = useModelsStore((s) => s.stopEngine)
  const syncAllServices = useModelsStore((s) => s.syncAllServices)

  const sessions = useChatStore((s) => s.sessions)
  const currentId = useChatStore((s) => s.currentId)

  const [menuOpen, setMenuOpen] = useState(false)
  const [refreshing, setRefreshing] = useState(false)
  const menuRef = useRef<HTMLDivElement>(null)

  const refreshServices = async () => {
    if (refreshing) return
    setRefreshing(true)
    try { await syncAllServices(true) } finally { setRefreshing(false) }
  }

  const current = sessions.find((s) => s.id === currentId)
  const title = view === 'chat' && current ? current.title : titleForView(view)
  const engineLabel = engine.state === 'ready' && (engine.modelName || engine.modelId)
    ? engine.modelName ?? engine.modelId ?? ''
    : ''
  const backendLabel = readableBackend(engine.backend)
  const enginePhaseText = phaseLabel(engine.phase, engine.state)
  const stateDot = engine.state === 'ready' ? 'ready'
    : engine.state === 'loading' ? 'loading'
    : engine.state === 'error' ? 'error' : 'idle'
  const canStop = engine.state === 'ready' || engine.state === 'loading'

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

  type ServiceRow = { id: string; name: string; running: boolean; installed: boolean; canStart: boolean; owned: boolean; config?: (typeof providers)[number]; busy: boolean }
  const serviceRows: ServiceRow[] = providers.map((p) => {
    const builtin = p.id === 'ollama' || p.id === 'lmstudio'
    const ps = providerStatusById[p.id]
    const bs = builtin ? (p.id === 'ollama' ? services.ollama : services.lmstudio) : null
    const running = bs?.running ?? ps?.running ?? false
    const installed = bs?.installed ?? ps?.installed ?? false
    return {
      id: p.id, name: p.name, running, installed,
      canStart: builtin ? installed : (ps?.canStart ?? !!p.startCmd),
      owned: ps?.owned ?? false, config: p,
      busy: builtin ? serviceBusy === p.id : providerBusy === p.id,
    }
  }).filter((row) => {
    const isPreset = row.config?.builtin === true
    return !isPreset || row.installed || row.running
  }).sort((a, b) => {
    const score = (s: ServiceRow) => (s.running ? 4 : 0) + (s.installed ? 2 : 0) + (s.canStart ? 1 : 0)
    return score(b) - score(a)
  })
  const runningServiceCount = serviceRows.filter((s) => s.running).length

  const toggleService = (row: ServiceRow) => {
    if (!row.config || row.busy) return
    if (row.running) {
      if (row.id === 'ollama' || row.id === 'lmstudio') void stopService(row.id as 'ollama' | 'lmstudio')
      else void stopProviderService(row.config)
    } else {
      if (row.id === 'ollama' || row.id === 'lmstudio') void startService(row.id as 'ollama' | 'lmstudio')
      else void startProviderService(row.config)
    }
  }

  useEffect(() => {
    if (!menuOpen) return
    const focusable = () => Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? [])
    const raf = window.requestAnimationFrame(() => focusable()[0]?.focus())
    const onDown = (event: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(event.target as Node)) setMenuOpen(false)
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') { setMenuOpen(false); return }
      if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return
      const items = focusable()
      if (items.length === 0) return
      event.preventDefault()
      const cur = items.indexOf(document.activeElement as HTMLButtonElement)
      const next = event.key === 'ArrowDown' ? (cur + 1) % items.length : (cur <= 0 ? items.length - 1 : cur - 1)
      items[next]?.focus()
    }
    window.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey)
    return () => { window.cancelAnimationFrame(raf); window.removeEventListener('mousedown', onDown); window.removeEventListener('keydown', onKey) }
  }, [menuOpen])

  const themeIcon = theme === 'system' ? <MonitorIcon size={16} /> : theme === 'dark' ? <MoonIcon size={16} /> : <SunIcon size={16} />
  const themeLabel = theme === 'system' ? '跟随系统' : theme === 'dark' ? '深色' : '浅色'

  return (
    <header className="winbar">
      <div className="winbar__traffic" aria-hidden />

      <div className="winbar__tools">
        <Tooltip label="显示 / 隐藏侧栏 (⌘B)">
          <IconButton label="切换侧栏" onClick={toggleSidebar}>
            <PanelLeftIcon size={16} />
          </IconButton>
        </Tooltip>
        <Tooltip label="搜索会话 (⌘K)">
          <IconButton label="搜索会话" onClick={() => { setView('chat'); focusSearch() }}>
            <SearchIcon size={16} />
          </IconButton>
        </Tooltip>
        {view === 'chat' ? (
          <Tooltip label={rightOpen ? '收起检查器' : '展开检查器'}>
            <IconButton label="切换检查器" onClick={toggleRight} active={rightOpen}>
              <PanelRightIcon size={16} />
            </IconButton>
          </Tooltip>
        ) : null}
      </div>

      <div className="winbar__brand">
        <span className="winbar__brand-name">ForU</span>
        <span className="winbar__brand-version">1.0.0</span>
      </div>

      <div className="winbar__title" title={title}>
        {title}
        {view === 'chat' ? (
          <span className="winbar__sub">
            <span className={`status-dot status-dot--${stateDot}`} title={enginePhaseText} />
            {backendLabel}
            {engineLabel && engine.state === 'ready' ? ` · ${shortModelName(engineLabel)}` : ''}
          </span>
        ) : null}
      </div>

      <div className="winbar__right">
        <Tooltip label={`主题：${themeLabel}（点击切换）`}>
          <IconButton label="切换主题" onClick={cycleTheme}>
            {themeIcon}
          </IconButton>
        </Tooltip>

        <div className="model-switcher" ref={menuRef}>
          <button
            type="button"
            className={`winbar__model-trigger${menuOpen ? ' winbar__model-trigger--open' : ''}`}
            onClick={() => setMenuOpen((v) => !v)}
            title={`服务启停与模型选择 · ${enginePhaseText}`}
          >
            <span className={`status-dot status-dot--${stateDot}`} />
            <span className="winbar__model-full" title={engineLabel ? shortModelName(engineLabel) : '服务与模型'}>
              {engineLabel ? shortModelName(engineLabel) : '服务与模型'}
            </span>
            <ChevronDownIcon size={12} />
          </button>
          {menuOpen ? (
            <div className="service-menu">
              <div className="service-menu__head">
                <span>服务与模型</span>
                <span className="muted">{runningServiceCount} 个运行中</span>
              </div>
              <div className="service-menu__section-label service-menu__section-label--with-action">
                <span>本地服务</span>
                <button type="button" className="service-menu__refresh" disabled={refreshing} onClick={() => void refreshServices()}>
                  <RefreshIcon size={12} className={refreshing ? 'spin' : ''} />
                  {refreshing ? '刷新中' : '刷新'}
                </button>
              </div>
              <div className="service-menu__services">
                {serviceRows.length === 0 ? (
                  <div className="service-menu__empty">暂无服务商</div>
                ) : serviceRows.map((row) => (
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
                      {row.busy ? <RefreshIcon size={13} className="spin" />
                        : row.running ? <StopIcon size={12} /> : <PlayIcon size={12} />}
                    </button>
                  </div>
                ))}
              </div>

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
                  <button type="button" className="service-menu__eject" title="卸载模型并释放内存" onClick={() => void stopEngine()}>
                    <StopIcon size={11} />卸载
                  </button>
                </div>
              ) : null}

              <div className="service-menu__section-label">
                可用模型 <span className="muted">{allModels.length}</span>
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
                      disabled={busyId !== null}
                      onClick={() => {
                        setMenuOpen(false)
                        if (model.id === activeId) return
                        if (model.config && model.record) void switchToProviderModel(model.config, model.record)
                        else if (model.record) void switchTo(model.record)
                      }}
                    >
                      <span className="service-menu__model-name truncate">{model.name}</span>
                      <span className="service-menu__model-src">{model.source}</span>
                      {model.id === activeId ? <CheckIcon size={13} /> : null}
                    </button>
                  ))}
                </div>
              )}
              <button type="button" className="service-menu__footer" onClick={() => { setMenuOpen(false); setView('models') }}>
                <BoxIcon size={12} />前往模型库 / 添加服务商
              </button>
            </div>
          ) : null}
        </div>

        <Tooltip label="设置">
          <IconButton label="设置" onClick={() => setView('settings')}>
            <SettingsIcon size={16} />
          </IconButton>
        </Tooltip>
      </div>
    </header>
  )
}
