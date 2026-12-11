import { Channel, invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import type {
  AppSettings,
  ArchSupport,
  AttachmentRecord,
  BootState,
  Capabilities,
  CatalogModel,
  ChatEvent,
  ChatSummaryRecord,
  CliAgentInfo,
  CliInstallStatus,
  DiagnosticsExport,
  DownloadEvent,
  DownloadRequest,
  EngineStatus,
  ExternalModels,
  HwInfo,
  LibraryItem,
  MessageRecord,
  MirrorAction,
  MirrorApplyResult,
  MirrorBootstrap,
  MirrorCacheInfo,
  MirrorCatalog,
  MirrorConfig,
  MirrorPlan,
  MirrorProbeResult,
  MirrorStatus,
  ModelRecord,
  OnlineModel,
  RequestTrace,
  SelfCheck,
  ServiceStatus,
  ServicePhase,
  ProviderConfig,
  ProviderServiceStatus,
  ResolvedModel,
  RuntimeConfig,
  RuntimeInfo,
  ServiceProbeResult,
  SessionConfig,
  SessionDetail,
  SessionRecord,
  SessionSummary,
  SwitchTarget,
} from './types'
import { compactImageDataUrl, compactImageMap } from './utils'

/** 从标题栏空白处拖动窗口；比 data-tauri-drag-region 更可靠（子元素无需逐个标注）。 */
export function startWindowDrag(e: { button: number; target: EventTarget | null }): void {
  if (e.button !== 0) return
  if (!(e.target instanceof HTMLElement)) return
  // 交互元素不触发拖动
  if (e.target.closest('button, a, input, textarea, select, [data-no-drag]')) return
  void getCurrentWindow().startDragging().catch(() => undefined)
}

export function errorMessage(error: unknown): string {
  if (typeof error === 'string') return error
  if (error && typeof error === 'object' && 'message' in error) {
    return String((error as { message: unknown }).message)
  }
  return '未知错误'
}

export const ipc = {
  ping: () => invoke<string>('ping'),

  hwProbe: () => invoke<HwInfo>('hw_probe'),

  mirrorCatalog: () => invoke<MirrorCatalog>('mirror_catalog'),
  mirrorBootstrap: () => invoke<MirrorBootstrap>('mirror_bootstrap'),
  mirrorConfig: () => invoke<MirrorConfig>('mirror_config_get'),
  mirrorStatus: () => invoke<MirrorStatus>('mirror_status'),
  mirrorPlan: (config: MirrorConfig) => invoke<MirrorPlan>('mirror_plan', { config }),
  mirrorApply: (config: MirrorConfig) => invoke<MirrorApplyResult>('mirror_apply', { config }),
  mirrorRestore: () => invoke<MirrorAction[]>('mirror_restore'),
  mirrorProbe: (urls: string[]) => invoke<MirrorProbeResult[]>('mirror_probe', { urls }),
  mirrorCacheScan: () => invoke<MirrorCacheInfo>('mirror_cache_scan'),
  mirrorCacheClean: (includeDownloads: boolean) =>
    invoke<MirrorAction[]>('mirror_cache_clean', { includeDownloads }),
  mirrorExportScript: (config: MirrorConfig, path: string) =>
    invoke<void>('mirror_export_script', { config, path }),

  engineStatus: () => invoke<EngineStatus>('engine_status'),
  engineDiagnosePhase: () => invoke<ServicePhase>('engine_diagnose_phase'),
  engineSwitch: (target: SwitchTarget) => invoke<EngineStatus>('engine_switch', { target }),
  /** 读取模型真实上下文窗口（MLX/ONNX 由 config.json 决定）；null = 读不到。 */
  modelMaxContext: (path: string) => invoke<number | null>('model_max_context', { path }),
  engineStop: () => invoke<void>('engine_stop'),
  engineStopAll: () => invoke<number>('engine_stop_all'),
  engineModels: () => invoke<ModelRecord[]>('engine_list_models'),
  engineLogs: () => invoke<string[]>('engine_logs'),
  engineProbe: () => invoke<Capabilities>('engine_probe'),
  engineSetCapabilities: (caps: Capabilities) =>
    invoke<EngineStatus>('engine_set_capabilities', { caps }),

  catalogSearch: (query: string, source?: string) =>
    invoke<OnlineModel[]>('catalog_search', { query, source: source ?? null }),
  embeddingCheck: (model: string) => invoke<string>('embedding_check', { model }),
  catalogGgufFiles: (repo: string, source?: string) =>
    invoke<string[]>('catalog_gguf_files', { repo, source: source ?? 'hf' }),
  catalogResolve: (url: string) =>
    invoke<ResolvedModel>('catalog_resolve', { url }),
  serviceStatus: (kind: 'ollama' | 'lmstudio') =>
    invoke<ServiceStatus>('service_status', { kind }),
  serviceStart: (kind: 'ollama' | 'lmstudio') =>
    invoke<ServiceStatus>('service_start', { kind }),
  serviceStop: (kind: 'ollama' | 'lmstudio') =>
    invoke<ServiceStatus>('service_stop', { kind }),

  providerList: () => invoke<ProviderConfig[]>('provider_list'),
  providerSave: (config: ProviderConfig) =>
    invoke<ProviderConfig[]>('provider_save', { config }),
  providerDelete: (id: string) => invoke<ProviderConfig[]>('provider_delete', { id }),
  providerModels: (config: ProviderConfig) =>
    invoke<ModelRecord[]>('provider_models', { config }),
  providerServiceStatus: (config: ProviderConfig) =>
    invoke<ProviderServiceStatus>('provider_service_status', { config }),
  providerServiceStart: (config: ProviderConfig) =>
    invoke<ProviderServiceStatus>('provider_service_start', { config }),
  providerServiceStop: (config: ProviderConfig) =>
    invoke<ProviderServiceStatus>('provider_service_stop', { config }),

  chatCancel: (turnId?: string) => invoke<void>('chat_cancel', { turnId }),
  /** 读取某会话已保存的输入草稿；无草稿返回 null。 */
  chatGetDraft: (sessionId: string) => invoke<string | null>('chat_get_draft', { sessionId }),
  chatSetDraft: (sessionId: string, content: string) =>
    invoke<void>('chat_set_draft', { sessionId, content }),
  /** 压缩会话上下文：保留最近 keepRecent 条，把更早的消息交给模型生成摘要。
   *  返回 null 表示消息太少或没有新增可压缩内容。 */
  chatCompress: (sessionId: string, keepRecent?: number) =>
    invoke<ChatSummaryRecord | null>('chat_compress', {
      sessionId,
      keepRecent: keepRecent ?? null,
    }),
  chatSummaryGet: (sessionId: string) =>
    invoke<ChatSummaryRecord | null>('chat_summary_get', { sessionId }),

  sessions: (query?: string) => invoke<SessionSummary[]>('session_list', { query: query || null }),
  sessionCreate: (title?: string) => invoke<SessionRecord>('session_create', { title: title || null }),
  /** 从已有会话派生新会话；uptoMessageId 为可选分叉点（含该条）。 */
  sessionFork: (sourceId: string, uptoMessageId?: string, title?: string) =>
    invoke<SessionRecord>('session_fork', {
      sourceId,
      uptoMessageId: uptoMessageId ?? null,
      title: title ?? null,
    }),
  sessionDetail: (sessionId: string) => invoke<SessionDetail>('session_detail', { sessionId }),
  sessionRename: (sessionId: string, title: string) =>
    invoke<void>('session_rename', { sessionId, title }),
  /** 用当前已加载模型为会话生成 AI 标题；返回 null 表示无需生成或失败。 */
  sessionGenerateTitle: (sessionId: string, fallbackTitle?: string) =>
    invoke<string | null>('session_generate_title', { sessionId, fallbackTitle: fallbackTitle ?? null }),
  sessionDelete: (sessionId: string) => invoke<void>('session_delete', { sessionId }),
  messagesTruncate: (messageId: string) => invoke<number>('messages_truncate', { messageId }),
  /** 回滚截断：把快照消息批量写回；可选删除本轮 send 新插入的消息，避免重复。 */
  messagesRestore: (
    messages: MessageRecord[],
    cleanup?: { sessionId: string; afterMs: number },
  ) => invoke<void>('messages_restore', {
    messages,
    sessionId: cleanup?.sessionId ?? null,
    afterMs: cleanup?.afterMs ?? null,
  }),
  /** 删除单条消息；返回是否确实删除（消息不存在时为 false）。 */
  messageDelete: (messageId: string) => invoke<boolean>('message_delete', { messageId }),
  sessionSetModel: (sessionId: string, modelId: string) =>
    invoke<void>('session_set_model', { sessionId, modelId }),
  sessionConfig: (sessionId: string) =>
    invoke<SessionConfig>('session_config_get', { sessionId }),
  sessionConfigSet: (sessionId: string, config: SessionConfig) =>
    invoke<void>('session_config_set', { sessionId, config }),
  setOpenSession: (sessionId: string) => invoke<void>('app_set_open_session', { sessionId }),

  attachments: (sessionId: string) =>
    invoke<AttachmentRecord[]>('attachments_list', { sessionId }),
  attach: (sessionId: string, path: string) =>
    invoke<AttachmentRecord>('attachment_ingest', { sessionId, path }),
  attachImage: (sessionId: string, name: string, data: string) =>
    invoke<AttachmentRecord>('attachment_save_image', { sessionId, name, data }),
  imageDataUrl: (path: string) => invoke<string>('image_data_url', { path }),
  /** 读取文本类附件内容，供预览面板展示。 */
  readAttachmentText: (path: string) => invoke<string>('attachment_read_text', { path }),
  /** 用系统默认应用打开本地文件（PDF 等无法在应用内预览的类型）。 */
  openLocalFile: (path: string) => invoke<void>('open_local_file', { path }),
  /** 路径是否为文件夹：拖入时要区分「单个文件」与「整个文件夹」。 */
  pathIsDir: (path: string) => invoke<boolean>('path_is_dir', { path }),
  attachFolder: (sessionId: string, path: string) =>
    invoke<AttachmentRecord[]>('attachment_import_folder', { sessionId, path }),
  detach: (attachmentId: string) => invoke<void>('attachment_delete', { attachmentId }),
  deleteSessions: (sessionIds: string[]) =>
    invoke<number>('session_delete_many', { sessionIds }),
  exportSession: (sessionId: string) => invoke<string>('session_export', { sessionId }),
  exportSessionSave: (sessionId: string, path: string) =>
    invoke<void>('session_export_save', { sessionId, path }),
  ragPreview: (sessionId: string, query: string) =>
    invoke<Array<{ text: string; score: number }>>('rag_preview', { sessionId, query }),

  /** 资料库：跨会话复用的文档副本。 */
  libraryList: () => invoke<LibraryItem[]>('library_list'),
  libraryImport: (paths: string[]) =>
    invoke<LibraryItem[]>('library_import', { paths }),
  libraryRemove: (itemId: string) => invoke<void>('library_remove', { itemId }),
  /** 引用资料库条目到某个会话：把副本索引成该会话的附件。 */
  libraryUse: (sessionId: string, itemId: string) =>
    invoke<AttachmentRecord>('library_use', { sessionId, itemId }),

  models: () => invoke<ModelRecord[]>('model_list'),
  scanModels: () => invoke<ModelRecord[]>('model_scan'),
  catalog: () => invoke<CatalogModel[]>('model_catalog'),
  recommend: () =>
    invoke<{
      recommended: CatalogModel
      usableGb: number
      recommendedTierGb: number
      totalGb: number
    }>('model_recommend'),
  importModel: (path: string) => invoke<ModelRecord>('model_import', { path }),
  deleteModel: (modelId: string, deleteFile = false) =>
    invoke<void>('model_delete', { modelId, deleteFile }),
  revealModel: (modelId: string) => invoke<void>('model_reveal', { modelId }),
  externalModels: () => invoke<ExternalModels>('model_external'),

  cancelDownload: (taskId: string) => invoke<boolean>('download_cancel', { taskId }),
  /** 删除任务留下的未完成文件（.part / .part.segN 等），已下好的模型文件不动。 */
  purgeDownload: (taskId: string, fileName: string, downloadOnly = false) =>
    invoke<void>('download_purge', { taskId, fileName, downloadOnly }),
  pauseDownload: (taskId: string) => invoke<boolean>('download_pause', { taskId }),
  resumeDownload: (taskId: string) => invoke<boolean>('download_resume', { taskId }),
  activeDownloads: () => invoke<Array<Record<string, unknown>>>('download_active'),
  modelsDir: () => invoke<string>('download_models_dir'),
  downloadsDir: () => invoke<string>('download_downloads_dir'),
  /** 读取未完成下载 .part 的实际字节数，用于恢复任务时校正续传偏移。 */
  downloadPartSize: (fileName: string, downloadOnly = false) => invoke<number>('download_part_size', { fileName, downloadOnly }),
  openModelsDir: () => invoke<void>('download_open_dir'),
  /** 打开某个下载任务的目录：bundle 打开模型子目录，单文件打开对应根目录。 */
  openDownloadDir: (fileName: string, downloadOnly = false) => invoke<void>('download_open_task_dir', { fileName, downloadOnly }),
  /** 在系统默认浏览器中打开 http/https 链接（Tauri webview 默认拦截外部导航）。 */
  openExternal: (url: string) => invoke<void>('open_external_url', { url }),

  cliStatus: () => invoke<CliInstallStatus>('cli_status'),
  cliInstall: () => invoke<CliInstallStatus>('cli_install'),
  cliAgents: () => invoke<CliAgentInfo[]>('cli_agents'),

  settings: () => invoke<AppSettings>('settings_get'),
  saveSettings: (settings: AppSettings) => invoke<AppSettings>('settings_set', { settings }),
  autostartEnabled: () => invoke<boolean>('autostart_enabled'),
  autostartSet: (enabled: boolean) => invoke<AppSettings>('autostart_set', { enabled }),
  onboardingState: () => invoke<boolean>('onboarding_state'),
  completeOnboarding: () => invoke<void>('onboarding_complete'),
  bootState: () => invoke<BootState>('boot_state'),
  ackCrash: () => invoke<void>('crash_recover_ack'),

  runtimeList: () => invoke<RuntimeInfo[]>('runtime_list'),
  runtimeConfig: () => invoke<RuntimeConfig>('runtime_config_get'),
  saveRuntimeConfig: (config: RuntimeConfig) => invoke<RuntimeConfig>('runtime_config_set', { config }),
  runtimeCheckUpdates: () => invoke<RuntimeInfo[]>('runtime_check_updates'),
  runtimeInstall: (id: string, version?: string) =>
    invoke<RuntimeInfo>('runtime_install', { id, version: version ?? null }),
  runtimeProbeService: (id: string) => invoke<ServiceProbeResult>('runtime_probe_service', { id }),
  runtimeArchSupport: () => invoke<ArchSupport[]>('runtime_arch_support'),

  selfcheck: () => invoke<SelfCheck>('diagnostics_selfcheck'),
  exportDiagnostics: () => invoke<DiagnosticsExport>('diagnostics_export'),
  logs: () => invoke<string[]>('diagnostics_logs'),
  traces: () => invoke<RequestTrace[]>('diagnostics_traces'),
}

/** 发送瞬间的开关状态，避免“刚切换就发消息”读到还没落库的旧设置。 */
export interface ChatToggles {
  thinkingEnabled: boolean
  searchEnabled: boolean
  /** 本轮显式思考档位；缺省 = 不覆盖，沿用后端设置。 */
  thinkingLevel?: import('./types').ReasoningEffort
}

/** 流式聊天：返回 Promise 在生成结束（或失败）后 resolve。 */
export async function chatStream(
  sessionId: string,
  content: string,
  images: string[],
  attachmentIds: string[],
  onEvent: (event: ChatEvent) => void,
  turnId: string,
  toggles?: ChatToggles,
  historyImages?: Record<string, string[]>,
): Promise<void> {
  const channel = new Channel<ChatEvent>()
  channel.onmessage = onEvent
  // 图片在发送前统一降采样：VLM 的视觉 token 随边长平方增长，
  // 1600px 的截图会让每轮首字从 0.3s 拖到 8s。历史图片同样需要压缩。
  const [compactImages, compactHistory] = await Promise.all([
    Promise.all(images.map(compactImageDataUrl)),
    compactImageMap(historyImages),
  ])
  return invoke<void>('chat_send', {
    sessionId,
    content,
    images: compactImages,
    attachmentIds,
    onEvent: channel,
    turnId,
    thinkingEnabled: toggles?.thinkingEnabled ?? null,
    searchEnabled: toggles?.searchEnabled ?? null,
    thinkingEffort: toggles?.thinkingLevel ?? null,
    historyImages: compactHistory ?? null,
  })
}

export function startDownload(
  req: DownloadRequest,
  onEvent: (event: DownloadEvent) => void,
): Promise<string> {
  const channel = new Channel<DownloadEvent>()
  channel.onmessage = onEvent
  return invoke<string>('download_start', { req, onEvent: channel })
}

export type { MessageRecord }
