import { create } from 'zustand'
import { parseToolMeta } from '../lib/agentTools'
import { chatStream, errorMessage, errorCode, ipc } from '../lib/ipc'
import { CommitBuffer } from '../lib/streamBatch'
import { parsePersistedStaged, stagedHasContent, type StagedState } from '../lib/staged'
import {
  forgetGroupPath,
  forgetWorkspaceUsedSessions,
  loadWorkspaceUsedSessions,
  markWorkspaceUsedSession,
  pushRecentWorkspace,
  rememberGroupPath,
  renameGroupPath,
} from '../lib/recentWorkspaces'
import { deriveTitle } from '../lib/utils'
import {
  EMPTY_THROUGHPUT,
  ThroughputMeter,
  type ThroughputSnapshot,
} from '../lib/throughput'
import type {
  AgentApprovalRequest,
  AppSettings,
  AttachmentRecord,
  ChatEvent,
  ChatSummaryRecord,
  DiagnosticReport,
  MessageRecord,
  PendingImage,
  ReasoningEffort,
  SessionConfig,
  SessionSummary,
  ToolCallEntry,
  WorkspaceSummary,
} from '../lib/types'
import { useModelsStore } from './models'
import { useSettingsStore } from './settings'
import { useUiStore } from './ui'

/**
 * send 的显式结果。编辑/重发回滚必须读它，不能读全局 error——
 * finally 里的队列补发会开启新一轮并立刻把 error 清空。
 */
export interface SendResult {
  ok: boolean
  error?: string
  /** 本轮发送开始时间，用于回滚时清理后端插入的新消息。 */
  startedAt: number
}

/** 当前生成的速率追踪器（不进入序列化状态）。 */
let throughputMeter: ThroughputMeter | null = null
/** 当前会话搜索词：无参刷新（生成结束/删除后）时复用，避免打断搜索结果。 */
let sessionQuery = ''
/** 会话切换序号：只允许最后一次选择写入消息、草稿与配置。 */
let sessionEpoch = 0
/** 正在进行的取消 Promise：调用方（如切换模型）必须等待它真正完成，而不是被首行守卫直接返回。 */
let stopPendingPromise: Promise<void> | null = null
/** 会话配置写序号 + 串行链：拖动滑块会高频调用 updateSessionConfig，
 *  串行化避免并发 IPC 乱序落库；序号保证只有最后一次写失败才回滚/提示，
 *  否则较早的失败会用旧快照覆盖期间已成功写入的新值。 */
let configWriteSeq = 0
let configWriteChain: Promise<void> = Promise.resolve()
/** 队列消费串行守卫：防止 ready 事件与上一轮 finally 同时触发重复出队。 */
let queueDraining = false
/** 补发失败后的有限退避重试：引擎已 ready 时不会再有 ready 事件驱动队列。 */
let queueRetryTimer: number | null = null
let queueRetryCount = 0
/**
 * 离开会话后发生的生成失败：按会话暂存，切回时展示。
 * 否则用户看到的是一条被删除的空占位，像「发了但模型没回应」。
 */
const pendingTurnErrors = new Map<string, string>()

/**
 * 自动压缩水位：记录上次自动压缩时的消息条数。
 * 同一水位附近不重复触发（继续聊 8 条后才允许下一次），避免长会话里抖动。
 */
const autoCompressMarks = new Map<string, number>()
/** 自动压缩阈值：prompt tokens 达到窗口的 85% 时兜底。 */
const AUTO_COMPRESS_RATIO = 0.85
/** 会话列表分页大小，与后端 `session_list` 默认 limit（300）保持一致。 */
const SESSION_PAGE_SIZE = 300
/** 会话打开时首屏加载的最近消息条数；更早的消息上滑时按页补齐。 */
const MESSAGE_PAGE_SIZE = 200

/** 按会话缓存未发送的附件暂存：切走再切回不应静默丢失内存中的图片/文件勾选。 */
const stagedBySession = new Map<string, StagedState>()
function rememberStaged(sessionId: string | null, state: StagedState) {
  if (!sessionId) return
  if (!stagedHasContent(state)) {
    stagedBySession.delete(sessionId)
    return
  }
  stagedBySession.delete(sessionId)
  stagedBySession.set(sessionId, {
    pendingImages: state.pendingImages,
    stagedAttachmentIds: state.stagedAttachmentIds,
    pendingFolderTag: state.pendingFolderTag,
  })
  // 防止长时间使用无限增长：只保留最近 24 个会话的暂存快照。
  while (stagedBySession.size > 24) {
    const oldest = stagedBySession.keys().next().value
    if (!oldest) break
    stagedBySession.delete(oldest)
  }
}

/**
 * 把暂存持久化到后端 KV（`staged:{session_id}`），与文本草稿同机制。
 * 内存缓存只兜「进程内切会话」，落盘兜「重启后恢复」——待发送图片此前
 * 只在内存里，应用一关就丢。只在切会话时写一次，不做高频防抖，
 * 避免图片 data URL 反复整串写库。
 */
function persistStaged(sessionId: string, state: StagedState) {
  void ipc.chatSetStaged(sessionId, stagedHasContent(state) ? JSON.stringify(state) : '')
    .catch(() => undefined)
}

/**
 * 回滚「编辑/重新生成」的破坏性截断：把快照消息写回数据库与内存。
 * 在 send 失败时调用，保证用户原文不因引擎/网络故障永久丢失。
 */
async function rollbackTruncation(
  snapshot: MessageRecord[],
  at: number,
  cleanup?: { sessionId: string; afterMs: number },
): Promise<void> {
  try {
    await ipc.messagesRestore(snapshot, cleanup)
  } catch {
    // 数据库恢复失败时仍尝试恢复内存，至少当前会话可见原文。
  }
  const snapIds = new Set(snapshot.map((m) => m.id))
  // 会话守卫：编辑/重新生成的生成耗时较长，期间用户可能已切到别的会话。
  // 此时当前 messages 属于另一个会话，把旧会话快照 slice/apend 进来会截断并污染
  // 新会话界面（DB 侧因 messagesRestore 带了 sessionId 是对的，不能因此动内存）。
  const targetSessionId = cleanup?.sessionId ?? snapshot[0]?.sessionId
  if (targetSessionId && useChatStore.getState().currentId !== targetSessionId) {
    return
  }
  useChatStore.setState((s) => ({
    messages: [
      ...s.messages.filter((m) => !snapIds.has(m.id)).slice(0, at),
      ...snapshot,
    ],
    error: null,
  }))
}
/** 排队项补发时的一次性参数覆盖：send 读取后立刻清空，不污染普通发送。 */
let queuedDispatchOverride: PreparedSend | null = null

/** 排队项：模型加载窗口期或生成过程中缓冲的用户输入，条件满足后按序补发。 */
interface QueuedSend {
  id: string
  content: string
  images: string[]
  /** 图片文件名：只在前端内存里保留，用于消息内联显示图片卡片。 */
  imageNames: string[]
  attachmentIds: string[]
  /** 附件文件名：队列面板里显示「📎 N 个文件」，不必展开会话才知道带了什么。 */
  attachmentNames: string[]
  folderTag: string | null
  sessionId: string
  /** 入队时的会话名：队列跨会话存在，跨会话时要标出这条是发给谁的。 */
  sessionTitle: string
  /** 入队时间：用于面板里显示先后顺序。 */
  createdAt: number
}

/** 排队项补发时复用 send 的事件处理逻辑，跳过重新收集图片/附件/会话。 */
interface PreparedSend {
  images: string[]
  imageNames: string[]
  attachmentIds: string[]
  sessionId: string
  folderTag: string | null
}

function now() {
  return Date.now()
}

/** 解析消息里的图片列表（data URL 数组）；解析失败按空列表处理。 */
function parseImageUrls(imagesJson: string | null | undefined): string[] {
  if (!imagesJson) return []
  try {
    const parsed: unknown = JSON.parse(imagesJson)
    if (!Array.isArray(parsed)) return []
    return parsed.filter((item): item is string => typeof item === 'string' && item.length > 0)
  } catch {
    return []
  }
}

/** 单张待发图片上限，与 Composer 的 HTML5 粘贴校验保持一致（20MB 原始字节）。 */
const MAX_PENDING_IMAGE_BYTES = 20 * 1024 * 1024

/** 由 data URL 估算原始图片字节数：base64 膨胀约 4/3，去掉头部后按 3/4 折算。 */
function dataUrlBytes(dataUrl: string): number {
  const comma = dataUrl.indexOf(',')
  const payloadLen = comma >= 0 ? dataUrl.length - comma - 1 : dataUrl.length
  return Math.floor(payloadLen * 3 / 4)
}

/**
 * 历史图片的压缩覆盖表：后端按最近优先从数据库取历史图，
 * 这里把前端已加载的消息图片按 id 传给后端，让发送前统一降采样生效。
 */
function historyImageOverrides(messages: MessageRecord[], sessionId: string): Record<string, string[]> {
  const out: Record<string, string[]> = {}
  for (const message of messages) {
    if (message.sessionId !== sessionId || !message.imagesJson) continue
    try {
      const parsed: unknown = JSON.parse(message.imagesJson)
      if (Array.isArray(parsed) && parsed.length > 0) {
        out[message.id] = parsed.map((url) => String(url))
      }
    } catch {
      // 旧数据里的非法 JSON 交给后端原样忽略，不阻断本轮发送。
    }
  }
  return out
}

function localMessage(
  sessionId: string,
  role: MessageRecord['role'],
  content: string,
): MessageRecord {
  const id = `local-${role}-${crypto.randomUUID()}`
  return {
    id,
    // 渲染键与业务 id 同源：生成结束后业务 id 会换成后端主键，渲染键保持不变。
    localKey: id,
    sessionId,
    role,
    content,
    tokenCount: null,
    createdAt: now(),
    toolCallsJson: null,
    thinking: null,
  }
}

function parseToolCalls(results: unknown): ToolCallEntry[] {
  if (!Array.isArray(results)) return []
  return results.map((raw) => {
    const item = raw as Record<string, unknown>
    const failed =
      !!item.result &&
      typeof item.result === 'object' &&
      typeof (item.result as { error?: unknown }).error === 'string'
    const usage = item.usage && typeof item.usage === 'object'
      ? item.usage as ToolCallEntry['usage']
      : undefined
    return {
      id: String(item.id ?? crypto.randomUUID()),
      name: String(item.name ?? 'tool'),
      arguments: item.arguments,
      result: item.result,
      // 后端 tool_entry 已内嵌 meta：原样规整后交给组件，避免前端再维护工具名清单。
      // 旧结果没有该字段时保留 undefined，MCP 动态工具的 null 也照原样透传。
      meta: parseToolMeta(item.meta),
      status: failed ? 'failed' : 'done',
      durationMs: typeof item.durationMs === 'number' ? item.durationMs : undefined,
      usage,
    }
  })
}

/** 模型原始 tool_calls → 进行中卡片；arguments 兼容 JSON 字符串与对象。 */
function parseToolStarts(calls: unknown): ToolCallEntry[] {
  if (!Array.isArray(calls)) return []
  return calls.map((raw, index) => {
    const item = raw as Record<string, unknown>
    const fn = (item.function ?? {}) as Record<string, unknown>
    const args = fn.arguments ?? item.arguments
    let parsed: unknown = args
    if (typeof args === 'string') {
      try {
        parsed = JSON.parse(args)
      } catch {
        parsed = args
      }
    }
    return {
      id: String(item.id ?? `call_${index}`),
      name: String(fn.name ?? item.name ?? 'tool'),
      arguments: parsed,
      result: undefined,
      status: 'running' as const,
      startedAt: Date.now(),
    }
  })
}

/** 合并工具结果：优先按 id 匹配进行中的卡片，其次按同名工具匹配。 */
function mergeToolResults(current: ToolCallEntry[], incoming: ToolCallEntry[]): ToolCallEntry[] {
  const next = [...current]
  for (const entry of incoming) {
    let index = next.findIndex(
      (item) => item.status === 'running' && item.id === entry.id,
    )
    if (index < 0) {
      const sameArgs = JSON.stringify(entry.arguments)
      index = next.findIndex(
        (item) =>
          item.status === 'running' &&
          item.name === entry.name &&
          JSON.stringify(item.arguments) === sameArgs,
      )
    }
    if (index < 0) {
      index = next.findIndex(
        (item) => item.status === 'running' && item.name === entry.name,
      )
    }
    if (index >= 0) {
      const startedAt = next[index].startedAt
      next[index] = {
        ...entry,
        startedAt,
        durationMs:
          entry.durationMs ?? (startedAt ? Date.now() - startedAt : undefined),
      }
    } else {
      next.push(entry)
    }
  }
  return next
}

function attachmentIdsForMessage(message: MessageRecord, attachments: AttachmentRecord[]): string[] {
  if (!message.attachmentIdsJson) {
    return attachments.filter((item) => item.createdAt <= message.createdAt).map((item) => item.id)
  }
  try {
    const parsed: unknown = JSON.parse(message.attachmentIdsJson)
    return Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === 'string') : []
  } catch {
    return []
  }
}

