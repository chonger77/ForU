import { create } from 'zustand'
import { errorMessage, friendlyErrorMessage, ipc, startDownload } from '../lib/ipc'
import type {
  CatalogModel,
  DownloadEvent,
  DownloadRequest,
  EngineStatus,
  ExternalModels,
  ModelLaunchOverrides,
  ModelRecord,
  OnlineModel,
  ProviderConfig,
  ProviderServiceStatus,
  ServiceStatus,
  SwitchTarget,
} from '../lib/types'
import { downloadOriginUrl } from '../lib/utils'
import { useUiStore } from './ui'
import { useChatStore } from './chat'
import { useSettingsStore } from './settings'

/** 纯外部 API 外部服务的退避探测计数（无启动命令且未运行时，降低轮询频率）。 */
const passiveProbeSkip: Record<string, number> = {}
/**
 * 模型切换令牌：抢占式切换时递增。只有最后一次请求有权写入 busyId/引擎状态，
 * 被抢占的旧请求即使稍后返回也不得覆盖新目标，避免"点了 A 又点 B 结果停在 A"。
 */
let switchToken = 0
/**
 * 在线模型搜索：单调递增请求序号 + 防抖定时器。
 * Tauri invoke 不支持 AbortSignal，无法真正取消在途请求，故用序号保护：
 * 只有最后一次请求（seq === onlineSearchSeq）的结果允许写入，慢的旧响应被丢弃，
 * 避免覆盖新结果；防抖减少按键风暴对 HF/ModelScope 的冲击。
 */
let onlineSearchSeq = 0
let onlineSearchTimer: ReturnType<typeof setTimeout> | null = null
const ONLINE_SEARCH_DEBOUNCE_MS = 250
let serviceSyncTask: Promise<void> | null = null
let serviceSyncPending = false
/** taskId → 原始下载请求；用于取消/失败后的「重新下载」（.part 断点续传）。 */
const downloadRequestById = new Map<string, DownloadRequest>()
/** 用户手动移除的任务：后端可能仍在 active 列表里，轮询必须跳过，避免删掉又冒出来。 */
const removedTaskIds = new Set<string>()
/**
 * 同一文件只保留一个任务行：started 事件与 pollDownloads 重建可能给出不同 taskId，
 * 不归一就会出现「一个正常跑、一个停在 0%」的重复行。
 * - canonicalByFile: fileName → 该文件当前规范 taskId
 * - aliasToCanonical: 任何 taskId（含重建的幽灵 id）→ 规范 taskId
 */
const canonicalByFile = new Map<string, string>()
const aliasToCanonical = new Map<string, string>()
const TERMINAL_STATUSES = new Set<DownloadItem['status']>(['done', 'error', 'cancelled'])

/** 把任意来源的 taskId 归一到规范 taskId；fileName 用于首次登记。 */
function resolveTaskId(taskId: string, fileName: string, downloads: Record<string, DownloadItem>): string {
  const alias = aliasToCanonical.get(taskId)
  if (alias && downloads[alias]) return alias
  if (fileName) {
    let canonical = canonicalByFile.get(fileName)
    // 兜底：映射表缺失（如 started 丢失、状态恢复）时，直接从现有行按文件名找任务。
    // 这是防止「同一文件两行、一个 0%」的关键——不能只依赖模块级映射。
    // 终态行（已下载 / 已取消 / 已失败）同样复用：点「重新下载」应该在原来那一行里重跑，
    // 而不是列表底部再冒出一条同名的新行。
    if (!canonical || !downloads[canonical]) {
      const match = Object.entries(downloads).find(([, d]) => d.fileName === fileName)
      if (match) canonical = match[0]
    }
    if (canonical && downloads[canonical]) {
      aliasToCanonical.set(taskId, canonical)
      canonicalByFile.set(fileName, canonical)
      return canonical
    }
    canonicalByFile.set(fileName, taskId)
  }
  // 首次登记：本次 taskId 即规范。
  aliasToCanonical.set(taskId, taskId)
  return taskId
}

/** 轮询重建任务时没有 req 上下文，用文件名构造最小可重试请求。 */
function fallbackRequest(fileName: string): DownloadRequest {
  return { url: fileName, fileName }
}

/**
 * 从下载请求推导目标文件名。started 事件的 fileName 若因任何原因缺失（如
 * 后端字段序列化不匹配的旧版本），必须有兜底，否则 resolveTaskId 会跳过归一，
 * 建出「空白文件名 0%」的幽灵行。
 */
function fileNameFromRequest(req: DownloadRequest): string {
  const candidate = req.fileName || req.file || (() => {
    const url = req.url?.split('?')[0].split('#')[0].replace(/\/+$/, '')
    return url?.split('/').pop()
  })()
  return candidate ? decodeURIComponent(candidate) : ''
}

/**
 * 旧版本下载的模型没有把仓库名写进数据库；从本地保留的下载任务里补齐展示信息。
 * 只在内存层合并，不覆盖后端已持久化的来源，也不伪造没有任务的本地文件来源。
 */
function attachDownloadSources(models: ModelRecord[], downloads: Record<string, DownloadItem>): ModelRecord[] {
  const tasks = Object.values(downloads)
  if (tasks.length === 0) return models
  return models.map((model) => {
    if ((model.repo && model.originUrl) || model.source === 'ollama' || model.source === 'lmstudio') return model
    const task = tasks.find((item) => {
      if (item.modelId === model.id) return true
      const taskFile = (item.fileName || fileNameFromRequest(item.req)).toLowerCase()
      const modelFile = (model.path || model.name || '').split('/').pop()?.toLowerCase() || ''
      return !!taskFile && taskFile === modelFile
    })
    if (!task?.req.repo) return model
    return {
      ...model,
      repo: model.repo ?? task.req.repo,
      originUrl: model.originUrl ?? downloadOriginUrl(task.req),
      name: model.repo ? model.name : task.req.repo,
    }
  })
}

export interface DownloadItem {
  taskId: string
  fileName: string
  percent: number
  received: number
  total: number | null
  speedBps: number
  etaSecs: number | null
  status: 'starting' | 'downloading' | 'paused' | 'verifying' | 'done' | 'error' | 'cancelled'
  message?: string
  /** 已下载完成的模型 id，来自 done 事件；用于 UI 展示「已下载」且不重复下载。 */
  modelId?: string
  /** 原始下载请求；取消/失败后用于「重新下载」（后端按 .part 断点续传）。 */
  req: DownloadRequest
  /**
   * 进程重启后从本地快照恢复的任务：后端内存任务表已清空，ipc.resumeDownload 无效，
   * 必须用 req 重新 download_start（后端读磁盘 .part/.seg 断点续传）。
   */
  recovered?: boolean
  /**
   * 轮询重建任务时拿不到原始请求，fallback 的 req（url=文件名）不可用。
   * 这类任务禁止「重试」，否则会把文件名当 URL 请求必然失败。
   */
  reqReliable?: boolean
  /** 正在清理未完成文件：行保持可见直到 purge 完成，失败可重试。 */
  removing?: boolean
}

