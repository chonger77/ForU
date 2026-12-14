import { useMemo, useState, useEffect } from 'react'
import { open } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc, startWindowDrag } from '../../lib/ipc'
import { modelSupports } from '../../lib/capabilities'
import { formatBytes, shortModelName } from '../../lib/utils'
import {
  THINKING_LABELS,
  THINKING_LEVELS,
  THINKING_SOURCE_LABELS,
  resolveThinking,
} from '../../lib/thinking'
import type { AgentPermission, AppSettings, PlanStep, SessionConfig, WorkspaceSummary } from '../../lib/types'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore, CODE_THEMES } from '../../stores/ui'
import {
  ActivityIcon,
  BrainIcon,
  EyeIcon,
  FileTextIcon,
  FolderIcon,
  PanelRightIcon,
  RefreshIcon,
  StopIcon,
  TrashIcon,
  WrenchIcon,
  ZapIcon,
} from '../ui/icons'
import { Button, IconButton, StatusDot } from '../ui/primitives'
import { Switch } from '../ui/Switch'
import { Tooltip } from '../ui/Tooltip'
import { RoleSelector } from '../chat/RoleSelector'
import { CheckpointTimeline } from '../chat/CheckpointTimeline'
import { ProjectMemoryPanel } from '../chat/ProjectMemoryPanel'
import { WorktreePanel } from '../chat/WorktreePanel'
import { ROLE_PRESETS } from '../../lib/roles'

