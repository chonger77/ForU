export type View = 'chat' | 'tasks' | 'models' | 'settings' | 'diagnostics' | 'runtimes' | 'mirrors'

/** P3.2 B1：Agent Task 六态。完成仅代表当前 turn 正常结束，不代表目标永久达成。 */
export type TaskStatus = 'pending' | 'running' | 'waiting_approval' | 'completed' | 'failed' | 'cancelled'

/** P3.2 B1：任务列表项（task_id 即 session_id，会话即任务）。 */
export interface TaskSummary {
  id: string
  title: string
  createdAt: number
  updatedAt: number
  modelId: string | null
  goal: string
  status: TaskStatus
  statusReason: string | null
  statusUpdatedAt: number
  activeTurnId: string | null
  messageCount: number
  lastMessage: string | null
}

/** P3.2 B1：任务详情 = 任务投影 + 真实消息 + 会话配置。 */
export interface TaskDetail {
  summary: TaskSummary
  messages: MessageRecord[]
  config: SessionConfig
}

/** P3.2 B1：轻量状态查询。 */
export interface TaskStatusView {
  taskId: string
  status: TaskStatus
  statusReason: string | null
  statusUpdatedAt: number
  activeTurnId: string | null
}

/** P3.2 B1：继续执行入口返回（预填 prompt，由用户确认后正常发送）。 */
export interface TaskContinueView {
  taskId: string
  status: TaskStatus
  continuePrompt: string
}

/** P3.2 B2：任务活动事件类型。 */
export type TaskActivityEventType =
  | 'task_started'
  | 'agent_phase'
  | 'tool_call_started'
  | 'tool_call_succeeded'
  | 'tool_call_failed'
  | 'approval_waiting'
  | 'approval_resolved'
  | 'approval_requested'
  | 'approval_approved'
  | 'approval_rejected'
  | 'approval_expired'
  | 'approval_cancelled'
  | 'file_created'
  | 'file_modified'
  | 'file_deleted'
  | 'file_moved'
  | 'file_copied'
  | 'restore_started'
  | 'restore_file_restored'
  | 'restore_file_already'
  | 'restore_file_skipped'
  | 'restore_file_conflict'
  | 'restore_file_failed'
  | 'restore_completed'
  | 'restore_partial_failure'
  | 'task_completed'
  | 'task_failed'
  | 'task_cancelled'

/** P3.2 B2：活动状态（决定图标与配色）。 */
export type TaskActivityStatus = 'info' | 'running' | 'success' | 'error' | 'pending'

/** P3.2 B2：单条任务活动记录。追加写，不含模型逐 Token 输出。 */
export interface TaskActivity {
  id: string
  sessionId: string
  turnId: string | null
  eventType: TaskActivityEventType
  title: string
  detail: string
  status: TaskActivityStatus
  metadata: Record<string, unknown>
  createdAt: number
}

/** P3.2 B2：一页活动记录（游标分页）。items 按时间正序。 */
export interface TaskActivityPage {
  items: TaskActivity[]
  hasMore: boolean
  nextCursor: string | null
}

/** P3.2 B3：审批状态机。终态不可再被改写。 */
export type ApprovalStatus = 'pending' | 'approved' | 'rejected' | 'cancelled' | 'expired'

/** P3.2 B3：单条审批记录（后端持久化，task_id = session_id）。 */
export interface ApprovalRecord {
  approvalId: string
  sessionId: string
  turnId: string | null
  toolName: string
  requestPayload: AgentApprovalRequest
  permissionScope: string
  status: ApprovalStatus
  decision: string | null
  decisionReason: string | null
  requestedAt: number
  decidedAt: number | null
  expiresAt: number
}

/** P3.2 B3：一页审批记录（游标分页）。items 按时间正序。 */
export interface ApprovalPage {
  items: ApprovalRecord[]
  hasMore: boolean
  nextCursor: string | null
}

/** P3.2 B4：文件变更操作类型。 */
export type FileOperation = 'created' | 'modified' | 'deleted' | 'moved' | 'copied'

/** P3.2 B4：采集可信度。exact = 文件工具精确采集；inferred = shell/MCP 快照推断。 */
export type FileChangeConfidence = 'exact' | 'inferred'

/**
 * P3.2 B4：单条文件变更事实记录。
 * beforeHash / afterHash 为内容 SHA-256；null 表示文件不存在（区别于空文件 hash）。
 * hashError 非空表示当时无法读取/计算 hash（状态未知，不伪造为不存在）。
 */
export interface FileChangeRecord {
  changeId: string
  sessionId: string
  turnId: string | null
  activityId: string | null
  filePath: string
  oldPath: string | null
  operation: FileOperation
  sourceType: 'tool' | 'shell' | 'mcp'
  sourceName: string
  beforeHash: string | null
  afterHash: string | null
  confidence: FileChangeConfidence
  hashError: string | null
  createdAt: number
}

/** P3.2 B4：一页文件变更记录（游标分页）。items 按时间正序。 */
export interface FileChangePage {
  items: FileChangeRecord[]
  hasMore: boolean
  nextCursor: string | null
}

/** P3.2 B5：差异中的一行，与 CheckpointDiffLine 结构一致。 */
export type FileDiffLine = CheckpointDiffLine

/** P3.2 B5：差异中的改动块，复用 CheckpointDiffHunk 结构。 */
export type FileDiffHunk = CheckpointDiffHunk

/**
 * P3.2 B5：差异摘要（列表用，不含 hunks）。
 * status: ready=可展示差异 / empty=无行级变化 / binary / too_large / read_error /
 * hash_mismatch=拒绝展示 / no_snapshot=推断或无历史内容。
 */
export interface FileDiffSummary {
  changeId: string
  turnId: string | null
  filePath: string
  oldPath: string | null
  operation: FileOperation
  confidence: FileChangeConfidence
  sourceName: string
  status: string
  hasContent: boolean
  added: number
  removed: number
  truncated: boolean
  beforeHash: string | null
  afterHash: string | null
  note: string
  createdAt: number
}

/** P3.2 B5：当前工作区文件与 Agent 最后一次写入 Hash 的一致性。 */
export interface FileCurrentState {
  /** matching / changed / missing / no_workspace / read_error */
  state: string
  currentHash: string | null
  expectedHash: string | null
  note: string
}

/** P3.2 B5：单条变更完整差异（hunks + 当前文件一致性）。 */
export interface FileDiffDetail {
  summary: FileDiffSummary
  hunks: FileDiffHunk[]
  current: FileCurrentState
}

// ---- P3.2 B6：安全恢复 ----