/** 下载任务本地持久化 key。仅记录元数据，真实字节在后端 models 目录的 .part/.seg。 */
const DOWNLOADS_PERSIST_KEY = 'foru.downloads.v1'
const TERMINAL_PERSIST_MAX = 12 // 最多保留的终态任务数，避免快照无限膨胀

/** 把任务列表压缩为可持久化结构（剔除瞬时字段）。 */
function serializeDownloads(downloads: Record<string, DownloadItem>): string {
  const items = Object.values(downloads).map((d) => ({
    taskId: d.taskId,
    fileName: d.fileName,
    percent: d.percent,
    received: d.received,
    total: d.total,
    // 未完成的活跃/暂停任务保留，重启后恢复为可续传；终态也保留少量供查看。
    status: d.status,
    req: d.req,
    ...(d.modelId ? { modelId: d.modelId } : {}),
  }))
  // 活跃任务优先，终态任务只留最近 N 条。
  const active = items.filter((d) => !TERMINAL_STATUSES.has(d.status as DownloadItem['status']))
  const terminal = items.filter((d) => TERMINAL_STATUSES.has(d.status as DownloadItem['status'])).slice(-TERMINAL_PERSIST_MAX)
  return JSON.stringify([...active, ...terminal])
}

/** 从本地快照恢复任务；活跃任务一律降级为「已暂停·可续传」。 */
function loadPersistedDownloads(): Record<string, DownloadItem> {
  try {
    const raw = localStorage.getItem(DOWNLOADS_PERSIST_KEY)
    if (!raw) return {}
    const parsed = JSON.parse(raw) as Array<Partial<DownloadItem> & { taskId: string; fileName: string; req: DownloadRequest }>
    if (!Array.isArray(parsed)) return {}
    const out: Record<string, DownloadItem> = {}
    for (const p of parsed) {
      if (!p.taskId || !p.req) continue
      const wasTerminal = TERMINAL_STATUSES.has(p.status as DownloadItem['status'])
      out[p.taskId] = {
        taskId: p.taskId,
        fileName: p.fileName || fileNameFromRequest(p.req),
        percent: wasTerminal ? (p.percent ?? 100) : (p.percent ?? 0),
        received: p.received ?? 0,
        total: p.total ?? null,
        speedBps: 0,
        etaSecs: null,
        status: wasTerminal ? (p.status as DownloadItem['status']) : 'paused',
        req: p.req,
        ...(p.modelId ? { modelId: p.modelId } : {}),
        ...(!wasTerminal ? { recovered: true, message: '已恢复 · 点击继续从断点续传' } : {}),
      }
      // 恢复活跃任务时登记归一映射，防止再次出现重复行。
      if (!wasTerminal) {
        aliasToCanonical.set(p.taskId, p.taskId)
        if (p.fileName || p.fileName === '') canonicalByFile.set(p.fileName, p.taskId)
        downloadRequestById.set(p.taskId, p.req)
      }
    }
    return out
  } catch {
    return {}
  }
}

/** 把下载完成的文件名映射为已下载模型 id，跨组件共享的「已下载」判定依据。 */
export function isDownloadedFileName(
  fileName: string | null | undefined,
  downloads: Record<string, DownloadItem>,
  local: ModelRecord[],
): boolean {
  if (!fileName) return false
  const base = fileName.split('/').pop()?.toLowerCase()
  if (!base) return false
  // 本地模型库按名称/路径匹配（含扫描到的旧模型）。
  if (local.some((m) => {
    const name = (m.name ?? '').toLowerCase()
    const path = (m.path ?? '').toLowerCase()
    return name === base || name.includes(base) || path.endsWith('/' + base) || path === base
  })) return true
  // 本次会话内刚完成的下载（done 状态）。
  return Object.values(downloads).some(
    (d) => d.status === 'done' && d.fileName.toLowerCase() === base,
  )
}

const idleEngine: EngineStatus = {
  state: 'idle',
  phase: 'notStarted',
  backend: null,
  modelId: null,
  modelName: null,
  message: null,
  capabilities: {
    tools: false, vision: false, abort: false,
    streaming: true, reasoning: false, audio: false, toolsExec: true,
  },
  retries: 0,
}

interface ModelsState {
  local: ModelRecord[]
  external: ExternalModels | null
  /** 外部服务模型列表读取失败的错误：保留旧数据，不让列表悄悄清空。 */
  externalError: string | null
  catalog: CatalogModel[]
  recommendedId: string | null
  usableGb: number
  engine: EngineStatus
  activeId: string | null
  busyId: string | null
  /** 引擎停止进行中：所有停止入口据此禁用，避免双击重复发 IPC。 */
  engineBusy: boolean
  loading: boolean
  /** 外部服务状态：用于在对话主界面直观展示"当前用的是哪个服务"。 */
  services: { ollama: ServiceStatus | null; lmstudio: ServiceStatus | null }
  serviceBusy: 'ollama' | 'lmstudio' | null
  /** 外部服务注册中心（内置预设 + 自定义）。 */
  providers: ProviderConfig[]
  providerBusy: string | null
  providerModelsById: Record<string, ModelRecord[]>
  providerStatusById: Record<string, ProviderServiceStatus | null>
  loadProviders: () => Promise<void>
  /** 对运行中的外部服务静默拉取模型（不弹 toast）。 */
  autoPullRunningModels: (providers?: ProviderConfig[], statuses?: Record<string, ProviderServiceStatus | null>) => Promise<void>
  /** 统一同步所有服务状态（轮询/聚焦时调用）。 */
  syncAllServices: (thorough?: boolean) => Promise<void>
  saveProvider: (config: ProviderConfig) => Promise<boolean>
  deleteProvider: (id: string) => Promise<boolean>
  pullProviderModels: (config: ProviderConfig) => Promise<ModelRecord[]>
  refreshProviderStatus: (config: ProviderConfig) => Promise<void>
  providerStart: (config: ProviderConfig) => Promise<void>
  providerStop: (config: ProviderConfig) => Promise<void>
  switchToProviderModel: (config: ProviderConfig, model: ModelRecord, forceReload?: boolean) => Promise<void>
  /** 统一停止引擎：停止推理子进程并卸载模型内存。 */
  stopEngine: () => Promise<void>
  /** 一键关停：停止引擎 + 所有正在运行的服务（含内置与自定义）。 */
  stopAll: () => Promise<void>
  refreshServices: () => Promise<void>
  startService: (kind: 'ollama' | 'lmstudio') => Promise<void>
  stopService: (kind: 'ollama' | 'lmstudio') => Promise<void>
  downloads: Record<string, DownloadItem>
  online: OnlineModel[]
  onlineLoading: boolean
  /** 「加载更多」专用加载态：与整页搜索的 onlineLoading 分离，避免列表闪骨架。 */
  onlineLoadingMore: boolean
  onlineSource: 'hf' | 'modelscope' | 'both'
  onlineQuery: string
  onlineError: string | null
  /** 已加载到的页码（从 1 起）。新搜索会重置为 1。 */
  onlinePage: number
  /** 上一页是否拿满了：false 时隐藏「加载更多」。 */
  onlineHasMore: boolean
  /** page=1 替换结果；page>1 追加并按 id 去重。 */
  searchOnline: (query: string, source?: 'hf' | 'modelscope' | 'both', page?: number) => Promise<void>
  setOnlineSource: (source: 'hf' | 'modelscope' | 'both') => void
  refreshLocal: () => Promise<void>
  /** 同步磁盘目录到库后再刷新（下载完成后调用，确保新目录被识别）。 */
  syncAndRefreshLocal: () => Promise<boolean>
  refreshExternal: () => Promise<void>
  /** 加载模型目录；autoRecommend=false 时不计算/展示推荐模型。 */
  loadCatalog: (autoRecommend?: boolean) => Promise<void>
  setEngine: (engine: EngineStatus) => void
  /** 主动探测细分状态（安装/启动/连接/模型），用于刷新入口。 */
  diagnosePhase: () => Promise<void>
  /** 加载模型；ctxOverride 仅对 GGUF（内置 llama.cpp）生效，null = 自动档位；
   *  launch 是本次/该模型专用的加载参数，仅作用于此模型，不污染其它模型。 */
  switchTo: (model: ModelRecord, forceReload?: boolean, ctxOverride?: number | null, launch?: ModelLaunchOverrides | null) => Promise<void>
  startDownload: (req: DownloadRequest) => Promise<void>
  /** 轮询后端实时进度，兜底 Channel 事件丢失导致的进度卡 0。 */
  pollDownloads: () => Promise<void>
  cancelDownload: (taskId: string) => Promise<void>
  pauseDownload: (taskId: string) => Promise<void>
  resumeDownload: (taskId: string) => Promise<void>
  /** 启动时自动续传上次未完成的下载（设置里可关闭）。 */
  autoResumeDownloads: () => Promise<void>
  /** 从下载列表移除任务（仅 UI 记录；活动任务会先取消后端下载）。 */
  removeDownload: (taskId: string) => Promise<void>
  scan: () => Promise<void>
  removeModel: (model: ModelRecord) => Promise<void>
}

