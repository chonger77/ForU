import type { AttachmentRecord, MessageRecord, PendingImage } from './types'

/**
 * 发送前的上下文粗估。
 *
 * 目的不是精确计费，而是在用户按下发送前给出「大概会占多少窗口」，
 * 避免本地模型静默截断历史。
 *
 * 口径与后端 `context_budget::estimate_text_tokens` 保持一致（宽字符 1.25
 * token/字、其余 4 字符/token）：发送前预估与组装后预检同源，用户看到的
 * HUD 数字才不会在发送后「跳变」。后端仍会按引擎回报的 prompt_tokens 校准。
 */

/**
 * 宽字符区间，与后端 context_budget.rs 的 is_wide 判定对齐：
 * CJK 标点与统一表意文字（基本区 + 扩展 A）、韩文音节、CJK 兼容表意文字、
 * 全角形式字符。用码点区间判断而不是正则：正则 match 会为每个汉字分配
 * 一个数组元素，而流式期间这个估算每提交一次就要重算一遍（正文还在增长），
 * 分配压力会随回答变长而放大。逐字符扫一遍不产生任何临时对象。
 */
function isWideCode(code: number): boolean {
  return (
    (code >= 0x3000 && code <= 0x9fff) || // CJK 标点 + 基本区 + 扩展 A
    (code >= 0xac00 && code <= 0xd7af) || // 韩文音节
    (code >= 0xf900 && code <= 0xfaff) || // CJK 兼容表意文字
    (code >= 0xff00 && code <= 0xffef) // 全角形式字符
  )
}

export function estimateTextTokens(text: string): number {
  if (!text) return 0
  let wide = 0
  for (let i = 0; i < text.length; i++) {
    if (isWideCode(text.charCodeAt(i))) wide++
  }
  const rest = Math.max(0, text.length - wide)
  // 与后端 saturating_mul(5).div_ceil(4) + other.div_ceil(4) 完全一致。
  return Math.ceil((wide * 5) / 4) + Math.ceil(rest / 4)
}

/** 单张图片的视觉 token 预算（已降采样到 1600px 内）。 */
const IMAGE_TOKENS = 800
/** 每个检索片段的平均注入量。 */
const CHUNK_TOKENS = 160

function countImages(imagesJson: string | null | undefined): number {
  if (!imagesJson) return 0
  try {
    const parsed: unknown = JSON.parse(imagesJson)
    return Array.isArray(parsed) ? parsed.length : 0
  } catch {
    return 0
  }
}

export interface PromptBreakdown {
  /** 最近携带的历史消息文本。 */
  recent: number
  /** 历史消息中的图片视觉 token。 */
  historyImages: number
  /** 当前草稿文本。 */
  draft: number
  /** 待发送图片的视觉 token。 */
  pendingImages: number
  /** 系统提示 / 压缩摘要注入。 */
  system: number
  /** 已暂存附件的检索片段。 */
  attachments: number
  total: number
}

/**
 * 分项估算：除了总数，还给出「窗口被什么占满」的构成，供上下文 HUD 展示。
 * 保留单独函数是为了让 estimatePromptTokens 保持旧签名与行为不变。
 */
export function estimatePromptBreakdown({
  messages,
  draft,
  attachments,
  stagedAttachmentIds,
  pendingImages,
  systemPrompt,
  summaryText = '',
  contextMessages,
}: {
  messages: MessageRecord[]
  draft: string
  attachments: AttachmentRecord[]
  stagedAttachmentIds: string[]
  pendingImages: PendingImage[]
  systemPrompt: string
  summaryText?: string
  contextMessages: number
}): PromptBreakdown {
  const recent = messages.slice(-Math.max(4, contextMessages))
  let recentTokens = 0
  let historyImageTokens = 0
  for (const message of recent) {
    recentTokens += estimateTextTokens(message.content)
    historyImageTokens += countImages(message.imagesJson) * IMAGE_TOKENS
  }
  const staged = attachments.filter((item) => stagedAttachmentIds.includes(item.id))
  const attachmentTokens = staged.reduce((sum, item) => sum + item.chunkCount * CHUNK_TOKENS, 0)
  const systemTokens = estimateTextTokens(systemPrompt) + estimateTextTokens(summaryText)
  const draftTokens = estimateTextTokens(draft)

  const total = recentTokens + historyImageTokens
    + draftTokens
    + pendingImages.length * IMAGE_TOKENS
    + systemTokens
    + attachmentTokens

  return {
    recent: recentTokens,
    historyImages: historyImageTokens,
    draft: draftTokens,
    pendingImages: pendingImages.length * IMAGE_TOKENS,
    system: systemTokens,
    attachments: attachmentTokens,
    total: Math.max(0, Math.round(total)),
  }
}

export function estimatePromptTokens({
  messages,
  draft,
  attachments,
  stagedAttachmentIds,
  pendingImages,
  systemPrompt,
  contextMessages,
}: {
  messages: MessageRecord[]
  draft: string
  attachments: AttachmentRecord[]
  stagedAttachmentIds: string[]
  pendingImages: PendingImage[]
  systemPrompt: string
  contextMessages: number
}): number {
  return estimatePromptBreakdown({
    messages,
    draft,
    attachments,
    stagedAttachmentIds,
    pendingImages,
    systemPrompt,
    contextMessages,
  }).total
}
