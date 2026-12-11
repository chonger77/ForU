import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { formatBytes, modelDisplayName, modelSourceName, shortModelName } from '../../lib/utils'
import { phaseLabel } from '../../lib/servicePhase'
import { modelSupports } from '../../lib/capabilities'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useUiStore } from '../../stores/ui'
import { ConfirmDialog } from '../ui/Dialog'
import type { ModelRecord } from '../../lib/types'
import {
  BoxIcon,
  CheckIcon,
  ChevronDownIcon,
  PlayIcon,
  RefreshIcon,
  StopIcon,
} from '../ui/icons'

type ProviderConfig = ReturnType<typeof useModelsStore.getState>['providers'][number]

type ModelEntry = {
  id: string
  name: string
  source: string
  config?: ProviderConfig
  record: ModelRecord
}

type ServiceEntry = { id: string; name: string; config?: ProviderConfig }

/**
 * 模型行：两行式布局。
 *
 * 第一行完整显示模型名（允许换行，绝不省略），第二行才是来源 / 量化 / 大小。
 * 这样同一仓库下的多个模型、多个量化都能一眼区分，不会再被截成同一段前缀。
 */
function ModelRow({
  record,
  active,
  busy,
  disabled,
  onPick,
}: {
  record: ModelRecord
  active: boolean
  busy: boolean
  disabled: boolean
  onPick: () => void
}) {
  const name = modelDisplayName(record)
  const source = modelSourceName(record)
  const meta = [
    // 标题已经就是完整仓库名时不再重复显示来源。
    source && source !== name ? source : null,
    record.quant || record.format?.toUpperCase(),
    record.sizeBytes > 0 ? formatBytes(record.sizeBytes) : null,
  ].filter((part): part is string => Boolean(part))
  return (
    <button
      type="button"
      className={`cmp-model${active && !busy ? ' cmp-model--active' : ''}${busy ? ' cmp-model--busy' : ''}`}
      disabled={disabled || busy}
      title={disabled ? '正在生成，暂时不能切换模型' : record.name}
      onClick={onPick}
    >
      <BoxIcon size={13} className="cmp-model__icon" />
      <span className="cmp-model__text">
        <span className="cmp-model__name">{name}</span>
        {busy ? (
          <span className="cmp-model__meta">加载中…</span>
        ) : meta.length > 0 ? (
          <span className="cmp-model__meta">
            {meta.map((part, index) => (
              <span key={`${part}-${index}`}>{part}</span>
            ))}
          </span>
        ) : null}
      </span>
      {busy ? <RefreshIcon size={13} className="spin" /> : active ? <CheckIcon size={13} /> : null}
    </button>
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
  const stopEngine = useModelsStore((s) => s.stopEngine)
  const stopAll = useModelsStore((s) => s.stopAll)
  const providers = useModelsStore((s) => s.providers)
  const providerModelsById = useModelsStore((s) => s.providerModelsById)
  const busyId = useModelsStore((s) => s.busyId)
  const streaming = useChatStore((s) => s.streaming)
  const toast = useUiStore((s) => s.toast)
  const modelOpen = useUiStore((s) => s.modelPickerOpen)
  const setModelOpen = useUiStore((s) => s.setModelPickerOpen)

  const [shutdownOpen, setShutdownOpen] = useState(false)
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

  /** 选择本地模型：显式点击一律重新发起切换，避免失败残留的勾选导致「点不动」。 */
  const pickLocalModel = (record: import('../../lib/types').ModelRecord) => {
    if (streaming) {
      toast('info', '正在生成：本轮结束或停止后才能切换模型')
      return
    }
    setModelOpen(false)
    void switchTo(record)
  }

  /** 启动服务但保持弹窗打开：服务进入运行态后会自动平铺出它的模型。 */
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
  // 胶囊只放「名字之外的事实」：量化已不在名称里重复，这里是体积与上下文窗口。
  const modelMetaLine = [
    activeModel?.record.sizeBytes ? formatBytes(activeModel.record.sizeBytes) : null,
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
    if (modelOpen) void syncAllServices(true)
  }, [modelOpen, syncAllServices])

  // 离开对话页时收起弹层：展开状态存在全局 ui store，不能留给下一次进入。
  useEffect(() => () => setModelOpen(false), [setModelOpen])

  // 弹窗从顶部向下展开，窄窗口时向右收拢，避免被窗口边缘裁掉。
  useLayoutEffect(() => {
    if (!modelOpen) return
    const positionMenu = () => {
      const menu = modelMenuRef.current
      if (!menu) return
      menu.style.left = '0px'
      const rect = menu.getBoundingClientRect()
      const margin = 12
      const maxRight = window.innerWidth - margin
      const shift = rect.right > maxRight ? maxRight - rect.right : rect.left < margin ? margin - rect.left : 0
      menu.style.left = `${shift}px`
    }
    positionMenu()
    window.addEventListener('resize', positionMenu)
    return () => window.removeEventListener('resize', positionMenu)
  }, [modelOpen])

  // 点击面板外部 / Esc 关闭。
  useEffect(() => {
    if (!modelOpen) return
    const onDown = (event: MouseEvent) => {
      if (modelPopoverRef.current && !modelPopoverRef.current.contains(event.target as Node)) {
        setModelOpen(false)
      }
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        // 只关闭浮层，不让全局 Esc 顺带停止正在进行的生成。
        event.preventDefault()
        event.stopPropagation()
        setModelOpen(false)
      }
    }
    window.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [modelOpen, setModelOpen])

  return (
    <>
      <span className="chat-model-cluster">
        <span className="composer__model-label chat-model-picker" ref={modelPopoverRef}>
          <button
            type="button"
            className={`composer__model-name${modelOpen ? ' composer__model-name--open' : ''}`}
            title={`模型与运行时 · ${enginePhaseText}`}
            onClick={() => setModelOpen(!modelOpen)}
          >
            <span className={`status-dot status-dot--${stateDot}`} title={enginePhaseText} />
            <span className="model-name-full" title={modelLabel}>{modelLabel}</span>
            {modelMetaLine ? <span className="model-pill__meta">{modelMetaLine}</span> : null}
            <ChevronDownIcon size={11} />
          </button>
          {modelOpen ? (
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
                    <button
                      type="button"
                      className="cmp-action"
                      title="卸载模型并释放内存，服务保持运行"
                      onClick={() => { setModelOpen(false); void stopEngine() }}
                    >
                      <StopIcon size={12} />
                      卸载模型
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="cmp-action cmp-action--danger"
                    disabled={!canShutdown}
                    title={canShutdown
                      ? '卸载模型，并停止本应用启动的所有服务'
                      : '当前没有运行中的模型或服务'}
                    onClick={() => setShutdownOpen(true)}
                  >
                    关闭模型与服务…
                  </button>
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
                        disabled={streaming}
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
                        <button
                          type="button"
                          className="cmp-model cmp-model--pull"
                          disabled={anyServiceBusy || !svc.config}
                          onClick={() => { if (svc.config) void pullProviderModels(svc.config) }}
                        >
                          <RefreshIcon size={13} className={anyServiceBusy ? 'spin' : ''} />
                          拉取 {svc.name} 的模型
                        </button>
                      ) : (
                        svcModels.map((m) => (
                          <ModelRow
                            key={m.id}
                            record={m.record}
                            active={m.id === activeId}
                            busy={busyId === m.id}
                            disabled={streaming}
                            onPick={() => {
                              if (streaming) return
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
                      <button
                        key={svc.id}
                        type="button"
                        className="cmp-service"
                        disabled={anyServiceBusy}
                        onClick={() => launchServiceInPlace(svc)}
                      >
                        <PlayIcon size={12} />
                        <span className="truncate">{svc.name}</span>
                      </button>
                    ))}
                  </div>
                ) : null}
              </div>
            </div>
          ) : null}
        </span>
      </span>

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
