import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { formatBytes, formatGb, modelDisplayName, modelSourceName, shortModelName } from '../../lib/utils'
import { estimateLoadMemory, type LoadMemoryLevel } from '../../lib/kvEstimate'
import { ipc } from '../../lib/ipc'
import { phaseLabel } from '../../lib/servicePhase'
import { modelSupports } from '../../lib/capabilities'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { pushEscHandler, useUiStore } from '../../stores/ui'
import { ConfirmDialog, Dialog } from '../ui/Dialog'
import { Button } from '../ui/primitives'
import type { HwInfo, ModelRecord } from '../../lib/types'
import {
  CheckIcon,
  ChevronDownIcon,
  CpuIcon,
  PlayIcon,
  RefreshIcon,
  StopIcon,
} from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

/** 加载参数：与模型库页共用同一份「上次使用」记忆，切换入口不会互相覆盖。 */
const MODEL_CTX_KEY = 'foru.modelCtx.v1'

function readSavedCtx(modelId: string): number | null {
  try {
    const raw = localStorage.getItem(MODEL_CTX_KEY)
    if (!raw) return null
    const map = JSON.parse(raw) as Record<string, unknown>
    const value = map[modelId]
    return typeof value === 'number' && value >= 512 ? value : null
  } catch {
    return null
  }
}

function writeSavedCtx(modelId: string, ctx: number | null) {
  try {
    const raw = localStorage.getItem(MODEL_CTX_KEY)
    const map = raw ? JSON.parse(raw) as Record<string, number> : {}
    if (ctx === null) delete map[modelId]
    else map[modelId] = ctx
    localStorage.setItem(MODEL_CTX_KEY, JSON.stringify(map))
  } catch {
    // 仅记忆偏好，写入失败不影响加载
  }
}

const CTX_CHOICES = [
  { value: 4096, label: '4K', hint: '省内存' },
  { value: 8192, label: '8K', hint: '推荐' },
  { value: 16384, label: '16K', hint: '长文' },
  { value: 32768, label: '32K', hint: '吃内存' },
] as const

/** 生成风格预设：加载时顺手把采样参数调成对应档位，避免加载完再翻一遍设置。 */
const STYLE_PRESETS = [
  { id: 'precise', label: '精确', hint: '低温度，答案更稳', temperature: 0.2, topP: 0.9, topK: 20 },
  { id: 'balanced', label: '平衡', hint: '恢复默认参数', temperature: 0.7, topP: 0.95, topK: 0 },
  { id: 'creative', label: '创意', hint: '更发散，适合写作', temperature: 1.0, topP: 0.98, topK: 60 },
] as const

const MEMORY_LABELS: Record<LoadMemoryLevel, string> = {
  unknown: '内存估算',
  easy: '余量充足',
  comfortable: '可以运行',
  tight: '运行吃紧',
  impossible: '可能无法加载',
}

/** 体积只在 ≥1MB 时展示：旧库里的 KB 级占位值会误导成错误的模型大小。 */
function displaySize(bytes: number | undefined): string | null {
  return bytes && bytes >= 1024 * 1024 ? formatBytes(bytes) : null
}

type ProviderConfig = ReturnType<typeof useModelsStore.getState>['providers'][number]

/** 格式标签的短名：safetensors 太长，在窄弹层里缩写为 SAFE。 */
const FORMAT_BADGE: Record<string, string> = {
  mlx: 'MLX',
  gguf: 'GGUF',
  safetensors: 'SAFE',
  onnx: 'ONNX',
}

type ModelEntry = {
  id: string
  name: string
  source: string
  config?: ProviderConfig
  record: ModelRecord
}

type ServiceEntry = { id: string; name: string; config?: ProviderConfig }

