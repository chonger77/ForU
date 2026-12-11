import { useMemo, useState } from 'react'
import { open } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc, startWindowDrag } from '../../lib/ipc'
import { modelSupports } from '../../lib/capabilities'
import { displayTps, formatDuration, formatTps, perTokenMs } from '../../lib/throughput'
import { formatBytes, shortModelName } from '../../lib/utils'
import {
  THINKING_LABELS,
  THINKING_LEVELS,
  THINKING_SOURCE_LABELS,
  resolveThinking,
} from '../../lib/thinking'
import type { AppSettings, SessionConfig } from '../../lib/types'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import {
  ActivityIcon,
  BrainIcon,
  EyeIcon,
  FileTextIcon,
  PanelRightIcon,
  RefreshIcon,
  StopIcon,
  TrashIcon,
  WrenchIcon,
  ZapIcon,
} from '../ui/icons'
import { Button, IconButton, StatusDot } from '../ui/primitives'
import { Tooltip } from '../ui/Tooltip'
import { RoleSelector } from '../chat/RoleSelector'
import { ROLE_PRESETS } from '../../lib/roles'

const STATE_DOT: Record<string, 'ready' | 'loading' | 'error' | 'idle'> = {
  ready: 'ready',
  loading: 'loading',
  error: 'error',
  idle: 'idle',
}

/**
 * 性能统计区：单独抽成子组件，自行订阅速率快照。
 *
 * 为什么要拆：速率快照在流式生成期间每次提交都会变，若由 RightPanel 订阅，
 * 整个右栏（600 行 JSX）会跟着每个 token 一起重渲染。拆出去之后，
 * 只有这一小块跟着刷新，其余右栏内容与流式输出彻底解耦。
 */
