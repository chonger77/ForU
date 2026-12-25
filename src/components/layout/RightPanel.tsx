import { useEffect, useMemo, useRef, useState } from 'react'
import { open } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc } from '../../lib/ipc'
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
  ChevronLeftIcon,
  CopyIcon,
  FileTextIcon,
  FolderIcon,
  PanelRightIcon,
  SparklesIcon,
  StopIcon,
  TrashIcon,
  WrenchIcon,
} from '../ui/icons'
import { Button, IconButton, StatusDot } from '../ui/primitives'
import { SegmentedTabs } from '../ui/SegmentedTabs'
import { Switch } from '../ui/Switch'
import { Tooltip } from '../ui/Tooltip'
import { RoleSelector } from '../chat/RoleSelector'
import { CheckpointTimeline } from '../chat/CheckpointTimeline'
import { ProjectMemoryPanel } from '../chat/ProjectMemoryPanel'
import { WorktreePanel } from '../chat/WorktreePanel'
import { useActiveRole } from '../../lib/useActiveRole'
import { loadRecentWorkspaces, pushRecentWorkspace } from '../../lib/recentWorkspaces'
import { BaseButton } from "../ui/BaseButton"

const STATE_DOT: Record<string, 'ready' | 'loading' | 'error' | 'idle'> = {
  ready: 'ready',
  loading: 'loading',
  error: 'error',
  idle: 'idle',
}

type Tab = 'agent' | 'gen' | 'files'

/** 三个检查器分区：图标 + 短名 + 一句话说明，标签页自己承担「这是什么」的表达。 */
const TAB_META: Record<Tab, { label: string; hint: string; Icon: typeof FolderIcon }> = {
  agent: { label: '工作区', hint: '目录、权限与检查点', Icon: FolderIcon },
  gen: { label: '生成', hint: '本次对话的采样设置', Icon: SparklesIcon },
  files: { label: '文件', hint: '附件、检索与运行环境', Icon: FileTextIcon },
}

/**
 * 右侧检查器：三 Tab 分栏替代近 1000 行的单页堆叠。
 *
 *   - 工作区：目录 / 规则 / 权限 / 自动批准 + 折叠的检查点、项目记忆、Worktree、计划；
 *   - 生成：作用域切换、行为模式、思考档位、采样参数（高级折叠）、系统提示词；
 *   - 文件：引擎单行摘要、附件与 RAG 预览、代码配色。
 *
 * 常驻长说明全部移除，只留关键实时数据与悬停提示；模型与运行状态不再
 * 与顶栏胶囊重复，能力看板收进模型弹层。
 */