/** 单文件恢复安全等级（服务端判定）。 */
export type RestoreSafety = 'already_restored' | 'restorable' | 'conflict' | 'skip'

/** 三方 Hash 比较的单文件判定。A=快照 / B=Agent 最近写入 / C=当前。 */
export interface RestoreDecision {
  filePath: string
  operation: FileOperation
  restoreTargetHash: string | null
  afterHash: string | null
  currentHash: string | null
  safety: RestoreSafety
  reason: string
  confidence: FileChangeConfidence
  canRestore: boolean
}

/** 恢复预览（只读）。 */
export interface RestorePreview {
  taskId: string
  checkpointId: string
  checkpointTruncated: boolean
  createdAtMs: number
  decisions: RestoreDecision[]
  restorableCount: number
  alreadyRestoredCount: number
  conflictCount: number
  skippedCount: number
  note: string
}

/** 用户确认恢复时提交的单文件项。 */
export interface RestoreExecuteItem {
  filePath: string
  previewCurrentHash: string | null
}

/** 单文件恢复结果。 */
export interface RestoreFileResult {
  filePath: string
  restoreStatus: string
  originalCurrentHash: string | null
  targetHash: string | null
  restoredHash: string | null
  conflictReason: string
  confidence: FileChangeConfidence
  blocked: boolean
}

/** 一次恢复操作的完整结果。 */
export interface RestoreExecution {
  restoreId: string
  taskId: string
  checkpointId: string
  createdAtMs: number
  results: RestoreFileResult[]
  restoredCount: number
  skippedCount: number
  conflictCount: number
  failedCount: number
  partialFailure: boolean
}

/** 持久化的单文件恢复记录。 */
export interface RestoreRecord {
  id: string
  restoreId: string
  sessionId: string
  checkpointId: string
  filePath: string
  originalCurrentHash: string | null
  targetHash: string | null
  restoredHash: string | null
  restoreStatus: string
  conflictReason: string
  confidence: FileChangeConfidence
  createdAt: number
}

export interface SessionRecord {
  id: string
  title: string
  createdAt: number
  updatedAt: number
  modelId: string | null
  /** 派生来源会话 id；null 表示这是根会话（非派生）。 */
  parentSessionId?: string | null
  /** 派生分叉点的消息 id（原会话内）；null 表示无对应分叉点。 */
  forkMessageId?: string | null
}

export interface SessionSummary extends SessionRecord {
  messageCount: number
  lastMessage: string | null
}

/** 会话上下文压缩摘要：cutoffAt 之前的消息不再发给模型，只发送这段摘要。 */
export interface ChatSummaryRecord {
  summary: string
  cutoffAt: number
  compressedCount: number
  updatedAt: number
  /** 摘要格式版本：1 = 旧版摘要；2 = 含工具轮次、按窗口预算截断的摘要。旧记录缺省为 1。 */
  version?: number
}

export interface MessageRecord {
  id: string
  /**
   * 前端渲染键（可选，仅前端产生）。
   *
   * 流式占位气泡先用本地 id（local-assistant-xxx），生成结束后后端会把它换成
   * 落库主键。业务 id 变化是必须的（后续编辑/删除/重发都靠它），但拿它当
   * React key 会让整颗气泡在生成结束的瞬间被卸载重建：Markdown 子树、工具
   * 卡片、思考块全部重来一遍，虚拟列表的测量缓存也跟着失效。
   * 这个字段在生成结束前后保持不变，专门用作 React key。
   */
  localKey?: string
  sessionId: string
  role: 'user' | 'assistant' | 'system' | 'tool'
  content: string
  tokenCount: number | null
  createdAt: number
  toolCallsJson: string | null
  thinking: string | null
  /** 思考阶段耗时（毫秒）：首个思考 token → 首个正文 token。流式前端计算，可能为 null/undefined。 */
  thinkingDurationMs?: number | null
  /** 随该消息发送的视觉图片（data URL 列表），用于历史回看。 */
  imagesJson?: string | null
  /**
   * 图片文件名（仅前端内存态）。
   * 后端只落库 data URL，文件名不持久化；用于在正文里显示图片卡片的名称。
   */
  imageNames?: string[] | null
  /** 随该消息发送的文件/文件夹附件 id；旧消息为 null/undefined。 */
  attachmentIdsJson?: string | null
  /** 该助手回复实际使用的模型显示名；历史消息为 null/undefined。 */
  model?: string | null
  /** 整轮耗时（毫秒，含工具执行）；旧消息为 null/undefined。 */
  elapsedMs?: number | null
  /** 该轮使用的思考档位；重新生成时沿用，历史消息可能缺失。 */
  thinkingLevel?: ReasoningEffort | null
}

/** 输入框中「待发送」的图片（尚未随消息发出）。 */
export interface PendingImage {
  id: string
  name: string
  /** data URL，可直接用于 <img src> 与模型发送。 */
  dataUrl: string
}

/** 会话级模型配置：非空字段覆盖全局设置。 */
/** auto = 跟随模型自身的思考默认值，不向请求写入任何思考参数。 */
export type ReasoningEffort = 'auto' | 'off' | 'low' | 'medium' | 'high'

/** 模型行为模式：native=原生默认（对齐终端 ollama run），custom=自定义参数生效。 */
export type BehaviorMode = 'native' | 'custom'

/** 内置联网搜索来源。bing=必应中国（国内可直连，默认）。 */
export type SearchProvider = 'bing' | 'duckduckgo' | 'baidu'

export interface SessionConfig {
  /** true = 生成参数跟随全局；false = 使用本会话覆盖值。 */
  useGlobal: boolean
  temperature: number
  topP: number
  maxTokens: number
  /** 上下文窗口（num_ctx）；0 = 跟随全局/模型默认。 */
  numCtx: number
  /** 会话级行为模式；空串 = 跟随全局。 */
  behaviorMode: BehaviorMode | ''
  systemPrompt: string
  /** 思考等级；空串 = 跟随全局。 */
  reasoningEffort: ReasoningEffort | ''
  /** 本会话偏好模型 id；null = 跟随当前引擎模型。 */
  modelId: string | null
  /** 本地工作区根目录（空串 = 未选择）。 */
  workspacePath: string
  /** 本会话当前使用的 git worktree 任务名；空串 = 使用原工作区。 */
  activeWorktree?: string
  /** 是否允许模型使用工作区工具（Agent 模式）。 */
  agentMode: boolean
  /** 工作区权限：read=只读 / edit=可改写文件 / full=可改写并执行命令。 */
  agentPermission: AgentPermission
  /** 自动批准工具操作：开启后写文件/执行命令不再逐次确认。 */
  agentAutoApprove: boolean
  /** 可拓展采样参数：undefined/0 = 跟随全局；其余为会话级覆盖。 */
  topK?: number
  minP?: number | null
  presencePenalty?: number | null
  frequencyPenalty?: number | null
  repeatPenalty?: number | null
  seed?: number
  stop?: string[]
  extraBodyJson?: string
}