/** 会话 → 来源文件夹名：文件夹附件发出后用于左侧分组。仅存本机，不参与请求协议。 */
const FOLDER_MAP_KEY = 'foru-session-folders'
/** 上限：每个会话一条，防止长期运行后 localStorage 无限增长。 */
const FOLDER_MAP_LIMIT = 500
/** 只保留最近写入的条目；load 与 save 都修剪，避免旧条目永久占位让新标签写不进去。 */
function pruneFolderMap(map: Record<string, string>): Record<string, string> {
  const keys = Object.keys(map)
  if (keys.length <= FOLDER_MAP_LIMIT) return map
  return Object.fromEntries(keys.slice(-FOLDER_MAP_LIMIT).map((key) => [key, map[key]]))
}
function loadFolderMap(): Record<string, string> {
  try {
    const raw = localStorage.getItem(FOLDER_MAP_KEY)
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    return pruneFolderMap(Object.fromEntries(
      Object.entries(parsed as Record<string, unknown>).filter(
        (entry): entry is [string, string] => typeof entry[1] === 'string',
      ),
    ))
  } catch {
    return {}
  }
}
function saveFolderMap(map: Record<string, string>) {
  try { localStorage.setItem(FOLDER_MAP_KEY, JSON.stringify(pruneFolderMap(map))) } catch { /* 非浏览器环境忽略 */ }
}
/** 删除会话时同步移除分组条目，避免与会话列表脱节的僵尸记录。 */
function withoutFolderTags(map: Record<string, string>, ids: string[]): Record<string, string> {
  if (ids.length === 0) return map
  const idSet = new Set(ids)
  return Object.fromEntries(Object.entries(map).filter(([key]) => !idSet.has(key)))
}
/** 从本地绝对路径里取最后一段作为分组名。 */
function folderLabel(path: string): string {
  const parts = path.replace(/\\/g, '/').split('/').filter(Boolean)
  return parts[parts.length - 1] || '未命名文件夹'
}

interface ChatState {
  sessions: SessionSummary[]
  /** 每个会话的来源文件夹名（发送带文件夹的对话后写入）。 */
  folderTags: Record<string, string>
  /** 曾挂载过工作区的会话：移除工作区后仍保留重新选择入口。 */
  workspaceUsedSessions: Record<string, boolean>
  /** 当前输入框里选中的文件夹，随下一条消息一并归入分组。 */
  pendingFolderTag: string | null
  currentId: string | null
  messages: MessageRecord[]
  attachments: AttachmentRecord[]
  /** 本次尚未随消息发送的附件 id。发送后清空，附件仍保留在会话中供检索。 */
  stagedAttachmentIds: string[]
  /** 待发送的图片队列：粘贴/拖入/选择的图片先入队，随下一条消息一起发送。 */
  pendingImages: PendingImage[]
  /** 当前会话的模型配置（右栏可编辑）。 */
  sessionConfig: SessionConfig | null
  /** 当前会话的上下文压缩摘要；null = 未压缩。原始消息仍在数据库中。 */
  summary: ChatSummaryRecord | null
  /** 是否正在生成摘要（压缩上下文）。 */
  compressing: boolean
  /**
   * 压缩当前会话的上下文：保留最近若干条，更早的消息交给模型生成摘要。
   * silent = true 时不弹提示（自动兜底使用）。返回是否成功生成摘要。
   */
  compressContext: (options?: { silent?: boolean }) => Promise<boolean>
  /** 本会话临时的思考档位覆盖；null = 跟随会话/全局设置。 */
  thinkingOverride: ReasoningEffort | null
  setThinkingOverride: (level: ReasoningEffort | null) => void
  /** 会话配置写入状态：右栏据此就地显示「已保存 / 保存失败」。 */
  configSaving: boolean
  configError: string | null
  streaming: boolean
  /** 用户主动取消生成的累计次数；自动修复循环据此识别中止信号。 */
  abortTick: number
  streamId: string | null
  /** 正在生成的会话：切到别的会话时生成转后台，回来可续看实时输出。 */
  streamSessionId: string | null
  thinking: string
  toolCalls: ToolCallEntry[]
  /** 等待用户确认的工具操作；null = 当前没有待审批请求。 */
  pendingApproval: AgentApprovalRequest | null
  /** 审批响应在途：防止用户连点导致同一请求被重复回应，且提交期间禁用按钮。 */
  approvalResponding: boolean
  /** 工具轮次已耗尽的助手消息 id：该气泡展示「继续执行」入口。 */
  continueFor: string | null
  /** 回应审批：仅本次允许 / 本会话允许此类 / 拒绝。 */
  respondApproval: (decision: 'allow' | 'allow_session' | 'deny') => Promise<void>
  error: string | null
  ttftMs: number | null
  /** 本轮发送时刻（performance.now）。首个 token 到达前用于展示「已等待 N 秒」。 */
  streamStartedAt: number | null
  /**
   * 首 token 前的等待阶段文案（后端 Waiting 事件）：模型加载中 / 已就绪生成中。
   * null = 后端尚未上报（或已开始输出）。占位气泡据此给出比秒数更有意义的状态。
   */
  waitStage: 'loading' | 'waiting' | null
  waitMessage: string | null
  promptTokens: number | null
  completionTokens: number | null
  /** 命中提示缓存的 token 数；运行时不上报时为 null（界面显示「未提供」）。 */
  cachedTokens: number | null
  /** 最近若干轮的上下文占用（prompt tokens），用于展示增长趋势。 */
  contextTrend: number[]
  /**
   * 本轮真实请求的分段占用（后端估算）：系统提示 / 历史 / 工具结果 / 本轮输入。
   * null = 还没发过请求；比前端预估更可信，尤其是工具结果被算进去了。
   */
  contextUsage: {
    segments: { label: string; tokens: number }[]
    total: number
    limit: number
  } | null
  /** 当前会话工作区的扫描摘要：上下文 HUD 用来估算工作区清单的 token 开销。 */
  workspaceSummary: WorkspaceSummary | null
  /** 最近一次自动诊断的报告：非空时执行过程里会出现「诊断」入口。 */
  diagnostics: DiagnosticReport | null
  /** 实时生成速率快照（生成中持续更新）。 */
  throughput: ThroughputSnapshot
  /** 供 UI 定时刷新瞬时速率（滑动窗口在无新 delta 时也会衰减）。 */
  tickThroughput: () => void
  loading: boolean
  draft: string
  setDraft: (draft: string) => void
  loadSessions: (query?: string) => Promise<void>
  /** 是否还有未加载的会话页（首屏 300 条之后）。 */
  sessionsHasMore: boolean
  /** 追加下一页会话（offset = 当前已加载条数）；无更多时直接返回。 */
  loadMoreSessions: () => Promise<void>
  /** 当前会话是否还有未加载的更早消息（首屏只取最近一页）。 */
  hasOlderMessages: boolean
  /** 上滑加载更早一页消息，拼到数组头部；无更多时直接返回。 */
  loadOlderMessages: () => Promise<void>
  /** 更早消息加载中（防重复触发）。 */
  loadingOlder: boolean
  selectSession: (id: string) => Promise<void>
  /** 新建会话；pendingFolderTag 可显式指定首条消息归属分组，null 表示普通对话。 */
  createSession: (options?: { pendingFolderTag?: string | null }) => Promise<string | null>
  /** 从既有会话派生新会话（分支）并切换过去；uptoMessageId 可选，表示分叉点。 */
  forkSession: (sourceId: string, uptoMessageId?: string) => Promise<string | null>
  /** 复制会话为独立副本并切换过去（无血缘，区别于派生分支）。 */
  copySession: (sourceId: string) => Promise<string | null>
  /** 从派生分支跳回原会话并定位到分叉消息。 */
  jumpToParent: () => Promise<void>
  /** 编辑一条用户消息：截断该消息及其后所有消息，用新内容重新发送。
   *  images 为编辑态最终的图片列表（data URL）；省略时沿用原消息的图片。
   *  attachmentIds 为编辑态最终保留的附件 id；省略时沿用原消息的附件。 */
  editMessage: (
    messageId: string,
    newContent: string,
    settings: AppSettings,
    images?: string[],
    attachmentIds?: string[],
  ) => Promise<boolean>
  /** 重新发送一条用户消息：恢复文本、图片与附件并追加新对话，不删除原记录。 */
  resendMessage: (messageId: string, settings: AppSettings) => Promise<void>
  renameSession: (id: string, title: string) => Promise<void>
  /** 应用后端 AI 生成的标题（后端已持久化，这里只同步本地列表）。 */
  applyGeneratedTitle: (id: string, title: string) => void
  /** 首轮对话完成后触发 AI 标题生成；失败静默保留本地兜底标题。 */
  maybeGenerateTitle: (sessionId: string, fallbackTitle: string) => Promise<void>
  deleteSession: (id: string) => Promise<void>
  deleteSessions: (ids: string[]) => Promise<void>
  exportSession: (id: string) => Promise<string | null>
  refreshAttachments: () => Promise<void>
  addAttachment: (path: string) => Promise<void>
  removeAttachment: (id: string) => Promise<void>
  /** 把当前所有未消费附件标记为待发送（用于切换会话后的恢复场景）。 */
  stageAllAttachments: () => void
  clearStagedAttachments: () => void
  /** turnSettings 允许编辑/重新生成沿用该轮记录下来的思考档位。 */
  send: (
    content: string,
    settings: AppSettings,
    turnSettings?: { thinkingLevel?: ReasoningEffort | null },
  ) => Promise<SendResult>
  /** 模型加载窗口期或生成过程中把用户输入缓冲下来，不插入消息、不进入 streaming。 */
  enqueueSend: (content: string) => Promise<void>
  /** 插队：把该条提到队首，下一轮先发。 */
  promoteQueued: (id: string) => void
  /** 删除单条排队消息。 */
  removeQueued: (id: string) => void
  /** 编辑排队消息的正文。 */
  updateQueued: (id: string, content: string) => void
  /** 取消全部排队输入；不影响正在进行的生成。 */
  cancelQueued: () => void
  /** 手动重试排队消息（重置退避计数后立即补发）。 */
  retryQueued: () => Promise<void>
  /** 引擎 ready 后按序补发队列；由 App 的 engine:status 订阅与 send 收尾共同驱动。 */
  drainQueue: () => Promise<void>
  queuedSends: QueuedSend[]
  /** 删除单条消息（含图片/工具卡片）；本地与后端同步移除。 */
  deleteMessage: (messageId: string) => Promise<void>
  /** 重新生成：删除该助手消息及其对应的用户消息后，用相同内容重新发送。 */
  regenerate: (
    assistantMessageId: string,
    settings: AppSettings,
    /** 显式指定本轮思考档位；用于「跳过思考」这类需要强制关闭的入口。 */
    forceThinking?: ReasoningEffort | null,
  ) => Promise<void>
  stop: () => Promise<void>
  addPendingImage: (name: string, dataUrl: string) => void
  addPendingImages: (items: Array<{ name: string; dataUrl: string }>) => void
  removePendingImage: (id: string) => void
  clearPendingImages: () => void
  /** 勾选 / 取消勾选某个已索引附件，让它随下一条消息发送。 */
  toggleStagedAttachment: (id: string) => void
  /** 设置本条消息所属分组（未发送前可改）。 */
  setPendingFolderTag: (tag: string | null) => void
  loadSessionConfig: () => Promise<void>
  updateSessionConfig: (patch: Partial<SessionConfig>) => Promise<void>
  addFolderAttachments: (path: string) => Promise<void>
  /** 设置/清除本会话工作区；设置时自动开启智能体，groupName 可保留重命名后的分组名。 */
  setWorkspacePath: (path: string | null, options?: { groupName?: string }) => Promise<void>
  /** 同步工作区扫描摘要给上下文 HUD（RightPanel 扫描完成后调用）。 */
  setWorkspaceSummary: (summary: WorkspaceSummary | null) => void
  /** 发送后把当前会话标记为来自该文件夹，供左侧「分组」使用。 */
  tagSessionFolder: (sessionId: string, folder: string) => void
  /** 重命名分组（只改归属标签） */
  renameFolder: (from: string, to: string) => void
  /** 解散分组（只解除归属，不删会话） */
  deleteFolder: (name: string) => void
  /** 移出分组（会话回到「普通对话」）。 */
  untagSessionFolder: (sessionId: string) => void
  clearError: () => void
}

/**
 * 上下文接近窗口上限时的自动兜底压缩。
 * 只在本轮成功结束后调用；同一水位附近不重复触发（继续聊 8 条后才允许下一次）。
 */
function maybeAutoCompress(sessionId: string, promptTokens: number | null) {
  if (promptTokens === null) return
  const state = useChatStore.getState()
  if (state.currentId !== sessionId || state.streaming || state.compressing) return
  const settings = useSettingsStore.getState().settings
  const activeCtx = useModelsStore.getState().engine.activeCtx ?? 0
  const window = activeCtx || settings.numCtx || 0
  if (window <= 0 || promptTokens < window * AUTO_COMPRESS_RATIO) return
  const mark = autoCompressMarks.get(sessionId)
  if (mark !== undefined && state.messages.length - mark < 8) return
  // 消息太少时压缩没有意义（例如单轮超长输入）。
  if (state.messages.length < 12) return
  void useChatStore.getState().compressContext({ silent: true }).then((ok) => {
    if (ok) {
      useUiStore.getState().toast('info', '上下文接近上限，已自动把早期对话压缩为摘要')
    }
  })
}