export function RightPanel({ visible }: { visible: boolean }) {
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
  const engineBusy = useModelsStore((s) => s.engineBusy)
  const diagnosePhase = useModelsStore((s) => s.diagnosePhase)
  const setView = useUiStore((s) => s.setView)
  const requestModelPicker = useUiStore((s) => s.requestModelPicker)
  const toggleRight = useUiStore((s) => s.toggleRight)
  const toast = useUiStore((s) => s.toast)
  const codeTheme = useUiStore((s) => s.codeTheme)
  const setCodeTheme = useUiStore((s) => s.setCodeTheme)
  const [tab, setTab] = useState<Tab>(sessionConfig?.agentMode ? 'agent' : 'gen')
  const [probing, setProbing] = useState(false)
  const [ragPreviewOpen, setRagPreviewOpen] = useState(false)
  const [ragQuery, setRagQuery] = useState('')
  const [ragHits, setRagHits] = useState<Array<{ text: string; score: number }>>([])
  const [ragBusy, setRagBusy] = useState(false)
  const [workspaceScan, setWorkspaceScan] = useState<{ path: string; summary: WorkspaceSummary } | null>(null)
  const [workspaceBusy, setWorkspaceBusy] = useState(false)
  // 「最近使用」→ 工作区详情是二级视图：返回只切回列表，不卸载当前工作区。
  const [workspacePickerOpen, setWorkspacePickerOpen] = useState(false)
  const [rulesBusy, setRulesBusy] = useState(false)
  const [planSteps, setPlanSteps] = useState<PlanStep[]>([])
  const [planOpen, setPlanOpen] = useState(false)
  const [advancedOpen, setAdvancedOpen] = useState(false)
  // 图五：跟随全局态的系统提示词默认只显示 2 行，可按需展开。
  const [globalPromptOpen, setGlobalPromptOpen] = useState(false)

  const [diskSpace, setDiskSpace] = useState<{
    modelsDir: string
    modelsFreeBytes: number | null
    downloadsDir: string
    downloadsFreeBytes: number | null
  } | null>(null)
  const messageCount = useChatStore((s) => s.messages.length)
  const workspacePath = sessionConfig?.workspacePath ?? ''
  // 最近目录直接读 localStorage：量小且低频，渲染时读取即可拿到 effect 刚写入的最新值。
  const recentWs = loadRecentWorkspaces()
  const agentMode = sessionConfig?.agentMode ?? false
  const agentPermission = sessionConfig?.agentPermission ?? 'edit'
  const agentAutoApprove = sessionConfig?.agentAutoApprove ?? false
  // 路径变化时旧扫描结果立即失效；只渲染与当前路径匹配的摘要。
  const workspace = workspaceScan?.path === workspacePath ? workspaceScan.summary : null
  // 未挂载目录，或用户从详情页点「返回」时，展示选择 / 最近使用列表。
  const showWorkspacePicker = workspacePickerOpen || !workspacePath

  // 仅切换会话时重置默认 Tab：在同一会话里开关 Agent 不应覆盖用户手动选的分区。
  // 用「渲染期比对前值」模式重置，避免在 effect 里同步 setState。
  const [prevSessionId, setPrevSessionId] = useState(currentId)
  if (prevSessionId !== currentId) {
    setPrevSessionId(currentId)
    setTab(agentMode ? 'agent' : 'gen')
  }

  // 滑块/系统提示词的防抖提交定时器：切会话或卸载时必须清理，且提交前校验
  // 目标会话仍是当前会话，避免把旧会话的参数写进新会话。
  const sliderTimerRef = useRef<number | null>(null)
  const promptTimerRef = useRef<number | null>(null)
  useEffect(() => () => {
    if (sliderTimerRef.current) window.clearTimeout(sliderTimerRef.current)
    if (promptTimerRef.current) window.clearTimeout(promptTimerRef.current)
    sliderTimerRef.current = null
    promptTimerRef.current = null
  }, [currentId])

  useEffect(() => {
    if (!workspacePath) {
      useChatStore.getState().setWorkspaceSummary(null)
      return
    }
    pushRecentWorkspace(workspacePath)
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
      setWorkspacePickerOpen(false)
      return selected
    } catch (error) {
      toast('error', `选择工作区失败：${errorMessage(error)}`)
      return null
    } finally {
      setWorkspaceBusy(false)
    }
  }

  // 磁盘容量属于低频数据：只在「文件」页签激活时拉一次。
  useEffect(() => {
    if (tab !== 'files' || diskSpace) return
    void ipc.downloadDiskSpace().then(setDiskSpace).catch(() => undefined)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab])

  /**
   * 自动批准：语义上依附于智能体。未选工作区时直接点开也走引导流程；
   * 智能体未开启时顺手一并开启，避免出现「自动批准开着但智能体关着」的无效组合。
   */
  const toggleAutoApprove = async (checked: boolean) => {
    if (!checked) {
      await updateSessionConfig({ agentAutoApprove: false })
      return
    }
    if (!workspacePath) {
      const selected = await pickWorkspace()
      if (!selected) return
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
  const useGlobal = sessionConfig?.useGlobal ?? true

  // 展示值：跟随全局时用全局设置，否则用会话覆盖值。
  const temp = useGlobal ? globalSettings.temperature : (sessionConfig?.temperature ?? globalSettings.temperature)
  const topP = useGlobal ? globalSettings.topP : (sessionConfig?.topP ?? globalSettings.topP)
  const maxTokens = useGlobal ? globalSettings.maxTokens : (sessionConfig?.maxTokens ?? globalSettings.maxTokens)
  const topK = useGlobal ? globalSettings.topK : (sessionConfig?.topK ?? globalSettings.topK)
  const minP = useGlobal
    ? (globalSettings.minP ?? 0.05)
    : (sessionConfig?.minP ?? globalSettings.minP ?? 0.05)
  const repeatPenalty = useGlobal
    ? (globalSettings.repeatPenalty ?? 1.1)
    : (sessionConfig?.repeatPenalty ?? globalSettings.repeatPenalty ?? 1.1)
  const numCtx = useGlobal ? globalSettings.numCtx : (sessionConfig?.numCtx ?? globalSettings.numCtx)
  const systemPrompt = useGlobal ? globalSettings.systemPrompt : (sessionConfig?.systemPrompt ?? '')
  const [promptDraft, setPromptDraft] = useState(systemPrompt)
  useEffect(() => {
    setPromptDraft(systemPrompt)
  }, [systemPrompt, currentId])
  // 反向匹配：若当前系统提示词恰好等于某个内置角色预设，则高亮该角色。
  const { roleId: currentRoleId } = useActiveRole(systemPrompt)
  const behaviorMode = useGlobal ? globalSettings.behaviorMode : (sessionConfig?.behaviorMode || globalSettings.behaviorMode)
  // 图五：作用域收敛为「跟随全局 / 本会话自定义」两态，本会话态即展示可编辑参数。
  const parametersEnabled = !useGlobal
  const supportsReasoning = modelSupports(engine.capabilities, 'reasoning')
  const resolvedThinking = resolveThinking(globalSettings, sessionConfig, null, engine.capabilities)

  /**
   * 控件在「跟随全局」状态下仍可操作：点一下自动切到本会话并写入该字段。
   */
  const setSessionValue = (patch: Partial<SessionConfig>) => {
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

  // 滑块每次 onChange 都发 IPC 会把后端写满：本地先乐观更新（setSessionValue 同步
  // 切作用域），实际提交 300ms 防抖合并；同一字段连续拖动只落最后一次。
  const debouncedSetSessionValue = (patch: Partial<SessionConfig>) => {
    const targetSessionId = currentId
    if (useGlobal) {
      // 首次拖动：立即切到本会话（让 UI 进入可编辑态），后续值走防抖提交。
      void updateSessionConfig({ useGlobal: false })
      toast('info', '已切换为「本会话」设置，不影响其他会话')
    }
    if (sliderTimerRef.current) window.clearTimeout(sliderTimerRef.current)
    sliderTimerRef.current = window.setTimeout(() => {
      sliderTimerRef.current = null
      if (useChatStore.getState().currentId !== targetSessionId) return
      void updateSessionConfig(patch)
    }, 300)
  }

  /** 系统提示词按 300ms 防抖落盘，避免逐字敲键打满 IPC；切会话自动取消。 */
  const commitSystemPrompt = (value: string) => {
    const targetSessionId = currentId
    if (promptTimerRef.current) window.clearTimeout(promptTimerRef.current)
    promptTimerRef.current = window.setTimeout(() => {
      promptTimerRef.current = null
      if (useChatStore.getState().currentId !== targetSessionId) return
      void updateSessionConfig({ systemPrompt: value })
    }, 300)
  }

  /** 上下文窗口属于加载参数：改完必须重新加载模型才生效。 */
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

  /** 打开检索预览时，默认用当前草稿或最后一条用户输入作为查询词。 */
  const openRagPreview = () => {
    if (!ragPreviewOpen && !ragQuery.trim()) {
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

  // 引擎摘要卡片：上行「状态点 + 状态 + 模型名」，下行「计数 + 操作链」。
  // 单行挤四个元素在窄面板里必然溢出截断，拆成两行后各区都有完整呼吸空间。
  const engineSummary = (
    <div className="rp-engine-bar">
      <div className="rp-engine-bar__top">
        <StatusDot state={serviceRunningWithoutModel ? 'ready' : (STATE_DOT[engine.state] ?? 'idle')} />
        <span className="rp-engine-bar__label">{engineLabel}</span>
        <span className="rp-engine-bar__model truncate" title={engine.modelName ?? engine.modelId ?? undefined}>
          {engine.modelName ? shortModelName(engine.modelName) : (engine.backend ?? '未连接')}
        </span>
      </div>
      <div className="rp-engine-bar__bottom">
        <span className="rp-engine-bar__count muted">{allModels.length} 个模型</span>
        <span className="rp-engine-bar__actions">
          <BaseButton
            type="button"
            className="panel-link"
            disabled={probing || !engineReady}
            title="重新探测当前模型能力"
            onClick={() => void reprobe()}
          >
            {probing ? '探测中…' : '重新探测'}
          </BaseButton>
          <BaseButton type="button" className="panel-link" onClick={() => void diagnosePhase()}>诊断</BaseButton>
          {engineReady || engine.state === 'loading' ? (
            <BaseButton type="button" className="panel-link" disabled={engineBusy} onClick={() => void stopEngine()}>
              <StopIcon size={12} /> 停止
            </BaseButton>
          ) : null}
        </span>
      </div>
    </div>
  )

  return (
    <aside className={`right-panel${visible ? ' right-panel--visible' : ''}`} aria-hidden={!visible}>
      {/* 头部只有「分区标签 + 收起」一行：分区名自带图标，不再重复一个面板大标题。 */}
      <div className="rp-head" data-tauri-drag-region>
        <div
          className="rp-tabs"
          role="tablist"
          aria-label="检查器分区"
          onKeyDown={(event) => {
            const keys = ['ArrowRight', 'ArrowLeft', 'Home', 'End']
            if (!keys.includes(event.key)) return
            const tabs = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]'))
            const index = tabs.indexOf(document.activeElement as HTMLButtonElement)
            if (index < 0) return
            event.preventDefault()
            const next = event.key === 'Home' ? 0
              : event.key === 'End' ? tabs.length - 1
                : (index + (event.key === 'ArrowRight' ? 1 : -1) + tabs.length) % tabs.length
            tabs[next]?.focus()
            setTab(tabs[next]?.dataset.tab as Tab)
          }}
        >
          {(Object.keys(TAB_META) as Tab[]).map((id) => {
            const { label, hint, Icon } = TAB_META[id]
            return (
              <BaseButton
                key={id}
                type="button"
                role="tab"
                data-tab={id}
                tabIndex={tab === id ? 0 : -1}
                aria-selected={tab === id}
                title={hint}
                className={`rp-tab${tab === id ? ' rp-tab--active' : ''}`}
                onClick={() => setTab(id)}
              >
                <Icon size={14} />
                <span>{label}</span>
              </BaseButton>
            )
          })}
        </div>
        <div className="rp-head__end">
          <IconButton label="收起检查器" showTitle active onClick={toggleRight}>
            <PanelRightIcon size={16} />
          </IconButton>
        </div>
      </div>

      <div className="right-panel__scroll" role="region" aria-label="检查器内容" tabIndex={0}>
      {tab === 'agent' ? (
        <section className="panel-section panel-section--agent">
          {/* 从 Agent 状态条切回普通对话后，工作区仍在，这里提供一键重新启用入口。 */}
          {workspacePath && !agentMode ? (
            <BaseButton
              type="button"
              className="rp-ws-enable-agent"
              onClick={() => void updateSessionConfig({ agentMode: true })}
            >
              <WrenchIcon size={12} />
              重新启用 Agent
            </BaseButton>
          ) : null}
          <div className="panel-field">
            {showWorkspacePicker ? (
              <>
                <span className="panel-field__label">
                  工作区
                  <em>{workspacePath ? '选择或切换目录' : '未挂载'}</em>
                </span>
                <Button size="sm" variant="outline" loading={workspaceBusy} onClick={() => void pickWorkspace()}>
                  <FolderIcon size={12} />
                  选择文件夹
                </Button>
                {workspacePath ? (
                  <BaseButton type="button" className="rp-ws-return" onClick={() => setWorkspacePickerOpen(false)}>
                    <ChevronLeftIcon size={12} />
                    返回当前工作区
                  </BaseButton>
                ) : null}
                {recentWs.length > 0 ? (
                  <div className="rp-ws-recent">
                    <span className="rp-ws-recent__title">最近使用</span>
                    {recentWs.map((path) => (
                      <BaseButton
                        key={path}
                        type="button"
                        className={`rp-ws-recent__item truncate${path === workspacePath ? ' is-current' : ''}`}
                        title={path}
                        onClick={() => { void setWorkspacePath(path); setWorkspacePickerOpen(false) }}
                      >
                        <FolderIcon size={12} />
                        <span className="truncate">{path.split(/[\\/]/).filter(Boolean).pop() ?? path}</span>
                        {path === workspacePath ? <span className="rp-ws-recent__current">当前</span> : null}
                      </BaseButton>
                    ))}
                  </div>
                ) : null}
              </>
            ) : (
              <>
                <div className="rp-ws-nav">
                  <BaseButton
                    type="button"
                    className="rp-ws-back"
                    onClick={() => setWorkspacePickerOpen(true)}
                  >
                    <ChevronLeftIcon size={12} />
                    返回工作区列表
                  </BaseButton>
                </div>
                <span className="panel-field__label">
                  工作区
                  {workspace ? (
                    <em>{workspace.name} · {workspace.fileCount} 文件 · {formatBytes(workspace.totalBytes)}</em>
                  ) : workspacePath ? <em>正在扫描…</em> : null}
                </span>
                <div className="session-model-readonly__row">
                  <span className="session-model-readonly__name truncate" title={workspacePath}>
                    {workspacePath}
                  </span>
                  <BaseButton type="button" className="panel-link" disabled={workspaceBusy} onClick={() => void pickWorkspace()}>
                    更换
                  </BaseButton>
                  <BaseButton type="button" className="panel-link" onClick={() => void setWorkspacePath(null)}>
                    移除
                  </BaseButton>
                </div>
                {/* 扫描出的实时概览：文件量、体积、识别到的入口/配置文件。 */}
                {workspace ? (
                  <div className="rp-ws-facts">
                    <span>{workspace.fileCount} 个文件</span>
                    <span>{formatBytes(workspace.totalBytes)}</span>
                    {workspace.truncated ? <span>已截断统计</span> : null}
                  </div>
                ) : null}
                {workspace && workspace.keyFiles.length > 0 ? (
                  <div className="rp-ws-keys">
                    {workspace.keyFiles.slice(0, 6).map((file) => (
                      <code key={file} className="rp-ws-keys__chip" title={file}>{file}</code>
                    ))}
                  </div>
                ) : null}
                <div className="rp-ws-actions">
                  <BaseButton
                    type="button"
                    className="panel-link"
                    onClick={() => void ipc.openLocalFile(workspacePath).catch((error) => toast('error', `打开失败：${errorMessage(error)}`))}
                  >
                    <FolderIcon size={12} />在 Finder 打开
                  </BaseButton>
                  <BaseButton
                    type="button"
                    className="panel-link"
                    onClick={() => void navigator.clipboard.writeText(workspacePath)
                      .then(() => toast('success', '已复制目录路径'))
                      .catch(() => toast('error', '复制失败'))}
                  >
                    <CopyIcon size={12} />复制路径
                  </BaseButton>
                </div>
                {workspace && workspace.ruleFiles.length > 0 ? (
                  <div className="field-hint" title={workspace.ruleFiles.join('\n')}>
                    已注入规则：{workspace.ruleFiles.join('、')}
                  </div>
                ) : null}
                {!(workspace?.ruleFiles ?? []).some((file) => file === 'AGENTS.md') ? (
                  <Button size="sm" variant="outline" loading={rulesBusy} onClick={() => void createRules()}>
                    <FileTextIcon size={12} />
                    生成 AGENTS.md
                  </Button>
                ) : null}
              </>
            )}
          </div>

          <div className="panel-field">
            <span className="panel-field__label">
              工作区权限
              <em>{agentPermission === 'read' ? '只读' : agentPermission === 'edit' ? '可改写' : '可执行'}</em>
            </span>
            <div className="thinking-seg" role="group" aria-label="工作区权限">
              {([
                ['read', '只读', '只能查看与搜索文件，不会改动任何内容'],
                ['edit', '可改写', '能新建 / 修改文件，覆盖前自动备份到本机'],
                ['full', '可执行', '额外允许运行构建、测试等命令（危险命令仍被拦截）'],
              ] as Array<[AgentPermission, string, string]>).map(([value, label, tip]) => (
                <BaseButton
                  key={value}
                  type="button"
                  aria-pressed={agentPermission === value}
                  title={tip}
                  className={`thinking-seg__item${agentPermission === value ? ' thinking-seg__item--active' : ''}`}
                  onClick={() => void updateSessionConfig({ agentPermission: value })}
                >
                  {label}
                </BaseButton>
              ))}
            </div>
          </div>

          <div className="setting-row">
            <div className="setting-row__main">
              <div className="setting-row__label">自动批准工具操作</div>
            </div>
            <Switch
              label="自动批准工具操作"
              checked={agentAutoApprove}
              onCheckedChange={(checked) => void toggleAutoApprove(checked)}
            />
          </div>
          {agentPermission === 'full' && agentAutoApprove ? (
            <div className="rp-warn-line">可执行 + 自动批准：模型将不经确认直接改文件、跑命令。</div>
          ) : null}

          {agentMode && !modelSupports(engine.capabilities, 'tools') ? (
            <div className="rp-alert">
              <span className="rp-alert__text">当前模型不支持工具调用，无法真正改代码</span>
              <BaseButton type="button" className="panel-link" onClick={requestModelPicker}>切模型</BaseButton>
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
              <BaseButton
                type="button"
                className="panel-link"
                onClick={() => setPlanOpen((value) => !value)}
              >
                当前计划 · {planSteps.filter((step) => step.status === 'completed').length}/{planSteps.length} 已完成
                {planOpen ? '（收起）' : '（展开）'}
              </BaseButton>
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
      ) : null}

      {tab === 'gen' ? (
        <section className="panel-section panel-section--config">
          {/* 作用域单独成行：左标签说明「这套设置管谁」，右分段控件切换。 */}
          <div className="rp-scope">
            <span className="rp-scope__label">配置来源</span>
            <SegmentedTabs
              size="sm"
              variant="subtle"
              ariaLabel="配置作用范围"
              value={useGlobal ? 'global' : 'custom'}
              items={[
                { key: 'global', label: '跟随全局' },
                { key: 'custom', label: '本会话自定义' },
              ]}
              onChange={(key) => {
                if (key === 'global') followGlobal()
                else void updateSessionConfig({ useGlobal: false, behaviorMode: 'custom' })
              }}
            />
          </div>
          <p className="rp-section-note">
            {useGlobal ? '使用设置页里的全局默认值，改动请到「编辑全局参数」。' : '只作用于当前会话，不影响其他对话。'}
          </p>

          {/* 图五：模型不支持思考时整行隐藏，不再灰着占一整行。 */}
          {supportsReasoning ? (
            <div className="panel-field">
              <span className="panel-field__label">
                思考等级
                <em title={resolvedThinking.source}>
                  {THINKING_LABELS[resolvedThinking.level]} · {THINKING_SOURCE_LABELS[resolvedThinking.source]}
                </em>
              </span>
              <SegmentedTabs
                size="sm"
                variant="subtle"
                ariaLabel="思考等级"
                value={resolvedThinking.level}
                items={THINKING_LEVELS.map((level) => ({ key: level, label: THINKING_LABELS[level] }))}
                onChange={(level) => setSessionValue({ reasoningEffort: level })}
              />
            </div>
          ) : null}

          {/* 跟随全局时把实际生效值摊开成逐行键值，标签与数值各自对齐。 */}
          {useGlobal ? (
            <div className="panel-field rp-eff">
              <div className="rp-eff__head">
                <span className="panel-field__label">当前生效参数<em>来自全局设置</em></span>
                <BaseButton type="button" className="panel-link" onClick={() => setView('settings')}>编辑全局参数 →</BaseButton>
              </div>
              <dl className="rp-eff-list">
                <div><dt>温度</dt><dd>{globalSettings.temperature.toFixed(2)}</dd></div>
                <div><dt>Top P</dt><dd>{globalSettings.topP.toFixed(2)}</dd></div>
                <div><dt>最大输出</dt><dd>{globalSettings.maxTokens} <small>tokens</small></dd></div>
                <div><dt>上下文窗口</dt><dd>{globalSettings.numCtx > 0 ? `${Math.round(globalSettings.numCtx / 1024)}K` : '模型默认'}</dd></div>
              </dl>
              <BaseButton type="button" className="panel-link" onClick={() => void updateSessionConfig({ useGlobal: false })}>
                在本会话单独调整 →
              </BaseButton>
            </div>
          ) : null}

          {useGlobal && globalSettings.systemPrompt.trim() ? (
            <div className="panel-field">
              <span className="panel-field__label">系统提示词<em>全局</em></span>
              <div className={`rp-prompt-preview${globalPromptOpen ? ' rp-prompt-preview--open' : ''}`}>
                <span className="rp-prompt-preview__text">{globalSettings.systemPrompt}</span>
              </div>
              <BaseButton type="button" className="panel-link" onClick={() => setGlobalPromptOpen((v) => !v)}>
                {globalPromptOpen ? '收起' : '展开全部'}
              </BaseButton>
            </div>
          ) : null}

          {parametersEnabled ? (
            <>
              <div className="session-fields session-fields--stack">
                <label className="panel-field">
                  <span className="panel-field__label">温度 <em>{temp.toFixed(2)}</em></span>
                  <input
                    type="range" min={0} max={2} step={0.05}
                    value={temp}
                    onChange={(e) => debouncedSetSessionValue({ temperature: Number(e.target.value) })}
                  />
                </label>
                <label className="panel-field">
                  <span className="panel-field__label">Top P <em>{topP.toFixed(2)}</em></span>
                  <input
                    type="range" min={0} max={1} step={0.01}
                    value={topP}
                    onChange={(e) => debouncedSetSessionValue({ topP: Number(e.target.value) })}
                  />
                </label>
                <label className="panel-field panel-field--wide">
                  <span className="panel-field__label">最大输出 tokens</span>
                  <span className="number-field">
                    <input
                      className="input input--sm" type="number" min={64} max={32768}
                      value={maxTokens}
                      onChange={(e) => debouncedSetSessionValue({ maxTokens: Number(e.target.value) })}
                    />
                    <span className="number-field__unit">tokens</span>
                  </span>
                </label>
              </div>

              <div className="rp-advanced">
                <BaseButton type="button" className="panel-link" onClick={() => setAdvancedOpen((v) => !v)}>
                  高级采样参数 {advancedOpen ? '（收起）' : '（展开）'}
                </BaseButton>
                {advancedOpen ? (
                  <>
                    <div className="session-fields session-fields--stack">
                      <label className="panel-field">
                        <span className="panel-field__label">Top K <em>{topK}</em></span>
                        <input
                          type="range" min={0} max={100} step={1}
                          value={topK}
                          onChange={(e) => debouncedSetSessionValue({ topK: Number(e.target.value) })}
                        />
                      </label>
                      <label className="panel-field">
                        <span className="panel-field__label">Min P <em>{minP.toFixed(2)}</em></span>
                        <input
                          type="range" min={0} max={1} step={0.01}
                          value={minP}
                          onChange={(e) => debouncedSetSessionValue({ minP: Number(e.target.value) })}
                        />
                      </label>
                      <label className="panel-field">
                        <span className="panel-field__label">重复惩罚 <em>{repeatPenalty.toFixed(2)}</em></span>
                        <input
                          type="range" min={0.5} max={2} step={0.05}
                          value={repeatPenalty}
                          onChange={(e) => debouncedSetSessionValue({ repeatPenalty: Number(e.target.value) })}
                        />
                      </label>
                    </div>

                    {/* 加载参数与采样参数分开：窗口长度只有重新加载模型才会变。 */}
                    <div className="param-restart">
                      <div className="param-restart__head">
                        <span className="panel-field__label">上下文窗口 <em>{numCtx > 0 ? `${Math.round(numCtx / 1024)}K` : '模型默认'}</em></span>
                        <BaseButton type="button" className="btn btn--outline btn--sm" onClick={restartModel}>
                          重启当前模型
                        </BaseButton>
                      </div>
                      <span className="number-field">
                        <input
                          className="input input--sm" type="number" min={512} max={1048576} step={1024}
                          value={numCtx}
                          onChange={(e) => debouncedSetSessionValue({ numCtx: Number(e.target.value) })}
                          aria-label="上下文窗口 tokens"
                        />
                        <span className="number-field__unit">tokens</span>
                      </span>
                    </div>
                  </>
                ) : null}
              </div>
            </>
          ) : null}

          {!useGlobal ? (
            <div className="prompt-field">
              <div className="prompt-field__head">
                <span className="prompt-field__title">系统提示词</span>
                <RoleSelector
                  inline
                  currentRoleId={currentRoleId}
                  emptyLabel={systemPrompt.trim() ? '自定义' : '选择角色'}
                  onSelect={(prompt) => {
                    if (promptTimerRef.current) window.clearTimeout(promptTimerRef.current)
                    promptTimerRef.current = null
                    setPromptDraft(prompt)
                    void updateSessionConfig({ systemPrompt: prompt })
                  }}
                />
              </div>
              <textarea
                className="input prompt-textarea"
                rows={6}
                aria-label="本会话系统提示词"
                value={promptDraft}
                placeholder="例如：你是一名严谨的中文技术编辑，回答先给结论再给理由。"
                onChange={(e) => {
                  setPromptDraft(e.target.value)
                  commitSystemPrompt(e.target.value)
                }}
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

          {!useGlobal ? (
            <div className="session-config__actions">
              <BaseButton type="button" className="panel-link" onClick={applyToGlobal}>应用为全局默认</BaseButton>
              <BaseButton type="button" className="panel-link" onClick={followGlobal}>恢复跟随全局</BaseButton>
            </div>
          ) : null}
        </section>
      ) : null}

      {tab === 'files' ? (
        <>
          <section className="panel-section panel-section--engine">
            <div className="panel-title"><span>引擎状态</span></div>
            {engineSummary}
            {/* 加载细节：窗口与软上限只有引擎知道，这里补齐顶栏胶囊不放的信息。 */}
            {engineReady ? (
              <div className="rp-engine-facts">
                {engine.activeCtx && engine.activeCtx > 0 ? (
                  <span><em>运行窗口</em>{Math.round(engine.activeCtx / 1024)}K</span>
                ) : null}
                {engine.ctxLimit && engine.ctxLimit > 0 ? (
                  <span><em>对话软上限</em>{Math.round(engine.ctxLimit / 1024)}K</span>
                ) : null}
                {engine.backend ? <span><em>后端</em>{engine.backend}</span> : null}
              </div>
            ) : null}
            {engine.message ? <div className="inspector-message">{engine.message}</div> : null}
          </section>

          {/* 本会话体量：数字来自聊天/工具/附件三处已有状态，不再另开数据源。 */}
          <section className="panel-section panel-section--session">
            <div className="panel-title"><span>本会话</span></div>
            <div className="rp-session-facts">
              <span><em>消息</em>{messageCount} 条</span>
              <span><em>工具调用</em>{toolCount} 次</span>
              <span><em>附件</em>{attachments.length} 个</span>
            </div>
          </section>

          <section className="panel-section panel-section--attachments">
            <div className="panel-title">
              <span>附件与本地检索</span>
              {attachments.length > 0 ? <span className="panel-title__hint">{attachments.length} 个文件</span> : null}
              <Tooltip label="添加附件">
                <IconButton label="添加附件" onClick={() => void addFile()}>
                  <FileTextIcon size={12} />
                </IconButton>
              </Tooltip>
            </div>
            {attachments.length === 0 ? (
              <div className="panel-empty">尚未添加附件。</div>
            ) : (
              attachments.map((item) => (
                <div key={item.id} className="attachment-row">
                  <FileTextIcon size={12} />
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
              <BaseButton type="button" className="panel-link" onClick={openRagPreview}>
                {ragPreviewOpen ? '收起检索预览' : '预览检索命中'}
              </BaseButton>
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
                    <div className="panel-empty">尚无结果。</div>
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

          {/* 本地存储概览：模型目录与下载目录的可用空间，从下载中心迁移而来。 */}
          <section className="panel-section panel-section--storage">
            <div className="panel-title"><span>本地存储</span></div>
            {diskSpace ? (
              <>
                <div className="rp-storage-row">
                  <div className="rp-storage-row__main">
                    <strong>模型目录</strong>
                    <span className="truncate" title={diskSpace.modelsDir}>{diskSpace.modelsDir}</span>
                  </div>
                  {diskSpace.modelsFreeBytes != null ? <span className="rp-storage-row__free">{formatBytes(diskSpace.modelsFreeBytes)} 可用</span> : null}
                  <BaseButton type="button" className="panel-link" onClick={() => void ipc.openModelsDir().catch((error) => toast('error', `打开失败：${errorMessage(error)}`))}>
                    打开
                  </BaseButton>
                </div>
                <div className="rp-storage-row">
                  <div className="rp-storage-row__main">
                    <strong>下载目录</strong>
                    <span className="truncate" title={diskSpace.downloadsDir}>{diskSpace.downloadsDir}</span>
                  </div>
                  {diskSpace.downloadsFreeBytes != null ? <span className="rp-storage-row__free">{formatBytes(diskSpace.downloadsFreeBytes)} 可用</span> : null}
                  <BaseButton type="button" className="panel-link" onClick={() => void ipc.openLocalFile(diskSpace.downloadsDir).catch((error) => toast('error', `打开失败：${errorMessage(error)}`))}>
                    打开
                  </BaseButton>
                </div>
              </>
            ) : (
              <div className="panel-empty">正在读取磁盘信息…</div>
            )}
          </section>

          {/* 代码配色与设置页「外观 → 代码块配色」是同一个设置项，改哪里都同步 */}
          <section className="panel-section panel-section--code">
            <div className="panel-title">代码配色</div>
            <div className="code-dots" role="group" aria-label="代码块配色">
              {CODE_THEMES.map((item) => (
                <BaseButton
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
        </>
      ) : null}
      </div>
    </aside>
  )
}