export interface SessionDetail {
  session: SessionRecord
  messages: MessageRecord[]
}

/** 工作区权限档位。 */
export type AgentPermission = 'read' | 'plan' | 'edit' | 'full'

/** 智能体任务计划中的单步。 */
export interface PlanStep {
  title: string
  status: 'pending' | 'in_progress' | 'completed'
}

/** 工作区扫描摘要（前端展示用）。 */
export interface WorkspaceSummary {
  path: string
  name: string
  fileCount: number
  totalBytes: number
  truncated: boolean
  keyFiles: string[]
  /** 已识别并注入 system prompt 的项目规则文件（AGENTS.md 等）。 */
  ruleFiles: string[]
}

export interface ModelRecord {
  id: string
  source: string
  path: string | null
  quant: string | null
  paramsB: number | null
  format: string
  sizeBytes: number | null
  sha256: string | null
  addedAt: number
  name: string
  /** 同目录存在配套 mmproj 投影文件（仅用于展示，不代表能力已实测）。 */
  hasProjector?: boolean
  /** 完整仓库名（org/repo）。 */
  repo?: string | null
  /** 用户最初粘贴的原始下载链接。 */
  originUrl?: string | null
}

/** 粘贴模型链接后的解析结果（与后端 ResolvedModel 对齐）。 */
/** 解析阶段给出的运行难度预估（类似 LM Studio 的 Fits / Tight / Won't fit）。 */
export interface FitAssessment {
  /** easy / comfortable / tight / impossible / unknown */
  level: string
  label: string
  detail: string
  requiredBytes: number
  weightBytes: number
}

/** 仓库文件的角色：决定它能不能当模型跑、要不要和主模型放在一起。 */
export type FileRole =
  | 'main'
  | 'projector'
  | 'draft'
  | 'adapter'
  | 'imatrix'
  | 'config'
  | 'tokenizer'
  | 'chatTemplate'
  | 'doc'
  | 'other'

export interface RepoFileDetail {
  path: string
  /** 平台未提供体积时为 null。 */
  sizeBytes: number | null
  role: FileRole
  /** 角色标签（如「MTP / 草稿权重」），可直接展示。 */
  label: string
  /** 这个文件是做什么用的，一句话说明。 */
  detail: string
  /** 能否作为模型直接加载运行。 */
  runnable: boolean
  /** 是否为本软件推荐下载的文件（同类里通常只有一个）。 */
  recommended?: boolean
}

export interface ResolvedModel {
  source: string
  repo: string
  revision: string
  file: string | null
  /** 可选变体列表：GGUF 分片组的首片只占一项。 */
  files: string[]
  /** 与 files 一一对应的实际仓库文件；分片变体包含全部分片。 */
  fileGroups?: string[][]
  /** 与 files 一一对应的变体总体积（分片为合计）；平台未提供时为 null。 */
  fileSizes?: (number | null)[]
  /** 与 files 一一对应的运行难度评估。 */
  fitness?: FitAssessment[]
  /** 仓库全部文件及其用途说明（含 MTP、配置、分词器等不会作为模型运行的文件）。 */
  fileDetails?: RepoFileDetail[]
  format: string
  supported: boolean
  reason: string
  /** 下载建议：推荐哪个文件、为什么（可直接展示）。 */
  recommendation?: string | null
  /** 未知平台的文件直链（含签名参数）；有值时下载直接用它。 */
  directUrl: string | null
  /** 粘贴 hf-mirror 链接时为 true，下载自动优先镜像。 */
  preferMirror?: boolean
  /** 用户最初粘贴的原始地址，下载完成后写进模型记录。 */
  originUrl?: string | null
}

export interface ExternalModels {
  ollamaAvailable: boolean
  lmstudioAvailable: boolean
  ollama: ModelRecord[]
  lmstudio: ModelRecord[]
}

export interface CatalogModel {
  id: string
  name: string
  repo: string
  file: string
  sizeGb: number
  quant: string
  paramsB: number
  description: string
  tierGb: number
  expectedSha256: string | null
}

export interface HardwareProfile {
  arch: string
  osName: string
  osVersion: string
  cpuBrand: string
  cpuCores: number
  totalMemoryBytes: number
  availableMemoryBytes: number
  otherAppsBytes: number
  usableMemoryBytes: number
  recommendedTierGb: number
  appleSilicon: boolean
  throughputRatio: number
  memBudgetMib: number
}

export interface HwInfo extends HardwareProfile {
  defaultCtx: number
  estimatedKvBytes: number
}

export interface Capabilities {
  tools: boolean
  vision: boolean
  abort: boolean
  /** SSE 流式输出；不可用时自动降级为非流式。 */
  streaming: boolean
  /** 是否识别思考/推理参数（thinking / reasoning_effort）。 */
  reasoning: boolean
  /** 音频输入（预留；当前应用无音频输入链路）。 */
  audio: boolean
  /** 是否具备内置工具执行链（get_time/calculate/web_search）。 */
  toolsExec: boolean
  /**
   * 模型「本身」是否支持工具调用（探测结论）。
   * 与 tools（当前是否启用）分开：用户可以在界面上关掉工具调用，
   * 此时 tools=false 而 modelTools 仍为 true，UI 才能区分「模型不支持」
   * 与「用户关闭了」。旧版后端没有该字段，按 tools 兜底。
   */
  modelTools?: boolean
}

export type EngineState = 'idle' | 'loading' | 'ready' | 'error'

/** 细分状态：解释引擎为什么可用/不可用，而不只是「运行中/未运行」。 */
export type ServicePhase =
  | 'notStarted'
  | 'loading'
  | 'ready'
  | 'notInstalled'
  | 'connectionFailed'
  | 'modelNotInstalled'
  | 'modelNotLoaded'
  | 'requestFailed'
  | 'stopped'

