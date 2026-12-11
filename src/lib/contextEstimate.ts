import type { AttachmentRecord, MessageRecord, PendingImage } from './types'

/**
 * 发送前的上下文粗估。
 *
 * 目的不是精确计费，而是在用户按下发送前给出「大概会占多少窗口」，
 * 避免本地模型静默截断历史。中文按字、英文按 ~3.6 字符/token 估算。
 */
export function estimateTextTokens(text: string): number {
  if (!text) return 0
  const cjk = (text.match(/[\u3400-\u9fff\uf900-\ufaff]/g) ?? []).length
  const rest = Math.max(0, text.length - cjk)
  return Math.ceil(cjk * 0.95 + rest / 3.6)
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
  const recent = messages.slice(-Math.max(4, contextMessages))
  let total = 0
  for (const message of recent) {
    total += estimateTextTokens(message.content)
    total += countImages(message.imagesJson) * IMAGE_TOKENS
  }
  total += estimateTextTokens(draft)
  total += pendingImages.length * IMAGE_TOKENS
  total += estimateTextTokens(systemPrompt)

  const staged = attachments.filter((item) => stagedAttachmentIds.includes(item.id))
  if (staged.length > 0) {
    total += staged.reduce((sum, item) => sum + item.chunkCount * CHUNK_TOKENS, 0)
  }
  return Math.max(0, Math.round(total))
}