function toTarget(model: ModelRecord): SwitchTarget {
  if (model.source === 'ollama') {
    return { modelId: model.id, source: 'ollama' }
  }
  if (model.source === 'lmstudio') {
    return { modelId: model.id, source: 'lmstudio' }
  }
  return {
    modelId: model.id,
    source: 'local',
    path: model.path,
    format: model.format,
    sizeBytes: model.sizeBytes,
    paramsB: model.paramsB,
    repo: model.repo ?? null,
  }
}

export const useModelsStore = create<ModelsState>((set, get) => ({
  local: [],
  external: null,
  externalError: null,
  catalog: [],
  recommendedId: null,
  usableGb: 0,
  engine: idleEngine,
  activeId: null,
  busyId: null,
  engineBusy: false,
  loading: false,
  services: { ollama: null, lmstudio: null },
  serviceBusy: null,
  providers: [],
  providerBusy: null,
  providerModelsById: {},
  providerStatusById: {},
  downloads: loadPersistedDownloads(),
  online: [],
  onlineLoading: false,
  onlineLoadingMore: false,
  onlineSource: 'both',
  onlineQuery: '',
  onlinePage: 1,
  onlineHasMore: false,
  onlineError: null,

  loadProviders: async () => {
    try {
      const providers = await ipc.providerList()
      set({ providers })
      // 并行探测每个外部服务的运行状态，用于列表中的启停按钮。
      const statuses: Record<string, ProviderServiceStatus | null> = {}
      await Promise.all(
        providers.map(async (p) => {
          try {
            statuses[p.id] = await ipc.providerServiceStatus(p)
          } catch {
            statuses[p.id] = get().providerStatusById[p.id] ?? null
          }
        }),
      )
      set({ providerStatusById: statuses })
      // 对已在运行的服务，自动拉取其模型列表——用户无需手动点「一键拉取」。
      await get().autoPullRunningModels(providers, statuses)
    } catch (error) {
      useUiStore.getState().toast('error', `读取外部服务失败：${errorMessage(error)}`)
    }
  },

  /** 对运行中的外部服务静默拉取模型（不弹 toast），用于启动后与轮询时自动填充列表。 */
  autoPullRunningModels: async (
    providers?: ProviderConfig[],
    statuses?: Record<string, ProviderServiceStatus | null>,
  ) => {
    const list = providers ?? get().providers
    const statusMap = statuses ?? get().providerStatusById
    const currentModels = get().providerModelsById
    // 有已保存凭据的外部服务不参与自动拉取：provider_models 需要读取真实 Key，
    // 自动路径会触发 Keychain 授权弹窗。用户主动点击「拉取模型」时再读取。
    const running = list.filter((p) => statusMap[p.id]?.running && !p.hasSecret)
    if (running.length === 0) return
    const results = await Promise.all(
      running.map(async (p) => {
        // 已有模型则跳过重复拉取；空列表会在服务刚启动时重新拉取。
        if ((currentModels[p.id]?.length ?? 0) > 0) return null
        try {
          const models = await ipc.providerModels(p)
          return { id: p.id, models }
        } catch {
          return null
        }
      }),
    )
    const updates: Record<string, ModelRecord[]> = {}
    for (const item of results) {
      if (item) updates[item.id] = item.models
    }
    if (Object.keys(updates).length > 0) {
      set((state) => ({ providerModelsById: { ...state.providerModelsById, ...updates } }))
      // 标记已拉取模型，供顶栏/输入框展示"可加载"状态。
      set((state) => {
        const next = { ...state.providerStatusById }
        for (const id of Object.keys(updates)) {
          if (next[id]) next[id] = { ...next[id]!, modelsLoaded: true }
        }
        return { providerStatusById: next }
      })
    }
  },

  /** 统一同步所有服务状态（供定时轮询与窗口聚焦时调用）：刷新外部服务状态 + 内置服务状态 + 自动拉取模型。 */
  syncAllServices: async (thorough = false) => {
    if (serviceSyncTask) {
      if (thorough) serviceSyncPending = true
      return serviceSyncTask
    }

    serviceSyncTask = (async () => {
      const providers = get().providers
      const prevStatuses = get().providerStatusById
      const prevServices = get().services
      const statuses: Record<string, ProviderServiceStatus | null> = {}
      await Promise.all(
        providers.map(async (p) => {
          // 按需探测：无启动命令且从未运行过的纯外部 API 外部服务，无需每次轮询都发请求；
          // 退避到每 4 轮探测一次。窗口聚焦（thorough）或已运行时仍每次探测，保证外部启动能被感知。
          const prev = prevStatuses[p.id]
          const passive = !p.startCmd?.trim() && !prev?.running
          if (passive && !thorough) {
            const n = (passiveProbeSkip[p.id] ?? 0) + 1
            passiveProbeSkip[p.id] = n
            if (n % 4 !== 0) {
              statuses[p.id] = prev ?? null
              return
            }
          } else {
            passiveProbeSkip[p.id] = 0
          }
          try {
            statuses[p.id] = await ipc.providerServiceStatus(p)
          } catch {
            statuses[p.id] = prev ?? null
          }
        }),
      )
      const [ollama, lmstudio] = await Promise.all([
        ipc.serviceStatus('ollama').catch(() => prevServices.ollama),
        ipc.serviceStatus('lmstudio').catch(() => prevServices.lmstudio),
      ])
      set({ providerStatusById: statuses, services: { ollama, lmstudio } })
      await get().autoPullRunningModels(providers, statuses)
    })()

    try {
      await serviceSyncTask
    } finally {
      serviceSyncTask = null
      if (serviceSyncPending) {
        serviceSyncPending = false
        void get().syncAllServices(true)
      }
    }
  },

  saveProvider: async (config) => {
    try {
      const providers = await ipc.providerSave(config)
      set({ providers })
      await get().syncAllServices(true)
      useUiStore.getState().toast('success', `已保存外部服务「${config.name}」`)
      return true
    } catch (error) {
      // P3.1-D：provider 密钥写入走 Keychain，拒绝授权时给出准确提示。
      useUiStore.getState().toast('error', friendlyErrorMessage(error, '保存失败：'))
      return false
    }
  },

  deleteProvider: async (id) => {
    try {
      const providers = await ipc.providerDelete(id)
      set((state) => {
        const providerModelsById = { ...state.providerModelsById }
        const providerStatusById = { ...state.providerStatusById }
        delete providerModelsById[id]
        delete providerStatusById[id]
        return { providers, providerModelsById, providerStatusById }
      })
      await get().syncAllServices(true)
      useUiStore.getState().toast('success', '已删除外部服务配置')
      return true
    } catch (error) {
      useUiStore.getState().toast('error', friendlyErrorMessage(error, '删除失败：'))
      return false
    }
  },

  pullProviderModels: async (config) => {
    set({ providerBusy: config.id })
    try {
      const models = await ipc.providerModels(config)
      set((state) => ({
        providerModelsById: { ...state.providerModelsById, [config.id]: models },
      }))
      if (models.length === 0) {
        useUiStore.getState().toast('info', `「${config.name}」未发现已部署的模型`)
      } else {
        useUiStore.getState().toast('success', `已拉取 ${models.length} 个模型`)
      }
      return models
    } catch (error) {
      useUiStore.getState().toast('error', `拉取失败：${errorMessage(error)}`)
      return []
    } finally {
      set({ providerBusy: null })
    }
  },

  refreshProviderStatus: async (config) => {
    try {
      const st = await ipc.providerServiceStatus(config)
      set((state) => ({ providerStatusById: { ...state.providerStatusById, [config.id]: st } }))
    } catch {
      set((state) => ({ providerStatusById: { ...state.providerStatusById, [config.id]: state.providerStatusById[config.id] ?? null } }))
    }
  },

  providerStart: async (config) => {
    set({ providerBusy: config.id })
    try {
      const st = await ipc.providerServiceStart(config)
      set((state) => ({ providerStatusById: { ...state.providerStatusById, [config.id]: st } }))
      useUiStore.getState().toast('success', `「${config.name}」服务已启动`)
      await get().pullProviderModels(config)
      await get().syncAllServices(true)
    } catch (error) {
      useUiStore.getState().toast('error', `启动失败：${errorMessage(error)}`)
    } finally {
      set({ providerBusy: null })
    }
  },

  providerStop: async (config) => {
    set({ providerBusy: config.id })
    try {
      const st = await ipc.providerServiceStop(config)
      set((state) => ({ providerStatusById: { ...state.providerStatusById, [config.id]: st } }))
      // 统一刷新内置服务、provider 与引擎状态，避免三处界面使用不同快照。
      await get().syncAllServices(true)
      useUiStore.getState().toast('info', `「${config.name}」已卸载驻留模型并停止外部服务`)
      const engine = await ipc.engineStatus().catch(() => null)
      if (engine) set({ engine, activeId: engine.modelId })
    } catch (error) {
      useUiStore.getState().toast('error', `停止失败：${errorMessage(error)}`)
    } finally {
      set({ providerBusy: null })
    }
  },

  switchToProviderModel: async (config, model, forceReload = false) => {
    // 与 switchTo 一致：抢占式切换 + token 保护 + 即时反馈。
    const token = ++switchToken
    set({ busyId: model.id })
    // 加载过程由对话区的进度条卡片呈现，不再用 toast（避免与进度条叠压）。
    try {
      const baseId = model.id.includes(':') ? model.id.split(':').slice(1).join(':') : model.id
      const target: SwitchTarget = {
        modelId: model.id,
        source: `provider:${config.id}`,
        path: null,
        format: model.format,
        sizeBytes: model.sizeBytes,
        paramsB: model.paramsB,
        provider: {
          baseUrl: config.baseUrl,
          apiKey: config.apiKey || null,
          protocol: config.protocol,
          label: config.name,
          healthPath: config.healthPath || null,
        },
        forceReload,
      }
      const status = await ipc.engineSwitch(target)
      if (token !== switchToken) return // 已被后续点击抢占
      set({ engine: status, activeId: model.id })
      // 切换成功后清掉上一次服务连接失败留下的错误横幅，避免误以为新模型也失败了。
      useChatStore.getState().clearError()
      const currentId = useChatStore.getState().currentId
      if (currentId) {
        void ipc.sessionSetModel(currentId, model.id).catch(() => undefined)
      }
      useUiStore.getState().toast('success', `已加载 ${baseId}`)
    } catch (error) {
      if (token !== switchToken) return
      useUiStore.getState().toast('error', errorMessage(error))
    } finally {
      if (token === switchToken) set({ busyId: null })
    }
  },

  stopEngine: async () => {
    if (get().engineBusy) return
    set({ engineBusy: true })
    // 使进行中的切换失效：用户主动停止后，在途的 switch 返回不得再写回 ready，
    // 否则界面会错误地重新显示「已加载」，与「已停止」相矛盾。
    switchToken += 1
    try {
      await ipc.engineStop()
      const engine = await ipc.engineStatus().catch(() => null)
      if (engine) set({ engine, activeId: engine.modelId ?? null, busyId: null })
      await get().syncAllServices(true)
      // 引擎状态里带「卸载失败」提示时不能再报成功：权重其实还占着内存，
      // 一句「已释放模型」会让用户以为内存已经还回去了。
      // 只认 phase=stopped 的消息：其它阶段的 message 是加载进度/报错文案，
      // 残留下来会被误报成停止失败。
      const note = engine?.phase === 'stopped' ? engine?.message?.trim() : ''
      if (note) {
        useUiStore.getState().toast('error', note)
      } else {
        useUiStore.getState().toast('info', '已停止引擎并释放模型')
      }
    } catch (error) {
      useUiStore.getState().toast('error', `停止失败：${errorMessage(error)}`)
    } finally {
      set({ engineBusy: false })
    }
  },

  refreshServices: async () => {
    const [ollama, lmstudio] = await Promise.all([
      ipc.serviceStatus('ollama').catch(() => null),
      ipc.serviceStatus('lmstudio').catch(() => null),
    ])
    set({ services: { ollama, lmstudio } })
  },

  startService: async (kind) => {
    if (get().serviceBusy) return
    set({ serviceBusy: kind })
    try {
      const st = await ipc.serviceStart(kind)
      set((state) => ({ services: { ...state.services, [kind]: st } }))
      // 服务起来后同步刷新外部模型列表与 provider 状态，主界面立刻能看到新模型。
      await Promise.all([get().refreshExternal(), get().syncAllServices(true)])
      useUiStore.getState().toast('success', `${kind === 'ollama' ? 'Ollama' : 'LM Studio'} 服务已启动`)
    } catch (error) {
      useUiStore.getState().toast('error', `启动失败：${errorMessage(error)}`)
    } finally {
      set({ serviceBusy: null })
    }
  },

  stopAll: async () => {
    await get().syncAllServices(true).catch(() => undefined)
    const { services, providers, providerStatusById } = get()
    const failed: string[] = []

    // 使进行中的切换失效，避免一键关停后其它 switch 结果写回「已加载」。
    switchToken += 1
    // 1) 停止内置引擎并回收所有残留模型进程。
    // 必须用 engineStopAll 而非 engineStop：后者只停当前槽位，watchdog 重建 /
    // 多实例遗留的进程会继续占着几 GB 统一内存，表现为「关停了但内存没释放」。
    let reaped = 0
    let engineFailed = false
    try {
      reaped = await ipc.engineStopAll()
    } catch (error) {
      engineFailed = true
      failed.push(`引擎：${errorMessage(error)}`)
    }
    // 引擎状态里的「卸载失败」提示也要汇总：权重还占着内存，一键关停不能
    // 报「全部成功」就完事。只认 phase=stopped 的消息（其它阶段是加载文案），
    // 且引擎步骤本身已经失败时不重复报——那次的错误信息已经写进去了。
    if (!engineFailed) {
      const stoppedEngine = await ipc.engineStatus().catch(() => null)
      if (stoppedEngine?.phase === 'stopped' && stoppedEngine.message?.trim()) {
        failed.push(stoppedEngine.message.trim())
      }
    }

    // 2) 停所有正在运行的内置服务（ollama / lmstudio）。
    for (const kind of ['ollama', 'lmstudio'] as const) {
      if (!services[kind]?.running) continue
      try {
        const st = await ipc.serviceStop(kind)
        set((state) => ({ services: { ...state.services, [kind]: st } }))
        // 驻留模型卸载失败：服务停了但权重还占着内存，必须汇总给用户。
        if (st.message?.trim()) failed.push(st.message.trim())
      } catch (error) {
        failed.push(`${kind}：${errorMessage(error)}`)
      }
    }

    // 3) 停所有正在运行的自定义 provider 服务。
    for (const config of providers) {
      if (config.id === 'ollama' || config.id === 'lmstudio') continue
      if (!providerStatusById[config.id]?.running) continue
      try {
        const st = await ipc.providerServiceStop(config)
        set((state) => ({ providerStatusById: { ...state.providerStatusById, [config.id]: st } }))
        if (/卸载失败/.test(st.message ?? '')) failed.push(`${config.name}：${st.message}`)
      } catch (error) {
        failed.push(`${config.name}：${errorMessage(error)}`)
      }
    }

    // 4) 统一刷新：引擎状态、服务状态、外部模型列表，清空旧的活动模型。
    await get().syncAllServices(true).catch(() => undefined)
    await get().refreshExternal().catch(() => undefined)
    const engine = await ipc.engineStatus().catch(() => null)
    set({ activeId: engine?.modelId ?? null, engine: engine ?? get().engine, busyId: null })

    if (failed.length > 0) {
      useUiStore.getState().toast('error', `部分停止失败：${failed.join('；')}`)
    } else {
      useUiStore.getState().toast(
        'info',
        reaped > 0
          ? `已停止模型与所有运行中的服务，并回收 ${reaped} 个残留进程`
          : '已停止模型与所有运行中的服务',
      )
    }
  },

  stopService: async (kind) => {
    if (get().serviceBusy) return
    set({ serviceBusy: kind })
    try {
      const st = await ipc.serviceStop(kind)
      set((state) => ({ services: { ...state.services, [kind]: st } }))
      // 停止外部服务已主动卸载驻留模型，同步刷新状态与内置引擎显示。
      await Promise.all([get().refreshExternal(), get().syncAllServices(true)])
      const engine = await ipc.engineStatus().catch(() => null)
      // 清空 activeId，否则模型菜单里旧模型仍被勾选、输入框仍显示已卸载的模型名。
      if (engine) set({ engine, activeId: engine.modelId ?? null })
      useUiStore.getState().toast('info', `已停止 ${kind === 'ollama' ? 'Ollama' : 'LM Studio'}，驻留模型已卸载`)
    } catch (error) {
      useUiStore.getState().toast('error', `停止失败：${errorMessage(error)}`)
    } finally {
      set({ serviceBusy: null })
    }
  },

  searchOnline: async (query, source, page) => {
    const trimmed = query.trim()
    const targetPage = Math.max(1, page ?? 1)
    // 每次调用都递增序号并使在途请求失效；清掉上一个防抖定时器。
    if (onlineSearchTimer !== null) {
      clearTimeout(onlineSearchTimer)
      onlineSearchTimer = null
    }
    const seq = ++onlineSearchSeq
    if (!trimmed) {
      set({ online: [], onlineQuery: '', onlineLoading: false, onlineError: null, onlinePage: 1, onlineHasMore: false })
      return
    }
    const effectiveSource = source ?? get().onlineSource
    // 「加载更多」：不进防抖，追加到现有结果并按 id 去重；整页搜索仍走防抖替换。
    if (targetPage > 1) {
      set({ onlineLoadingMore: true, onlineError: null })
      try {
        const results = await ipc.catalogSearch(trimmed, effectiveSource, targetPage)
        if (seq !== onlineSearchSeq) return
        set((state) => {
          const seen = new Set(state.online.map((item) => item.id))
          const merged = [...state.online, ...results.filter((item) => !seen.has(item.id))]
          return {
            online: merged,
            onlinePage: targetPage,
            // 单源每页 24 条：拿不满一页说明到底了。
            onlineHasMore: results.length >= 24,
          }
        })
      } catch (error) {
        if (seq === onlineSearchSeq) set({ onlineError: errorMessage(error) })
      } finally {
        if (seq === onlineSearchSeq) set({ onlineLoadingMore: false })
      }
      return
    }
    // 即时反馈：输入即进入加载态并展示当前查询，真正请求延迟到防抖后。
    set({
      onlineLoading: true,
      onlineQuery: trimmed,
      onlineSource: effectiveSource,
      onlineError: null,
      onlinePage: 1,
      onlineHasMore: false,
    })
    // 用普通 setTimeout（而非 await Promise）发起请求：被下一次调用 clearTimeout
    // 时不会留下永远 pending 的 promise。真正请求只在防抖窗口存活后执行。
    onlineSearchTimer = setTimeout(() => {
      onlineSearchTimer = null
      if (seq !== onlineSearchSeq) return
      void (async () => {
        try {
          const results = await ipc.catalogSearch(trimmed, effectiveSource, 1)
          // 只接受最后一次请求的结果：慢的旧响应不得覆盖新结果。
          if (seq !== onlineSearchSeq) return
          set({
            online: results,
            onlineHasMore: results.length >= 24,
            onlineError: results.length === 0 ? '没有找到匹配的模型，试试其它关键词或切换来源。' : null,
          })
        } catch (error) {
          if (seq !== onlineSearchSeq) return
          const message = errorMessage(error)
          // 搜索失败只走内联错误区：这里再弹 toast 会与页面内的错误提示双报。
          set({ online: [], onlineError: message })
        } finally {
          if (seq === onlineSearchSeq) set({ onlineLoading: false })
        }
      })()
    }, ONLINE_SEARCH_DEBOUNCE_MS)
  },

  setOnlineSource: (source) => {
    set({ onlineSource: source })
    // 同步写入全局设置，下次打开保持一致。
    void useSettingsStore.getState().save({ catalogSource: source })
  },

  refreshLocal: async () => {
    try {
      const models = await ipc.models()
      set({ local: attachDownloadSources(models, get().downloads) })
    } catch (error) {
      useUiStore.getState().toast('error', `读取模型库失败：${errorMessage(error)}`)
    }
  },

  syncAndRefreshLocal: async () => {
    try {
      // 先让后端扫描 models_dir，把新下载/新落盘的目录同步到库，再读列表。
      const models = await ipc.scanModels()
      set({ local: attachDownloadSources(models, get().downloads) })
      return true
    } catch (error) {
      useUiStore.getState().toast('error', `同步模型库失败：${errorMessage(error)}`)
      // 扫描失败也尝试读取现有库，避免列表空白。
      void get().refreshLocal()
      return false
    }
  },

  refreshExternal: async () => {
    try {
      const external = await ipc.externalModels()
      set({ external, externalError: null })
    } catch (error) {
      // 刷新失败保留旧数据，不悄悄清空已暂存列表；错误通过 externalError 暴露给界面。
      set({ externalError: errorMessage(error) })
      console.warn('external models unavailable', error)
    }
  },

  loadCatalog: async (autoRecommend) => {
    try {
      const enabled = autoRecommend ?? useSettingsStore.getState().settings.autoRecommend
      const [catalog, recommendation] = await Promise.all([
        ipc.catalog(),
        enabled ? ipc.recommend() : Promise.resolve(null),
      ])
      // 关闭「启动时推荐模型」后不再展示推荐标记；目录本身始终加载。
      set({
        catalog,
        recommendedId: enabled ? (recommendation?.recommended?.id ?? null) : null,
        usableGb: recommendation?.usableGb ?? get().usableGb,
      })
    } catch (error) {
      useUiStore.getState().toast('error', `加载模型目录失败：${errorMessage(error)}`)
    }
  },

  setEngine: (engine) => {
    // 只有真正加载中/就绪才算「已选中」。error / idle / stopped 状态下即使
    // engine.modelId 残留（旧后端事件、切换失败），也不能据此勾选模型，否则
    // 弹窗里会显示勾但点击被「已 ready 则跳过」吞掉，看起来像无法选择。
    const active = engine.state === 'ready' || engine.state === 'loading'
      ? (engine.modelId ?? null)
      : null
    set({ engine, activeId: active })
  },

  diagnosePhase: async () => {
    try {
      await ipc.engineDiagnosePhase()
      const engine = await ipc.engineStatus().catch(() => null)
      if (engine) set({ engine, activeId: engine.modelId })
      await get().syncAllServices(true)
    } catch (error) {
      useUiStore.getState().toast('error', `诊断服务状态失败：${errorMessage(error)}`)
    }
  },

  switchTo: async (model, forceReload = false, ctxOverride = null, launch = null) => {
    // 抢占式切换：旧的加载不必等它结束，直接发起新目标。后端 engineSwitch 内部
    // 会先 stop 再加载，并保证 generation 单调递增，旧加载结果不会覆盖新目标。
    // 用 token 保证「只有最后一次点击」能改写 busyId/状态，避免旧请求 finally
    // 把新请求的 busyId 误清成 null（否则按钮过早恢复、可重复点击）。
    const token = ++switchToken
    set({ busyId: model.id })
    // 加载过程由对话区的进度条卡片呈现，不再用 toast（避免与进度条叠压）。
    try {
      const status = await ipc.engineSwitch({
        ...toTarget(model),
        forceReload,
        ctxOverride: ctxOverride ?? null,
        launch: launch ?? null,
      })
      if (token !== switchToken) return // 已被后续点击抢占，丢弃这次结果
      set({ engine: status, activeId: model.id })
      // 切换成功后清掉上一次服务连接失败留下的错误横幅，避免误以为新模型也失败了。
      useChatStore.getState().clearError()
      // 把当前会话绑定到新模型：同时写会话模型字段与会话级配置偏好，保持一致。
      const chat = useChatStore.getState()
      const currentId = chat.currentId
      if (currentId) {
        void ipc.sessionSetModel(currentId, model.id).catch(() => undefined)
        void chat.updateSessionConfig({ modelId: model.id }).catch(() => undefined)
      }
      useUiStore.getState().toast('success', `已加载 ${model.name}`)
    } catch (error) {
      if (token !== switchToken) return // 被抢占的旧请求失败属预期，不提示
      // 切换失败：后端已清掉 active_target，这里同步清掉本模型「已选中」状态，
      // 否则弹窗里仍打勾、且 ready 守卫会吞掉再次点击，表现为「停掉后再也点不动」。
      set((state) => ({
        engine: { ...state.engine, state: 'error', modelId: null, modelName: null },
        activeId: null,
      }))
      useUiStore.getState().toast('error', errorMessage(error))
    } finally {
      if (token === switchToken) set({ busyId: null })
    }
  },

  startDownload: async (req) => {
    let rawTaskId = ''
    try {
      await startDownload(req, (event: DownloadEvent) => {
        set((state) => {
          const downloads = { ...state.downloads }
          if (event.event === 'starting' || event.event === 'started') {
            rawTaskId = event.data.taskId
            // fileName 兜底：事件字段缺失时从原始 req 推导，确保按文件名归一。
            const eventFileName = event.data.fileName || fileNameFromRequest(req)
            // 同一文件归一到唯一规范任务：避免「一个正常跑、一个停在 0%」的重复行。
            const id = resolveTaskId(rawTaskId, eventFileName, downloads)
            downloadRequestById.set(rawTaskId, req)
            downloadRequestById.set(id, req)
            const existing = downloads[id]
            const total = event.event === 'started' ? event.data.total : null
            // 只有「重新下载」（已完成的任务）才真的从头开始；已取消 / 失败的任务
            // 是续传，进度必须保留——否则用户会看到进度被清零，误以为又要重下几 GB。
            const redownload = existing?.status === 'done'
            const wasTerminal = existing ? TERMINAL_STATUSES.has(existing.status) : false
            // starting 在进入下载队列时立即到达；started 是真正开始（携带总体积）。
            const status = event.event === 'starting'
              ? 'starting'
              : existing && !wasTerminal && existing.status !== 'starting'
                ? existing.status
                : 'downloading'
            downloads[id] = {
              taskId: id,
              fileName: eventFileName || existing?.fileName || '',
              percent: redownload ? 0 : existing ? existing.percent : 0,
              received: redownload ? 0 : existing ? existing.received : 0,
              total: total ?? (redownload ? null : existing?.total ?? null),
              speedBps: 0,
              etaSecs: null,
              status,
              req: existing?.req ?? req,
              ...(!redownload && existing?.modelId ? { modelId: existing.modelId } : {}),
              ...(!redownload && wasTerminal ? { message: '正在续传…' } : {}),
            }
          } else {
            // 非 started 事件不带 fileName：用后端真实 id 经别名表解析到规范行。
            const id = aliasToCanonical.get(rawTaskId) ?? rawTaskId
            if (id && downloads[id]) {
              const item = { ...downloads[id] }
              if (event.event === 'progress') {
                item.percent = event.data.percent
                item.received = event.data.received
                item.total = event.data.total
                item.speedBps = event.data.speedBps
                item.etaSecs = event.data.etaSecs
                item.status = 'downloading'
              } else if (event.event === 'verifying') {
                item.status = 'verifying'
                item.percent = 100
              } else if (event.event === 'done') {
                item.status = 'done'
                item.percent = 100
                item.received = event.data.sizeBytes
                item.modelId = event.data.modelId
                item.message = '已下载 · 校验通过'
                // 仅下载文件在独立目录，扫描它既无意义又会把用户不想运行的模型塞进列表。
                if (!item.req.downloadOnly) {
                  // 下载完成后扫描磁盘并刷新，确保新落盘的模型（尤其 MLX 多文件目录）
                  // 立刻出现在本地列表与对话模型选择器中。
                  void get().syncAndRefreshLocal()
                }
                // 完成的任务不留在下载列表：短暂展示「已下载」后自动移除。
                // 定时器里复查状态，避免这期间用户已重新下载同一文件被误删。
                window.setTimeout(() => {
                  const cur = get().downloads[id]
                  if (cur && cur.status === 'done') void get().removeDownload(id)
                }, 8_000)
              } else if (event.event === 'error') {
                item.status = 'error'
                item.message = event.data.message
              } else if (event.event === 'cancelled') {
                item.status = 'cancelled'
                item.message = '已取消 · 已下载部分保留，可继续'
              } else if (event.event === 'paused') {
                item.status = 'paused'
                item.received = event.data.received
                // 暂停事件只带字节数：百分比要跟着 received 走，否则进度条会停在旧位置。
                if (item.total && item.total > 0) {
                  item.percent = Math.min(100, (event.data.received / item.total) * 100)
                }
                item.speedBps = 0
                item.etaSecs = null
                item.message = '已暂停 · 进度已保存'
              } else if (event.event === 'resumed') {
                item.status = 'downloading'
                item.received = event.data.received
                if (item.total && item.total > 0) {
                  item.percent = Math.min(100, (event.data.received / item.total) * 100)
                }
                item.message = undefined
              }
              downloads[id] = item
            }
          }
          return { downloads }
        })
      })
    } catch (error) {
      useUiStore.getState().toast('error', `下载失败：${errorMessage(error)}`)
    }
  },

  pollDownloads: async () => {
    try {
      const actives = await ipc.activeDownloads()
      // 清理「已移除任务」黑名单：后端不再上报的任务说明它已到终态并被后端清理，
      // 继续留在黑名单里只会让这个集合随应用生命周期无限增长。
      const activeIds = new Set<string>()
      for (const raw of actives) activeIds.add(String(raw.taskId ?? ''))
      for (const id of removedTaskIds) {
        if (!activeIds.has(id)) removedTaskIds.delete(id)
      }
      if (!actives.length) return
      set((state) => {
        const downloads = { ...state.downloads }
        let changed = false
        for (const raw of actives) {
          const rawId = String(raw.taskId ?? '')
          if (!rawId || removedTaskIds.has(rawId)) continue
          const fileName = String(raw.fileName ?? '')
          // 归一到该文件唯一规范任务：started 与轮询的不同 taskId 不能各自建行。
          const taskId = resolveTaskId(rawId, fileName, downloads)
          const received = Number(raw.received ?? 0)
          const totalRaw = raw.total
          const total = totalRaw == null ? null : Number(totalRaw)
          const percent = Number(raw.percent ?? 0)
          const speedBps = Number(raw.speedBps ?? 0)
          const etaRaw = raw.etaSecs
          const etaSecs = etaRaw == null ? null : Number(etaRaw)
          const status = String(raw.status ?? 'downloading') as DownloadItem['status']
          const existing = downloads[taskId]
          if (!existing) {
            // Started 事件丢失时，轮询也能重建任务条目。
            const knownReq = downloadRequestById.get(rawId) ?? downloadRequestById.get(taskId)
            downloads[taskId] = {
              taskId,
              fileName,
              percent,
              received,
              total,
              speedBps,
              etaSecs,
              status,
              req: knownReq ?? fallbackRequest(fileName),
              // 没有原始请求时标记不可重试，避免把文件名当 URL 请求。
              reqReliable: knownReq !== undefined,
            }
            changed = true
            continue
          }
          // 终态（done/error/cancelled）以事件为准，避免轮询把 UI 状态倒退。
          if (existing.status === 'done' || existing.status === 'error' || existing.status === 'cancelled') continue
          // 暂停态以事件为准：轮询只同步字节数，绝不把「已暂停」改回「下载中」。
          const next: DownloadItem = {
            ...existing,
            received: Math.max(existing.received, received),
            percent: Math.max(existing.percent, percent),
            speedBps: existing.status === 'paused' ? 0 : speedBps,
            etaSecs: existing.status === 'paused' ? null : etaSecs,
            status: existing.status === 'paused'
              ? 'paused'
              : status === 'verifying' ? 'verifying'
              : status === 'paused' ? 'paused'
              : 'downloading',
          }
          if (total != null) next.total = total
          if (next.received !== existing.received || next.percent !== existing.percent || next.status !== existing.status) {
            downloads[taskId] = next
            changed = true
          }
        }
        return changed ? { downloads } : state
      })
    } catch {
      // 轮询失败静默：Channel 事件仍可能是唯一进度来源。
    }
  },

  cancelDownload: async (taskId) => {
    // 乐观更新：点击后立即反映「已取消」，不等待后端 stream 循环唤醒。
    set((state) => {
      const item = state.downloads[taskId]
      if (!item || item.status === 'done' || item.status === 'cancelled') return state
      return {
        downloads: {
          ...state.downloads,
          [taskId]: { ...item, status: 'cancelled', speedBps: 0, etaSecs: null, message: '已取消 · 已下载部分保留，可继续' },
        },
      }
    })
    try {
      await ipc.cancelDownload(taskId)
    } catch (error) {
      useUiStore.getState().toast('error', `取消失败：${errorMessage(error)}`)
    }
  },

  pauseDownload: async (taskId) => {
    // 乐观更新为已暂停，后端落盘 .part 后会再发 paused 事件校准字节数。
    // 记录操作前状态，失败时回滚，避免 UI 显示暂停而后端仍在下载。
    // 校验中不可暂停：哈希必须从头算，暂停只会让用户以为停了。
    let priorStatus: DownloadItem['status'] | null = null
    set((state) => {
      const item = state.downloads[taskId]
      if (!item || item.status !== 'downloading' && item.status !== 'starting') return state
      priorStatus = item.status
      return {
        downloads: {
          ...state.downloads,
          [taskId]: { ...item, status: 'paused', speedBps: 0, etaSecs: null, message: '正在暂停…' },
        },
      }
    })
    if (priorStatus === null) return
    const rollback = () => set((state) => {
      const cur = state.downloads[taskId]
      if (!cur || cur.status !== 'paused') return state
      return { downloads: { ...state.downloads, [taskId]: { ...cur, status: priorStatus!, message: undefined } } }
    })
    try {
      const ok = await ipc.pauseDownload(taskId)
      if (!ok) {
        rollback()
        useUiStore.getState().toast('error', '暂停失败：任务已结束')
      }
    } catch (error) {
      rollback()
      useUiStore.getState().toast('error', `暂停失败：${errorMessage(error)}`)
    }
  },

  resumeDownload: async (taskId) => {
    const item = get().downloads[taskId]
    if (!item || item.status !== 'paused') return
    // 进程重启恢复的任务：后端内存任务表已不存在，必须用原 req 重新 download_start。
    // 后端按磁盘 .part/.seg 断点续传，不会从头下载。
    if (item.recovered) {
      // 重启恢复：读磁盘 .part 实际长度校正 received/percent，保证进度显示与
      // 后端续传起点一致（后端Range也按 .part 实际大小，不受快照进度影响）。
      let actualReceived = item.received
      try {
        const partBytes = await ipc.downloadPartSize(item.fileName, item.req.downloadOnly)
        if (partBytes > 0) actualReceived = partBytes
      } catch {
        // 读取失败保留快照值。
      }
      const correctedTotal = item.total && item.total > 0 ? item.total : null
      const correctedPercent = correctedTotal && correctedTotal > 0
        ? Math.min(100, Math.round((actualReceived / correctedTotal) * 100))
        : item.percent
      set((state) => {
        const cur = state.downloads[taskId]
        if (!cur) return state
        return { downloads: { ...state.downloads, [taskId]: {
          ...cur,
          status: 'downloading',
          recovered: false,
          received: actualReceived,
          percent: correctedPercent,
          message: '正在续传…',
        } } }
      })
      await get().startDownload(item.req)
      return
    }
    set((state) => {
      const cur = state.downloads[taskId]
      if (!cur || cur.status !== 'paused') return state
      return {
        downloads: {
          ...state.downloads,
          [taskId]: { ...cur, status: 'downloading', message: '正在续传…' },
        },
      }
    })
    const rollback = () => set((state) => {
      const cur = state.downloads[taskId]
      if (!cur || cur.status !== 'downloading') return state
      return { downloads: { ...state.downloads, [taskId]: { ...cur, status: 'paused', message: undefined } } }
    })
    try {
      const ok = await ipc.resumeDownload(taskId)
      if (!ok) {
        // 后端内存任务表里已经没有这个任务（失败 / 取消 / 被清理）：
        // resume 只能改内存标志，对磁盘断点毫无作用。改用原 req 重新发起，
        // 后端按 .part/.seg 断点续传，不会从头下载。
        await get().startDownload(item.req)
      }
    } catch (error) {
      rollback()
      useUiStore.getState().toast('error', `继续失败：${errorMessage(error)}`)
    }
  },

  autoResumeDownloads: async () => {
    // 只恢复「上次处于活跃态」的任务：它们被快照降级为 paused + recovered。
    // 逐个串行发起，避免启动瞬间同时向多个源探测造成网络抖动。
    const recovered = Object.values(get().downloads).filter(
      (item) => item.recovered && item.status === 'paused' && item.reqReliable !== false,
    )
    for (const item of recovered) {
      // 用户可能中途手动取消了某个恢复任务，下一轮循环前重新确认状态。
      if (get().downloads[item.taskId]?.status !== 'paused') continue
      await get().resumeDownload(item.taskId)
    }
  },

  removeDownload: async (taskId) => {
    const item = get().downloads[taskId]
    if (!item || item.removing) return
    // 行先标记为「清理中」，不乐观删除：purge 失败时用户仍看得到这一行并可以重试。
    set((state) => ({
      downloads: { ...state.downloads, [taskId]: { ...item, removing: true } },
    }))
    // 删除任务 = 放弃这次下载：先取消后端并等它退出，再删掉它留下的未完成文件，
    // 否则几 GB 的 .part / .part.segN 会一直占着磁盘（暂停/取消仍保留断点）。
    try {
      await ipc.purgeDownload(taskId, item.fileName, item.req.downloadOnly)
    } catch (error) {
      set((state) => {
        const cur = state.downloads[taskId]
        return cur
          ? { downloads: { ...state.downloads, [taskId]: { ...cur, removing: false } } }
          : {}
      })
      useUiStore.getState().toast('error', `清理未完成文件失败：${errorMessage(error)}`,
        { label: '重试', onClick: () => void get().removeDownload(taskId) })
      return
    }
    // 加入黑名单：后端 active 列表可能还残留该任务，避免轮询把它重建出来。
    removedTaskIds.add(taskId)
    downloadRequestById.delete(taskId)
    // 清理归一映射，避免同名文件重新下载时被归到已删除的旧 id。
    for (const [alias, canonical] of aliasToCanonical) {
      if (canonical === taskId || alias === taskId) aliasToCanonical.delete(alias)
    }
    if (canonicalByFile.get(item.fileName) === taskId) canonicalByFile.delete(item.fileName)
    set((state) => {
      const downloads = { ...state.downloads }
      delete downloads[taskId]
      return { downloads }
    })
  },

  scan: async () => {
    set({ loading: true })
    try {
      const models = await ipc.scanModels()
      set({ local: attachDownloadSources(models, get().downloads) })
      useUiStore.getState().toast('success', `扫描完成，本地共 ${models.length} 个模型`)
    } catch (error) {
      useUiStore.getState().toast('error', `扫描失败：${errorMessage(error)}`)
    } finally {
      set({ loading: false })
    }
  },

  removeModel: async (model) => {
    const wasActive = get().activeId === model.id
    // 删除正在使用的模型时，后端会卸载引擎并清除目标；同时使在途 switch 失效，
    // 避免它稍后写回「已加载」而删除后的模型其实已不可用。
    if (wasActive) switchToken += 1
    try {
      await ipc.deleteModel(model.id, model.source !== 'ollama' && model.source !== 'lmstudio')
      if (wasActive) {
        set({ activeId: null, engine: idleEngine, busyId: null })
      }
      await get().refreshLocal()
      useUiStore.getState().toast('success', '已删除模型记录')
    } catch (error) {
      useUiStore.getState().toast('error', `删除失败：${errorMessage(error)}`)
    }
  },
}))

// 下载任务元数据持久化：每次 downloads 变化都写本地快照，进程重启后由
// loadPersistedDownloads() 恢复为可续传任务。真实字节在后端 .part/.seg，不受影响。
let persistTimer: ReturnType<typeof setTimeout> | null = null
useModelsStore.subscribe((state, prev) => {
  if (state.downloads === prev.downloads) return
  // 节流：进度每 100ms 更新，写盘合并到 400ms 一次即可。
  if (persistTimer) clearTimeout(persistTimer)
  persistTimer = setTimeout(() => {
    persistTimer = null
    try {
      localStorage.setItem(DOWNLOADS_PERSIST_KEY, serializeDownloads(useModelsStore.getState().downloads))
    } catch {
      // localStorage 不可用/超额时静默：不影响下载主流程。
    }
  }, 400)
})