export interface EngineStatus {
  state: EngineState
  backend: string | null
  modelId: string | null
  modelName: string | null
  message: string | null
  capabilities: Capabilities
  retries: number
  /** 旧版本缓存可能缺少该字段，读取时按 notStarted 兜底。 */
  phase?: ServicePhase
  /** 进入 loading 的起始时间戳（Unix 毫秒）；就绪/失败后为 null。 */
  loadingSinceMs?: number | null
  /** 引擎实际采用的上下文窗口长度（token）；未加载时为 0。 */
  activeCtx?: number
  /** MLX 等运行时的「对话上下文上限」软限制（token）；0 = 未设置。 */
  ctxLimit?: number
  /** 本次加载是否启用了投机解码（GGUF MTP / MLX 草稿）。 */
  draft?: boolean
  /** 本次加载是否启用了极速模式（更大 batch / 一次性读入内存）。 */
  turbo?: boolean
  /** 本次加载实际下发的 --n-gpu-layers；null/缺省 = 不适用或未加载；-2 = 自动 fit。 */
  gpuLayers?: number | null
  /** 加载阶段序号（0 起）；配合 loadingTotal 画分段进度条。 */
  loadingStage?: number | null
  /** 加载阶段总数。 */
  loadingTotal?: number | null
}

/** 用户自定义快捷提示词：标签用于展示，prompt 为点击后填入输入框的内容。 */
export interface QuickPrompt {
  id: string
  label: string
  prompt: string
}

export interface AppSettings {
  /** 行为模式：native=原生默认（不注入/不覆盖，对齐终端）；custom=下列参数真正生效。 */
  behaviorMode: BehaviorMode
  temperature: number
  topP: number
  maxTokens: number
  /** 上下文窗口长度（num_ctx）；0=沿用模型默认，与 maxTokens(num_predict) 不同。 */
  numCtx: number
  systemPrompt: string
  /** 思考等级：auto 跟随模型 / off 关闭 / low / medium / high。 */
  reasoningEffort: ReasoningEffort | ''
  launchAtLogin: boolean
  autoRecommend: boolean
  ragEnabled: boolean
  embeddingModel: string
  activeModelId: string | null
  /** 引擎空闲多少分钟后自动卸载（0 = 永不自动卸载）。 */
  idleTimeoutMinutes: number
  /** 在线模型目录来源。 */
  catalogSource: 'hf' | 'modelscope' | 'both'
  /** 用户自定义快捷提示词（可增删改查、拖动排序）。 */
  quickPrompts: QuickPrompt[]
  /** 自定义模型根目录；为空表示使用默认的 ~/.foru/models。 */
  modelsDir: string
  /** 思考总开关：关闭后对所有思考型模型强制关闭思考（含原生模式）。 */
  thinkingEnabled: boolean
  /** 极速模式（实验性）：加大 llama.cpp batch、一次性读入内存（--load-mode none）；失败自动回退。 */
  turboMode?: boolean
  /** llama.cpp 权重加载模式；auto/mmap 允许按需换页，权重大于物理内存也能加载。 */
  llamaLoadMode?: 'auto' | 'mmap' | 'none' | 'mlock' | 'mmap+mlock' | 'dio'
  /** llama.cpp 张量懒加载；on 需要 mmap。 */
  llamaLazyMode?: 'auto' | 'on' | 'off'
  /** 卸载到 GPU/Metal 的层数；0 = 纯 CPU，99 = 全部。 */
  llamaGpuLayers?: number
  /** -ot 张量缓冲覆盖，例如 per_layer_token_embd=CPU。 */
  llamaTensorOverrides?: string
  /** --n-cpu-moe：MoE 模型留在 CPU 的专家层数；0 = 交给 llama.cpp 自动。 */
  llamaNCpuMoe?: number
  /** 附加 llama-server 启动参数，例如 --temp 1.0 --min-p 0.01。 */
  llamaExtraArgs?: string
  /** 内置联网搜索总开关。开启后模型可自动调用 web_search。 */
  searchEnabled: boolean
  /** 搜索来源。 */
  searchProvider: SearchProvider
  /** 单次搜索注入的条数（1-10）。 */
  searchResultCount: number
  /** 发送给模型的最近会话消息数；越小首字延迟越低（4-60）。 */
  contextMessages: number
  /** Agent 单轮最多工具调用轮次。 */
  agentMaxRounds: number
  /** 单次读取文件的上限（KB）。 */
  agentMaxReadKb: number
  /** run_command 单条命令超时（秒）。 */
  agentShellTimeoutSecs: number
  /** 工作区清单最多收录的文件数。 */
  agentMaxIndexFiles: number
  /** 等待用户确认写文件/执行命令的超时（秒）；超时视为拒绝。 */
  agentApprovalTimeoutSecs: number
  /** 追加忽略的目录名（逗号分隔）。 */
  agentExcludedDirs: string
  /** 「提交前检查」默认运行的测试命令；留空则让用户手动填写。 */
  agentTestCommand: string
  /** 写操作后自动运行项目诊断；仅在工作区允许执行命令时生效。 */
  agentAutoDiagnose: boolean
  /** 回合首次写操作前自动建立工作区检查点，可在时间线里整体回退。 */
  agentAutoCheckpoint: boolean
  /** 无原生 tool calling 的本地模型使用内置 `<tool_call>` 文本协议。 */
  agentBuiltinTools: boolean
  /** 自动诊断命令；留空 = 按项目类型自动检测。 */
  agentDiagnoseCommand: string
  /** 子智能体使用的外部服务 id；与 agentSubagentModel 同时非空才生效，留空跟随主模型。 */
  agentSubagentProvider: string
  /** 子智能体的模型名。 */
  agentSubagentModel: string
  /** 同时进行的下载任务数（1-8）。 */
  downloadConcurrency: number
  /** 下载限速（KB/s，0 = 不限速），所有任务共享。 */
  downloadRateLimitKbps: number
  /** 重启后自动续传上次未完成的下载。 */
  downloadAutoResume: boolean
  /** 对外 OpenAI 兼容 API 服务（仅监听 127.0.0.1）。 */
  apiEnabled: boolean
  /** API 监听端口（默认 13300）。 */
  apiPort: number
  /** Bearer 令牌；开启且为空时后端自动生成一次。 */
  apiKey: string
  /** 点击窗口关闭按钮的行为：hide=隐藏到 Dock（默认）；quit=完全退出程序。 */
  closeAction: 'hide' | 'quit'
  /** 可拓展采样参数（仅在 custom 模式生效；0/null/空 = 不覆盖模型默认）。 */
  topK: number
  /** min_p：相对最高概率的采样阈值；null = 不覆盖。 */
  minP: number | null
  presencePenalty: number | null
  frequencyPenalty: number | null
  repeatPenalty: number | null
  seed: number
  stop: string[]
  /** 逃生舱：任意额外请求体字段（JSON 对象字符串），透传给推理后端。 */
  extraBodyJson: string
}