/** 流结束/失败时收尾仍处于 running 的卡片，避免一直转圈。 */
function settleToolCalls(calls: ToolCallEntry[], status: 'done' | 'failed'): ToolCallEntry[] {
  return calls.map((call) =>
    call.status === 'running'
      ? {
          ...call,
          status,
          durationMs: call.startedAt ? Date.now() - call.startedAt : undefined,
        }
      : call,
  )
}

/** 思考标签的闭合/开场写法：模型可能只输出闭合标签（开场标签在模板里）。 */
export const THINK_CLOSERS = ['</thinking>', '</think>', '＜/thinking＞', '＜/think＞']
export const THINK_OPENERS = ['<thinking>', '<think>', '＜thinking＞', '＜think＞']

/**
 * 拆出「孤儿闭合标签」：没有开场标签、却出现 `</think>` 时，
 * 标签前的内容其实是模型推理，标签本身不该出现在正文里。
 * 返回 null 表示没有该问题（含正常成对标签的情况，交给后端解析）。
 */
export function splitOrphanThink(text: string): { thinking: string; content: string } | null {
  if (THINK_OPENERS.some((tag) => text.includes(tag))) return null
  let at = -1
  let matched = ''
  for (const tag of THINK_CLOSERS) {
    const index = text.indexOf(tag)
    if (index >= 0 && (at < 0 || index < at)) {
      at = index
      matched = tag
    }
  }
  if (at < 0) return null
  return { thinking: text.slice(0, at), content: text.slice(at + matched.length) }
}

/**
 * 重叠窗口长度 = 最长思考标签字符数 - 1。增量扫描只在新到达文本上做检测，
 * 保留这段重叠可捕获「跨 delta 边界被拆开」的标签（如 `<thi` + `nk>`）。
 */
const LEAK_SCAN_OVERLAP =
  Math.max(...THINK_OPENERS.map((t) => t.length), ...THINK_CLOSERS.map((t) => t.length)) - 1

/**
 * 思考标签泄漏的增量检测器。
 *
 * splitOrphanThink(produced) 原本在每个 delta 都对累积全文跑 4 次 opener +
 * 4 次 closer 的全串搜索，随输出增长为 O(n²)：长回答后段每个 token 都要
 * 反复扫描上万字符。本检测器只在新到达文本（含重叠窗口）上判断「是否可能
 * 出现标签」，绝大多数无标签的 delta 因此从 8 次全串扫描降为 4 次短串扫描；
 * 只有真正出现标签候选时才让调用方对 produced 做一次全量 split（低频）。
 *
 * 语义与「每个 delta 调用一次 splitOrphanThink(当时的 produced)」完全一致：
 * - produced 一旦出现过 opener，恒不拆分（正常思考流走 thinking 通道）；
 * - 否则出现 closer 时返回 true，由调用方全量 split，成功后 reset 重建基线。
 */
export function createLeakScanner() {
  let scannedUpTo = 0
  let openerSeen = false

  return {
    /** produced 被整体替换/截断后调用，重新建立扫描基线。 */
    reset() {
      scannedUpTo = 0
      openerSeen = false
    },
    /** delta 追加到 produced 后调用；true 表示应对 produced 做一次全量 splitOrphanThink。 */
    needsFullSplit(produced: string): boolean {
      // 从重叠窗口起点扫描，覆盖跨 delta 边界被拆开的标签。
      const from = Math.max(0, scannedUpTo - LEAK_SCAN_OVERLAP)
      const fresh = produced.slice(from)
      if (!openerSeen && THINK_OPENERS.some((tag) => fresh.includes(tag))) {
        openerSeen = true
      }
      scannedUpTo = produced.length
      // 有 opener → splitOrphanThink 恒返回 null，无需全量扫描。
      if (openerSeen) return false
      return THINK_CLOSERS.some((tag) => fresh.includes(tag))
    },
  }
}

/** 历史消息兜底：把历史上被当成正文落库的推理搬到思考字段。 */
function repairThinkLeak(message: MessageRecord): MessageRecord {
  if (message.role !== 'assistant') return message
  const split = splitOrphanThink(message.content)
  if (!split) return message
  return {
    ...message,
    content: split.content.trimStart(),
    thinking: split.thinking.trim()
      ? `${message.thinking ?? ''}${split.thinking}`
      : message.thinking,
  }
}

/**
 * 引用 token 在第一个标点处截断（保留 `.` 文件名与 `:` 行号 / git:diff）。
 * 中文里 `@src/a.rs，还有` 这种粘连很常见，只去掉末尾标点会带进「，还有」。
 */