function PerformanceStats({ messageCount, attachmentChunks }: { messageCount: number; attachmentChunks: number }) {
  const throughput = useChatStore((s) => s.throughput)
  const streaming = useChatStore((s) => s.streaming)
  const ttftMs = useChatStore((s) => s.ttftMs)
  const promptTokens = useChatStore((s) => s.promptTokens)
  const completionTokens = useChatStore((s) => s.completionTokens)
  const sessionConfig = useChatStore((s) => s.sessionConfig)
  const summary = useChatStore((s) => s.summary)
  const compressing = useChatStore((s) => s.compressing)
  const compressContext = useChatStore((s) => s.compressContext)
  const hasMessages = useChatStore((s) => s.messages.length > 0)
  const globalNumCtx = useSettingsStore((s) => s.settings.numCtx)
  // 引擎实际采用的窗口（MLX 由模型决定），作为未显式设置 num_ctx 时的分母。
  const activeCtx = useModelsStore((s) => s.engine.activeCtx)
  // MLX 等运行时只能设「软上限」：占用条应以这个有效上限为分母。
  const ctxLimit = useModelsStore((s) => s.engine.ctxLimit)
  // 加速状态（后端 / 投机解码）只需要这一份快照，避免订阅整个 store。
  const engine = useModelsStore((s) => s.engine)
  // 0 表示交给引擎自动决定；此时没有可靠的窗口值，不展示估算进度条。
  // 会话/全局未显式设置 num_ctx 时，用引擎实际窗口作分母，
  // 否则占用条永远不显示，用户也无从判断还剩多少上下文。
  const numCtx = ctxLimit || sessionConfig?.numCtx || globalNumCtx || activeCtx || 0
  const ctxRatio = numCtx > 0 && promptTokens !== null ? promptTokens / numCtx : 0

  const decodeMs = throughput.elapsedMs
  const totalMs = ttftMs === null ? decodeMs : ttftMs + decodeMs
  const perToken = perTokenMs(throughput)

  return (
    <section className="panel-section panel-section--performance">
      <div className="panel-title">
        <span>性能 · 本次生成</span>
        {streaming ? <span className="live-badge"><span className="live-badge__dot" />实时</span> : null}
      </div>
      <div className="perf-hero">
        <div className="perf-hero__value">
          {decodeMs > 0 ? formatTps(displayTps(throughput, streaming)) : '—'}
        </div>
        <div className="perf-hero__unit">tok/s</div>
        <div className="perf-hero__sub">
          {throughput.exact
            ? '引擎精确平均 · 不含首字延迟'
            : streaming
              ? `实时估算 · 窗口 ${formatTps(throughput.instantaneous)}`
              : decodeMs > 0
                ? '本次平均（估算）'
                : '等待生成'}
        </div>
      </div>
      <div className="stat-grid">
        <div className="stat" title="输出 tokens ÷ 解码耗时（首字→末字），不含首字延迟">
          <div className="stat__label">平均速率</div>
          <div className="stat__value">
            {throughput.average > 0 ? `${formatTps(throughput.average)}` : '—'}
            <span className="stat__unit">tok/s</span>
          </div>
        </div>
        <div className="stat" title="滑动窗口估算峰值；结束后按精确/估算 token 比例校正">
          <div className="stat__label">峰值速率</div>
          <div className="stat__value">
            {throughput.peak > 0 ? `${formatTps(throughput.peak)}` : '—'}
            <span className="stat__unit">tok/s</span>
          </div>
        </div>
        <div className="stat" title="从发送到第一个可见 token：含 prompt eval 与服务端排队">
          <div className="stat__label">首字延迟</div>
          <div className="stat__value">{ttftMs === null ? '—' : `${ttftMs} ms`}</div>
        </div>
        <div className="stat" title="首字到达 → 末字到达；不含首字延迟与 usage 帧处理时间">
          <div className="stat__label">解码耗时</div>
          <div className="stat__value">{formatDuration(decodeMs)}</div>
        </div>
        <div className="stat" title="解码耗时 ÷ 输出 tokens = 1000 ÷ 平均速率，恒不使用瞬时速率">
          <div className="stat__label">每 Token 耗时</div>
          <div className="stat__value">{perToken > 0 ? `${perToken.toFixed(1)} ms` : '—'}</div>
        </div>
        <div className="stat">
          <div className="stat__label">输出 Tokens</div>
          <div className="stat__value">
            {completionTokens !== null
              ? completionTokens
              : throughput.totalTokens > 0
                ? `~${Math.round(throughput.totalTokens)}`
                : '—'}
          </div>
        </div>
        <div className="stat">
          <div className="stat__label">输入 / 输出</div>
          <div className="stat__value stat__value--sm">
            {promptTokens === null && completionTokens === null
              ? '—'
              : `${promptTokens ?? '—'} / ${completionTokens ?? '—'}`}
          </div>
        </div>
        <div className="stat" title="首字延迟 + 解码耗时">
          <div className="stat__label">总耗时</div>
          <div className="stat__value">{totalMs > 0 ? formatDuration(totalMs) : '—'}</div>
        </div>
        <div className="stat" title="本次收到的流式增量次数（近似模型输出块数）">
          <div className="stat__label">消息 / 流式块</div>
          <div className="stat__value stat__value--sm">{messageCount} / {throughput.chunkCount}</div>
        </div>
        <div className="stat" title="当前会话附件切分出的检索片段数">
          <div className="stat__label">附件段</div>
          <div className="stat__value stat__value--sm">{attachmentChunks}</div>
        </div>
      </div>
      {engine.backend ? (
        <div className="perf-accel" title="当前推理引擎已启用的加速项">
          <span className="perf-accel__label">加速</span>
          <span className="perf-accel__items">
            {engine.backend.startsWith('llama') ? (
              <>
                <span className="perf-chip">Metal</span>
                <span className="perf-chip">Flash Attn</span>
                <span className="perf-chip">KV q8</span>
              </>
            ) : null}
            {engine.backend.startsWith('mlx') ? <span className="perf-chip">Metal · MLX</span> : null}
            {engine.turbo ? <span className="perf-chip perf-chip--on">极速模式</span> : null}
            {engine.draft ? (
              <span className="perf-chip perf-chip--on">投机解码</span>
            ) : engine.backend.startsWith('llama') || engine.backend.startsWith('mlx') ? (
              <span className="perf-chip perf-chip--off">未启用投机解码</span>
            ) : (
              <span className="perf-chip">由外部服务管理</span>
            )}
          </span>
        </div>
      ) : null}
      {numCtx > 0 ? (
        <div
          className="ctx-meter"
          title="本轮实际送入模型的 tokens 占上下文窗口的比例；历史消息、图片、工具结果与系统提示都计入"
        >
          <div className="ctx-meter__head">
            <span>上下文占用</span>
            <span>
              {promptTokens === null
                ? `窗口 ${numCtx.toLocaleString()}`
                : `${promptTokens.toLocaleString()} / ${numCtx.toLocaleString()} · ${Math.round(ctxRatio * 100)}%`}
            </span>
          </div>
          <div className="ctx-meter__track">
            <div
              className={`ctx-meter__fill${ctxRatio > 0.85 ? ' ctx-meter__fill--warn' : ''}`}
              style={{ width: `${Math.min(100, Math.max(0, ctxRatio * 100))}%` }}
            />
          </div>
          {ctxRatio > 0.85 ? (
            <div className="ctx-meter__warn">接近上下文上限，可压缩上下文或减少历史图片</div>
          ) : null}
        </div>
      ) : null}
      <div className="ctx-actions">
        <button
          type="button"
          className="btn btn--ghost btn--sm"
          disabled={compressing || streaming || !hasMessages}
          title="把较早的对话交给当前模型生成摘要，后续只发送摘要；数据库里的完整记录不会删除"
          onClick={() => void compressContext()}
        >
          {compressing ? '压缩中…' : summary ? '重新压缩上下文' : '压缩上下文'}
        </button>
        <span className="ctx-actions__note">
          {summary
            ? `已压缩 ${summary.compressedCount} 条早期消息`
            : '上下文过长时可手动压缩；接近窗口上限时会自动兜底'}
        </span>
      </div>
      <div className="perf-footnote">
        口径：tok/s = 输出 tokens ÷ 解码耗时（首字→末字，不含首字延迟）。生成中由文本估算，结束后由引擎 usage 精确校正；峰值按同一比例校正。
      </div>
    </section>
  )
}