/** 在线目录搜索到的模型（Hugging Face / ModelScope）。 */
export interface OnlineModel {
  id: string
  name: string
  repo: string
  source: 'hf' | 'modelscope'
  paramsB: number | null
  likes: number | null
  downloads: number | null
  updatedAt: string | null
  tags: string[]
  /** 推断出的首选 GGUF 文件名（若有）。 */
  file: string | null
}

/** 外部服务的安装与运行状态。 */
export interface ServiceStatus {
  kind: string
  installed: boolean
  running: boolean
  /** 可执行的启动命令或 App 路径。 */
  launchHint: string | null
  /** 停止内置引擎时的结果提示（例如驻留模型卸载失败，权重可能仍占用内存）。 */
  message?: string | null
}

/** MCP 服务器配置：用户显式添加的本地 stdio 工具服务。 */
export interface McpServerConfig {
  name: string
  command: string
  args: string[]
  env: Record<string, string>
  enabled: boolean
}

/** MCP 服务器连接/工具发现状态。 */
export interface McpServerStatus {
  name: string
  enabled: boolean
  ok: boolean
  toolCount: number
  error: string
}

/** 已发现并暴露给 Agent 的 MCP 工具。 */
export interface McpToolInfo {
  server: string
  name: string
  fullName: string
  description: string
  inputSchema: unknown
  readOnly: boolean
}

/** LSP 语言服务器配置：模型只能使用，不能自行增删。 */
export interface LspServerConfig {
  name: string
  languageIds: string[]
  command: string
  args: string[]
  enabled: boolean
}

/** LSP 服务器可用性状态（不启动进程，只检查命令是否存在）。 */
export interface LspServerStatus {
  name: string
  enabled: boolean
  ok: boolean
  languages: string[]
  error: string
}

/** git worktree 任务隔离目录。 */
export interface WorktreeInfo {
  name: string
  path: string
  branch: string
  head: string
  active: boolean
  managed: boolean
  dirty: boolean
  status: string
  locked: boolean
}

/** worktree 创建/合并/删除的统一结果。 */
export interface WorktreeOutcome {
  ok: boolean
  message: string
  output: string
  worktree?: WorktreeInfo | null
}

/** 模型外部服务配置：内置预设 + 用户自定义。 */
export interface ProviderConfig {
  id: string
  name: string
  preset: string
  /** openai（/v1/chat/completions）或 ollama（/api/chat）。 */
  protocol: 'openai' | 'ollama' | string
  baseUrl: string
  apiKey: string
  modelsPath: string
  healthPath: string
  startCmd: string
  stopCmd: string
  builtin: boolean
  /** 用户是否实际添加或配置过；未配置的内置预设仅在添加服务时展示。 */
  configured: boolean
  /** 数据库是否登记过该外部服务的凭据引用（不含明文，由后端只读 SQLite 计算）。 */
  hasSecret?: boolean
  createdAt: number
}

/** 自定义外部服务服务的运行状态。 */
export interface ProviderServiceStatus {
  id: string
  running: boolean
  canStart: boolean
  owned: boolean
  /** 本机是否安装该服务（把"本地已有"置顶）。 */
  installed: boolean
  /** 是否已拉取到可加载模型（前端维护）。 */
  modelsLoaded: boolean
  message: string
}

export interface TokenUsage {
  promptTokens: number | null
  completionTokens: number | null
  totalTokens: number | null
}

export interface BootState {
  crashRecovered: boolean
  recoveredMessageCount: number
  recoveredDraft: string | null
  onboardingDone: boolean
  activeModelId: string | null
  openSessionId: string | null
}

export interface AttachmentRecord {
  id: string
  sessionId: string
  name: string
  path: string
  mime: string
  sizeBytes: number
  createdAt: number
  chunkCount: number
}

/** 资料库条目：应用自持的一份文档副本，跨会话复用。 */
export interface LibraryItem {
  id: string
  name: string
  path: string
  mime: string
  sizeBytes: number
  source: string
  createdAt: number
}

export interface ProviderConnection {
  baseUrl: string
  apiKey: string | null
  protocol: string
  label: string
  healthPath?: string | null
}

export interface SwitchTarget {
  modelId: string
  source: string
  path?: string | null
  format?: string | null
  sizeBytes?: number | null
  paramsB?: number | null
  /** 完整仓库名，运行时也展示真实来源。 */
  repo?: string | null
  provider?: ProviderConnection | null
  /** 显式重载：跳过「同模型已就绪」短路，强制重建引擎。 */
  forceReload?: boolean | null
  /** 加载时手动指定的上下文窗口（仅 GGUF / 内置 llama.cpp 生效）；空 = 自动。 */
  ctxOverride?: number | null
  /** 本次加载专用的 llama.cpp 参数（按模型保存，仅作用于该模型）。 */
  launch?: ModelLaunchOverrides | null
}

/**
 * 单个模型的 llama.cpp 加载参数。全部可选：未指定的字段回落到智能默认。
 * loadMode 的 `lowmem` 是 UI 语义值：展开为 mmap + 懒加载，并按模型大小自动决定
 * 是否把逐层词嵌入 / MoE 专家放到 CPU（小模型不会被拖慢）。
 */
export interface ModelLaunchOverrides {
  loadMode?: 'auto' | 'none' | 'mmap' | 'mlock' | 'mmap+mlock' | 'dio' | 'lowmem' | null
  gpuLayers?: number | null
  tensorOverrides?: string | null
  nCpuMoe?: number | null
  extraArgs?: string | null
}

/** 每个流式事件都带请求/会话/轮次 ID，用于丢弃过期或串会话的事件。 */
export interface ChatEventMeta {
  requestId: string
  sessionId: string
  turnId: string
}

/** 需要用户确认的工具操作（写文件 / 执行命令）。 */
export interface AgentApprovalRequest {
  id: string
  category: 'write' | 'run'
  tool: string
  path: string
  command: string
  /** 写文件为内容片段，修改文件为 old/new 差异，命令为命令本身。 */
  preview: string
  args: Record<string, unknown>
  /**
   * 可选：后端审批载荷当前未下发此字段；若后续内嵌 meta 则用它补充显示名与操作性质。
   * 缺省时一律回退到真实的 category / tool / args，不影响现有审批机制。
   */
  meta?: ToolMeta | null
}

/** 撤销条目：与后端 agent_undo_batch 的参数一一对应。 */
export interface UndoItem {
  path: string
  backup?: string | null
  action: 'created' | 'overwritten' | 'edited' | string
}

export interface UndoOutcome {
  restored: number
  deleted: number
  errors: string[]
}

