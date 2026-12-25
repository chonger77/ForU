import { Channel, invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import type {
  AgentCheckState,
  AppSettings,
  ArchSupport,
  AttachmentRecord,
  BootState,
  Capabilities,
  CatalogModel,
  ChatEvent,
  ChatSummaryRecord,
  CheckpointDiff,
  CheckpointMeta,
  CheckpointRestore,
  CliAgentInfo,
  CliInstallStatus,
  DiagnosticCommand,
  DiagnosticReport,
  DiagnosticsExport,
  DownloadEvent,
  DownloadRequest,
  EngineStatus,
  ExternalModels,
  GitHunks,
  GitOverview,
  HwInfo,
  LibraryItem,
  LspServerConfig,
  LspServerStatus,
  MessageRecord,
  MirrorAction,
  MirrorApplyResult,
  MirrorBootstrap,
  MirrorCacheInfo,
  MirrorCatalog,
  MirrorConfig,
  MirrorPlan,
  MirrorProbeResult,
  McpServerConfig,
  McpServerStatus,
  McpToolInfo,
  MirrorStatus,
  ModelProfile,
  ModelRecord,
  OnlineModel,
  PlanStep,
  RequestTrace,
  SelfCheck,
  ServiceStatus,
  ServicePhase,
  ProviderConfig,
  ProviderServiceStatus,
  ResolvedModel,
  RuntimeConfig,
  RuntimeInfo,
  RuntimeInstallEvent,
  RuntimeVersionOption,
  ServiceProbeResult,
  SessionConfig,
  SessionDetail,
  SessionRecord,
  SessionSummary,
  SwitchTarget,
  ApprovalPage,
  ApprovalStatus,
  FileChangePage,
  FileChangeRecord,
  FileCurrentState,
  FileDiffDetail,
  FileDiffSummary,
  FileOperation,
  RestoreExecuteItem,
  RestoreExecution,
  RestorePreview,
  RestoreRecord,
  TaskContinueView,
  TaskActivityPage,
  TaskDetail,
  TaskRun,
  TaskStatus,
  TaskStatusView,
  TaskSummary,
  UndoItem,
  UndoOutcome,
  WorkspaceSummary,
  WorktreeInfo,
  WorktreeOutcome,
} from './types'
import { compactImageDataUrl, compactImageMap } from './utils'

/** 顶栏统一高度（与 CSS --topbar-height 一致）：整个窗口顶部 52px 都是可拖拽区。 */
export const TOPBAR_HEIGHT = 52

/** 交互控件始终保留点击 / 输入 / 选择，不参与拖窗。 */
const DRAG_BLOCK_SELECTOR =
  'button, a, input, textarea, select, [contenteditable="true"], [role="button"], [role="tab"], [data-no-drag]'

/** 从标题栏拖动窗口；比 data-tauri-drag-region 更可靠（子元素无需逐个标注）。 */
export function startWindowDrag(e: { button: number; target: EventTarget | null }): void {
  if (e.button !== 0) return
  if (!(e.target instanceof HTMLElement)) return
  // 交互元素不触发拖动
  if (e.target.closest(DRAG_BLOCK_SELECTOR)) return
  void getCurrentWindow().startDragging().catch(() => undefined)
}

/**
 * 整条顶部的拖拽兜底：挂在外壳根节点上，只要落点在窗口顶部 52px 内
 * （左栏 / 主区 / 右栏任意位置，包括面板间隙与标题文字），且不在交互控件上，
 * 就启动窗口拖动；这样每个界面都复用同一套拖拽规则，无需逐页标注。
 */
export function startTopBarDrag(e: {
  button: number
  clientY: number
  currentTarget: EventTarget | null
  target: EventTarget | null
}): void {
  if (e.button !== 0 || !(e.currentTarget instanceof HTMLElement)) return
  if (e.clientY - e.currentTarget.getBoundingClientRect().top > TOPBAR_HEIGHT) return
  startWindowDrag(e)
}

export function errorMessage(error: unknown): string {
  if (typeof error === 'string') return error
  if (error && typeof error === 'object' && 'message' in error) {
    return String((error as { message: unknown }).message)
  }
  return '未知错误'
}

/**
 * 读取后端 AppError 的结构化 code（P3.1-D）。
 * 后端在 AppError 上序列化了 `code` 字段：对 Secret 变体是 secrets/keygen 的语义码
 * （permission_denied / not_found / missing_credential / backend_unavailable / …），
 * 对应用层原生对话框拒绝是 `consent_denied`。
 * 前端一律据此分支，不再解析 message 字符串。
 */
export function errorCode(error: unknown): string | undefined {
  if (!error || typeof error !== 'object') return undefined
  const code = (error as { code?: unknown }).code
  return typeof code === 'string' && code.length > 0 ? code : undefined
}

/**
 * 把凭据类错误码映射成准确的用户提示。返回 undefined 表示不属于凭据错误，
 * 调用方应回退到通用 errorMessage。仅覆盖明确知道语义的 code，未知码不误判。
 */
export function credentialErrorMessage(code: string | undefined): string | undefined {
  switch (code) {
    case 'permission_denied':
      return '你拒绝了 macOS 钥匙串访问授权，ForU 无法读取或保存相关凭据。请在系统授权弹窗中允许访问，然后重试。'
    case 'consent_denied':
      return '你未在确认对话框中授权此凭据操作，操作已取消。如需继续，请重新操作并点击「允许」。'
    case 'missing_credential':
      return '凭据曾配置但当前已丢失，请在下方「凭据与恢复」中处理，切勿重新生成覆盖旧 Key。'
    case 'backend_unavailable':
      return '系统凭据服务当前不可用（钥匙串可能已锁定），请解锁钥匙串后重试。'
    case 'corrupted':
      return '凭据内容已损坏，请在「凭据与恢复」中处理。'
    case 'invalid_reference':
      return '凭据引用无效，请检查配置后重试。'
    case 'storage_error':
      return '凭据存储操作失败，请稍后重试。'
    case 'not_found':
      return '凭据尚未设置，请先生成或配置。'
    default:
      return undefined
  }
}

/** 组合：从任意错误对象得到面向用户的提示。
 * 凭据类错误（尤其 permission_denied）直接用专门提示，不再拼「保存失败」等通用前缀，
 * 避免把「用户拒绝授权」误报成普通保存失败；非凭据错误才回退到 prefix + message。 */
export function friendlyErrorMessage(error: unknown, prefix = ''): string {
  const hint = credentialErrorMessage(errorCode(error))
  if (hint) return hint
  return `${prefix}${errorMessage(error)}`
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

  catalogSearch: (query: string, source?: string, page?: number) =>
    invoke<OnlineModel[]>('catalog_search', { query, source: source ?? null, page: page ?? null }),
  embeddingCheck: (model: string) => invoke<string>('embedding_check', { model }),
  catalogGgufFiles: (repo: string, source?: string) =>
    invoke<string[]>('catalog_gguf_files', { repo, source: source ?? 'hf' }),
  catalogResolve: (url: string) =>
    invoke<ResolvedModel>('catalog_resolve', { url }),
  /** 仓库文件哪些已存在于本地模型目录（含手动放入的）；返回命中的仓库路径。 */
  catalogLocalHits: (files: string[]) =>
    invoke<string[]>('catalog_local_hits', { files }),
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
  /** 读取某会话未发送的暂存（待发送图片 / 附件勾选 / 文件夹标签）JSON。 */
  chatGetStaged: (sessionId: string) => invoke<string | null>('chat_get_staged', { sessionId }),
  chatSetStaged: (sessionId: string, content: string) =>
    invoke<void>('chat_set_staged', { sessionId, content }),
  /** 压缩会话上下文：保留最近 keepRecent 条，把更早的消息交给模型生成摘要。
   *  返回 null 表示消息太少或没有新增可压缩内容。 */
  chatCompress: (sessionId: string, keepRecent?: number, background?: boolean) =>
    invoke<ChatSummaryRecord | null>('chat_compress', {
      sessionId,
      keepRecent: keepRecent ?? null,
      background: background ?? false,
    }),
  chatSummaryGet: (sessionId: string) =>
    invoke<ChatSummaryRecord | null>('chat_summary_get', { sessionId }),
  /** 读取会话持久化的智能体任务计划步骤。 */
  chatPlanGet: (sessionId: string) =>
    invoke<PlanStep[]>('chat_plan_get', { sessionId }),

  sessions: (query?: string, limit?: number, offset?: number) =>
    invoke<SessionSummary[]>('session_list', {
      query: query || null,
      limit: limit ?? 300,
      offset: offset ?? 0,
    }),
  // ---- P3.2 B1：Agent Task（会话即任务）----
  taskCreate: (goal: string, modelId?: string | null, config?: SessionConfig) =>
    invoke<TaskSummary>('task_create', {
      goal,
      modelId: modelId ?? null,
      config: config ?? null,
    }),
  taskList: (query?: string, status?: TaskStatus | null, limit?: number, offset?: number) =>
    invoke<TaskSummary[]>('task_list', {
      query: query || null,
      status: status ?? null,
      limit: limit ?? 100,
      offset: offset ?? 0,
    }),
  taskDetail: (taskId: string) => invoke<TaskDetail>('task_detail', { taskId }),
  taskStatus: (taskId: string) => invoke<TaskStatusView>('task_status', { taskId }),
  taskContinue: (taskId: string) => invoke<TaskContinueView>('task_continue', { taskId }),
  taskCancel: (taskId: string) => invoke<string | null>('task_cancel', { taskId }),
  // ---- P3.2 B2：任务活动记录 ----
  /**
   * 读取任务活动（时间正序）。`before` 为游标：传入当前最早一条的 id 即可继续
   * 加载更早的记录；不传则取最新一页。
   */
  taskActivityList: (taskId: string, limit?: number, before?: string | null) =>
    invoke<TaskActivityPage>('task_activity_list', {
      taskId,
      limit: limit ?? 120,
      before: before ?? null,
    }),
  // ---- P3.2 B3：任务审批持久化记录 ----
  /** 读取任务审批记录（时间正序）。status/turnId 可选过滤；before 为更早记录游标。 */
  taskApprovalList: (
    taskId: string,
    status?: ApprovalStatus | null,
    turnId?: string | null,
    limit?: number,
    before?: string | null,
  ) =>
    invoke<ApprovalPage>('task_approval_list', {
      taskId,
      status: status ?? null,
      turnId: turnId ?? null,
      limit: limit ?? 120,
      before: before ?? null,
    }),
  /** 任务是否存在待处理审批（仅任务会话可见）。 */
  taskApprovalHasPending: (taskId: string) =>
    invoke<boolean>('task_approval_has_pending', { taskId }),
  // ---- P3.2 B4：任务文件变更记录 ----
  /** 读取任务文件变更（时间正序）。filePath/operation 可选过滤；before 为更早记录游标。 */
  taskFileChangeList: (
    taskId: string,
    filePath?: string | null,
    operation?: FileOperation | null,
    limit?: number,
    before?: string | null,
  ) =>
    invoke<FileChangePage>('task_file_change_list', {
      taskId,
      filePath: filePath ?? null,
      operation: operation ?? null,
      limit: limit ?? 120,
      before: before ?? null,
    }),
  /** 任务是否已有文件变更记录（仅任务会话可见）。 */
  taskFileChangeHasChanges: (taskId: string) =>
    invoke<boolean>('task_file_change_has_changes', { taskId }),
  /** B6 预留：某文件最近一次 Agent 精确写入后的 after_hash。 */
  taskFileChangeLatestHash: (taskId: string, filePath: string) =>
    invoke<string | null>('task_file_change_latest_hash', { taskId, filePath }),
  /** B6 预留：某文件 before/after hash 历史（最近在前）。 */
  taskFileChangeHistory: (taskId: string, filePath: string, limit?: number) =>
    invoke<FileChangeRecord[]>('task_file_change_history', {
      taskId,
      filePath,
      limit: limit ?? 50,
    }),
  // ---- P3.2 B5：只读文件差异（无恢复） ----
  /** 任务差异摘要列表（可选按文件路径过滤；before 为更早记录游标）。 */
  taskFileDiffList: (
    taskId: string,
    filePath?: string | null,
    limit?: number,
    before?: string | null,
  ) =>
    invoke<FileDiffSummary[]>('task_file_diff_list', {
      taskId,
      filePath: filePath ?? null,
      limit: limit ?? 120,
      before: before ?? null,
    }),
  /** 单条变更的完整差异（hunks + 当前文件一致性提示）。 */
  taskFileDiffDetail: (taskId: string, changeId: string) =>
    invoke<FileDiffDetail>('task_file_diff_detail', { taskId, changeId }),
  /** 某文件当前工作区与 Agent 最后一次写入 Hash 的一致性。 */
  taskFileDiffCurrent: (taskId: string, filePath: string) =>
    invoke<FileCurrentState>('task_file_diff_current', { taskId, filePath }),
  // ---- P3.2 B6：Safe Restore（服务端安全判定，前端只展示 / 确认） ----
  /** 恢复预览：读取 Checkpoint + 三方 Hash 比较，只读不修改文件。 */
  taskRestorePreview: (taskId: string, checkpointId: string) =>
    invoke<RestorePreview>('task_restore_preview', { taskId, checkpointId }),
  /** 执行恢复：后端重新校验后只恢复明确允许的文件。 */
  taskRestoreExecute: (
    taskId: string,
    checkpointId: string,
    items: RestoreExecuteItem[],
  ) => invoke<RestoreExecution>('task_restore_execute', { taskId, checkpointId, items }),
  /** 恢复历史记录（最新在前，before 为更早游标）。 */
  taskRestoreHistory: (taskId: string, limit?: number, before?: string | null) =>
    invoke<RestoreRecord[]>('task_restore_history', {
      taskId,
      limit: limit ?? 120,
      before: before ?? null,
    }),
  sessionCreate: (title?: string) => invoke<SessionRecord>('session_create', { title: title || null }),
  /** 从已有会话派生新会话；uptoMessageId 为可选分叉点（含该条）。 */
  sessionFork: (sourceId: string, uptoMessageId?: string, title?: string) =>
    invoke<SessionRecord>('session_fork', {
      sourceId,
      uptoMessageId: uptoMessageId ?? null,
      title: title ?? null,
    }),
  /** 复制会话为独立副本（无血缘），区别于派生分支。 */
  sessionCopy: (sourceId: string) =>
    invoke<SessionRecord>('session_copy', { sourceId, title: null }),
  sessionDetail: (sessionId: string, limit?: number) =>
    invoke<SessionDetail>('session_detail', { sessionId, limit: limit ?? null }),
  /** 读取锚点消息之前的更早一页（上滑加载历史）。 */
  sessionMessagesBefore: (sessionId: string, beforeId: string, limit?: number) =>
    invoke<MessageRecord[]>('session_messages_before', { sessionId, beforeId, limit: limit ?? 200 }),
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
  /** 扫描本地工作区：返回文件数量、体积与关键文件，供右栏展示。 */
  workspaceScan: (path: string, maxFiles?: number) =>
    invoke<WorkspaceSummary>('workspace_scan', { path, maxFiles: maxFiles ?? null }),
  /** 输入框 @ 引用的候选文件（工作区相对路径，不读内容）。 */
  workspaceMentions: (sessionId: string, query?: string, limit?: number) =>
    invoke<string[]>('workspace_mentions', {
      sessionId,
      query: query ?? null,
      limit: limit ?? null,
    }),
  /** 回应用户对一次工具操作的审批（可附带拒绝说明）；返回 false 表示该请求已超时或已处理。 */
  agentApprovalRespond: (
    requestId: string,
    decision: 'allow' | 'allow_session' | 'deny',
    reason?: string | null,
  ) =>
    invoke<boolean>('agent_approval_respond', {
      requestId,
      decision,
      reason: reason ?? null,
    }),
  /** 撤销智能体的文件修改（单步或本轮全部）。 */
  agentUndoBatch: (sessionId: string, items: UndoItem[]) =>
    invoke<UndoOutcome>('agent_undo_batch', { sessionId, items }),
  /** 读取项目记忆 .foru/MEMORY.md（跨会话约定与决策）。 */
  workspaceMemoryGet: (sessionId: string) =>
    invoke<{ path: string; content: string; entries: string[] }>('workspace_memory_get', { sessionId }),
  /** 整份保存项目记忆；用户可在右栏面板直接编辑或删除条目。 */
  workspaceMemorySet: (sessionId: string, content: string) =>
    invoke<{ ok: boolean; path: string; bytes: number }>('workspace_memory_set', {
      sessionId,
      content,
    }),
  /** 列出会话的工作区检查点（最新在前，不含正文）。 */
  checkpointList: (sessionId: string) =>
    invoke<CheckpointMeta[]>('checkpoint_list', { sessionId }),
  /** 手动建立检查点。 */
  checkpointCreate: (sessionId: string, label?: string) =>
    invoke<CheckpointMeta | null>('checkpoint_create', {
      sessionId,
      label: label ?? null,
    }),
  /** 对比两个检查点；任一侧传 `working` 表示当前工作区。 */
  checkpointDiff: (sessionId: string, fromId: string, toId: string) =>
    invoke<CheckpointDiff>('checkpoint_diff', { sessionId, fromId, toId }),
  /** 把工作区整体回退到某个检查点。 */
  checkpointRestore: (sessionId: string, checkpointId: string) =>
    invoke<CheckpointRestore>('checkpoint_restore', { sessionId, checkpointId }),
  /** 删除单个检查点。 */
  checkpointDelete: (sessionId: string, checkpointId: string) =>
    invoke<boolean>('checkpoint_delete', { sessionId, checkpointId }),
  /** 清空会话的全部检查点，返回删除数量。 */
  checkpointClear: (sessionId: string) =>
    invoke<number>('checkpoint_clear', { sessionId }),
  /** 提交前检查：读取工作区 git 分支与改动统计。 */
  workspaceGitCheck: (sessionId: string) =>
    invoke<GitOverview>('workspace_git_check', { sessionId }),
  /** 读取工作区 diff 文本（可按文件过滤 / 只看已暂存区）。 */
  workspaceGitDiff: (sessionId: string, path?: string | null, staged?: boolean) =>
    invoke<string>('workspace_git_diff', {
      sessionId,
      path: path ?? null,
      staged: staged ?? false,
    }),
  /** 逐 hunk 审阅：把 diff 拆成「文件 → 改动块」。 */
  workspaceGitHunks: (sessionId: string, staged?: boolean) =>
    invoke<GitHunks>('workspace_git_hunks', { sessionId, staged: staged ?? false }),
  /** 撤销单个改动块（反向应用该 hunk），同文件其它块不受影响。 */
  workspaceRevertHunk: (sessionId: string, path: string, index: number, staged?: boolean) =>
    invoke<{ path: string; index: number; staged: boolean; remaining: number }>(
      'workspace_revert_hunk',
      { sessionId, path, index, staged: staged ?? false },
    ),
  /** 在工作区运行测试/构建等检查命令。 */
  workspaceTaskRun: (sessionId: string, command: string, timeoutSecs?: number) =>
    invoke<TaskRun>('workspace_task_run', {
      sessionId,
      command,
      timeoutSecs: timeoutSecs ?? null,
    }),
  /** 读取本会话的验证状态（跨重启恢复上次结果与已试次数）。 */
  agentCheckState: (sessionId: string) =>
    invoke<AgentCheckState[]>('agent_check_state', { sessionId }),
  /** MCP：读取用户配置的 stdio 服务器。 */
  mcpListServers: () => invoke<McpServerConfig[]>('mcp_list_servers'),
  /** MCP：保存配置并立即重连、刷新工具清单。 */
  mcpSaveServers: (servers: McpServerConfig[]) =>
    invoke<McpServerStatus[]>('mcp_save_servers', { servers }),
  /** MCP：手动重连所有启用的服务器。 */
  mcpRefresh: () => invoke<McpServerStatus[]>('mcp_refresh'),
  mcpStatuses: () => invoke<McpServerStatus[]>('mcp_statuses'),
  mcpTools: () => invoke<McpToolInfo[]>('mcp_tools'),
  /** LSP：读取本机语言服务器配置。 */
  lspListServers: () => invoke<LspServerConfig[]>('lsp_list_servers'),
  /** LSP：保存配置并刷新命令可用性。 */
  lspSaveServers: (servers: LspServerConfig[]) =>
    invoke<LspServerStatus[]>('lsp_save_servers', { servers }),
  /** LSP：重新检测所有服务器命令是否存在。 */
  lspRefresh: () => invoke<LspServerStatus[]>('lsp_refresh'),
  lspStatuses: () => invoke<LspServerStatus[]>('lsp_statuses'),
  /** git worktree：列出会话仓库的隔离任务目录。 */
  worktreeList: (sessionId: string) =>
    invoke<WorktreeInfo[]>('worktree_list', { sessionId }),
  worktreeStatus: (sessionId: string, name?: string) =>
    invoke<Record<string, unknown>>('worktree_status', { sessionId, name: name ?? null }),
  worktreeDiff: (sessionId: string, name: string) =>
    invoke<WorktreeOutcome>('worktree_diff', { sessionId, name }),
  worktreeCreate: (sessionId: string, name: string, base?: string, activate?: boolean) =>
    invoke<WorktreeOutcome>('worktree_create', {
      sessionId,
      name,
      base: base ?? null,
      activate: activate ?? false,
    }),
  worktreeSwitch: (sessionId: string, name: string) =>
    invoke<WorktreeOutcome>('worktree_switch', { sessionId, name }),
  worktreeMerge: (sessionId: string, name: string, deleteBranch?: boolean) =>
    invoke<WorktreeOutcome>('worktree_merge', { sessionId, name, deleteBranch: deleteBranch ?? false }),
  worktreeRemove: (sessionId: string, name: string, deleteBranch?: boolean) =>
    invoke<WorktreeOutcome>('worktree_remove', { sessionId, name, deleteBranch: deleteBranch ?? false }),
  /** 检测工作区可用的诊断命令（设置里手填的优先）。 */
  workspaceDiagnosticsCommand: (sessionId: string) =>
    invoke<DiagnosticCommand | null>('workspace_diagnostics_command', { sessionId }),
  /** 运行结构化诊断：返回分文件分级的条目与新增/已修复对比。 */
  workspaceDiagnostics: (
    sessionId: string,
    command?: string | null,
    timeoutSecs?: number,
  ) =>
    invoke<DiagnosticReport>('workspace_diagnostics', {
      sessionId,
      command: command ?? null,
      timeoutSecs: timeoutSecs ?? null,
    }),
  /** 读取工作区文件片段（诊断「点击定位」预览用）。 */
  workspaceReadFile: (sessionId: string, path: string, offset?: number, limit?: number) =>
    invoke<{
      path: string
      content: string
      startLine: number
      endLine: number
      totalLines: number
      sizeBytes: number
      truncated: boolean
      note: string
    }>('workspace_read_file', { sessionId, path, offset: offset ?? null, limit: limit ?? null }),
  /** 清除验证状态：给 command 只清该命令，否则清空整个会话。 */
  agentCheckClear: (sessionId: string, command?: string | null) =>
    invoke<void>('agent_check_clear', { sessionId, command: command ?? null }),
  /** 把对话里的代码块写入工作区文件（自动备份，可撤销）。 */
  workspaceWriteFile: (sessionId: string, path: string, content: string) =>
    invoke<{ path: string; action: string; bytes: number; backup?: string | null }>(
      'workspace_write_file',
      { sessionId, path, content },
    ),
  /** 列出工作区目录结构（只读，供工作区文件树浏览器使用）。 */
  workspaceListFiles: (sessionId: string, path?: string | null, depth?: number) =>
    invoke<{
      path: string
      count: number
      truncated: boolean
      entries: Array<{ path: string; type: 'dir' | 'file'; sizeBytes?: number }>
    }>('workspace_list_files', {
      sessionId,
      path: path ?? null,
      depth: depth ?? null,
    }),
  /** 暂存工作区更改。 */
  workspaceGitStage: (sessionId: string, paths?: string[]) =>
    invoke<{ ok: boolean }>('workspace_git_stage', { sessionId, paths: paths ?? [] }),
  /** 提交工作区更改（无暂存内容时自动暂存全部）。 */
  workspaceGitCommit: (sessionId: string, message: string) =>
    invoke<{ ok: boolean; hash: string; message: string }>('workspace_git_commit', {
      sessionId,
      message,
    }),
  /** 为工作区创建初始化 AGENTS.md 规则模板。 */
  workspaceCreateRules: (sessionId: string) =>
    invoke<{ path: string; created: boolean; message: string }>('workspace_create_rules', {
      sessionId,
    }),
  detach: (attachmentId: string) => invoke<void>('attachment_delete', { attachmentId }),
  deleteSessions: (sessionIds: string[]) =>
    invoke<number>('session_delete_many', { sessionIds }),
  exportSession: (sessionId: string) => invoke<string>('session_export', { sessionId }),
  exportSessionSave: (sessionId: string, path: string) =>
    invoke<void>('session_export_save', { sessionId, path }),
  exportSessionsBatchSave: (sessionIds: string[], path: string) =>
    invoke<number>('session_export_batch_save', { sessionIds, path }),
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
  /** 本机模型的能力档案：视觉 / MTP / 工具实测、推荐量化、机器适配评分。 */
  modelProfiles: () => invoke<ModelProfile[]>('model_profiles'),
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
  /** 下载目录所在磁盘的可用空间，用于下载中心展示与容量预警。 */
  downloadDiskSpace: () =>
    invoke<{
      modelsDir: string
      modelsFreeBytes: number | null
      downloadsDir: string
      downloadsFreeBytes: number | null
    }>('download_disk_space'),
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
  /** 压缩数据库，回收删除与历史累积留下的空间。宜在空闲时调用。 */
  dbVacuum: () => invoke<{ beforeBytes: number; afterBytes: number; reclaimedBytes: number }>('db_vacuum'),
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
  runtimeLlamacppVersions: () => invoke<RuntimeVersionOption[]>('runtime_llamacpp_versions'),
  /** 所有运行时的实时可安装版本（与 llama.cpp 同一入口） */
  runtimeVersions: (id: string, force = false) => invoke<RuntimeVersionOption[]>('runtime_versions', { id, force }),
  runtimeInstall: (
    id: string,
    version: string | undefined,
    onEvent: (event: RuntimeInstallEvent) => void,
  ) => {
    const channel = new Channel<RuntimeInstallEvent>()
    channel.onmessage = onEvent
    return invoke<RuntimeInfo>('runtime_install', { id, version: version ?? null, onEvent: channel })
  },
  runtimeProbeService: (id: string) => invoke<ServiceProbeResult>('runtime_probe_service', { id }),
  runtimeRestartService: (
    id: string,
    onEvent?: (event: RuntimeInstallEvent) => void,
  ) => {
    const channel = new Channel<RuntimeInstallEvent>()
    if (onEvent) channel.onmessage = onEvent
    return invoke<ServiceProbeResult>('runtime_restart_service', { id, onEvent: channel })
  },
  runtimeArchSupport: () => invoke<ArchSupport[]>('runtime_arch_support'),

  selfcheck: () => invoke<SelfCheck>('diagnostics_selfcheck'),
  exportDiagnostics: () => invoke<DiagnosticsExport>('diagnostics_export'),
  revealExport: (path: string) => invoke<void>('diagnostics_reveal_export', { path }),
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
  /** 正文里 @ 点名的工作区相对路径：后端读取内容并注入本轮请求。 */
  workspaceRefs?: string[],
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
    workspaceRefs: workspaceRefs ?? [],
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
