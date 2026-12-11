export type View = 'chat' | 'models' | 'settings' | 'diagnostics' | 'runtimes' | 'mirrors'

export interface SessionRecord {
  id: string
  title: string
  createdAt: number
  updatedAt: number
  modelId: string | null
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
}

export interface MessageRecord {
  id: string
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
  /** 可拓展采样参数：undefined/0 = 跟随全局；其余为会话级覆盖。 */
  topK?: number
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
  files: string[]
  /** 与 files 一一对应的单文件体积（字节）；平台未提供时为 null。 */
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
  /** 内置联网搜索总开关。开启后模型可自动调用 web_search。 */
  searchEnabled: boolean
  /** 搜索来源。 */
  searchProvider: SearchProvider
  /** 单次搜索注入的条数（1-10）。 */
  searchResultCount: number
  /** 发送给模型的最近会话消息数；越小首字延迟越低（4-60）。 */
  contextMessages: number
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
}

/** 模型服务商配置：内置预设 + 用户自定义。 */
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
  createdAt: number
}

/** 自定义服务商服务的运行状态。 */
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
}

/** 每个流式事件都带请求/会话/轮次 ID，用于丢弃过期或串会话的事件。 */
export interface ChatEventMeta {
  requestId: string
  sessionId: string
  turnId: string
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
      event: 'toolCall'
      data: { meta: ChatEventMeta; calls: unknown; results: unknown }
    }
  | {
      event: 'done'
      data: {
        meta: ChatEventMeta
        message: MessageRecord
        promptTokens: number | null
        completionTokens: number | null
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
  ttftMs: number | null
  durationMs: number
  promptTokens: number | null
  completionTokens: number | null
  thinkingChars: number
  finished: string
  error: string | null
}

export interface ToolCallEntry {
  id: string
  name: string
  arguments: unknown
  result: unknown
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
}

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