/** 提交前检查：单个文件的 git 改动。 */
export interface GitChange {
  path: string
  /** M 修改 / A 新增 / D 删除 / R 重命名 / ?? 未跟踪 / UU 冲突。 */
  code: string
  staged: boolean
  added: number
  removed: number
}

/** 提交前检查：工作区 git 总览。 */
export interface GitOverview {
  isRepo: boolean
  branch: string
  changes: GitChange[]
  added: number
  removed: number
  /** 非仓库 / 未安装 git 时的说明文案。 */
  message: string
  truncated: boolean
}

/** 一个改动块（git hunk）。 */
export interface DiffHunk {
  /** 在该文件当前 diff 里的序号，撤销时按它定位。 */
  index: number
  /** `@@ -a,b +c,d @@` 原文。 */
  header: string
  /** header 后的上下文标题（git 常放函数名）。 */
  section: string
  added: number
  removed: number
  /** 原始行（保留 ' ' / '+' / '-' / '\' 前缀）。 */
  lines: string[]
}

/** 一个文件的全部改动块。 */
export interface FileHunks {
  path: string
  /** modified / added / deleted / renamed / binary。 */
  kind: string
  added: number
  removed: number
  /** 能否逐块撤销；新增/删除/重命名/二进制暂不支持。 */
  revertible: boolean
  note: string
  hunks: DiffHunk[]
}

/** 逐 hunk 审阅视图。 */
export interface GitHunks {
  isRepo: boolean
  staged: boolean
  message: string
  files: FileHunks[]
}

/** 工作区检查点：写操作前的整目录文本快照，可在时间线里整体回退。 */
export interface CheckpointMeta {
  id: string
  sessionId: string
  /** 触发这次修改的用户问题（截断短标签）。 */
  label: string
  createdAtMs: number
  fileCount: number
  bytes: number
  /** 快照触顶：回退只能恢复被快照到的部分。 */
  truncated: boolean
}

/** 回退检查点的结果。 */
export interface CheckpointRestore {
  restored: number
  removed: number
  errors: string[]
}

/** 检查点 diff 中的一行。行号为 1-based，缺失侧为 null。 */
export interface CheckpointDiffLine {
  kind: 'ctx' | 'add' | 'del' | string
  text: string
  oldLine: number | null
  newLine: number | null
}

/** 检查点 diff 中的改动块（带上下文）。 */
export interface CheckpointDiffHunk {
  header: string
  oldStart: number
  oldCount: number
  newStart: number
  newCount: number
  lines: CheckpointDiffLine[]
  added: number
  removed: number
}

/** 单个文件在两个检查点之间的差异。 */
export interface CheckpointFileDiff {
  path: string
  /** modified / added / removed。 */
  kind: string
  added: number
  removed: number
  hunks: CheckpointDiffHunk[]
  truncated: boolean
  note: string
}

/** 两个检查点之间的完整对比结果。任一侧的 id 可以是 `working`（当前工作区）。 */
export interface CheckpointDiff {
  fromId: string
  fromLabel: string
  toId: string
  toLabel: string
  files: CheckpointFileDiff[]
  fileCount: number
  added: number
  removed: number
  truncated: boolean
}

/** 一条结构化诊断（编译器 / 类型检查 / lint 的统一形态）。 */
export interface Diagnostic {
  /** 工作区相对路径。 */
  file: string
  /** 1-based 行号；0 = 工具未提供。 */
  line: number
  /** 1-based 列号；0 = 工具未提供。 */
  column: number
  /** error / warning / info。 */
  severity: string
  /** 规则号或错误码，例如 E0308 / TS2322 / no-unused-vars。 */
  code: string
  message: string
  /** 来源解析器：rustc / tsc / eslint / generic。 */
  source: string
}

/** 按级别统计的诊断数量。 */
export interface DiagnosticCounts {
  error: number
  warning: number
  info: number
}

/** 一次诊断运行的完整报告。 */
export interface DiagnosticReport {
  command: string
  label: string
  ok: boolean
  exitCode: number | null
  timedOut: boolean
  durationMs: number
  /** 命中的解析器标签；none = 未解析出结构化条目。 */
  parser: string
  diagnostics: Diagnostic[]
  counts: DiagnosticCounts
  /** 去重后的总条数（可能大于 diagnostics.length）。 */
  total: number
  truncated: boolean
  /** 与上次相比新增的条数。 */
  newCount: number
  /** 与上次相比已修复的条数。 */
  fixedCount: number
  /** 失败时的高信号原始输出摘要（结构化解析失败时兜底）。 */
  rawExcerpt: string
}

/** 自动检测出的诊断命令。 */
export interface DiagnosticCommand {
  command: string
  label: string
}

/** 检查命令（测试/构建/类型检查）的运行结果。 */
export interface TaskRun {
  command: string
  ok: boolean
  exitCode: number | null
  timedOut: boolean
  durationMs: number
  timeoutSecs: number
  stdout: string
  stderr: string
  /** 失败时的高信号摘要，用于回灌模型修复。 */
  errorSummary: string
  /** 失败分类：type / lint / test / build / timeout / unknown（通过时为空）。 */
  kind: string
  /** 定向修复提示：按分类告诉模型先看什么。 */
  repairHint: string
  /** 状态机状态：passed / failed / exhausted（已触顶）。 */
  status: string
  /** 本次验证周期内的第几次运行（跨重启累计）。 */
  attempts: number
  /** 是否已触顶：再自动修复也不会继续。 */
  exhausted: boolean
  /** 结构化诊断条目：前端分组展示、点击定位、一键修复都基于它。 */
  diagnostics: Diagnostic[]
  /** 按级别统计的诊断数量。 */
  diagnosticCounts: DiagnosticCounts
  /** 命中的解析器标签。 */
  parser: string
}

/** 一条验证状态：某会话某条检查命令的当前通过/失败情况（落库，可跨重启恢复）。 */
export interface AgentCheckState {
  sessionId: string
  command: string
  kind: string
  status: string
  attempts: number
  exitCode: number | null
  failureSummary: string
  updatedAt: number
}