export function RightPanel() {
  const engine = useModelsStore((s) => s.engine)
  const local = useModelsStore((s) => s.local)
  const external = useModelsStore((s) => s.external)
  const providers = useModelsStore((s) => s.providers)
  const providerModelsById = useModelsStore((s) => s.providerModelsById)
  const providerStatusById = useModelsStore((s) => s.providerStatusById)
  const services = useModelsStore((s) => s.services)

  const attachments = useChatStore((s) => s.attachments)
  // 只订阅消息条数：整段 messages 数组在流式输出期间每个 token 都会换引用，
  // 订阅它会让整个右栏跟着每个 token 重渲染。
  const messageCount = useChatStore((s) => s.messages.length)
  const currentId = useChatStore((s) => s.currentId)
  const sessionConfig = useChatStore((s) => s.sessionConfig)
  const configSaving = useChatStore((s) => s.configSaving)
  const configError = useChatStore((s) => s.configError)
  const updateSessionConfig = useChatStore((s) => s.updateSessionConfig)
  const setThinkingOverride = useChatStore((s) => s.setThinkingOverride)
  const addAttachment = useChatStore((s) => s.addAttachment)
  const removeAttachment = useChatStore((s) => s.removeAttachment)
  const globalSettings = useSettingsStore((s) => s.settings)

  const stopEngine = useModelsStore((s) => s.stopEngine)
  const diagnosePhase = useModelsStore((s) => s.diagnosePhase)
  const setView = useUiStore((s) => s.setView)
  const requestModelPicker = useUiStore((s) => s.requestModelPicker)
  const toggleRight = useUiStore((s) => s.toggleRight)
  const rightOpen = useUiStore((s) => s.rightOpen)
  const toast = useUiStore((s) => s.toast)
  const [probing, setProbing] = useState(false)
  const [ragPreviewOpen, setRagPreviewOpen] = useState(false)
  const [ragQuery, setRagQuery] = useState('')
  const [ragHits, setRagHits] = useState<Array<{ text: string; score: number }>>([])
  const [ragBusy, setRagBusy] = useState(false)

  // 模型清单用 useMemo 缓存：模型列表变化很慢，没必要每次渲染都重建 Map。
  const allModels = useMemo(() => {
    const map = new Map<string, { record: (typeof local)[number]; config?: (typeof providers)[number] }>()
    for (const model of [...local, ...(external?.ollama ?? []), ...(external?.lmstudio ?? [])]) {
      if (!map.has(model.id)) map.set(model.id, { record: model })
    }
    for (const provider of providers) {
      for (const model of providerModelsById[provider.id] ?? []) {
        if (!map.has(model.id)) map.set(model.id, { record: model, config: provider })
      }
    }
    return [...map.values()]
  }, [local, external, providers, providerModelsById])

  const runningServiceNames = [...new Set([
    ...(services.ollama?.running ? ['Ollama'] : []),
    ...(services.lmstudio?.running ? ['LM Studio'] : []),
    ...providers.filter((provider) => providerStatusById[provider.id]?.running).map((provider) => provider.name),
  ])]
  const serviceRunningWithoutModel = engine.state === 'idle' && runningServiceNames.length > 0
  const backendConnected = !!engine.backend || runningServiceNames.length > 0
  const engineReady = engine.state === 'ready'
  const engineLabel = engineReady
    ? '模型运行中'
    : engine.state === 'loading'
      ? '正在加载模型'
      : engine.state === 'error'
        ? '运行异常'
        : serviceRunningWithoutModel
          ? '服务已就绪'
          : '尚未加载模型'
  const engineHint = engineReady
    ? '可以开始对话'
    : engine.state === 'error'
      ? '请诊断后重试'
      : backendConnected
        ? '选择模型后即可对话'
        : '添加服务并加载模型'
  const useGlobal = sessionConfig?.useGlobal ?? true

  // 展示值：跟随全局时用全局设置，否则用会话覆盖值。
  const temp = useGlobal ? globalSettings.temperature : (sessionConfig?.temperature ?? globalSettings.temperature)
  const topP = useGlobal ? globalSettings.topP : (sessionConfig?.topP ?? globalSettings.topP)
  const maxTokens = useGlobal ? globalSettings.maxTokens : (sessionConfig?.maxTokens ?? globalSettings.maxTokens)
  const systemPrompt = useGlobal ? globalSettings.systemPrompt : (sessionConfig?.systemPrompt ?? '')
  // 反向匹配：若当前系统提示词恰好等于某个内置角色预设，则高亮该角色；
  // 否则视为「自定义」，角色选择器显示「选择角色」。
  const currentRoleId = ROLE_PRESETS.find((r) => r.prompt === systemPrompt)?.id ?? null
  const behaviorMode = useGlobal ? globalSettings.behaviorMode : (sessionConfig?.behaviorMode || globalSettings.behaviorMode)
  const parametersEnabled = !useGlobal && behaviorMode === 'custom'
  const supportsReasoning = modelSupports(engine.capabilities, 'reasoning')
  const resolvedThinking = resolveThinking(globalSettings, sessionConfig, null, engine.capabilities)

  /**
   * 控件在「跟随全局」状态下仍可操作：点一下自动切到本会话并写入该字段。
   * 比先让用户找范围开关、再回来改参数少一步，也不会静默改全局。
   */
  const setSessionValue = (patch: Partial<SessionConfig>) => {
    // 在本面板改档位 = 明确选择本会话设置，清掉输入框里的临时覆盖，避免两处不同步。
    if (patch.reasoningEffort) setThinkingOverride(null)
    if (useGlobal) {
      void updateSessionConfig({ useGlobal: false, ...patch })
      toast('info', '已切换为「本会话」设置，不影响其他会话')
      return
    }
    void updateSessionConfig(patch)
  }

  const followGlobal = () => {
    setThinkingOverride(null)
    void updateSessionConfig({ useGlobal: true })
  }

  const applyToGlobal = () => {
    const patch: Partial<AppSettings> = {
      behaviorMode,
      temperature: temp,
      topP,
      maxTokens,
      // 用户点「应用为全局」时，空提示词也是明确意图（清空全局角色设定）；
      // 只在非空时写入会让清空操作永远不生效。
      systemPrompt,
      reasoningEffort: resolvedThinking.level,
    }
    void useSettingsStore.getState().save(patch).then((ok) => {
      if (ok) toast('success', '已应用为全局默认')
    })
  }

  const addFile = async () => {
    if (!currentId) {
      toast('info', '请先新建一个会话')
      return
    }
    try {
      const selected = await open({
        multiple: false,
        directory: false,
        filters: [
          {
            name: '可索引文件',
            extensions: ['txt', 'md', 'markdown', 'json', 'csv', 'log', 'rs', 'ts', 'tsx', 'js', 'py', 'pdf'],
          },
        ],
      })
      if (typeof selected === 'string') await addAttachment(selected)
    } catch (error) {
      toast('error', `选择文件失败：${errorMessage(error)}`)
    }
  }

  const reprobe = async () => {
    if (engine.state !== 'ready') {
      toast('info', '请先加载模型再探测能力')
      return
    }
    setProbing(true)
    try {
      const caps = await ipc.engineProbe()
      useModelsStore.setState((state) => ({
        engine: { ...state.engine, capabilities: caps },
      }))
      toast('success', '能力探测完成')
    } catch (error) {
      toast('error', `探测失败：${errorMessage(error)}`)
    } finally {
      setProbing(false)
    }
  }

  /** 能力看板：模型支持 / 不支持，一目了然。开关统一在输入框的能力组里。 */
  const capabilityRows = [
    {
      key: 'vision',
      name: '看图',
      icon: <EyeIcon size={13} />,
      supported: modelSupports(engine.capabilities, 'vision'),
      hint: modelSupports(engine.capabilities, 'vision')
        ? '支持图片输入，可粘贴或拖入图片。'
        : '不支持图片输入。需下载主模型 + 视觉投影（mmproj*.gguf）后重新加载。',
    },
    {
      key: 'tools',
      name: '工具',
      icon: <WrenchIcon size={13} />,
      supported: modelSupports(engine.capabilities, 'tools'),
      hint: modelSupports(engine.capabilities, 'tools')
        ? '模型支持工具调用，可请求时间 / 计算 / 联网搜索。是否启用由输入框「工具」开关决定。'
        : '模型不支持工具调用，联网搜索会降级为提示词注入。',
    },
    {
      key: 'reasoning',
      name: '思考',
      icon: <BrainIcon size={13} />,
      supported: modelSupports(engine.capabilities, 'reasoning'),
      hint: modelSupports(engine.capabilities, 'reasoning')
        ? '支持思考 / 推理过程输出，由输入框「思考」开关控制。'
        : '未识别思考能力，输入框「思考」开关对此模型不会生效。',
    },
    {
      key: 'streaming',
      name: '流式',
      icon: <ZapIcon size={13} />,
      supported: Boolean(engine.capabilities.streaming),
      hint: 'SSE 流式输出；不可用时自动降级为非流式请求。',
    },
    {
      key: 'abort',
      name: '中断',
      icon: <StopIcon size={13} />,
      supported: Boolean(engine.capabilities.abort),
      hint: '所有后端均支持断连取消，中断恒可用、不可关闭。',
    },
    {
      key: 'toolsExec',
      name: '工具执行',
      icon: <ActivityIcon size={13} />,
      supported: Boolean(engine.capabilities.toolsExec) && modelSupports(engine.capabilities, 'tools'),
      hint: '内置工具执行链（取时间 / 计算 / 联网搜索），需模型支持工具调用。',
    },
  ]
  const supportedCount = capabilityRows.filter((row) => row.supported).length
  const toolNote = !modelSupports(engine.capabilities, 'tools')
    ? '当前模型不支持工具调用：联网搜索会降级为提示词注入。可在输入框「工具」开关预开，供支持工具的模型使用。'
    : !engine.capabilities.tools
      ? '工具调用已关闭（模型本身支持）：联网搜索会降级为提示词注入。可在输入框「工具」开关重新开启。'
      : null

  /** 打开检索预览时，默认用当前草稿或最后一条用户输入作为查询词。 */
  const openRagPreview = () => {
    if (!ragPreviewOpen && !ragQuery.trim()) {
      // 这里只在点击时读一次最新消息，不必为它订阅整个 messages 数组。
      const lastUser = [...useChatStore.getState().messages].reverse().find((m) => m.role === 'user')
      setRagQuery(useChatStore.getState().draft.trim() || lastUser?.content.trim() || '')
    }
    setRagPreviewOpen((v) => !v)
  }

  const previewRag = async () => {
    if (!currentId) {
      toast('info', '请先新建一个会话')
      return
    }
    const query = ragQuery.trim()
    if (!query) {
      toast('info', '请输入用于检索的问题')
      return
    }
    setRagBusy(true)
    try {
      const hits = await ipc.ragPreview(currentId, query)
      setRagHits(hits)
      if (hits.length === 0) {
        toast('info', '没有命中片段：请确认已添加附件，且设置中已启用本地检索')
      }
    } catch (error) {
      toast('error', `检索预览失败：${errorMessage(error)}`)
    } finally {
      setRagBusy(false)
    }
  }

  return (
    <aside className={`right-panel${rightOpen ? '' : ' right-panel--rail'}`}>
      <div className="right-panel__head" data-tauri-drag-region onMouseDown={startWindowDrag}>
        {rightOpen ? (
          <div className="right-panel__heading">
            <strong>检查器</strong>
            <span>会话与运行状态</span>
          </div>
        ) : null}
        <IconButton label="切换检查器" noTitle active={rightOpen} onClick={toggleRight}><PanelRightIcon size={20} /></IconButton>
      </div>

      <div className="right-panel__scroll" role="region" aria-label="检查器内容" tabIndex={0}>
      <section className="panel-section panel-section--engine">
        <div className="panel-title">
          <span>运行状态</span>
        </div>
        <div className="model-card inspector-engine">
          <div className="model-card__name inspector-engine__status">
            <StatusDot state={serviceRunningWithoutModel ? 'ready' : (STATE_DOT[engine.state] ?? 'idle')} />{' '}
            <span>{engineLabel}</span>
          </div>
          {(engine.modelName ?? engine.modelId) ? (
            <div className="inspector-engine__model" title={engine.modelName ?? engine.modelId ?? undefined}>
              {engine.modelName ?? engine.modelId}
            </div>
          ) : null}
          <div className="inspector-engine__hint">{engineHint}</div>
          {engine.message ? <div className="inspector-message">{engine.message}</div> : null}
          <div className="model-card__meta inspector-engine__counts">
            <span>已加载 {engineReady ? 1 : 0} 个模型</span>
            <span>可用 {allModels.length} 个</span>
          </div>
          <div className="model-card-item__actions inspector-engine__actions">
            <Button size="sm" variant="ghost" onClick={() => void diagnosePhase()}>
              <RefreshIcon size={12} />
              诊断状态
            </Button>
            {engineReady || engine.state === 'loading' ? (
              <Button size="sm" variant="ghost" onClick={() => void stopEngine()}>
                <StopIcon size={12} />
                停止
              </Button>
            ) : null}
          </div>
          <div className="inspector-capabilities">
            <div className="inspector-capabilities__label">
              <span>模型能力</span>
              <button
                type="button"
                className="chip chip--button chip--probe"
                title="重新探测当前模型能力"
                disabled={probing || !engineReady}
                onClick={() => void reprobe()}
              >
                <RefreshIcon size={11} />
                {probing ? '探测中…' : '重新探测'}
              </button>
            </div>
            {engineReady ? (
              <>
                {/* 能力看板：只回答「这个模型支持什么」，支持与否都摆出来，
                    一眼分清「模型做不到」与「做得到但本轮没开」。
                    开关统一放在输入框的能力组里，这里不再重复出现可点按钮。 */}
                <div className="capability-board">
                  {capabilityRows.map((row) => (
                    <div
                      key={row.key}
                      className={`capability-tile${row.supported ? ' capability-tile--on' : ''}`}
                      title={row.hint}
                    >
                      <span className="capability-tile__icon" aria-hidden>{row.icon}</span>
                      <span className="capability-tile__name">{row.name}</span>
                      <span className="capability-tile__state">
                        {row.supported ? '支持' : '不支持'}
                      </span>
                    </div>
                  ))}
                </div>
                <div className="capability-board__summary">
                  支持 {supportedCount} 项 · 不支持 {capabilityRows.length - supportedCount} 项
                  <span className="capability-board__model" title={engine.modelName ?? engine.modelId ?? undefined}>
                    {engine.modelName ?? engine.modelId ?? '当前模型'}
                  </span>
                </div>
                {toolNote ? <div className="capability-board__note">{toolNote}</div> : null}
              </>
            ) : (
              <div className="inspector-capabilities__empty">
                <span>{engine.state === 'loading' ? '模型加载完成后显示能力' : '加载模型后显示能力'}</span>
              </div>
            )}
          </div>
        </div>
      </section>

      {/* 会话级配置：范围先行，参数后置；模型选择不再放在这里 */}
      <section className="panel-section panel-section--config">
        <div className="panel-title">
          <span>本会话生成</span>
          <div className="scope-switch" role="tablist" aria-label="配置作用范围">
            <button
              type="button"
              role="tab"
              aria-selected={useGlobal}
              className={`scope-switch__item${useGlobal ? ' scope-switch__item--active' : ''}`}
              onClick={followGlobal}
            >
              跟随全局
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={!useGlobal}
              className={`scope-switch__item${!useGlobal ? ' scope-switch__item--active' : ''}`}
              onClick={() => void updateSessionConfig({ useGlobal: false })}
            >
              本会话
            </button>
          </div>
        </div>

        <div className="panel-field session-model-readonly">
          <span className="panel-field__label">使用全局模型</span>
          <div className="session-model-readonly__row">
            <span className="session-model-readonly__name truncate" title={engine.modelName ?? undefined}>
              {engine.modelName ? shortModelName(engine.modelName) : '尚未加载模型'}
            </span>
            <button type="button" className="panel-link" onClick={requestModelPicker}>切换</button>
          </div>
          <div className="field-hint">模型是全局单例：切换会卸载当前模型并重新加载，作用于所有会话。</div>
        </div>

        <div className="panel-field">
          <span className="panel-field__label">行为模式</span>
          <div className="behavior-choices behavior-choices--compact" role="radiogroup" aria-label="行为模式">
            <button
              type="button"
              role="radio"
              aria-checked={behaviorMode === 'native'}
              className={`behavior-choice${behaviorMode === 'native' ? ' behavior-choice--active' : ''}`}
              onClick={() => setSessionValue({ behaviorMode: 'native' })}
            >
              <span className="behavior-choice__radio" />
              <span><strong>原生默认</strong><small>贴近终端运行</small></span>
            </button>
            <button
              type="button"
              role="radio"
              aria-checked={behaviorMode === 'custom'}
              className={`behavior-choice${behaviorMode === 'custom' ? ' behavior-choice--active' : ''}`}
              onClick={() => setSessionValue({ behaviorMode: 'custom' })}
            >
              <span className="behavior-choice__radio" />
              <span><strong>自定义参数</strong><small>覆盖采样与提示词</small></span>
            </button>
          </div>
        </div>

        <div className="panel-field">
          <span className="panel-field__label">
            思考等级
            <em>
              {supportsReasoning
                ? `${THINKING_LABELS[resolvedThinking.level]} · ${THINKING_SOURCE_LABELS[resolvedThinking.source]}`
                : '模型不支持'}
            </em>
          </span>
          <div className="thinking-seg" role="group" aria-label="思考等级">
            {THINKING_LEVELS.map((level) => (
              <button
                key={level}
                type="button"
                disabled={!supportsReasoning}
                aria-pressed={level === resolvedThinking.level}
                className={`thinking-seg__item${level === resolvedThinking.level ? ' thinking-seg__item--active' : ''}`}
                onClick={() => setSessionValue({ reasoningEffort: level })}
              >
                {THINKING_LABELS[level]}
              </button>
            ))}
          </div>
          <div className="field-hint">
            {!supportsReasoning
              ? '当前模型未识别思考能力，档位不会生效；切换支持思考的模型后再设置。'
              : `按「${THINKING_LABELS[resolvedThinking.level]}」下发；输入框里也能快速调整，互相同步。`}
          </div>
        </div>

        {parametersEnabled ? (
          <div className="session-fields">
            <label className="panel-field">
              <span className="panel-field__label">温度 <em>{temp.toFixed(2)}</em></span>
              <input
                type="range" min={0} max={2} step={0.05}
                value={temp}
                onChange={(e) => void updateSessionConfig({ temperature: Number(e.target.value) })}
              />
            </label>
            <label className="panel-field">
              <span className="panel-field__label">Top P <em>{topP.toFixed(2)}</em></span>
              <input
                type="range" min={0} max={1} step={0.01}
                value={topP}
                onChange={(e) => void updateSessionConfig({ topP: Number(e.target.value) })}
              />
            </label>
            <label className="panel-field">
              <span className="panel-field__label">最大输出 tokens</span>
              <input
                className="input input--sm" type="number" min={64} max={32768}
                value={maxTokens}
                onChange={(e) => void updateSessionConfig({ maxTokens: Number(e.target.value) })}
              />
            </label>
          </div>
        ) : null}

        {/* 系统提示词不是采样参数：本会话独立时就该可设，不应被「自定义参数」模式绑架。
            用 div 而非 label —— label 会把点击转发给内部第一个可标签化控件，
            导致点遮罩关闭角色菜单时被重新激活（交互回归测试确认的 bug）。 */}
        {!useGlobal ? (
          <div className="panel-field">
            <span className="panel-field__label">系统提示词（本会话）</span>
            <RoleSelector
              currentRoleId={currentRoleId}
              emptyLabel={systemPrompt.trim() ? '自定义提示词' : '选择角色'}
              onSelect={(prompt) => void updateSessionConfig({ systemPrompt: prompt })}
            />
            <textarea
              className="input input--sm" rows={6}
              aria-label="本会话系统提示词"
              value={systemPrompt}
              placeholder="留空则使用全局系统提示词"
              onChange={(e) => void updateSessionConfig({ systemPrompt: e.target.value })}
            />
          </div>
        ) : null}

        <div className="config-save-state" aria-live="polite">
          {configSaving
            ? '保存中…'
            : configError
              ? `保存失败：${configError}`
              : !useGlobal
                ? '已保存到本会话'
                : ''}
        </div>

        <div className="session-config__actions">
          {!useGlobal ? (
            <button type="button" className="panel-link" onClick={applyToGlobal}>应用为全局默认</button>
          ) : (
            <button type="button" className="panel-link" onClick={() => setView('settings')}>编辑全局参数 →</button>
          )}
          {!useGlobal ? (
            <button
              type="button"
              className="panel-link"
              onClick={followGlobal}
            >
              恢复跟随全局
            </button>
          ) : null}
        </div>
      </section>

      <PerformanceStats
        messageCount={messageCount}
        attachmentChunks={attachments.reduce((sum, item) => sum + item.chunkCount, 0)}
      />

      <section className="panel-section panel-section--attachments">
        <div className="panel-title">
          <span>附件与本地检索</span>
          {attachments.length > 0 ? <span className="panel-title__hint">{attachments.length} 个文件</span> : null}
          <Tooltip label="添加附件">
            <IconButton label="添加附件" onClick={() => void addFile()}>
              <FileTextIcon size={13} />
            </IconButton>
          </Tooltip>
        </div>
        {attachments.length === 0 ? (
          <div className="panel-empty">尚未添加附件。文本内容会被切分并建立本地索引，对话时按相关度注入。</div>
        ) : (
          attachments.map((item) => (
            <div key={item.id} className="attachment-row">
              <FileTextIcon size={13} />
              <div className="attachment-row__main">
                <div className="attachment-row__name" title={item.path}>
                  {item.name}
                </div>
                <div className="attachment-row__meta">
                  {formatBytes(item.sizeBytes)} · {item.chunkCount} 段
                </div>
              </div>
              <IconButton label="移除附件" onClick={() => void removeAttachment(item.id)}>
                <TrashIcon size={12} />
              </IconButton>
            </div>
          ))
        )}
        <div className="rag-preview">
          <button type="button" className="panel-link" onClick={openRagPreview}>
            {ragPreviewOpen ? '收起检索预览' : '预览实际检索命中（排查 RAG 是否生效）'}
          </button>
          {ragPreviewOpen ? (
            <>
              <input
                className="input input--sm"
                value={ragQuery}
                placeholder="用于检索的问题"
                onChange={(event) => setRagQuery(event.target.value)}
              />
              <Button size="sm" variant="outline" loading={ragBusy} onClick={() => void previewRag()}>
                运行检索
              </Button>
              {ragHits.length === 0 ? (
                <div className="panel-empty">尚无结果。运行检索后可看到实际注入模型的片段与相关度。</div>
              ) : (
                <div className="rag-preview__hits">
                  {ragHits.map((hit, index) => (
                    <div key={`${index}-${hit.text.slice(0, 24)}`} className="rag-hit">
                      <div className="rag-hit__score">片段 {index + 1} · 相关度 {hit.score.toFixed(3)}</div>
                      <div className="rag-hit__text">{hit.text}</div>
                    </div>
                  ))}
                </div>
              )}
            </>
          ) : null}
        </div>
      </section>

      <section className="panel-section panel-section--privacy">
        <div className="panel-title">隐私</div>
        <div className="panel-empty">
          推理在独立子进程内完成，界面进程不链接推理库；所有请求只发往本机 127.0.0.1。
        </div>
      </section>
      </div>
    </aside>
  )
}