const STATE_DOT: Record<string, 'ready' | 'loading' | 'error' | 'idle'> = {
  ready: 'ready',
  loading: 'loading',
  error: 'error',
  idle: 'idle',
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
  const currentId = useChatStore((s) => s.currentId)
  const sessionConfig = useChatStore((s) => s.sessionConfig)
  const configSaving = useChatStore((s) => s.configSaving)
  const configError = useChatStore((s) => s.configError)
  const toolCount = useChatStore((s) => s.toolCalls.length)
  const updateSessionConfig = useChatStore((s) => s.updateSessionConfig)
  const setThinkingOverride = useChatStore((s) => s.setThinkingOverride)
  const addAttachment = useChatStore((s) => s.addAttachment)
  const removeAttachment = useChatStore((s) => s.removeAttachment)
  const setWorkspacePath = useChatStore((s) => s.setWorkspacePath)
  const globalSettings = useSettingsStore((s) => s.settings)

  const stopEngine = useModelsStore((s) => s.stopEngine)
  const diagnosePhase = useModelsStore((s) => s.diagnosePhase)
  const setView = useUiStore((s) => s.setView)
  const requestModelPicker = useUiStore((s) => s.requestModelPicker)
  const toggleRight = useUiStore((s) => s.toggleRight)
  const rightOpen = useUiStore((s) => s.rightOpen)
  const toast = useUiStore((s) => s.toast)
  const codeTheme = useUiStore((s) => s.codeTheme)
  const setCodeTheme = useUiStore((s) => s.setCodeTheme)
  const [probing, setProbing] = useState(false)
  const [ragPreviewOpen, setRagPreviewOpen] = useState(false)
  const [ragQuery, setRagQuery] = useState('')
  const [ragHits, setRagHits] = useState<Array<{ text: string; score: number }>>([])
  const [ragBusy, setRagBusy] = useState(false)
  const [workspaceScan, setWorkspaceScan] = useState<{ path: string; summary: WorkspaceSummary } | null>(null)
  const [workspaceBusy, setWorkspaceBusy] = useState(false)
  const [rulesBusy, setRulesBusy] = useState(false)
  const [planSteps, setPlanSteps] = useState<PlanStep[]>([])
  const [planOpen, setPlanOpen] = useState(false)
  const workspacePath = sessionConfig?.workspacePath ?? ''
  const agentMode = sessionConfig?.agentMode ?? false
  const agentPermission = sessionConfig?.agentPermission ?? 'edit'
  const agentAutoApprove = sessionConfig?.agentAutoApprove ?? false
  // 路径变化时旧扫描结果立即失效；只渲染与当前路径匹配的摘要。
  const workspace = workspaceScan?.path === workspacePath ? workspaceScan.summary : null

  useEffect(() => {
    if (!workspacePath) {
      useChatStore.getState().setWorkspaceSummary(null)
      return
    }
    let alive = true
    void ipc.workspaceScan(workspacePath)
      .then((summary) => {
        if (alive) {
          setWorkspaceScan({ path: workspacePath, summary })
          // 同步给上下文 HUD：Agent 模式下工作区清单会注入 system，是窗口开销的大头。
          useChatStore.getState().setWorkspaceSummary(summary)
        }
      })
      .catch(() => { if (alive) setWorkspaceScan(null) })
    return () => { alive = false }
  }, [workspacePath])

  // 计划由后端持久化到会话 kv：切会话、重启应用都能恢复；工具轮次变化时重新读取。
  useEffect(() => {
    let alive = true
    if (!currentId) {
      void Promise.resolve([] as PlanStep[]).then((steps) => { if (alive) setPlanSteps(steps) })
      return () => { alive = false }
    }
    void ipc.chatPlanGet(currentId)
      .then((steps) => { if (alive) setPlanSteps(steps ?? []) })
      .catch(() => { if (alive) setPlanSteps([]) })
    return () => { alive = false }
  }, [currentId, toolCount])

  const pickWorkspace = async (): Promise<string | null> => {
    setWorkspaceBusy(true)
    try {
      const selected = await open({ multiple: false, directory: true })
      if (typeof selected !== 'string') return null
      await setWorkspacePath(selected)
      return selected
    } catch (error) {
      toast('error', `选择工作区失败：${errorMessage(error)}`)
      return null
    } finally {
      setWorkspaceBusy(false)
    }
  }

  /**
   * 自动批准：语义上依附于智能体。未选工作区时直接点开也走引导流程；
   * 智能体未开启时顺手一并开启，避免出现「自动批准开着但智能体关着」的无效组合。
   * （智能体的开启/关闭入口在输入框工具栏的「对话 / Agent 编码」切换。）
   */
  const toggleAutoApprove = async (checked: boolean) => {
    if (!checked) {
      await updateSessionConfig({ agentAutoApprove: false })
      return
    }
    if (!workspacePath) {
      const selected = await pickWorkspace()
      if (!selected) return
      // 工作区设置失败（目录不可读等）时不会写入 config，这里兜底确认。
      if (!useChatStore.getState().sessionConfig?.workspacePath) return
      await updateSessionConfig({ agentAutoApprove: true })
      return
    }
    await updateSessionConfig({
      agentAutoApprove: true,
      ...(!agentMode ? { agentMode: true } : {}),
    })
  }

  /** 生成 AGENTS.md：按工作区技术栈写一份最小规则模板，之后智能体会自动读取。 */
  const createRules = async () => {
    if (!currentId || !workspacePath) return
    setRulesBusy(true)
    try {
      const result = await ipc.workspaceCreateRules(currentId)
      toast(result.created ? 'success' : 'info', result.message)
      if (result.created) {
        const summary = await ipc.workspaceScan(workspacePath)
        setWorkspaceScan({ path: workspacePath, summary })
      }
    } catch (error) {
      toast('error', `生成规则文件失败：${errorMessage(error)}`)
    } finally {
      setRulesBusy(false)
    }
  }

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
  const topK = useGlobal ? globalSettings.topK : (sessionConfig?.topK ?? globalSettings.topK)
  const repeatPenalty = useGlobal
    ? (globalSettings.repeatPenalty ?? 1.1)
    : (sessionConfig?.repeatPenalty ?? globalSettings.repeatPenalty ?? 1.1)
  const numCtx = useGlobal ? globalSettings.numCtx : (sessionConfig?.numCtx ?? globalSettings.numCtx)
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

  /** 上下文窗口属于加载参数：改完必须重新加载模型才生效，这里给一个显式重启入口。 */
  const restartModel = () => {
    const store = useModelsStore.getState()
    const model = store.local.find((item) => item.id === store.activeId)
    if (!model) {
      toast('info', '当前没有可重启的本地模型')
      return
    }
    void store.switchTo(model, true, numCtx > 0 ? numCtx : null)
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
          <>
            <div className="session-fields session-fields--stack">
              <label className="panel-field">
                <span className="panel-field__label">温度 <em>{temp.toFixed(2)}</em></span>
                <input
                  type="range" min={0} max={2} step={0.05}
                  value={temp}
                  onChange={(e) => void updateSessionConfig({ temperature: Number(e.target.value) })}
                />
                <span className="param-hint">越高越发散；问答 0.7，代码 0.2–0.4。</span>
              </label>
              <label className="panel-field">
                <span className="panel-field__label">Top P <em>{topP.toFixed(2)}</em></span>
                <input
                  type="range" min={0} max={1} step={0.01}
                  value={topP}
                  onChange={(e) => void updateSessionConfig({ topP: Number(e.target.value) })}
                />
                <span className="param-hint">候选词累计概率上限；推荐 0.95。</span>
              </label>
              <label className="panel-field">
                <span className="panel-field__label">Top K <em>{topK}</em></span>
                <input
                  type="range" min={0} max={100} step={1}
                  value={topK}
                  onChange={(e) => void updateSessionConfig({ topK: Number(e.target.value) })}
                />
                <span className="param-hint">每步保留前 K 个候选；推荐 40，0 = 关闭。</span>
              </label>
              <label className="panel-field">
                <span className="panel-field__label">重复惩罚 <em>{repeatPenalty.toFixed(2)}</em></span>
                <input
                  type="range" min={0.5} max={2} step={0.05}
                  value={repeatPenalty}
                  onChange={(e) => void updateSessionConfig({ repeatPenalty: Number(e.target.value) })}
                />
                <span className="param-hint">抑制复读；推荐 1.10，过高会语句变形。</span>
              </label>
              <label className="panel-field panel-field--wide">
                <span className="panel-field__label">最大输出 tokens</span>
                <span className="number-field">
                  <input
                    className="input input--sm" type="number" min={64} max={32768}
                    value={maxTokens}
                    onChange={(e) => void updateSessionConfig({ maxTokens: Number(e.target.value) })}
                  />
                  <span className="number-field__unit">tokens</span>
                </span>
                <span className="param-hint">单轮回复上限；推荐 2048，长文可设 4096。</span>
              </label>
            </div>

            {/* 加载参数与采样参数分开：窗口长度只有重新加载模型才会变。 */}
            <div className="param-restart">
              <div className="param-restart__head">
                <span className="panel-field__label">上下文窗口 <em>{numCtx > 0 ? `${Math.round(numCtx / 1024)}K` : '模型默认'}</em></span>
                <button type="button" className="btn btn--outline btn--sm" onClick={restartModel}>
                  重启当前模型
                </button>
              </div>
              <span className="number-field">
                <input
                  className="input input--sm" type="number" min={512} max={1048576} step={1024}
                  value={numCtx}
                  onChange={(e) => void updateSessionConfig({ numCtx: Number(e.target.value) })}
                  aria-label="上下文窗口 tokens"
                />
                <span className="number-field__unit">tokens</span>
              </span>
              <span className="param-hint">0 = 跟随模型默认；8B 模型推荐 8K–16K。改完点右上角按钮重新加载才生效。</span>
            </div>
          </>
        ) : null}

        {/* 系统提示词不是采样参数：本会话独立时就该可设，不应被「自定义参数」模式绑架。
            用 div 而非 label —— label 会把点击转发给内部第一个可标签化控件，
            导致点遮罩关闭角色菜单时被重新激活（交互回归测试确认的 bug）。 */}
        {!useGlobal ? (
          <div className="prompt-field">
            <div className="prompt-field__head">
              <span className="prompt-field__title">系统提示词</span>
              <RoleSelector
                inline
                currentRoleId={currentRoleId}
                emptyLabel={systemPrompt.trim() ? '自定义' : '选择角色'}
                onSelect={(prompt) => void updateSessionConfig({ systemPrompt: prompt })}
              />
            </div>
            <span className="param-hint">只作用于本会话；留空则跟随全局系统提示词。</span>
            <textarea
              className="input prompt-textarea"
              rows={6}
              aria-label="本会话系统提示词"
              value={systemPrompt}
              placeholder="例如：你是一名严谨的中文技术编辑，回答先给结论再给理由。"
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

      <section className="panel-section panel-section--agent">
        <div className="panel-title">
          <span>智能体与工作区</span>
          {workspace ? <span className="panel-title__hint">{workspace.fileCount} 个文件</span> : null}
        </div>
        <div className="panel-field">
          <span className="panel-field__label">工作区文件夹</span>
          {workspacePath ? (
            <div className="session-model-readonly__row">
              <span className="session-model-readonly__name truncate" title={workspacePath}>
                {workspace?.name ?? workspacePath.split(/[\\/]/).filter(Boolean).pop() ?? workspacePath}
              </span>
              <button type="button" className="panel-link" disabled={workspaceBusy} onClick={() => void pickWorkspace()}>
                更换
              </button>
              <button type="button" className="panel-link" onClick={() => void setWorkspacePath(null)}>
                移除
              </button>
            </div>
          ) : (
            <Button size="sm" variant="outline" loading={workspaceBusy} onClick={() => void pickWorkspace()}>
              <FolderIcon size={13} />
              选择文件夹
            </Button>
          )}
          <div className="field-hint">
            {workspacePath
              ? `${workspace ? `${workspace.fileCount} 个可读文件 · ${formatBytes(workspace.totalBytes)}${workspace.truncated ? '（已截断）' : ''}` : '正在扫描工作区…'}。模型会直接读取真实文件，不需要你粘贴代码。`
              : '选择一个项目文件夹，模型即可自行浏览、搜索、修改代码，不需要你把代码贴进对话框。'}
          </div>
          {workspace && workspace.ruleFiles.length > 0 ? (
            <div className="field-hint" title={workspace.ruleFiles.join('\n')}>
              已注入项目规则：{workspace.ruleFiles.join('、')}
            </div>
          ) : null}
          {workspacePath && !(workspace?.ruleFiles ?? []).some((file) => file === 'AGENTS.md') ? (
            <Button size="sm" variant="outline" loading={rulesBusy} onClick={() => void createRules()}>
              <FileTextIcon size={13} />
              生成 AGENTS.md
            </Button>
          ) : null}
        </div>

        {/* 「启用智能体」开关已上移到输入框工具栏（对话/Agent 编码一键切换），
            这里不再放第二份开关，只保留权限与自动批准两个细节控制。 */}

        <div className="panel-field">
          <span className="panel-field__label">
            工作区权限
            <em>{agentPermission === 'read' ? '只读' : agentPermission === 'edit' ? '可改写文件' : '可改写并执行命令'}</em>
          </span>
          <div className="thinking-seg" role="group" aria-label="工作区权限">
            {([
              ['read', '只读'],
              ['edit', '可改写'],
              ['full', '可执行'],
            ] as Array<[AgentPermission, string]>).map(([value, label]) => (
              <button
                key={value}
                type="button"
                aria-pressed={agentPermission === value}
                className={`thinking-seg__item${agentPermission === value ? ' thinking-seg__item--active' : ''}`}
                onClick={() => void updateSessionConfig({ agentPermission: value })}
              >
                {label}
              </button>
            ))}
          </div>
          <div className="field-hint">
            只读=只能查看；可改写=能新建/修改文件（覆盖前自动备份到本机）；可执行=额外允许运行构建、测试等命令。
          </div>
        </div>

        <div className="setting-row">
          <div className="setting-row__main">
            <div className="setting-row__label">自动批准工具操作</div>
            <div className="setting-row__desc">
              关闭时，写文件或执行命令前会弹出确认；开启后模型可直接执行（仍受工作区权限与危险命令拦截约束）。
            </div>
          </div>
          <Switch
            label="自动批准工具操作"
            checked={agentAutoApprove}
            onCheckedChange={(checked) => void toggleAutoApprove(checked)}
          />
        </div>

        {agentMode && !modelSupports(engine.capabilities, 'tools') ? (
          <div className="panel-empty">
            当前模型未识别到工具调用能力：智能体只能读取文件清单与关键文件内容，无法真正改代码。建议切换到支持工具调用的模型。
          </div>
        ) : null}

        <CheckpointTimeline
          sessionId={currentId ?? ''}
          hasWorkspace={Boolean(workspacePath)}
          canWrite={agentPermission !== 'read'}
        />

        <ProjectMemoryPanel
          sessionId={currentId ?? ''}
          hasWorkspace={Boolean(workspacePath)}
          canWrite={agentPermission !== 'read'}
        />

        <WorktreePanel
          sessionId={currentId ?? ''}
          hasWorkspace={Boolean(workspacePath)}
          canWrite={agentPermission !== 'read'}
          active={sessionConfig?.activeWorktree ?? ''}
          onActiveChange={(name) => void updateSessionConfig({ activeWorktree: name })}
        />

        {planSteps.length > 0 ? (
          <div className="panel-field">
            <button
              type="button"
              className="panel-link"
              onClick={() => setPlanOpen((value) => !value)}
            >
              当前计划 · {planSteps.filter((step) => step.status === 'completed').length}/{planSteps.length} 已完成
              {planOpen ? '（收起）' : '（展开）'}
            </button>
            {planOpen ? (
              <ol className="agent-plan">
                {planSteps.map((step, index) => (
                  <li className={`agent-plan__item agent-plan__item--${step.status}`} key={`${index}-${step.title}`}>
                    <span className="agent-plan__mark">
                      {step.status === 'completed' ? '✓' : step.status === 'in_progress' ? '▶' : '○'}
                    </span>
                    <span className="agent-plan__title">{step.title}</span>
                  </li>
                ))}
              </ol>
            ) : null}
          </div>
        ) : null}
      </section>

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

      {/* 代码配色与设置页「外观 → 代码块配色」是同一个设置项，改哪里都同步 */}
      <section className="panel-section panel-section--code">
        <div className="panel-title">代码配色</div>
        <div className="code-dots" role="group" aria-label="代码块配色">
          {CODE_THEMES.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`code-dot${codeTheme === item.id ? ' code-dot--active' : ''}`}
              data-code-theme={item.id}
              title={`${item.label} · ${item.desc}`}
              aria-label={item.label}
              aria-pressed={codeTheme === item.id}
              onClick={() => setCodeTheme(item.id)}
            />
          ))}
        </div>
        <div className="code-dots__hint">
          当前：{CODE_THEMES.find((item) => item.id === codeTheme)?.label ?? '石墨'}
        </div>
      </section>
      </div>
    </aside>
  )
}