export type ChatEvent =
  | { event: 'delta'; data: { meta: ChatEventMeta; text: string } }
  | { event: 'thinking'; data: { meta: ChatEventMeta; text: string } }
  | {
      event: 'replace'
      data: { meta: ChatEventMeta; text: string; thinking: string }
    }
  | { event: 'notice'; data: { meta: ChatEventMeta; message: string } }
  | {
      /** 等待阶段：模型加载中（loading）/ 已就绪等待首 token（waiting）。 */
      event: 'waiting'
      data: { meta: ChatEventMeta; stage: 'loading' | 'waiting' | string; message: string }
    }
  | { event: 'roundLimit'; data: { meta: ChatEventMeta; message: string } }
  | {
      event: 'approvalRequest'
      data: { meta: ChatEventMeta; request: AgentApprovalRequest }
    }
  | {
      event: 'approvalResolved'
      data: { meta: ChatEventMeta; requestId: string }
    }
  | {
      event: 'toolCallStart'
      data: { meta: ChatEventMeta; calls: unknown }
    }
  | {
      event: 'toolCall'
      data: { meta: ChatEventMeta; calls: unknown; results: unknown }
    }
  | {
      event: 'planUpdate'
      data: { meta: ChatEventMeta; steps: PlanStep[] }
    }
  | {
      event: 'contextUsage'
      data: {
        meta: ChatEventMeta
        /** 本轮真实请求的分段占用（后端估算 token）。 */
        segments: { label: string; tokens: number }[]
        total: number
        /** 上下文窗口上限；0 = 未配置。 */
        limit: number
      }
    }
  | {
      event: 'toolProgress'
      data: {
        meta: ChatEventMeta
        /** 对应 toolCallStart 里的 call id。 */
        callId: string
        /** stdout / stderr。 */
        stream: string
        chunk: string
      }
    }
  | {
      /** 写操作后自动诊断的结果：诊断面板据此展示并可一键让模型修复。 */
      event: 'diagnostics'
      data: { meta: ChatEventMeta; report: DiagnosticReport }
    }
  | {
      event: 'done'
      data: {
        meta: ChatEventMeta
        message: MessageRecord
        promptTokens: number | null
        completionTokens: number | null
        /** 命中提示缓存的 token 数；运行时不提供时为 null。 */
        cachedTokens?: number | null
      }
    }
  | {
      event: 'error'
      data: { meta: ChatEventMeta; message: string; partial: string }
    }
  | {
      event: 'cancelled'
      data: { meta: ChatEventMeta; message: MessageRecord | null }
    }

export interface DownloadRequest {
  repo?: string
  file?: string
  url?: string
  fileName?: string
  expectedSha256?: string | null
  preferMirror?: boolean
  source?: string
  revision?: string
  /** 多文件 bundle：MLX 目录，或 GGUF 主模型 + mmproj，落到同一子目录。 */
  files?: string[]
  /** bundle 子目录名；GGUF 模型包传主模型文件名，保证主模型与投影归属同一目录。 */
  bundleName?: string
  /** bundle 内按仓库相对路径分别校验 sha256。 */
  expectedSha256ByFile?: Record<string, string>
  /** 仅下载：落到 ~/.foru/downloads，不写模型库、不触发扫描。 */
  downloadOnly?: boolean
  /** 显式覆盖已存在的同名文件（仅「重新下载」按钮会设置）。 */
  overwriteExisting?: boolean
  /** 用户最初粘贴的原始地址；缺省时由 repo/source 生成规范仓库地址。 */
  originUrl?: string | null
}

export type DownloadEvent =
  | { event: 'starting'; data: { taskId: string; fileName: string } }
  | { event: 'started'; data: { taskId: string; fileName: string; total: number | null } }
  | {
      event: 'progress'
      data: {
        received: number
        total: number | null
        speedBps: number
        etaSecs: number | null
        percent: number
      }
    }
  | { event: 'verifying'; data: { progress: number } }
  | {
      event: 'done'
      data: {
        modelId: string
        path: string
        sha256: string
        sizeBytes: number
        fileName: string
      }
    }
  | { event: 'error'; data: { message: string } }
  | { event: 'cancelled'; data: { received: number } }
  | { event: 'paused'; data: { received: number } }
  | { event: 'resumed'; data: { received: number } }

export interface CheckItem {
  name: string
  ok: boolean
  detail: string
}

export interface SelfCheck {
  generatedAt: string
  appVersion: string
  arch: string
  hw: HardwareProfile
  dataDir: string
  dbOk: boolean
  sessions: number
  messages: number
  models: number
  engine: EngineStatus
  ollamaAvailable: boolean
  lmstudioAvailable: boolean
  logs: string[]
  checks: CheckItem[]
}

export interface DiagnosticsExport {
  path: string
  preview: string
}

/** 单轮请求诊断记录（脱敏，不含聊天正文）。 */
export interface RequestTrace {
  id: string
  sessionId: string
  modelId: string
  backend: string
  behaviorMode: string
  optionsSummary: string
  hasSystem: boolean
  hasTools: boolean
  messageCount: number
  startedAtMs: number
  /** 引擎侧首字延迟（ms）：锚点在引擎就绪之后，只含 prefill 与首字。 */
  ttftMs: number | null
  /** 端到端首字延迟（ms）：从按下发送到首个可见 token，含模型加载与提示词组装。 */
  ttftTotalMs: number | null
  durationMs: number
  promptTokens: number | null
  completionTokens: number | null
  thinkingChars: number
  finished: string
  error: string | null
}

/**
 * 后端 `infra/tool_metadata.rs` 序列化后的展示元数据（camelCase）。
 * 这是后端单一注册表的投影，前端不得再维护第二份工具名清单。
 * `meta = null` 表示动态工具（MCP 等）不在注册表内；字段缺省表示旧历史数据。
 */
export interface ToolMeta {
  name: string
  displayName: string
  /** read / write / run / plan / delegate / web / memory / lsp / worktree。未知值按 other 降级。 */
  category: string
  /** 是否会修改数据；只用于展示与统计，不参与授权。 */
  mutates: boolean
  /** 工具默认是否需要确认；不等于本次实际授权状态。 */
  requiresApproval: boolean
  /** 是否进入「智能体活动」时间线。 */
  inActivity: boolean
}

export interface ToolCallEntry {
  id: string
  name: string
  arguments: unknown
  result: unknown
  /** 后端随工具结果/历史记录下发的展示元数据；null=动态工具，缺省=旧数据。 */
  meta?: ToolMeta | null
  /** 运行状态：running=正在执行；缺省视为已完成（历史记录）。 */
  status?: 'running' | 'done' | 'failed'
  /** 前端记录的开始时间与耗时，用于展示每一步执行了多久。 */
  startedAt?: number
  durationMs?: number
  /** 执行中的实时输出（run_command 边跑边推）；结果到达后即清空。 */
  liveOutput?: { stdout: string; stderr: string }
  /** 本步所在那轮推理的 token 用量（后端附带，历史旧记录可能没有）。 */
  usage?: {
    promptTokens?: number | null
    completionTokens?: number | null
    cachedTokens?: number | null
  }
}