/**
 * 模型行：单行布局 —— 格式徽标 + 名称 + 量化类型 + 体积。
 *
 * 量化（Q4_K_M / Q8_0…）直接排在名称右侧，一眼区分同仓库的不同量化档。
 * 体积只在 ≥1MB 时显示：旧库的脏 sizeBytes（几 KB 占位值）会渲染成误导性的
 * 「8K」，宁可不显示也不显示错的。完整名称/仓库仍留在 tooltip。
 */
function ModelRow({
  record,
  active,
  busy,
  onPick,
}: {
  record: ModelRecord
  active: boolean
  busy: boolean
  onPick: () => void
}) {
  const name = modelDisplayName(record)
  const source = modelSourceName(record)
  const formatKey = (record.format || '').toLowerCase()
  const badge = FORMAT_BADGE[formatKey] ?? (record.format || 'MODEL').toUpperCase().slice(0, 6)
  const size = displaySize(record.sizeBytes)
  // 名称可能被省略，把完整名称 / 仓库 / 量化都留在 tooltip 里。
  const fullTitle = [record.name, source && source !== record.name ? source : null,
    record.quant, size, record.hasProjector ? '含视觉投影' : null].filter(Boolean).join(' · ')
  return (
    <BaseButton
      type="button"
      className={`cmp-model${active && !busy ? ' cmp-model--active' : ''}${busy ? ' cmp-model--busy' : ''}`}
      disabled={busy}
      title={fullTitle}
      onClick={onPick}
    >
      <span className={`cmp-model__badge cmp-model__badge--${formatKey}`}>{badge}</span>
      <span className="cmp-model__name">{busy ? '加载中…' : name}</span>
      {record.quant ? <span className="cmp-model__quant">{record.quant}</span> : null}
      {record.hasProjector ? <span className="cmp-model__vision">多模态</span> : null}
      {size ? <span className="cmp-model__size">{size}</span> : null}
      {busy ? <RefreshIcon size={12} className="spin" /> : active ? <CheckIcon size={12} /> : null}
    </BaseButton>
  )
}

/**
 * 会话顶部的「模型胶囊」。
 *
 * 它是模型与运行时的唯一入口：
 *   - 当前模型、量化、上下文、后端、能力事实都收在详情里；
 *   - 卸载模型与「关闭模型并停止所有服务」合并成一个危险操作区，一步完成；
 *   - 切换模型前明确提示「会先卸载当前模型」，生成中禁止切换；
 *   - 不再与 TopBar / 右栏各维护一份模型选择。
 */