export function cleanWorkspaceRef(raw: string): string {
  return (raw.split(/[\s，。；、！？（）【】「」『』《》,;!?()[\]{}<>"'`]/)[0] ?? '').replace(/[.:]+$/, '')
}

/** 从正文里提取 `@相对路径` 形式的显式引用（去重，最多 8 个，与后端上限一致）。 */
export function extractWorkspaceRefs(text: string): string[] {
  const refs: string[] = []
  for (const match of text.matchAll(/@([^\s@]+)/g)) {
    const path = cleanWorkspaceRef(match[1])
    if (!path || refs.includes(path)) continue
    refs.push(path)
  }
  return refs.slice(0, 8)
}

/** 手动压缩上下文的唯一可用条件（自动兜底走 12 条 + 窗口水位，不复用此选择器）。 */
export const COMPRESS_MIN_MESSAGES = 8
export function selectCanCompress(state: Pick<ChatState, 'currentId' | 'streaming' | 'compressing' | 'messages'>): boolean {
  return !!state.currentId && !state.streaming && !state.compressing && state.messages.length >= COMPRESS_MIN_MESSAGES
}

export const useChatStore = create<ChatState>((set, get) => ({
  sessions: [],
  sessionsHasMore: false,
  hasOlderMessages: false,
  loadingOlder: false,
  folderTags: loadFolderMap(),
  workspaceUsedSessions: loadWorkspaceUsedSessions(),
  pendingFolderTag: null,
  currentId: null,
  messages: [],
  attachments: [],
  stagedAttachmentIds: [],
  pendingImages: [],
  sessionConfig: null,
  summary: null,
  compressing: false,
  thinkingOverride: null,
  setThinkingOverride: (level) => set({ thinkingOverride: level }),
  configSaving: false,
  configError: null,
  queuedSends: [],
  streaming: false,
  abortTick: 0,
  streamId: null,
  streamSessionId: null,
  thinking: '',
  toolCalls: [],
  pendingApproval: null,
  approvalResponding: false,
  continueFor: null,
  error: null,
  ttftMs: null,
  streamStartedAt: null,
  waitStage: null,
  waitMessage: null,
  promptTokens: null,
  completionTokens: null,
  cachedTokens: null,
  contextTrend: [],
  /** 本轮真实请求的分段占用；切换会话时清空，避免串到上一个会话。 */
  contextUsage: null,
  workspaceSummary: null,
  diagnostics: null,
  throughput: EMPTY_THROUGHPUT,
  tickThroughput: () => {
    if (!throughputMeter) return
    set({ throughput: throughputMeter.snapshot() })
  },
  loading: false,
  draft: '',

  setDraft: (draft) => set({ draft }),

  loadSessions: async (query) => {
    // 显式传参（含空串）即更新当前搜索词；无参刷新则复用，避免生成/删除后闪回全量。
    if (query !== undefined) sessionQuery = query.trim()
    try {
      // 把搜索词交给后端 FTS：后端有全量索引，能命中列表 300 条之外的历史会话。
      const sessions = await ipc.sessions(sessionQuery || undefined)
      // 满页即认为可能还有下一页；不满页说明已到底。loadMoreSessions 据此决定是否继续拉。
      set({ sessions, sessionsHasMore: sessions.length >= SESSION_PAGE_SIZE })
    } catch (error) {
      useUiStore.getState().toast('error', `读取会话失败：${errorMessage(error)}`)
    }
  },

  loadMoreSessions: async () => {
    if (!get().sessionsHasMore) return
    const offset = get().sessions.length
    try {
      const more = await ipc.sessions(sessionQuery || undefined, SESSION_PAGE_SIZE, offset)
      if (more.length === 0) {
        set({ sessionsHasMore: false })
        return
      }
      // 追加时按 id 去重：生成/删除期间列表可能已变化，避免重复条目。
      const seen = new Set(get().sessions.map((s) => s.id))
      const fresh = more.filter((s) => !seen.has(s.id))
      set({
        sessions: [...get().sessions, ...fresh],
        sessionsHasMore: more.length >= SESSION_PAGE_SIZE,
      })
    } catch (error) {
      useUiStore.getState().toast('error', `读取更多会话失败：${errorMessage(error)}`)
    }
  },

  loadOlderMessages: async () => {
    const sessionId = get().currentId
    if (!sessionId || !get().hasOlderMessages || get().loadingOlder) return
    const anchor = get().messages[0]
    if (!anchor) return
    set({ loadingOlder: true })
    try {
      const older = await ipc.sessionMessagesBefore(sessionId, anchor.id, MESSAGE_PAGE_SIZE)
      if (get().currentId !== sessionId) return
      if (older.length === 0) {
        set({ hasOlderMessages: false, loadingOlder: false })
        return
      }
      const seen = new Set(get().messages.map((m) => m.id))
      const fresh = older.filter((m) => !seen.has(m.id)).map(repairThinkLeak)
      set({
        messages: [...fresh, ...get().messages],
        hasOlderMessages: older.length >= MESSAGE_PAGE_SIZE,
        loadingOlder: false,
      })
    } catch {
      set({ loadingOlder: false })
    }
  },

  selectSession: async (id) => {
    const epoch = ++sessionEpoch
    // 切换会话不再中断生成：本轮回复转入后台继续——delta 被 handle 的
    // 会话守卫丢弃，终态事件做后台收尾并提示；正文由后端照常落库，
    // 切回该会话即可看到完整回复。
    if (!get().streamId) throughputMeter = null
    // 把旧会话的未保存草稿先落回它自己的 KV，防止串写到即将切换的会话。
    const prevId = get().currentId
    const prevDraft = get().draft
    if (prevId && prevId !== id) {
      if (prevDraft.trim()) void ipc.chatSetDraft(prevId, prevDraft).catch(() => undefined)
      // 图片切走时同时写内存缓存（即时恢复）与后端 KV（重启后恢复）。
      const current = get()
      const staged = {
        pendingImages: current.pendingImages,
        stagedAttachmentIds: current.stagedAttachmentIds,
        pendingFolderTag: current.pendingFolderTag,
      }
      rememberStaged(prevId, staged)
      persistStaged(prevId, staged)
    }
    const restoredStaged = stagedBySession.get(id)
    stagedBySession.delete(id)
    set({
      currentId: id,
      loading: true,
      summary: null,
      compressing: false,
      // 思考档位是会话内临时覆盖：切走即失效，避免把 A 会话的选择带进 B。
      thinkingOverride: null,
      // 离开期间本会话的生成失败要带回来，不能静默。
      error: pendingTurnErrors.get(id) ?? null,
      thinking: '',
      // 工具卡片属于「一次生成」的瞬态：不清空会把上一次的工具卡片带进下一次生成。
      toolCalls: [],
      // 审批弹窗只属于触发它的那一轮，切会话必须关闭。
      pendingApproval: null,
      ttftMs: null,
      streamStartedAt: null,
      waitStage: null,
      waitMessage: null,
      promptTokens: null,
      completionTokens: null,
      cachedTokens: null,
      // 占用趋势属于会话：切换会话必须清空，否则会混入上一个会话的曲线。
      contextTrend: [],
      contextUsage: null,
      // 诊断报告属于「一次生成」的瞬态：切会话必须清空，避免串到别的会话。
      diagnostics: null,
      throughput: EMPTY_THROUGHPUT,
      pendingImages: restoredStaged?.pendingImages ?? [],
      // 按会话恢复未发送的附件/文件夹标签；新会话仍从空开始。
      stagedAttachmentIds: restoredStaged?.stagedAttachmentIds ?? [],
      pendingFolderTag: restoredStaged?.pendingFolderTag ?? null,
      // 先清空本地草稿：新会话的草稿在下方从后端恢复，期间禁止防抖保存串写。
      draft: '',
      hasOlderMessages: false,
      loadingOlder: false,
    })
    try {
      const [detail, savedDraft, summary, savedStagedRaw] = await Promise.all([
        // 首屏只取最近一页：长会话不再把全部消息（含 base64 图片）读进内存，
        // 更早的消息由 MessageList 上滑时按页补齐。
        ipc.sessionDetail(id, MESSAGE_PAGE_SIZE),
        ipc.chatGetDraft(id).catch(() => null),
        ipc.chatSummaryGet(id).catch(() => null),
        ipc.chatGetStaged(id).catch(() => null),
      ])
      if (epoch !== sessionEpoch || get().currentId !== id) return
      // 会话可能已被其它操作删除，detail 为空时安全降级为空消息，避免崩溃。
      // 历史里可能存着「推理被当正文」的旧消息，加载时统一矫正一次。
      const restored = (detail?.messages ?? []).map(repairThinkLeak)
      // 内存缓存优先（切会话刚落盘的最新状态）；无内存缓存时用后端 KV 恢复，
      // 覆盖应用重启后待发送图片丢失的缺口。
      const persistedStaged = restoredStaged ?? parsePersistedStaged(savedStagedRaw)
      if (persistedStaged) {
        set({
          pendingImages: persistedStaged.pendingImages,
          stagedAttachmentIds: persistedStaged.stagedAttachmentIds,
          pendingFolderTag: persistedStaged.pendingFolderTag,
        })
      }
      set({
        messages: restored,
        draft: savedDraft ?? '',
        summary,
        // 满页即认为可能还有更早的消息；不满页说明已加载全部。
        hasOlderMessages: restored.length >= MESSAGE_PAGE_SIZE,
      })
      // 切回仍在生成的会话：补回占位气泡（id 与 streamId 一致），
      // 后续 delta/思考/终态事件恢复实时写入，用户看到接着长的回复。
      const live = get()
      if (live.streamId && live.streamSessionId === id
        && !restored.some((m) => m.id === live.streamId)) {
        const placeholderId = live.streamId
        set((state) => ({
          messages: [...state.messages, {
            ...localMessage(id, 'assistant', ''),
            id: placeholderId,
          }],
        }))
      }
      void ipc.setOpenSession(id)
      await Promise.all([get().refreshAttachments(), get().loadSessionConfig()])
      useUiStore.getState().focusComposer()
    } catch (error) {
      if (epoch !== sessionEpoch || get().currentId !== id) return
      useUiStore.getState().toast('error', errorMessage(error))
      set({ messages: [] })
    } finally {
      if (epoch === sessionEpoch && get().currentId === id) set({ loading: false })
    }
  },

  createSession: async (options) => {
    // 空会话复用：还没发过消息就反复点「新对话」，不再堆新的空会话，直接留在当前。
    // 关键：只复用「确实存在于会话列表中」的空会话。删光会话后 currentId 可能仍
    // 指向已删除的 id（不在 sessions 里），此时必须新建，否则会把失效 id 当成
    // 空会话复用，导致后续发送报「会话不存在」。
    const cur = get().currentId
    const curRec = cur ? get().sessions.find((s) => s.id === cur) : null
    if (curRec && !get().streaming && get().messages.length === 0
      && (curRec.messageCount ?? 0) === 0) {
      // 复用空会话时也要按本次入口刷新待归组标签：分组「+」归组，主「新对话」归普通对话。
      if (options?.pendingFolderTag !== undefined) set({ pendingFolderTag: options.pendingFolderTag })
      void ipc.setOpenSession(curRec.id)
      useUiStore.getState().focusComposer()
      return curRec.id
    }
    const epoch = ++sessionEpoch
    try {
      // 生成期间新建会话：与切换会话同口径——不再打断，原回复转后台继续；
      // 新会话里的发送由 Composer 自动排队，本轮结束后按队列补发。
      if (!get().streamId) throughputMeter = null
      if (epoch !== sessionEpoch) return null
      // 旧会话的未保存草稿先落回它自己的 KV，再进入全新会话。
      const prevId = get().currentId
      const prevDraft = get().draft
      if (prevId && prevDraft.trim()) {
        void ipc.chatSetDraft(prevId, prevDraft).catch(() => undefined)
      }
      if (prevId) {
        const current = get()
        const staged = {
          pendingImages: current.pendingImages,
          stagedAttachmentIds: current.stagedAttachmentIds,
          pendingFolderTag: current.pendingFolderTag,
        }
        rememberStaged(prevId, staged)
        persistStaged(prevId, staged)
      }
      const session = await ipc.sessionCreate()
      if (epoch !== sessionEpoch) return null
      // 防御：后端异常或 IPC 返回空时不要访问 session.id，避免崩溃。
      if (!session || !session.id) {
        throw new Error('后端未返回新会话')
      }
      const summary: SessionSummary = { ...session, messageCount: 0, lastMessage: null }
      set((state) => ({
        sessions: [summary, ...state.sessions.filter((s) => s.id !== session.id)],
        currentId: session.id,
        messages: [],
        attachments: [],
        stagedAttachmentIds: [],
        pendingFolderTag: options?.pendingFolderTag ?? null,
        pendingImages: [],
        sessionConfig: null,
        summary: null,
        compressing: false,
        thinkingOverride: null,
        draft: '',
        error: null,
        thinking: '',
        toolCalls: [],
        pendingApproval: null,
        ttftMs: null,
        streamStartedAt: null,
        waitStage: null,
        waitMessage: null,
        promptTokens: null,
        completionTokens: null,
        cachedTokens: null,
        contextTrend: [],
        diagnostics: null,
        throughput: EMPTY_THROUGHPUT,
      }))
      throughputMeter = null
      void ipc.setOpenSession(session.id)
      void get().loadSessionConfig()
      useUiStore.getState().focusComposer()
      return session.id
    } catch (error) {
      useUiStore.getState().toast('error', `新建会话失败：${errorMessage(error)}`)
      return null
    }
  },

  forkSession: async (sourceId, uptoMessageId) => {
    try {
      const created = await ipc.sessionFork(sourceId, uptoMessageId)
      if (!created?.id) throw new Error('后端未返回派生会话')
      await get().loadSessions()
      await get().selectSession(created.id)
      const where = created.forkMessageId ? '，可从头部跳回原处' : ''
      useUiStore.getState().toast('success', `已创建分支「${created.title}」${where}`)
      return created.id
    } catch (error) {
      useUiStore.getState().toast('error', `派生会话失败：${errorMessage(error)}`)
      return null
    }
  },

  copySession: async (sourceId) => {
    try {
      const created = await ipc.sessionCopy(sourceId)
      if (!created?.id) throw new Error('后端未返回副本会话')
      await get().loadSessions()
      await get().selectSession(created.id)
      useUiStore.getState().toast('success', `已复制为「${created.title}」`)
      return created.id
    } catch (error) {
      useUiStore.getState().toast('error', `复制会话失败：${errorMessage(error)}`)
      return null
    }
  },

  jumpToParent: async () => {
    const current = get().sessions.find((s) => s.id === get().currentId)
    const parentId = current?.parentSessionId
    if (!parentId) return
    const forkMessageId = current?.forkMessageId
    // 父会话可能已被删除：先确认它还在，否则给出明确提示而不是跳到空视图。
    const parentExists = get().sessions.some((s) => s.id === parentId)
      || !!(await ipc.sessionDetail(parentId).catch(() => null))
    if (!parentExists) {
      useUiStore.getState().toast('info', '原会话已被删除，无法跳回')
      return
    }
    await get().selectSession(parentId)
    // selectSession 完成后消息已 set；跳转在 MessageList 的 messageIds effect 里消费。
    if (forkMessageId) useUiStore.getState().requestJump(forkMessageId)
  },

  editMessage: async (messageId, newContent, settings, imagesOverride, attachmentIdsOverride) => {
    if (get().streaming) return false
    const trimmed = newContent.trim()
    const list = get().messages
    const idx = list.findIndex((m) => m.id === messageId)
    if (idx < 0 || list[idx].role !== 'user') return false

    // 图片：编辑态若动过图（增删），以编辑态结果为准；否则沿用原消息的图片
    // （编辑文字不应丢掉随消息发送的图片）。
    let images: PendingImage[] = []
    const source = imagesOverride ?? parseImageUrls(list[idx].imagesJson)
    images = source.map((dataUrl, i) => ({
      id: `edit-${crypto.randomUUID()}-${i}`,
      name: list[idx].imageNames?.[i] ?? `图片 ${i + 1}`,
      dataUrl,
    }))
    // 附件同理：编辑态删过文件就以编辑态结果为准，否则原样保留（md 等文件不会静默丢失）。
    const attachmentIds = attachmentIdsOverride ?? attachmentIdsForMessage(list[idx], get().attachments)
    // 纯图片 / 纯附件消息允许没有文字：把「（图片）」占位清掉后仍可照常重发。
    if (!trimmed && images.length === 0 && attachmentIds.length === 0) return false
    // 必须在破坏性截断之前校验：输入框待发图片 + 原消息图片合并后超过后端 8 张
    // 上限时，若照常发送会整轮失败，用户新暂存的多张图片还会被 send 清空且无法回滚。
    if (get().pendingImages.length + images.length > 8) {
      useUiStore.getState().toast('info', '待发送图片与编辑消息的图片合计超过 8 张，请先发送或移除输入框中的图片')
      return false
    }
    // 破坏性截断前留快照：从目标消息到末尾全部消息。send 失败时用它回滚，
    // 避免「原文已删、新消息没发出」造成不可撤销的数据丢失。
    const removedSnapshot = list.slice(idx)
    // 会话守卫：messagesTruncate 是异步 IPC，等待期间用户可能已切到别的会话。
    // 截断后若照常 slice 内存并 send，会把 A 的消息数组截掉并把编辑内容发进 B。
    const originSessionId = get().currentId
    const epoch = sessionEpoch
    try {
      // 删除这条用户消息及其后全部消息（旧回复），再以新内容重新走发送链路。
      await ipc.messagesTruncate(messageId)
    } catch (error) {
      useUiStore.getState().toast('error', `编辑失败：${errorMessage(error)}`)
      return false
    }
    if (epoch !== sessionEpoch || get().currentId !== originSessionId) {
      // 会话已切换：DB 截断对原会话仍有效，把它回滚回去，避免误删；
      // 但不再动当前内存（已属另一会话），也不发送。
      await ipc.messagesRestore(removedSnapshot, originSessionId
        ? { sessionId: originSessionId, afterMs: Date.now() }
        : undefined)
      useUiStore.getState().toast('info', '会话已切换，编辑已取消，原消息已保留')
      return false
    }
    // 截断可能删到已压缩区间，后端会同步失效摘要；异步拉取真实状态。
    if (originSessionId) {
      void ipc.chatSummaryGet(originSessionId)
        .then((next) => {
          if (get().currentId === originSessionId) set({ summary: next })
        })
        .catch(() => undefined)
    }
    set((state) => ({
      messages: state.messages.slice(0, idx),
      pendingImages: [...state.pendingImages, ...images],
      stagedAttachmentIds: [...new Set([...state.stagedAttachmentIds, ...attachmentIds])],
    }))
    const result = await get().send(trimmed, settings)
    // 必须读 send 的显式结果：全局 error 会被队列补发的新一轮清空。
    if (!result.ok) {
      await rollbackTruncation(removedSnapshot, idx, {
        sessionId: list[idx].sessionId,
        afterMs: result.startedAt,
      })
      useUiStore.getState().toast('error', '编辑发送失败，已恢复原消息')
      return false
    }
    return true
  },

  resendMessage: async (messageId, settings) => {
    if (get().streaming) return
    const state = get()
    const message = state.messages.find((item) => item.id === messageId)
    if (!message || message.role !== 'user') return
    if (state.draft.trim() || state.pendingImages.length > 0 || state.stagedAttachmentIds.length > 0 || state.pendingFolderTag) {
      useUiStore.getState().toast('info', '输入框还有未发送内容，请先发送或清空后再重新发送')
      return
    }

    let images: PendingImage[] = []
    if (message.imagesJson) {
      try {
        const parsed: unknown = JSON.parse(message.imagesJson)
        if (Array.isArray(parsed)) {
          images = parsed.filter((item): item is string => typeof item === 'string').slice(0, 8).map((dataUrl, index) => ({
            id: `resend-${crypto.randomUUID()}-${index}`,
            name: `图片 ${index + 1}`,
            dataUrl,
          }))
        }
      } catch {
        images = []
      }
    }
    const content = message.content === '（图片）' ? '' : message.content.trim()
    if (!content && images.length === 0) {
      useUiStore.getState().toast('error', '这条消息没有可重新发送的内容')
      return
    }

    const originalIds = attachmentIdsForMessage(message, state.attachments)
    const availableIds = new Set(state.attachments.map((item) => item.id))
    const restoredIds = [...new Set(originalIds)].filter((id) => availableIds.has(id))
    const missingCount = new Set(originalIds).size - restoredIds.length

    set({ pendingImages: images, stagedAttachmentIds: restoredIds, pendingFolderTag: null })
    // 必须先发再按结果提示：早期实现在 send 前就报「已重新发送」，send 失败时
    // 用户被骗以为成功。失败时内容仍留在输入框，明确告知以便重试。
    const result = await get().send(content, settings)
    if (!result.ok) {
      useUiStore.getState().toast('error', '重新发送失败，内容仍保留在输入框，请重试')
      return
    }
    useUiStore.getState().toast(
      missingCount > 0 ? 'info' : 'success',
      missingCount > 0
        ? `已重新发送；${missingCount} 个原附件已从会话移除，本次使用剩余附件`
        : '已重新发送，原消息与历史记录保留',
    )
  },

  renameSession: async (id, title) => {
    const trimmed = title.trim()
    if (!trimmed) return
    try {
      await ipc.sessionRename(id, trimmed)
      set((state) => ({
        sessions: state.sessions.map((s) => (s.id === id ? { ...s, title: trimmed } : s)),
      }))
    } catch (error) {
      useUiStore.getState().toast('error', errorMessage(error))
    }
  },

  applyGeneratedTitle: (id, title) => {
    const clean = title.trim()
    if (!clean) return
    set((state) => ({
      sessions: state.sessions.map((s) => (s.id === id ? { ...s, title: clean } : s)),
    }))
  },

  maybeGenerateTitle: async (sessionId, fallbackTitle) => {
    // 标题是后台短任务：稍等片刻再触发，让本轮 chat_send 释放模型锁、并把首字
    // 让给用户可能紧接着发出的下一条消息。若这期间用户又开始新对话，则跳过，
    // 避免标题任务与用户对话抢同一个模型、拖慢下一条的首字。
    await new Promise((resolve) => window.setTimeout(resolve, 1200))
    if (get().streaming || get().currentId !== sessionId) return
    try {
      const title = await ipc.sessionGenerateTitle(sessionId, fallbackTitle)
      if (title) get().applyGeneratedTitle(sessionId, title)
    } catch {
      // AI 标题失败时保留前端 deriveTitle 兜底，不打扰用户。
    }
  },

  deleteSession: async (id) => {
    try {
      await ipc.sessionDelete(id)
      const remaining = get().sessions.filter((s) => s.id !== id)
      const nextFolderTags = withoutFolderTags(get().folderTags, [id])
      saveFolderMap(nextFolderTags)
      forgetWorkspaceUsedSessions([id])
      set({ sessions: remaining, folderTags: nextFolderTags, workspaceUsedSessions: loadWorkspaceUsedSessions() })
      if (get().currentId === id) {
        if (remaining.length > 0) {
          await get().selectSession(remaining[0].id)
        } else {
          await get().createSession()
        }
      }
    } catch (error) {
      useUiStore.getState().toast('error', errorMessage(error))
    }
  },

  deleteSessions: async (ids) => {
    if (ids.length === 0) return
    try {
      const count = await ipc.deleteSessions(ids)
      const idSet = new Set(ids)
      const remaining = get().sessions.filter((s) => !idSet.has(s.id))
      const nextFolderTags = withoutFolderTags(get().folderTags, ids)
      saveFolderMap(nextFolderTags)
      forgetWorkspaceUsedSessions(ids)
      set({ sessions: remaining, folderTags: nextFolderTags, workspaceUsedSessions: loadWorkspaceUsedSessions() })
      if (get().currentId && idSet.has(get().currentId!)) {
        if (remaining.length > 0) {
          await get().selectSession(remaining[0].id)
        } else {
          await get().createSession()
        }
      }
      useUiStore.getState().toast('success', `已删除 ${count} 个会话`)
    } catch (error) {
      useUiStore.getState().toast('error', `批量删除失败：${errorMessage(error)}`)
    }
  },

  exportSession: async (id) => {
    try {
      return await ipc.exportSession(id)
    } catch (error) {
      useUiStore.getState().toast('error', `导出失败：${errorMessage(error)}`)
      return null
    }
  },

  refreshAttachments: async () => {
    const sessionId = get().currentId
    const epoch = sessionEpoch
    if (!sessionId) {
      set({ attachments: [] })
      return
    }
    try {
      const attachments = await ipc.attachments(sessionId)
      if (epoch === sessionEpoch && get().currentId === sessionId) set({ attachments })
    } catch (error) {
      // 刷新失败保留已暂存的附件，不清空列表；给出可见错误与重试入口。
      if (epoch === sessionEpoch && get().currentId === sessionId) {
        useUiStore.getState().toast('error', `刷新附件列表失败：${errorMessage(error)}`, {
          label: '重试',
          onClick: () => void get().refreshAttachments(),
        })
      }
    }
  },

  addAttachment: async (path) => {
    let sessionId = get().currentId
    if (!sessionId) sessionId = await get().createSession()
    if (!sessionId) return
    const before = new Set(get().attachments.map((item) => item.id))
    const epoch = sessionEpoch
    try {
      await ipc.attach(sessionId, path)
      // 附件写入的会话与当前视图会话可能已不一致：此刻的 attachments 属于别的会话，
      // 不能据此计算 added 并把它们暂存进当前消息。
      if (epoch !== sessionEpoch || get().currentId !== sessionId) return
      await get().refreshAttachments()
      const added = get().attachments.filter((item) => !before.has(item.id)).map((item) => item.id)
      set((state) => ({ stagedAttachmentIds: [...state.stagedAttachmentIds, ...added] }))
      useUiStore.getState().toast('success', '附件已索引，将随下一条消息发送')
    } catch (error) {
      useUiStore.getState().toast('error', errorMessage(error))
    }
  },

  removeAttachment: async (id) => {
    try {
      await ipc.detach(id)
      await get().refreshAttachments()
      set((state) => ({ stagedAttachmentIds: state.stagedAttachmentIds.filter((item) => item !== id) }))
    } catch (error) {
      useUiStore.getState().toast('error', errorMessage(error))
    }
  },

  stageAllAttachments: () => set((state) => ({ stagedAttachmentIds: state.attachments.map((item) => item.id) })),

  clearStagedAttachments: () => set({ stagedAttachmentIds: [], pendingFolderTag: null }),

  send: async (content, settings, turnSettings) => {
    const trimmed = content.trim()
    const sendStartedAt = Date.now()
    let sendError: string | null = null
    // 排队补发：一次性取出快照参数，且不触碰用户此刻新输入的草稿/图片/附件。
    const override = queuedDispatchOverride
    queuedDispatchOverride = null
    // 待发送图片随本条消息一起走；纯图片（无文字）也允许发送。
    const pending = get().pendingImages
    const images = override ? override.images : pending.map((item) => item.dataUrl)
    // 文件名不落库（后端只存 data URL），仅用于本轮消息里的图片卡片标签。
    const imageNames = override ? override.imageNames : pending.map((item) => item.name)
    if ((!trimmed && images.length === 0) || get().streaming) {
      return { ok: false, error: '没有可发送的内容', startedAt: sendStartedAt }
    }
    let sessionId = override?.sessionId ?? get().currentId
    // 会话失效兜底：currentId 可能仍指向一个已被删除的会话（例如用户删光了
    // 全部会话），此时直接发送会被后端以「会话不存在」拒绝。发送前校验它是否
    // 仍在会话列表中，失效则视为无会话，交给下方自动新建，避免把错误抛给用户。
    // 注意 override（编辑/重发/排队补发）携带的会话也要校验，防止补发到失效会话。
    if (sessionId && !get().sessions.some((s) => s.id === sessionId)) {
      sessionId = null
    }
    // 新会话不在侧栏列表中，结束时需全量拉一次把它带进来；已有会话则在
    // 本函数内增量更新摘要，不必每轮重拉（避免 300 行 × 2 子查询 + 侧栏整树重渲染）。
    const wasNewSession = !get().sessions.some((s) => s.id === sessionId)
    if (!sessionId) {
      sessionId = await get().createSession()
      // 创建会话是异步窗口：期间用户可能切换/新建会话。此时绝对不能把消息
      // 写进创建出来的会话，否则用户会在另一个会话里凭空看到内容。
      if (sessionId && get().currentId !== sessionId) {
        return { ok: false, error: '会话已切换，请重新发送', startedAt: sendStartedAt }
      }
    }
    if (!sessionId) {
      return { ok: false, error: '无法创建会话', startedAt: sendStartedAt }
    }

    const attachmentIds = override
      ? override.attachmentIds
      : [...new Set(get().stagedAttachmentIds)]
    const titleCandidate = deriveTitle(trimmed)
    const sessionBefore = get().sessions.find((s) => s.id === sessionId)
    const shouldAutoTitle = !sessionBefore || sessionBefore.title === '新对话'
    const finalTitle = shouldAutoTitle ? titleCandidate : sessionBefore?.title ?? titleCandidate
    // 续跑标记含零宽字符，气泡里显示成可读文案；发给后端的仍是原标记。
    const displayContent = trimmed.includes('\u200Bforu:continue\u200B')
      ? '继续执行未完成的任务'
      : trimmed
    const userMessage: MessageRecord = {
      ...localMessage(sessionId, 'user', displayContent || '（图片）'),
      imagesJson: images.length > 0 ? JSON.stringify(images) : null,
      imageNames: images.length > 0 ? imageNames : null,
      attachmentIdsJson: JSON.stringify(attachmentIds),
    }
    // 本轮实际下发的思考档位：编辑/重新生成可显式沿用该轮记录；
    // 否则按「会话临时覆盖 > 本会话配置 > 跟随全局」解析。
    const sessionCfg = get().sessionConfig
    const sessionLevel = sessionCfg?.useGlobal === false ? sessionCfg.reasoningEffort : ''
    const thinkingLevel: ReasoningEffort | null = turnSettings?.thinkingLevel
      ?? get().thinkingOverride
      ?? (sessionLevel || null)
    const assistantId = `local-assistant-${crypto.randomUUID()}`
    const assistantMessage: MessageRecord = {
      ...localMessage(sessionId, 'assistant', ''),
      id: assistantId,
      localKey: assistantId,
      thinkingLevel,
    }
    // 文件夹附件随本条消息发出：把会话归入以文件夹命名的分组。
    const sentFolderTag = override ? override.folderTag : get().pendingFolderTag
    const nextFolderTags = sentFolderTag
      ? { ...get().folderTags, [sessionId]: sentFolderTag }
      : get().folderTags
    if (sentFolderTag) saveFolderMap(nextFolderTags)
    set((state) => ({
      folderTags: nextFolderTags,
      // 排队补发时用户可能已在输入框写了新内容，不清这些字段。
      pendingFolderTag: override ? state.pendingFolderTag : null,
      messages: [...state.messages, userMessage, assistantMessage],
      streaming: true,
      streamId: assistantId,
      streamSessionId: sessionId,
      thinking: '',
      toolCalls: [],
      // 新一轮开始：清空上一轮的诊断报告，避免面板显示旧会话的错误。
      diagnostics: null,
      pendingApproval: null,
      // 新一轮开始：上一条消息的「继续执行」入口失效，避免误点到旧轮次。
      continueFor: null,
      error: null,
      ttftMs: null,
      streamStartedAt: now(),
      waitStage: null,
      waitMessage: null,
      promptTokens: null,
      completionTokens: null,
      cachedTokens: null,
      throughput: EMPTY_THROUGHPUT,
      draft: override ? state.draft : '',
      pendingImages: override ? state.pendingImages : [],
      // 附件已随本条消息进入会话检索，输入框的暂存托盘立即收起。
      stagedAttachmentIds: override ? state.stagedAttachmentIds : [],
      sessions: state.sessions.map((s) =>
        s.id === sessionId
          ? {
              ...s,
              lastMessage: trimmed || '（图片）',
              messageCount: s.messageCount + 2,
              updatedAt: now(),
              title: finalTitle,
            }
          : s,
      ),
    }))
    void ipc.chatSetDraft(sessionId, '')
    // 图片/附件已随本条消息发出，落盘暂存同步清掉，避免重启后复活。
    void ipc.chatSetStaged(sessionId, '').catch(() => undefined)
    // 自动生成的标题立即持久化，重启后侧栏与顶栏保持一致。
    if (shouldAutoTitle) {
      void ipc.sessionRename(sessionId, finalTitle).catch(() => undefined)
    }

    const startedAt = performance.now()
    throughputMeter = new ThroughputMeter()
    const leakScanner = createLeakScanner()
    let firstOutput = true
    let produced = ''
    let producedThinking = ''
    // 思考耗时打点：首个思考 token 到达 → 首个正文 token 到达的间隔。
    // 只展示「真实推理耗时」，不含 prompt eval 与排队。
    let thinkingStartAt: number | null = null
    let thinkingDurationMs: number | null = null

    // 没有任何输出就失败时，移除占位的空助手消息，避免显示"（模型未返回内容）"。
    const removeEmptyAssistant = () => {
      set((state) => ({
        messages: state.messages.filter(
          (m) => !(m.id === assistantId && !m.content.trim() && !m.thinking && !m.toolCallsJson),
        ),
      }))
    }

    // 流式增量合并提交：本地模型按 token 推送 delta，逐个 set() 会让每个 token
    // 都复制一遍整条消息数组并触发整棵消息树重渲染。这里把增量攒批提交
    // （32ms ≈ 两帧），提交时只替换「正在流式的那一条」消息对象，
    // 历史消息引用保持不变，MessageBubble 的 React.memo 才能真正跳过重渲染。
    // 关键约束：done / cancelled / error 到达前必须 flush，否则最后几个 token 会丢。
    const buffer = new CommitBuffer<{ content?: string; thinking?: string; thinkingDurationMs?: number | null }>({
      delayMs: 32,
      emit: (patch) => {
        // 兜底：用户切走会话后，本轮缓冲里可能还留着未提交的增量。此时若还
        // 把它提交进「当前会话」的消息数组，会凭空改写另一条会话的消息，
        // 还会让 messages 引用变化触发一串无谓重渲染。
        if (get().currentId !== sessionId || get().streamId !== assistantId) return
        const snapshot = throughputMeter?.snapshot() ?? EMPTY_THROUGHPUT
        set((state) => {
          const next: Partial<ChatState> = { throughput: snapshot }
          if (patch.thinking !== undefined) {
            // 思考也要落在全局：只写消息时，报错/取消清空 streamId 后气泡
            // 拿不到推理；只写全局时，同理。两者都写才能兜住异常结束。
            next.thinking = patch.thinking
          }
          // 单次遍历同时应用三个字段。原先每帧对整条数组 map 三次（每个字段
          // 一次），merge 回填使三个字段几乎总是同时存在 → 三次全量遍历 +
          // 两个中间数组。这里合并为一次遍历、一次对象构造。
          if (
            patch.content === undefined &&
            patch.thinking === undefined &&
            patch.thinkingDurationMs === undefined
          ) {
            return next
          }
          next.messages = state.messages.map((m) => {
            if (m.id !== assistantId) return m
            const updated = { ...m }
            if (patch.content !== undefined) updated.content = patch.content
            if (patch.thinking !== undefined) updated.thinking = patch.thinking
            if (patch.thinkingDurationMs !== undefined) {
              updated.thinkingDurationMs = patch.thinkingDurationMs
            }
            return updated
          })
          return next
        })
      },
      merge: (current, patch) => ({
        content: patch.content ?? current.content,
        thinking: patch.thinking ?? current.thinking,
        thinkingDurationMs: patch.thinkingDurationMs ?? current.thinkingDurationMs,
      }),
    })

    /**
     * 后台收尾：用户切走后本轮到达终态。复位全局流式标记、更新侧栏摘要、
     * 给一条 toast 让用户知道「刚才那个会话回完了」。正文由后端 save_assistant
     * 落库，切回时 sessionDetail 自然拉到完整回复。
     */
    const finalizeBackground = (preview: string | null, kind: 'done' | 'cancelled' | 'error') => {
      // 缓冲属于本会话的占位气泡：用户不在看，直接丢弃，避免污染当前会话的
      // 消息数组与吞吐展示。
      buffer.dispose()
      throughputMeter?.stop()
      throughputMeter = null
      set((state) => ({
        streaming: false,
        streamId: null,
        streamSessionId: null,
        sessions: state.sessions.map((s) => s.id === sessionId
          ? { ...s, lastMessage: preview || s.lastMessage, updatedAt: now() }
          : s),
      }))
      const label = get().sessions.find((s) => s.id === sessionId)?.title ?? '对话'
      useUiStore.getState().toast(
        kind === 'error' ? 'error' : 'success',
        kind === 'error' ? `「${label}」生成失败` : `「${label}」回复已完成`,
      )
    }

    const handle = (event: ChatEvent) => {
      // 事件 ID 化：切会话或停止后，旧流仍可能推来几个 delta。
      // 只接受本轮（turnId = 本条助手消息 id）的事件，杜绝串写新消息。
      if (event.data.meta?.turnId !== assistantId) return
      if (get().currentId !== sessionId || get().streamId !== assistantId) {
        // 用户可能在生成途中切到别的会话。UI 增量更新要跳过，但失败本身必须记录：
        // edit / regenerate 依赖 send() 的返回值做破坏性回滚，切走会话不能把
        // 失败吞成成功，否则原文已被截断又没回滚，永久丢失。
        if (event.event === 'error') {
          sendError = event.data.message || '生成失败，请检查模型或服务状态'
          pendingTurnErrors.set(sessionId, sendError)
        }
        if (get().streamId === assistantId) {
          if (event.event === 'done') {
            finalizeBackground(produced.trim() || null, 'done')
            if (shouldAutoTitle && produced.trim()) void get().maybeGenerateTitle(sessionId, finalTitle)
            maybeAutoCompress(sessionId, event.data.promptTokens ?? null)
          } else if (event.event === 'cancelled') {
            finalizeBackground(produced.trim() || null, 'cancelled')
          } else if (event.event === 'error') {
            finalizeBackground(null, 'error')
          }
        }
        return
      }
      switch (event.event) {
        case 'delta': {
          // 首个可见 token：立刻提交，不等合并窗口。首字是用户最敏感的一帧，
          // 让它再等一个 32ms 窗口纯属浪费（后端节流已经保证首帧零延迟）。
          const isFirst = firstOutput
          if (firstOutput) {
            firstOutput = false
            // 首 token 延迟取「第一个可见 token（正文或思考）到达的时刻」，
            // 与批量提交时刻、usage 帧时刻无关。
            set({ ttftMs: Math.round(performance.now() - startedAt), waitStage: null, waitMessage: null })
          }
          // 首个正文 token 到达时结算思考耗时（此前若有思考阶段）。
          if (thinkingStartAt !== null && thinkingDurationMs === null) {
            thinkingDurationMs = Math.round(performance.now() - thinkingStartAt)
            buffer.commit({ thinkingDurationMs })
          }
          produced += event.data.text
          throughputMeter?.push(event.data.text)
          // 模型只输出闭合思考标签时，标签前的内容是推理：搬去 thinking，
          // 否则会像普通回答一样直接显示出来（还会带一个 </think> 尾巴）。
          // 增量检测：仅在新增文本（含跨边界重叠窗口）出现标签候选时才做全量
          // 拆分，避免每个 token 都重复扫描已经确认无标签的整段 produced。
          const leaked = leakScanner.needsFullSplit(produced) ? splitOrphanThink(produced) : null
          if (leaked) {
            producedThinking += leaked.thinking
            produced = leaked.content
            // produced 被截断，旧扫描游标指向的位置已失效。
            leakScanner.reset()
            buffer.commit({ content: produced }, { immediate: isFirst })
            if (producedThinking) buffer.commit({ thinking: producedThinking })
          } else {
            buffer.commit({ content: produced }, { immediate: isFirst })
          }
          break
        }
        case 'thinking': {
          const isFirst = firstOutput
          if (firstOutput) {
            firstOutput = false
            set({ ttftMs: Math.round(performance.now() - startedAt), waitStage: null, waitMessage: null })
          }
          // 只记首个思考 token 的时间点，用于计算思考总耗时。
          if (thinkingStartAt === null) thinkingStartAt = performance.now()
          producedThinking += event.data.text
          // 思考过程的 token 也计入吞吐，避免思考型模型速率显示为 0。
          throughputMeter?.push(event.data.text)
          buffer.commit({ thinking: producedThinking }, { immediate: isFirst })
          break
        }
        case 'replace': {
          // 非流式重试修复了逐 token 解码乱码：整段替换，不追加。
          produced = event.data.text
          producedThinking = event.data.thinking
          leakScanner.reset()
          firstOutput = false
          buffer.commit({ content: produced, thinking: producedThinking })
          // 整段替换是低频路径：立即提交，不必等下一个合并窗口。
          buffer.flush()
          break
        }
        case 'waiting': {
          // 首 token 前的等待阶段：先在占位气泡里显示「模型加载中… / 正在生成」，
          // 比只有「已等待 N 秒」更能解释为什么还没出字。
          set({
            waitStage: event.data.stage === 'loading' ? 'loading' : 'waiting',
            waitMessage: event.data.message || null,
          })
          break
        }
        case 'notice': {
          // 后端自动重试等轻量提示：不污染消息内容，仅以 toast 呈现。
          useUiStore.getState().toast('info', event.data.message)
          break
        }
        case 'contextUsage': {
          // 真实请求的分段占用：用于「记忆面板」里的窗口构成与溯源。
          set({ contextUsage: event.data })
          break
        }
        case 'diagnostics': {
          // 写操作后的自动诊断：执行过程面板据此展示结构化错误。
          set({ diagnostics: event.data.report })
          break
        }
        case 'roundLimit': {
          // 工具轮次耗尽：这个气泡上挂一个「继续执行」，让用户可以一键续跑。
          set({ continueFor: assistantId })
          break
        }
        case 'approvalRequest': {
          // 写文件/执行命令前的确认：弹窗挂到 Composer 上方，本轮工具在此等待。
          set({ pendingApproval: event.data.request })
          break
        }
        case 'approvalResolved': {
          set((state) =>
            state.pendingApproval?.id === event.data.requestId
              ? { pendingApproval: null }
              : {},
          )
          break
        }
        case 'toolCallStart': {
          const entries = parseToolStarts(event.data.calls)
          if (entries.length > 0) {
            set((state) => ({ toolCalls: [...state.toolCalls, ...entries] }))
          }
          break
        }
        case 'toolCall': {
          const entries = parseToolCalls(event.data.results)
          if (entries.length > 0) {
            set((state) => ({ toolCalls: mergeToolResults(state.toolCalls, entries) }))
          }
          break
        }
        case 'toolProgress': {
          // 命令执行中的增量日志：追加到对应卡片，等最终结果到达时整条清掉。
          const { callId, stream, chunk } = event.data
          if (!chunk) break
          const matchLive = (item: ToolCallEntry) =>
            item.id === callId ||
            // 部分运行时（如 Ollama 原生）不回 tool_call id：命令在第二阶段
            // 串行执行，同一时刻只有一个在跑的 run_command，退回按它匹配。
            (!callId && item.status === 'running' && item.name === 'run_command')
          set((state) => ({
            toolCalls: state.toolCalls.map((item) => {
              if (!matchLive(item)) return item
              const live = item.liveOutput ?? { stdout: '', stderr: '' }
              // 单张卡片最多保留 12k 字符：长构建日志没必要全塞进前端内存。
              const tail = (text: string) => (text.length > 12000 ? text.slice(-12000) : text)
              return {
                ...item,
                liveOutput:
                  stream === 'stderr'
                    ? { ...live, stderr: tail(live.stderr + chunk) }
                    : { ...live, stdout: tail(live.stdout + chunk) },
              }
            }),
          }))
          break
        }
        case 'done': {
          // 本轮成功，清掉可能存在的旧失败记录（如重试路径先失败后成功）。
          pendingTurnErrors.delete(sessionId)
          set((state) => ({ toolCalls: settleToolCalls(state.toolCalls, 'done') }))
          // 先把缓冲区里未提交的增量刷出：done 之后不会再有 delta 到达，
          // 不刷就会丢掉最后几个 token。
          buffer.flush()
          // 用引擎返回的精确 token 数校正速率；完成后速率口径统一为全程平均，
          // 与消息气泡共用 displayTps()。估算值仅用于生成中的实时展示。
          // 部分运行时（MLX 的 prompt cache）会报负数 usage，负值一律视为未知，
          // 否则速率、上下文占用会显示成「-4159 tokens」这类错误数据。
          const exactCompletion = event.data.completionTokens != null
            ? Math.max(0, event.data.completionTokens)
            : null
          throughputMeter?.finalize(exactCompletion ?? undefined)
          const finalThroughput = throughputMeter?.snapshot() ?? EMPTY_THROUGHPUT
          const finalPrompt = event.data.promptTokens != null
            ? Math.max(0, event.data.promptTokens)
            : get().promptTokens
          const finalCompletion = exactCompletion ?? get().completionTokens
          set((state) => {
            // 一次遍历定位目标消息：此前 some() + map() 是两趟全数组扫描。
            const index = state.messages.findIndex((m) => m.id === assistantId)
            const nextMessage: MessageRecord = {
              ...event.data.message,
              // 渲染键保持不变：后端给的是落库主键（后续编辑/删除/重发都靠它），
              // 但 React key 不能跟着变，否则整颗气泡会在生成结束的瞬间被
              // 卸载重建（Markdown 子树、工具卡片、思考块全部重来一遍）。
              localKey:
                (index >= 0 ? state.messages[index].localKey : undefined) ??
                event.data.message.id,
              tokenCount: exactCompletion,
              thinkingDurationMs: thinkingDurationMs ?? event.data.message.thinkingDurationMs,
            }
            const messages =
              index >= 0
                ? state.messages.map((m, i) =>
                    i === index
                      ? {
                          ...nextMessage,
                          thinkingLevel:
                            event.data.message.thinkingLevel ?? m.thinkingLevel ?? null,
                        }
                      : m,
                  )
                // 竞态兜底：生成期间切走又切回时，占位气泡可能没赶上数据库加载，
                // 直接把最终消息补进列表，避免本轮回复凭空丢失。
                : [...state.messages, nextMessage]
            return {
              messages,
              promptTokens: finalPrompt,
              completionTokens: finalCompletion,
              cachedTokens: event.data.cachedTokens != null
                ? Math.max(0, event.data.cachedTokens)
                : null,
              // 只保留最近 12 轮：足够看出「是否在持续吃紧」，又不会无限增长。
              contextTrend:
                finalPrompt != null && finalPrompt > 0
                  ? [...state.contextTrend, finalPrompt].slice(-12)
                  : state.contextTrend,
              throughput: finalThroughput,
              streaming: false,
              streamId: null,
              streamSessionId: null,
              waitStage: null,
              waitMessage: null,
              pendingApproval: null,
            }
          })
          // 首轮对话完成后，用当前已加载模型归纳一个真正概括内容的标题，
          // 替换发送时 deriveTitle 的本地兜底标题。异步且不阻塞对话。
          if (shouldAutoTitle && produced.trim()) {
            void get().maybeGenerateTitle(sessionId, finalTitle)
          }
          // 本轮输入已接近上下文窗口：自动压缩早期消息，避免下一轮溢出。
          maybeAutoCompress(sessionId, event.data.promptTokens ?? null)
          break
        }
        case 'cancelled': {
          // 取消前同样要刷出缓冲区：否则用户会看到最后几个 token 凭空消失。
          buffer.flush()
          throughputMeter?.stop()
          const stoppedThroughput = throughputMeter?.snapshot() ?? EMPTY_THROUGHPUT
          if (event.data.message) {
            const final = event.data.message
            set((state) => ({
              messages: state.messages.map((m) => (m.id === assistantId
                ? {
                    ...final,
                    // 渲染键保持不变（与 done 分支同理）。
                    localKey: m.localKey ?? m.id,
                    thinkingLevel: final.thinkingLevel ?? m.thinkingLevel ?? null,
                  }
                : m)),
            }))
          } else {
            // 首 token 前就点停止：后端没有可落库内容，占位气泡否则会一直
            // 显示「（模型未返回内容）」直到刷新。
            removeEmptyAssistant()
          }
          set((state) => ({
            streaming: false,
            abortTick: state.abortTick + 1,
            streamId: null,
            streamSessionId: null,
            throughput: stoppedThroughput,
            waitStage: null,
            waitMessage: null,
            pendingApproval: null,
          }))
          break
        }
        case 'error': {
          set((state) => ({ toolCalls: settleToolCalls(state.toolCalls, 'failed') }))
          // 后端 error 帧携带它实际生成的完整正文。Channel 不保证每个 delta
          // 都送达，用它兜底可以修回本地少收的尾部内容。
          const serverPartial = event.data.partial
          if (serverPartial && serverPartial.length > produced.length) {
            produced = serverPartial
            leakScanner.reset()
            buffer.commit({ content: produced })
          }
          // 先刷出缓冲区：已生成的部分内容必须保留，
          // 否则 removeEmptyAssistant 会把它当成空消息删掉。
          buffer.flush()
          throughputMeter?.stop()
          removeEmptyAssistant()
          sendError = event.data.message || '生成失败，请检查模型或服务状态'
          pendingTurnErrors.set(sessionId, sendError)
          const errorThroughput = throughputMeter?.snapshot() ?? EMPTY_THROUGHPUT
          set({
            streaming: false,
            streamId: null,
            streamSessionId: null,
            error: sendError,
            throughput: errorThroughput,
            waitStage: null,
            waitMessage: null,
            pendingApproval: null,
          })
          break
        }
      }
    }

    try {
      await chatStream(
        sessionId,
        trimmed,
        images,
        attachmentIds,
        handle,
        assistantId,
        {
          thinkingEnabled: thinkingLevel ? thinkingLevel !== 'off' : settings.thinkingEnabled,
          searchEnabled: settings.searchEnabled,
          thinkingLevel: thinkingLevel ?? undefined,
        },
        historyImageOverrides(get().messages, sessionId),
        extractWorkspaceRefs(trimmed),
      )
    } catch (error) {
      // 异常收尾同样先刷出缓冲：已生成的内容不能因为没走 done/cancelled 而丢失。
      buffer.flush()
      throughputMeter?.stop()
      removeEmptyAssistant()
      // P3.2 B1：同一任务已有在途 turn（后端门闩拒绝）时给明确提示，
      // 而不是把它当成一次普通生成失败。
      if (errorCode(error) === 'task_busy') {
        useUiStore.getState().toast(
          'info',
          '该任务正在执行中，请等待当前步骤完成，或先取消后再重新发送。',
        )
      }
      // 与 error 事件同口径：失败结果无条件记录，UI 状态只在仍是本会话时改。
      sendError = errorMessage(error)
      pendingTurnErrors.set(sessionId, sendError)
      if (get().currentId === sessionId && get().streamId === assistantId) {
        const catchThroughput = throughputMeter?.snapshot() ?? EMPTY_THROUGHPUT
        set({
          streaming: false,
          streamId: null,
          streamSessionId: null,
          error: sendError,
          throughput: catchThroughput,
          waitStage: null,
          waitMessage: null,
        })
      }
    } finally {
      // 兜底刷出并停掉定时器：流已结束，不能再有残留提交。
      buffer.flush()
      buffer.dispose()
      // 旧流结束时可能已经开始新一轮生成，不能用它关闭新轮的 streaming 状态。
      if (get().streamId === assistantId) {
        set({ streaming: false, streamId: null, streamSessionId: null })
      }
      // 仅新会话需要全量刷新拉进侧栏；已有会话的摘要已在上方增量更新。
      if (wasNewSession) void get().loadSessions()
      // 本轮生成结束，尝试消费队列中的下一条（守卫在 drainQueue 内部）。
      void get().drainQueue()
    }
    return {
      ok: !sendError,
      error: sendError ?? undefined,
      startedAt: sendStartedAt,
    }
  },

  enqueueSend: async (content) => {
    const trimmed = content.trim()
    const pending = get().pendingImages
    // 生成中同样允许入队：用户可以边看回答边把后续问题排好队，本轮结束后自动补发。
    if (!trimmed && pending.length === 0) return
    let sessionId = get().currentId
    if (!sessionId) {
      sessionId = await get().createSession()
      if (sessionId && get().currentId !== sessionId) return
    }
    if (!sessionId) return
    // 快照全部发送参数：图片、附件、文件夹标签此刻一并取走并清空输入框，
    // 避免用户在等待期间继续编辑造成队列项内容漂移。
    const attachmentIds = [...new Set(get().stagedAttachmentIds)]
    const item: QueuedSend = {
      id: crypto.randomUUID(),
      content: trimmed,
      images: pending.map((image) => image.dataUrl),
      imageNames: pending.map((image) => image.name),
      attachmentIds,
      attachmentNames: get().attachments.filter((a) => attachmentIds.includes(a.id)).map((a) => a.name),
      folderTag: get().pendingFolderTag,
      sessionId,
      sessionTitle: get().sessions.find((s) => s.id === sessionId)?.title ?? '',
      createdAt: now(),
    }
    set((state) => ({
      queuedSends: [...state.queuedSends, item],
      draft: '',
      pendingImages: [],
      stagedAttachmentIds: [],
      pendingFolderTag: null,
    }))
    void ipc.chatSetDraft(sessionId, '')
    // 图片/附件已随本条消息发出，落盘暂存同步清掉，避免重启后复活。
    void ipc.chatSetStaged(sessionId, '').catch(() => undefined)
    // 自动标题与会话计数延后到真正补发时由 send() 处理，这里只给用户即时反馈。
    const label = trimmed || '图片'
    useUiStore.getState().toast('info', get().streaming ? `已排队「${label}」，本轮结束后自动发送` : `已排队「${label}」`)
  },

  /** 插队：把某条排队提到队首，下一轮先发它。 */
  promoteQueued: (id) => set((state) => {
    const index = state.queuedSends.findIndex((item) => item.id === id)
    if (index <= 0) return state
    const next = [...state.queuedSends]
    const [item] = next.splice(index, 1)
    next.unshift(item)
    return { queuedSends: next }
  }),

  /** 删除单条排队消息。 */
  removeQueued: (id) => set((state) => {
    if (!state.queuedSends.some((item) => item.id === id)) return state
    return { queuedSends: state.queuedSends.filter((item) => item.id !== id) }
  }),

  /** 编辑排队消息的正文（图片与附件保持原样）。 */
  updateQueued: (id, content) => set((state) => {
    const index = state.queuedSends.findIndex((item) => item.id === id)
    if (index < 0) return state
    const next = [...state.queuedSends]
    next[index] = { ...next[index], content: content.trim() }
    return { queuedSends: next }
  }),

  cancelQueued: () => {
    if (queueRetryTimer !== null) window.clearTimeout(queueRetryTimer)
    queueRetryTimer = null
    queueRetryCount = 0
    if (get().queuedSends.length === 0) return
    set({ queuedSends: [] })
    useUiStore.getState().toast('info', '已取消排队消息')
  },

  retryQueued: async () => {
    if (queueRetryTimer !== null) window.clearTimeout(queueRetryTimer)
    queueRetryTimer = null
    queueRetryCount = 0
    await get().drainQueue()
  },

  drainQueue: async () => {
    // 串行守卫 + 生成中不出队：ensure_ready 触发的 ready 事件可能与上一轮
    // finally 同时到达，重复出队会把两条消息塞进同一个流。
    if (queueDraining || get().streaming) return
    if (get().queuedSends.length === 0) return
    queueDraining = true
    try {
      while (!get().streaming) {
        const item = get().queuedSends[0]
        if (!item) break
        const restoreId = get().currentId
        // 补发可能切到别的会话：先还原上下文。注意这段 await 期间绝不能
        // 出队或提前设置 override——用户此时按 Enter 会开启新一轮生成，
        // 补发 send 会被 streaming 守卫拒绝，队列项连同图片/附件永久丢失。
        if (get().currentId !== item.sessionId) {
          await get().selectSession(item.sessionId)
        }
        // await 期间用户已开始新生成：本轮不消费队列，等本轮结束后再次触发。
        if (get().streaming) break
        // 到这里才出队并快照 override，保证 send 一定能拿到它。
        set((state) => ({ queuedSends: state.queuedSends.slice(1) }))
        queuedDispatchOverride = {
          images: item.images,
          imageNames: item.imageNames,
          attachmentIds: item.attachmentIds,
          sessionId: item.sessionId,
          folderTag: item.folderTag,
        }
        // 用补发瞬间的设置，而不是入队时的快照：排队期间用户改了思考/搜索开关
        // 应当立即对下一条生效。
        const result = await get().send(item.content, useSettingsStore.getState().settings)
        if (!result.ok) {
          // 补发失败不能静默丢消息：放回队首；引擎已 ready 时不会再有
          // ready 事件，必须自己安排有限次退避重试，否则 UI 会永远卡在
          // 「加载完成后将发送 1 条」且只有取消按钮。
          set((state) => ({ queuedSends: [item, ...state.queuedSends] }))
          queuedDispatchOverride = null
          if (queueRetryCount < 3) {
            queueRetryCount += 1
            if (queueRetryTimer !== null) window.clearTimeout(queueRetryTimer)
            queueRetryTimer = window.setTimeout(() => {
              queueRetryTimer = null
              void useChatStore.getState().drainQueue()
            }, 2000)
          } else {
            useUiStore.getState().toast('error', '排队消息发送失败，请点「重试」或取消后重新发送')
          }
          break
        }
        queueRetryCount = 0
        // 补发结束后回到用户原本所在的会话；若用户生成期间已手动切走则尊重其选择。
        if (restoreId && restoreId !== item.sessionId && get().currentId === item.sessionId) {
          await get().selectSession(restoreId)
        }
      }
    } finally {
      queueDraining = false
      queuedDispatchOverride = null
    }
  },

  deleteMessage: async (messageId) => {
    if (get().streaming) return
    try {
      const deleted = await ipc.messageDelete(messageId)
      if (deleted) {
        set((state) => ({
          messages: state.messages.filter((m) => m.id !== messageId),
        }))
        void get().loadSessions()
      }
    } catch (error) {
      useUiStore.getState().toast('error', `删除消息失败：${errorMessage(error)}`)
    }
  },

  regenerate: async (assistantMessageId, settings, forceThinking) => {
    if (get().streaming) return
    const list = get().messages
    const idx = list.findIndex((m) => m.id === assistantMessageId)
    if (idx <= 0) return
    // 向前找最近的「用户」消息作为要重发的输入。
    let userIdx = idx - 1
    while (userIdx >= 0 && list[userIdx].role !== 'user') userIdx--
    if (userIdx < 0) return
    const userMsg = list[userIdx]
    // 沿用该轮记录下来的思考档位；历史消息没有记录时退回当前设置。
    // forceThinking 允许「跳过思考」等入口强制覆盖。
    const recordedThinking = forceThinking !== undefined
      ? forceThinking
      : (list[idx]?.thinkingLevel ?? null)
    const content = userMsg.content === '（图片）' ? '' : userMsg.content
    const attachmentIds = attachmentIdsForMessage(userMsg, get().attachments)
    let images: PendingImage[] = []
    if (userMsg.imagesJson) {
      try {
        const parsed: unknown = JSON.parse(userMsg.imagesJson)
        if (Array.isArray(parsed)) {
          images = parsed.map((dataUrl, i) => ({
            id: `regen-${crypto.randomUUID()}-${i}`,
            name: `图片 ${i + 1}`,
            dataUrl: String(dataUrl),
          }))
        }
      } catch {
        images = []
      }
    }

    // 与编辑同口径：截断前校验图片总数，避免发送失败后用户暂存图片丢失。
    if (get().pendingImages.length + images.length > 8) {
      useUiStore.getState().toast('info', '待发送图片与重新生成消息的图片合计超过 8 张，请先发送或移除输入框中的图片')
      return
    }
    // 截断前留快照：重新生成失败时恢复原用户消息与旧回复。
    const removedSnapshot = list.slice(userIdx)
    // 会话守卫：等待截断 IPC 期间用户可能切换会话，此时不得 slice 新会话内存、
    // 也不得把重新生成的内容发进新会话；DB 截断则回滚到原会话。
    const originSessionId = get().currentId
    const epoch = sessionEpoch
    try {
      // 删除该用户消息及其后所有消息（含旧的助手回复）。
      await ipc.messagesTruncate(userMsg.id)
    } catch (error) {
      useUiStore.getState().toast('error', `重新生成失败：${errorMessage(error)}`)
      return
    }
    if (epoch !== sessionEpoch || get().currentId !== originSessionId) {
      await ipc.messagesRestore(removedSnapshot, originSessionId
        ? { sessionId: originSessionId, afterMs: Date.now() }
        : undefined)
      useUiStore.getState().toast('info', '会话已切换，重新生成已取消，原消息已保留')
      return
    }
    // 截断可能删到已压缩区间，后端会同步失效摘要；异步拉取真实状态。
    if (originSessionId) {
      void ipc.chatSummaryGet(originSessionId)
        .then((next) => {
          if (get().currentId === originSessionId) set({ summary: next })
        })
        .catch(() => undefined)
    }
    set((state) => ({
      messages: state.messages.slice(0, userIdx),
      pendingImages: [...state.pendingImages, ...images],
      stagedAttachmentIds: [...new Set([...state.stagedAttachmentIds, ...attachmentIds])],
    }))
    const result = await get().send(content, settings, { thinkingLevel: recordedThinking })
    if (!result.ok) {
      await rollbackTruncation(removedSnapshot, userIdx, {
        sessionId: userMsg.sessionId,
        afterMs: result.startedAt,
      })
      useUiStore.getState().toast('error', '重新生成失败，已恢复原消息')
    }
  },

  stop: () => {
    if (stopPendingPromise) return stopPendingPromise
    const task = (async () => {
      const targetId = get().streamId
      // 只复位「本轮」生成：streamId 已变说明用户又开了新轮，不能误伤。
      const resetIfSameTurn = () => {
        if (targetId && get().streaming && get().streamId === targetId) {
          set({ streaming: false, streamId: null, streamSessionId: null, pendingApproval: null })
        }
      }
      // 看门狗：IPC 成功但后端未发 cancelled 事件（引擎半死）时，
      // 3s 内解除 streaming，避免发送按钮永久禁用。
      if (targetId) window.setTimeout(resetIfSameTurn, 3000)
      try {
        await ipc.chatCancel(targetId ?? undefined)
      } catch (error) {
        useUiStore.getState().toast('error', `取消失败：${errorMessage(error)}`)
        // IPC 异常时后端很可能未真正取消：立即复位，保证用户能重新发送。
        resetIfSameTurn()
      }
    })()
    // IPC 永不 settle 时也不能让 selectSession 无限等待；与看门狗同口径 3s 上限。
    const guarded = Promise.race([
      task,
      new Promise<void>((resolve) => window.setTimeout(resolve, 3000)),
    ])
    stopPendingPromise = guarded
    void guarded.finally(() => { stopPendingPromise = null })
    return guarded
  },

  respondApproval: async (decision) => {
    const request = get().pendingApproval
    if (!request || get().approvalResponding) return
    // 提交期间禁用按钮 + 本地守卫，避免用户连点把同一请求重复回应两次。
    // 关键：不能在 IPC 之前关闭弹窗。后端在决策真正落库后才唤醒等待中的工具；
    // 若 IPC 失败就提前关窗，任务会一直停在 waiting_approval，用户却看不到
    // 任何可重试的入口。只有收到后端确认（applied=true）或明确的终态反馈
    // （applied=false：已过期/已决策）才关闭，失败则保留弹窗供用户重试。
    set({ approvalResponding: true })
    try {
      const applied = await ipc.agentApprovalRespond(request.id, decision)
      // 仅在弹窗仍是本请求时收尾：提交期间若已被 approvalResolved 事件或
      // 上一轮取消清掉，就不要误关掉新出现的另一条审批。
      if (get().pendingApproval?.id === request.id) {
        set({ pendingApproval: null })
      }
      if (!applied) {
        useUiStore.getState().toast('info', '该审批已被处理或已过期，无需再次操作')
      }
    } catch (error) {
      // 保留弹窗，让用户能看到失败并重试；否则任务会静默卡在等待审批。
      useUiStore.getState().toast('error', `审批失败：${errorMessage(error)}，请重试`)
    } finally {
      set({ approvalResponding: false })
    }
  },

  addPendingImage: (name, dataUrl) => {
    const current = get().pendingImages
    if (current.length >= 8) {
      useUiStore.getState().toast('error', '单条消息最多附带 8 张图片')
      return
    }
    // 大小校验收敛到 store：原生拖放 / 图片选择 / 粘贴三条入口都走这里，
    // 避免只有 HTML5 粘贴路径拦 20MB、其余路径放大 data URL 拖垮内存。
    if (dataUrlBytes(dataUrl) > MAX_PENDING_IMAGE_BYTES) {
      useUiStore.getState().toast('error', `「${name}」超过 20MB，无法作为图片发送`)
      return
    }
    set({ pendingImages: [...current, { id: crypto.randomUUID(), name, dataUrl }] })
  },

  addPendingImages: (items) => {
    const room = 8 - get().pendingImages.length
    if (room <= 0) {
      useUiStore.getState().toast('error', '单条消息最多附带 8 张图片')
      return
    }
    // 先按大小过滤，再用剩余名额截断，保证不因超大图占用名额挤掉正常图。
    let rejected = 0
    const withinLimit = items.filter((item) => {
      if (dataUrlBytes(item.dataUrl) > MAX_PENDING_IMAGE_BYTES) {
        rejected += 1
        return false
      }
      return true
    })
    const accepted = withinLimit.slice(0, room).map((item) => ({
      id: crypto.randomUUID(),
      name: item.name,
      dataUrl: item.dataUrl,
    }))
    if (rejected > 0) {
      useUiStore.getState().toast('error', `${rejected} 张图片超过 20MB，已跳过`)
    } else if (accepted.length < items.length) {
      useUiStore.getState().toast('info', `已添加前 ${accepted.length} 张，单条消息最多 8 张`)
    }
    set((state) => ({ pendingImages: [...state.pendingImages, ...accepted] }))
  },

  removePendingImage: (id) => {
    set((state) => ({ pendingImages: state.pendingImages.filter((img) => img.id !== id) }))
  },

  clearPendingImages: () => set({ pendingImages: [] }),

  toggleStagedAttachment: (id) => set((state) => ({
    stagedAttachmentIds: state.stagedAttachmentIds.includes(id)
      ? state.stagedAttachmentIds.filter((item) => item !== id)
      : [...state.stagedAttachmentIds, id],
  })),

  setPendingFolderTag: (tag) => set({ pendingFolderTag: tag }),

  loadSessionConfig: async () => {
    const sessionId = get().currentId
    const epoch = sessionEpoch
    if (!sessionId) {
      set({ sessionConfig: null })
      return
    }
    try {
      const config = await ipc.sessionConfig(sessionId)
      if (epoch === sessionEpoch && get().currentId === sessionId) set({ sessionConfig: config })
    } catch {
      if (epoch === sessionEpoch && get().currentId === sessionId) set({ sessionConfig: null })
    }
  },

  compressContext: async (options) => {
    const sessionId = get().currentId
    if (!sessionId || get().streaming || get().compressing || (!options?.silent && get().messages.length < 8)) {
      if (!options?.silent) {
        useUiStore.getState().toast(
          'info',
          get().streaming
            ? '请等本轮生成结束后再压缩上下文'
            : get().messages.length < 8
              ? '消息还不多，暂时不需要压缩'
              : '当前没有可压缩的会话',
        )
      }
      return false
    }
    set({ compressing: true })
    try {
      const summary = await ipc.chatCompress(sessionId, undefined, options?.silent ?? false)
      if (get().currentId === sessionId) set({ summary })
      if (!summary) {
        if (!options?.silent) {
          useUiStore.getState().toast('info', '消息还不多，暂时不需要压缩')
        }
        return false
      }
      // 记录水位：自动兜底在继续聊 8 条之内不再重复触发。
      autoCompressMarks.set(sessionId, get().messages.length)
      if (!options?.silent) {
        useUiStore.getState().toast(
          'success',
          `已压缩 ${summary.compressedCount} 条早期消息，后续对话只发送摘要`,
        )
      }
      return true
    } catch (error) {
      if (!options?.silent) {
        useUiStore.getState().toast('error', `压缩上下文失败：${errorMessage(error)}`)
      }
      return false
    } finally {
      set({ compressing: false })
    }
  },

  updateSessionConfig: async (patch) => {
    const sessionId = get().currentId
    const epoch = sessionEpoch
    if (!sessionId) return
    const base = get().sessionConfig ?? {
      useGlobal: true,
      temperature: 0.7,
      topP: 0.95,
      maxTokens: 4096,
      numCtx: 0,
      behaviorMode: '',
      systemPrompt: '',
      reasoningEffort: '',
      modelId: null,
      workspacePath: '',
      agentMode: false,
      agentPermission: 'edit',
      agentAutoApprove: false,
    }
    const next = { ...base, ...patch }
    // 乐观更新
    set({ sessionConfig: next, configSaving: true, configError: null })
    const seq = ++configWriteSeq
    // 串行排队：后端按调用顺序写库，最终值即最后一次拖动的值。
    const write = configWriteChain.then(() => ipc.sessionConfigSet(sessionId, next))
    configWriteChain = write.then(() => undefined, () => undefined)
    try {
      await write
      if (seq === configWriteSeq) set({ configSaving: false, configError: null })
    } catch (error) {
      // 只有最新一次写入失败才回滚/提示；较早失败的 base 是过期快照，
      // 回滚它会覆盖期间已成功写入的新配置。
      if (seq !== configWriteSeq) return
      if (epoch === sessionEpoch && get().currentId === sessionId) {
        // 字段级恢复：仅把本次 patch 涉及的字段还原，保留期间其它字段的更新。
        set((state) => {
          const current = state.sessionConfig
          if (!current) return { sessionConfig: base }
          const restored = { ...current } as unknown as Record<string, unknown>
          const baseRecord = base as unknown as Record<string, unknown>
          for (const key of Object.keys(patch)) {
            restored[key] = baseRecord[key]
          }
          return { sessionConfig: restored as unknown as typeof current }
        })
      }
      if (seq === configWriteSeq) {
        set({ configSaving: false, configError: errorMessage(error) })
      }
      useUiStore.getState().toast('error', `保存会话配置失败：${errorMessage(error)}`)
    }
  },

  addFolderAttachments: async (path) => {
    await get().setWorkspacePath(path)
  },

  setWorkspaceSummary: (summary) => set({ workspaceSummary: summary }),

  setWorkspacePath: async (path, options) => {
    let sessionId = get().currentId
    if (!sessionId) sessionId = await get().createSession()
    if (!sessionId) return
    const epoch = sessionEpoch
    try {
      if (!path) {
        await get().updateSessionConfig({ workspacePath: '', agentMode: false })
        if (epoch === sessionEpoch && get().currentId === sessionId) {
          // 移除工作区即自动回到普通对话：同步解除分组归属，不再需要手动「移出分组」。
          get().untagSessionFolder(sessionId)
          set({ pendingFolderTag: null })
          useUiStore.getState().toast('info', '已移除工作区，归入「普通对话」')
        }
        return
      }
      // 先扫描一次：既校验目录可读，也把真实文件数告诉用户，
      // 避免「选了文件夹但模型看不到」的旧问题再次出现。
      const summary = await ipc.workspaceScan(path)
      if (epoch !== sessionEpoch || get().currentId !== sessionId) return
      await get().updateSessionConfig({ workspacePath: summary.path, agentMode: true })
      if (epoch !== sessionEpoch || get().currentId !== sessionId) return
      // 分组名以用户选择的分组为准；只有直接选目录时才用目录短名新建同名分组。
      const label = options?.groupName?.trim() || folderLabel(summary.path)
      pushRecentWorkspace(summary.path)
      rememberGroupPath(label, summary.path)
      markWorkspaceUsedSession(sessionId)
      set({ pendingFolderTag: label, workspaceUsedSessions: loadWorkspaceUsedSessions() })
      get().tagSessionFolder(sessionId, label)
      useUiStore.getState().toast(
        'success',
        `已设为工作区：${summary.fileCount} 个文件${summary.truncated ? '（已截断）' : ''}。智能体可直接读取与修改，权限可在右栏调整`,
      )
    } catch (error) {
      useUiStore.getState().toast('error', errorMessage(error))
    }
  },

  tagSessionFolder: (sessionId, folder) => {
    const next = { ...get().folderTags, [sessionId]: folder }
    saveFolderMap(next)
    set({ folderTags: next })
  },

  /** 移出分组：会话回到「普通对话」，不再属于任何分组。 */
  untagSessionFolder: (sessionId) => {
    if (!get().folderTags[sessionId]) return
    const next = { ...get().folderTags }
    delete next[sessionId]
    saveFolderMap(next)
    set({ folderTags: next })
  },

  /** 重命名分组：会话本身不动，只把它们的归属标签与目录绑定一起改名。 */
  renameFolder: (from, to) => {
    const name = to.trim()
    if (!name || name === from) return
    const next = { ...get().folderTags }
    for (const [id, tag] of Object.entries(next)) {
      if (tag === from) next[id] = name
    }
    saveFolderMap(next)
    renameGroupPath(from, name)
    set({
      folderTags: next,
      pendingFolderTag: get().pendingFolderTag === from ? name : get().pendingFolderTag,
    })
  },

  /** 解散分组：只解除归属，聊天记录一条都不删。 */
  deleteFolder: (name) => {
    const next = { ...get().folderTags }
    let changed = false
    for (const [id, tag] of Object.entries(next)) {
      if (tag === name) {
        delete next[id]
        changed = true
      }
    }
    if (!changed) return
    saveFolderMap(next)
    forgetGroupPath(name)
    set({
      folderTags: next,
      pendingFolderTag: get().pendingFolderTag === name ? null : get().pendingFolderTag,
    })
  },

  clearError: () => {
    // 同步清掉当前会话的暂存错误：否则用户点了「关闭」，切走再切回时
    // selectSession 会从 pendingTurnErrors 把同一条错误重新弹出；模型切换
    // 成功走 clearError 时也会误报旧模型的失败。
    const id = get().currentId
    if (id) pendingTurnErrors.delete(id)
    set({ error: null })
  },
}))