/** 模型能力档案：静态能力 + 推荐量化 + 机器适配评分。 */
export interface ModelProfile {
  modelId: string
  /** 同目录存在视觉投影（mmproj）。 */
  vision: boolean
  /** 同目录存在 MTP / 草稿权重，加载时启用投机解码。 */
  mtp: boolean
  /** 工具调用是否已实测支持；null = 尚未实测。 */
  tools: boolean | null
  toolsNote: string
  /** 按本机可用内存推荐的量化；与当前量化相同或无法推断时为 null。 */
  recommendedQuant: string | null
  /** 0-100 适配分，越高越轻松。 */
  fitScore: number
  fitLevel: 'easy' | 'comfortable' | 'tight' | 'impossible' | 'unknown' | string
  fitLabel: string
  fitDetail: string
}

/** 运行时中心配置：镜像源、版本固定与更新检查偏好。 */
export interface RuntimeConfig {
  /** auto | official | tsinghua | aliyun | custom */
  pipIndex: string
  pipCustom: string
  /** GitHub 下载失败时的代理前缀，如 https://ghproxy.net */
  githubProxy: string
  /** HF 下载是否优先走 hf-mirror.com（关闭时直连优先，镜像仍作兜底） */
  hfPreferMirror: boolean
  /** ModelScope 站点地址（官方或私有镜像/反代），留空走 www.modelscope.cn */
  modelscopeBase: string
  /** 在线目录搜索/解析的 HTTP/SOCKS 代理（如 http://127.0.0.1:7890），留空直连 */
  catalogProxy: string
  mistralrsVersion: string
  mlxVersion: string
  /** mlx-vlm 版本锁定：留空跟随内置下限（0.8.4+）；可填 GitHub 分支地址 */
  mlxVlmVersion: string
  onnxVersion: string
  autoCheck: boolean
  lastCheckAt: string
}

export interface RuntimeInfo {
  /** llamacpp | mlx | mlx-vlm | mistralrs | onnx | ollama */
  id: string
  name: string
  /** bundled | python | external */
  kind: string
  installed: boolean
  version: string
  latest: string
  path: string
  sizeBytes: number
  note: string
  canInstall: boolean
  /** 外部服务的安装方式（homebrew | standalone | unknown），其余运行时为空串。 */
  installMethod: string
}

/** 运行时中心「可安装版本」候选项，来自 GitHub releases.atom 实时解析。 */
export interface RuntimeVersionOption {
  /** 发布 tag，如 b13359 */
  version: string
  /** 纯数字构建号，用于排序与门槛判断 */
  build: number
  /** 发布日期 YYYY-MM-DD */
  releasedAt: string
}

/** 运行时安装进度事件（后端 Channel，结构见 Rust RuntimeInstallEvent）。 */
export type RuntimeInstallEvent =
  | { event: 'starting'; data: { runtimeId: string; version: string; message: string } }
  | {
      event: 'progress'
      data: {
        runtimeId: string
        phase: string
        received: number
        total: number
        percent: number
        speedBps: number
        /** pip 真实输出 / 阶段说明，可为空 */
        message?: string
      }
    }
  | { event: 'done'; data: { runtimeId: string; version: string } }
  | { event: 'failed'; data: { runtimeId: string; message: string } }

/** 单个模型架构（model_type）在本机 MLX 运行时里的支持情况。 */
export interface ArchSupport {
  modelType: string
  mlxLm: boolean
  mlxVlm: boolean
  /** mlx-lm / mlx-vlm / unsupported */
  backend: string
  /** 只有 mlx-vlm 有实现（mlx-lm 缺），需要 mlx-vlm 0.8.4+ 才有 */
  vlmOnly: boolean
}

export interface ServiceProbeResult {
  id: string
  reachable: boolean
  modelCount: number
  /** 运行中服务回报的版本（如 Ollama /api/version），读不到时为空串。 */
  version: string
  message: string
}

/** 网络与换源：用户选择；custom 时读 custom[category]。 */
export interface MirrorConfig {
  homebrew: string
  github: string
  python: string
  node: string
  rust: string
  go: string
  huggingface: string
  custom: Record<string, string>
  shellPath: string
  manageShell: boolean
  manageGit: boolean
  manageBrewRemote: boolean
  syncRuntime: boolean
  noAutoUpdate: boolean
  noEnvHints: boolean
  gitSshRewrite: boolean
  autoAccelerateLinks: boolean
}

export interface MirrorPreset {
  id: string
  category: string
  label: string
  note: string
  home: string
  probe: string
  values: Record<string, string>
}

export interface MirrorCategoryInfo {
  id: string
  label: string
  desc: string
  recommended: string
  official: string
}

export interface MirrorLink {
  label: string
  desc: string
  url: string
}

export interface MirrorCatalog {
  categories: MirrorCategoryInfo[]
  presets: MirrorPreset[]
  links: MirrorLink[]
}

export interface MirrorPlan {
  shellPath: string
  shellName: string
  envLines: Array<[string, string]>
  removals: string[]
  shellSnippet: string
  gitSnippet: string
  gitFileSnippet: string
  brewCommands: string[]
  conflicts: string[]
  preview: string
  needsRestartShell: boolean
}

export interface MirrorAction {
  step: string
  status: 'ok' | 'skipped' | 'failed' | string
  detail: string
}

export interface MirrorApplyResult {
  actions: MirrorAction[]
  backupDir: string
  historyId: string
  config: MirrorConfig
}

export interface MirrorStatus {
  shellPath: string
  shellExists: boolean
  managedBlock: boolean
  gitManaged: boolean
  brewInstalled: boolean
  brewPrefix: string
  brewRemotes: Record<string, string>
  effectiveEnv: Record<string, string>
  config: MirrorConfig
  appliedAt: string
  backupCount: number
  restoredAt: string
}

export interface MirrorBootstrap {
  catalog: MirrorCatalog
  status: MirrorStatus
  cache: MirrorCacheInfo | null
  cacheError: string
}

export interface MirrorProbeResult {
  url: string
  ok: boolean
  latencyMs: number
  status: number
  error: string
}

export interface MirrorCacheInfo {
  path: string
  exists: boolean
  bytes: number
  fileCount: number
  note: string
}

/** foru 命令行工具安装状态。 */
export interface CliInstallStatus {
  installed: boolean
  linkPath: string
  sourcePath: string
  inPath: boolean
  pathDir: string
  needsRehash: boolean
  sourceAvailable: boolean
  message: string
}

/** 可由 foru launch 一键配置的 AI Agent。 */
export interface CliAgentInfo {
  key: string
  display: string
  binary: string
  transport: 'chat' | 'responses' | 'anthropic' | 'gemini' | string
  runHint: string
}