export function ChatModelPicker() {
  const engine = useModelsStore((s) => s.engine)
  const local = useModelsStore((s) => s.local)
  const external = useModelsStore((s) => s.external)
  const activeId = useModelsStore((s) => s.activeId)
  const serviceBusy = useModelsStore((s) => s.serviceBusy)
  const services = useModelsStore((s) => s.services)
  const startService = useModelsStore((s) => s.startService)
  const providerStatusById = useModelsStore((s) => s.providerStatusById)
  const providerBusy = useModelsStore((s) => s.providerBusy)
  const switchTo = useModelsStore((s) => s.switchTo)
  const switchToProviderModel = useModelsStore((s) => s.switchToProviderModel)
  const startProviderService = useModelsStore((s) => s.providerStart)
  const pullProviderModels = useModelsStore((s) => s.pullProviderModels)
  const syncAllServices = useModelsStore((s) => s.syncAllServices)
  const syncAndRefreshLocal = useModelsStore((s) => s.syncAndRefreshLocal)
  const stopEngine = useModelsStore((s) => s.stopEngine)
  const engineBusy = useModelsStore((s) => s.engineBusy)
  const stopAll = useModelsStore((s) => s.stopAll)
  const providers = useModelsStore((s) => s.providers)
  const providerModelsById = useModelsStore((s) => s.providerModelsById)
  const busyId = useModelsStore((s) => s.busyId)
  const streaming = useChatStore((s) => s.streaming)
  const toast = useUiStore((s) => s.toast)
  const modelOpen = useUiStore((s) => s.modelPickerOpen)
  const setModelOpen = useUiStore((s) => s.setModelPickerOpen)

  const [shutdownOpen, setShutdownOpen] = useState(false)
  /** 点某个本地模型后的「二级加载面板」：先定上下文窗口，再真正加载。 */
  const [loadTarget, setLoadTarget] = useState<ModelRecord | null>(null)
  const [ctxDraft, setCtxDraft] = useState(8192)
  const [hw, setHw] = useState<HwInfo | null>(null)
  const [customCtx, setCustomCtx] = useState('')
  const [stylePreset, setStylePreset] = useState<'precise' | 'balanced' | 'creative'>('balanced')
  const modelPopoverRef = useRef<HTMLSpanElement>(null)
  const modelMenuRef = useRef<HTMLDivElement>(null)

  // 模型清单用 useMemo 缓存：模型列表变化很慢，没必要每次渲染都重建 Map。
  const allModels: ModelEntry[] = useMemo(() => {
    const map = new Map<string, ModelEntry>()
    for (const m of [...local, ...(external?.ollama ?? []), ...(external?.lmstudio ?? [])]) {
      if (!map.has(m.id)) map.set(m.id, { id: m.id, name: m.name, source: m.source, record: m })
    }
    for (const p of providers) {
      for (const m of providerModelsById[p.id] ?? []) {
        if (!map.has(m.id)) map.set(m.id, { id: m.id, name: m.name, source: p.name, config: p, record: m })
      }
    }
    return [...map.values()]
  }, [local, external?.ollama, external?.lmstudio, providers, providerModelsById])
  const activeModel = allModels.find((m) => m.id === activeId)

  // 本地模型（source='local'，GGUF / MLX）：由内置引擎按需加载，单独成组。
  const localModels: ModelEntry[] = local.map((m) => ({ id: m.id, name: m.name, source: 'local', record: m }))

  // 运行中的服务列表（内置走 services，其余走 provider）。
  const runningServices: ServiceEntry[] = providers.flatMap((p) => {
    const builtin = p.id === 'ollama' || p.id === 'lmstudio'
    const bs = builtin ? (p.id === 'ollama' ? services.ollama : services.lmstudio) : null
    const running = (bs?.running ?? false) || (providerStatusById[p.id]?.running ?? false)
    return running ? [{ id: p.id, name: p.name, config: p }] : []
  })
  // 本机已安装但未运行的服务，供「一键启动」引导。
  const startableServices: ServiceEntry[] = providers.flatMap((p) => {
    const builtin = p.id === 'ollama' || p.id === 'lmstudio'
    const bs = builtin ? (p.id === 'ollama' ? services.ollama : services.lmstudio) : null
    const installed = (bs?.installed ?? false) || (providerStatusById[p.id]?.installed ?? false)
    const running = (bs?.running ?? false) || (providerStatusById[p.id]?.running ?? false)
    const canStart = builtin ? installed : (providerStatusById[p.id]?.canStart ?? !!p.startCmd)
    return installed && !running && canStart ? [{ id: p.id, name: p.name, config: p }] : []
  })
  const modelsForService = (serviceId: string) =>
    allModels.filter((m) => m.source === serviceId || m.config?.id === serviceId)

  /** 选择本地模型：先进入二级面板定加载参数（上下文窗口），确认后才切换。 */
  const pickLocalModel = (record: import('../../lib/types').ModelRecord) => {
    if (streaming) {
      toast('info', '正在生成：本轮结束或停止后才能切换模型')
      return
    }
    const saved = readSavedCtx(record.id)
    setCtxDraft(saved ?? 8192)
    setCustomCtx(String(saved ?? 8192))
    // 每次打开加载面板都从「平衡（默认）」起步，避免上一个模型的风格残留。
    setStylePreset('balanced')
    setLoadTarget(record)
    setModelOpen(false)
  }

  /** 二级面板确认：强制重新加载（即使同模型已加载，也要让新的上下文窗口生效）。 */
  const confirmLoad = () => {
    if (!loadTarget) return
    const ctx = Math.max(512, Math.min(1_048_576, Math.floor(ctxDraft) || 8192))
    writeSavedCtx(loadTarget.id, ctx)
    // 采样参数属于会话级设置：按所选风格一并写入，选「平衡」即恢复默认参数。
    const preset = STYLE_PRESETS.find((item) => item.id === stylePreset)
    if (preset) {
      void useChatStore.getState().updateSessionConfig({
        temperature: preset.temperature,
        topP: preset.topP,
        topK: preset.topK,
      })
    }
    setLoadTarget(null)
    void switchTo(loadTarget, true, ctx)
  }

  /** 启动外部服务但保持弹窗打开：外部服务进入运行态后会自动平铺出它的模型。 */
  const launchServiceInPlace = (svc: ServiceEntry) => {
    const task = svc.id === 'ollama' || svc.id === 'lmstudio'
      ? startService(svc.id as 'ollama' | 'lmstudio')
      : (svc.config ? startProviderService(svc.config) : Promise.resolve())
    void task.then(() => void syncAllServices(true))
  }

  const serviceRunningWithoutModel = engine.state === 'idle' && runningServices.length > 0
  const stateDot = engine.state === 'ready' ? 'ready'
    : engine.state === 'loading' ? 'loading'
    : engine.state === 'error' ? 'error'
    : serviceRunningWithoutModel ? 'ready' : 'idle'
  const enginePhaseText = serviceRunningWithoutModel
    ? '服务运行中 · 模型未加载'
    : engine.state === 'loading' && engine.message
      ? engine.message
      : phaseLabel(engine.phase, engine.state)
  const anyServiceBusy = serviceBusy !== null || providerBusy !== null
  const modelLabel = activeModel
    ? modelDisplayName(activeModel.record)
    : (engine.modelName ? shortModelName(engine.modelName) : '选择模型')
  const engineReady = engine.state === 'ready'
  const canStopEngine = engineReady || engine.state === 'loading' || engine.state === 'error'
  const canShutdown = canStopEngine || runningServices.length > 0
  // 胶囊只放量化标签；窗口 K 值不再挂在名字后面——未加载时它显示的是
  // 上次的残留值，加载后反而变化/消失，误导严重。窗口信息统一在弹层详情里看。
  const modelPillMeta = activeModel?.record.quant ?? null
  const modelMetaLine = [
    displaySize(activeModel?.record.sizeBytes),
    engine.activeCtx ? `窗口 ${engine.activeCtx.toLocaleString()}` : null,
  ].filter(Boolean).join(' · ')

  const capabilityFacts = [
    { key: 'vision', label: '看图', on: modelSupports(engine.capabilities, 'vision') },
    { key: 'tools', label: '工具', on: modelSupports(engine.capabilities, 'tools') },
    { key: 'reasoning', label: '思考', on: modelSupports(engine.capabilities, 'reasoning') },
    { key: 'streaming', label: '流式', on: Boolean(engine.capabilities.streaming) },
    { key: 'abort', label: '中断', on: Boolean(engine.capabilities.abort) },
  ]

  const shutdown = async () => {
    setShutdownOpen(false)
    setModelOpen(false)
    // 先停本轮生成，避免关停后仍有一个流在等待已释放的适配器。
    await useChatStore.getState().stop()
    await stopAll()
  }

  useEffect(() => {
    if (!modelOpen) return
    // 打开「选择模型」面板即刷新：syncAllServices 只探测服务状态，本地 GGUF/MLX
    // 清单不会更新——新落盘/新下载的模型此前只有进模型库页才会被 scan 识别。
    // 这里补上磁盘扫描 + 本地列表刷新，与服务探测并行，点开即可看到最新模型。
    void syncAndRefreshLocal()
    void syncAllServices(true)
  }, [modelOpen, syncAllServices, syncAndRefreshLocal])

  // 离开对话页时收起弹层：展开状态存在全局 ui store，不能留给下一次进入。
  useEffect(() => () => setModelOpen(false), [setModelOpen])

  // 打开二级加载面板时读一次硬件信息，用于事前估算 KV 缓存与总内存需求。
  useEffect(() => {
    if (!loadTarget) return
    let active = true
    void ipc.hwProbe().then((info) => { if (active) setHw(info) }).catch(() => {})
    return () => { active = false }
  }, [loadTarget])

  const memoryEstimate = useMemo(
    () => loadTarget ? estimateLoadMemory(loadTarget.sizeBytes, ctxDraft, hw?.totalMemoryBytes) : null,
    [loadTarget, ctxDraft, hw],
  )

  // 弹层 portal 到 body 并 fixed 定位：中栏 .fu-main / .chat-view 都是 overflow:hidden，
  // 留在头部内会被左侧栏与右检查器裁掉。这里按中栏可用宽度自适应并收边，
  // z-index 也提升到 --z-popover，避免抽屉态侧栏压住弹层。
  // 异步刷新（服务探测 / 磁盘扫描）会改变列表高度，用 ResizeObserver 重算位置。
  useLayoutEffect(() => {
    if (!modelOpen) return
    const menu = modelMenuRef.current
    if (!menu) return
    const positionMenu = () => {
      const trigger = modelPopoverRef.current
      if (!trigger) return
      const anchor = trigger.getBoundingClientRect()
      const main = document.querySelector('.fu-main')?.getBoundingClientRect()
      const margin = 10
      // 可用区间取中栏（自动让开常驻左右侧栏）与视口的交集。
      const leftBound = Math.max(margin, main?.left ?? margin)
      const rightBound = Math.min(window.innerWidth - margin, main?.right ?? window.innerWidth - margin)
      const available = Math.max(240, rightBound - leftBound - margin * 2)
      const width = Math.min(404, available)
      // 触发器在中栏右端：弹层右缘与触发器对齐，再收进中栏可用区间，
      // 既不会越过右检查器，也不会为了避让而大幅左移显得脱离触发器。
      const left = Math.min(
        Math.max(anchor.right - width, leftBound + margin),
        Math.max(leftBound + margin, rightBound - margin - width),
      )
      const below = window.innerHeight - anchor.bottom - margin
      const above = anchor.top - margin
      const openUp = below < 240 && above > below
      const maxHeight = Math.max(180, Math.min(580, openUp ? above : below))
      menu.style.width = `${width}px`
      menu.style.left = `${left}px`
      menu.style.maxHeight = `${maxHeight}px`
      if (openUp) {
        menu.style.top = 'auto'
        menu.style.bottom = `${Math.max(margin, window.innerHeight - anchor.top + 8)}px`
      } else {
        menu.style.bottom = 'auto'
        menu.style.top = `${anchor.bottom + 8}px`
      }
    }
    positionMenu()
    window.addEventListener('resize', positionMenu)
    window.addEventListener('scroll', positionMenu, true)
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(positionMenu)
    observer?.observe(menu)
    return () => {
      window.removeEventListener('resize', positionMenu)
      window.removeEventListener('scroll', positionMenu, true)
      observer?.disconnect()
    }
  }, [modelOpen, local.length, runningServices.length, startableServices.length])

  // 点击面板外部 / Esc 关闭（portal 后菜单不再位于触发器的 DOM 子树内）。
  useEffect(() => {
    if (!modelOpen) return
    const onDown = (event: MouseEvent) => {
      const target = event.target as Node
      if (modelPopoverRef.current?.contains(target) || modelMenuRef.current?.contains(target)) return
      setModelOpen(false)
    }
    // 只消费 Esc 关闭浮层，不让全局 Esc 顺带停止正在进行的生成。
    const popEsc = pushEscHandler(() => { setModelOpen(false); return true })
    window.addEventListener('mousedown', onDown)
    return () => {
      popEsc()
      window.removeEventListener('mousedown', onDown)
    }
  }, [modelOpen, setModelOpen])

  return (
    <>
      <span className="chat-model-cluster">
        <span className="composer__model-label chat-model-picker" ref={modelPopoverRef}>
          <BaseButton
            type="button"
            className={`composer__model-name${modelOpen ? ' composer__model-name--open' : ''}`}
            title={`模型与运行时 · ${enginePhaseText}`}
            aria-haspopup="dialog"
            aria-expanded={modelOpen}
            onClick={() => setModelOpen(!modelOpen)}
          >
            <span className={`status-dot status-dot--${stateDot}`} title={enginePhaseText} />
            <span className="sr-only">状态：{enginePhaseText}</span>
            <span className="model-name-full" title={modelLabel}>{modelLabel}</span>
            {modelPillMeta ? <span className="model-pill__meta">{modelPillMeta}</span> : null}
            <ChevronDownIcon size={12} />
          </BaseButton>
          {modelOpen ? createPortal((
            <div className="composer__model-popover chat-model-picker__popover" ref={modelMenuRef}>
              <div className="cmp-head">
                <span>模型与运行时</span>
                <span className="muted">{localModels.length} 个本地 · {runningServices.length} 个服务</span>
              </div>

              <div className="cmp-current">
                <div className="cmp-current__row">
                  <span className={`status-dot status-dot--${stateDot}`} title={enginePhaseText} />
                  <div className="cmp-current__main">
                    <strong className="cmp-current__name" title={engine.modelName ?? undefined}>
                      {engineReady || engine.state === 'loading' ? modelLabel : (serviceRunningWithoutModel ? '服务已就绪，未加载模型' : '尚未加载模型')}
                    </strong>
                    <span className="cmp-current__phase">{enginePhaseText}</span>
                  </div>
                </div>
                {engineReady && modelMetaLine ? <div className="cmp-current__meta">{modelMetaLine}</div> : null}
                {engineReady ? (
                  <div className="cmp-current__caps" aria-label="模型能力">
                    {capabilityFacts.map((fact) => (
                      <span
                        key={fact.key}
                        className={`cmp-cap${fact.on ? ' cmp-cap--on' : ''}`}
                        title={fact.on ? `支持${fact.label}` : `不支持${fact.label}`}
                      >
                        {fact.label}
                      </span>
                    ))}
                  </div>
                ) : null}
                <div className="cmp-current__actions">
                  {canStopEngine ? (
                    <BaseButton
                      type="button"
                      className="cmp-action"
                      title="卸载模型并释放内存，服务保持运行"
                      disabled={engineBusy}
                      onClick={() => { setModelOpen(false); void stopEngine() }}
                    >
                      <StopIcon size={12} />
                      卸载模型
                    </BaseButton>
                  ) : null}
                  <BaseButton
                    type="button"
                    className="cmp-action cmp-action--danger"
                    disabled={!canShutdown}
                    title={canShutdown
                      ? '卸载模型，并停止本应用启动的所有服务'
                      : '当前没有运行中的模型或服务'}
                    onClick={() => setShutdownOpen(true)}
                  >
                    关闭模型与服务…
                  </BaseButton>
                </div>
              </div>

              {streaming ? (
                <div className="cmp-switch-hint">正在生成：本轮结束或停止后才能切换模型。</div>
              ) : engineReady ? (
                <div className="cmp-switch-hint">切换模型会先卸载当前模型，再加载所选模型。</div>
              ) : null}

              <div className="cmp-scroll">
                <div className="cmp-section">
                  <div className="cmp-section-label">本地模型 · 内置引擎</div>
                  {localModels.length === 0 ? (
                    <div className="cmp-empty cmp-empty--inline">
                      <span className="muted">本地还没有模型</span>
                    </div>
                  ) : (
                    localModels.map((m) => (
                      <ModelRow
                        key={m.id}
                        record={m.record}
                        active={m.id === activeId}
                        busy={busyId === m.id}
                        onPick={() => pickLocalModel(m.record)}
                      />
                    ))
                  )}
                </div>

                {/* 每个运行中的服务直接平铺出模型，避免「选一个模型点两次」。 */}
                {runningServices.map((svc) => {
                  const svcModels = modelsForService(svc.id)
                  return (
                    <div className="cmp-section" key={svc.id}>
                      <div className="cmp-section-label">
                        <span className="status-dot status-dot--ready" />
                        <span className="cmp-section-label__name">{svc.name}</span>
                        <span className="muted">{svcModels.length} 个模型</span>
                      </div>
                      {svcModels.length === 0 ? (
                        <BaseButton
                          type="button"
                          className="cmp-model cmp-model--pull"
                          disabled={anyServiceBusy || !svc.config}
                          onClick={() => { if (svc.config) void pullProviderModels(svc.config) }}
                        >
                          <RefreshIcon size={12} className={anyServiceBusy ? 'spin' : ''} />
                          拉取 {svc.name} 的模型
                        </BaseButton>
                      ) : (
                        svcModels.map((m) => (
                          <ModelRow
                            key={m.id}
                            record={m.record}
                            active={m.id === activeId}
                            busy={busyId === m.id}
                            onPick={() => {
                              if (streaming) {
                                toast('info', '正在生成：本轮结束或停止后才能切换模型')
                                return
                              }
                              setModelOpen(false)
                              if (m.config && m.record) void switchToProviderModel(m.config, m.record)
                              else if (m.record) void switchTo(m.record)
                            }}
                          />
                        ))
                      )}
                    </div>
                  )
                })}

                {startableServices.length > 0 ? (
                  <div className="cmp-section">
                    <div className="cmp-section-label">本地已有 · 点按启动</div>
                    {startableServices.map((svc) => (
                      <BaseButton
                        key={svc.id}
                        type="button"
                        className="cmp-service"
                        disabled={anyServiceBusy}
                        onClick={() => launchServiceInPlace(svc)}
                      >
                        <PlayIcon size={12} />
                        <span className="truncate">{svc.name}</span>
                      </BaseButton>
                    ))}
                  </div>
                ) : null}
              </div>
            </div>
          ), document.body) : null}
        </span>
      </span>

      <Dialog
        open={!!loadTarget}
        onOpenChange={(open) => { if (!open) setLoadTarget(null) }}
        title="加载模型"
        description={loadTarget
          ? `为「${modelDisplayName(loadTarget)}」设置加载参数，确认后开始加载（会先卸载当前模型）。`
          : undefined}
        icon={<CpuIcon size={16} />}
        tone="info"
        width={480}
        footer={
          <>
            <Button variant="ghost" onClick={() => setLoadTarget(null)}>取消</Button>
            <Button
              variant="primary"
              loading={!!loadTarget && busyId === loadTarget.id}
              onClick={confirmLoad}
            >
              加载模型
            </Button>
          </>
        }
      >
        <div className="load-params">
          <div className="load-params__row">
            <span className="load-params__label">上下文窗口</span>
            <span className="load-params__value">
              {ctxDraft >= 1024 && ctxDraft % 1024 === 0
                ? `${ctxDraft / 1024}K tokens`
                : `${ctxDraft.toLocaleString()} tokens`}
            </span>
          </div>
          <div className="load-params__chips">
            {CTX_CHOICES.map((choice) => (
              <BaseButton
                key={choice.value}
                type="button"
                className={`load-chip${ctxDraft === choice.value ? ' load-chip--active' : ''}`}
                onClick={() => { setCtxDraft(choice.value); setCustomCtx(String(choice.value)) }}
              >
                <strong>{choice.label}</strong>
                <small>{choice.hint}</small>
              </BaseButton>
            ))}
            <label className={`load-chip load-chip--custom${CTX_CHOICES.some((c) => c.value === ctxDraft) ? '' : ' load-chip--active'}`}>
              <span>自定义</span>
              <input
                type="number"
                min={512}
                max={1048576}
                step={1024}
                value={customCtx}
                aria-label="自定义上下文窗口 tokens"
                className="load-chip__input"
                onChange={(event) => {
                  setCustomCtx(event.target.value)
                  const next = Number(event.target.value)
                  if (Number.isFinite(next) && next >= 512) setCtxDraft(next)
                }}
              />
            </label>
          </div>
          <div className="load-params__row load-params__row--gap">
            <span className="load-params__label">生成风格</span>
            <span className="load-params__value">{STYLE_PRESETS.find((item) => item.id === stylePreset)?.label}</span>
          </div>
          <div className="load-params__styles">
            {STYLE_PRESETS.map((preset) => (
              <BaseButton
                key={preset.id}
                type="button"
                className={`load-style${stylePreset === preset.id ? ' load-style--active' : ''}`}
                onClick={() => setStylePreset(preset.id)}
              >
                <strong>{preset.label}</strong>
                <small>{preset.hint}</small>
              </BaseButton>
            ))}
          </div>
          <span className="load-params__hint">风格只影响采样参数（温度 / Top P / Top K），之后仍可在右侧「行为」面板逐项微调。</span>

          <ul className="load-params__notes">
            <li><strong>作用</strong>：模型一次能记住的 token 总量，包含系统提示词、历史消息和本次回复。</li>
            <li><strong>推荐</strong>：8K 起步（约 6000 汉字）；16GB 内存跑 7B/8B 的 4bit 模型建议不超过 16K。</li>
            <li><strong>代价</strong>：窗口越大 KV 缓存越占内存、加载越慢，推理速度基本不变。</li>
          </ul>
          {memoryEstimate ? (
            <div
              className={`load-params__memory load-params__memory--${memoryEstimate.level}`}
              role={memoryEstimate.level === 'impossible' ? 'alert' : 'status'}
            >
              <div className="load-params__memory-head">
                <strong>{MEMORY_LABELS[memoryEstimate.level]}</strong>
                <span>窗口 KV 约 {formatGb(memoryEstimate.kvBytes)}</span>
              </div>
              <p>
                {memoryEstimate.requiredBytes > 0
                  ? `预计共需 ${formatGb(memoryEstimate.requiredBytes)} 内存（权重 ×1.3 + KV 缓存）${hw ? `，本机物理内存 ${formatGb(hw.totalMemoryBytes)}` : ''}。`
                  : '模型体积未知，仅能估算窗口 KV 缓存占用。'}
                {memoryEstimate.level === 'impossible' || memoryEstimate.level === 'tight'
                  ? ' 建议调小上下文窗口或换更小的量化版本，以免加载失败或换页卡顿。'
                  : ''}
              </p>
            </div>
          ) : null}
          {loadTarget ? (
            <div className="load-params__facts">
              {loadTarget.format ? <span>{loadTarget.format.toUpperCase()}</span> : null}
              {loadTarget.quant ? <span>{loadTarget.quant}</span> : null}
              {displaySize(loadTarget.sizeBytes) ? <span>{displaySize(loadTarget.sizeBytes)}</span> : null}
              <span className="muted">超过模型自身上限的部分会被自动截断</span>
            </div>
          ) : null}
        </div>
      </Dialog>

      <ConfirmDialog
        open={shutdownOpen}
        onOpenChange={setShutdownOpen}
        title="关闭模型并停止所有服务？"
        description={`将卸载「${engine.modelName ? shortModelName(engine.modelName) : '当前模型'}」，并停止本应用启动的所有本地服务。聊天记录不会受影响。`}
        confirmText="关闭模型与服务"
        tone="danger"
        onConfirm={shutdown}
      />
    </>
  )
}
