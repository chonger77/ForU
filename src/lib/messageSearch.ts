/** 会话内消息搜索的纯逻辑：与 UI 解耦，便于单测。 */

export interface SearchableMessage {
  id: string
  role: string
  content: string
  thinking?: string
}

export interface MessageHit {
  id: string
  role: string
  /** 命中所在的正文片段（含关键词），用于结果列表预览。 */
  snippet: string
  /** 来自正文还是思考：用于结果标注，避免用户困惑「我明明搜到了却看不到」。 */
  source: 'content' | 'thinking'
}

function previewText(text: string): string {
  return text.replace(/\s+/g, ' ').trim()
}

/** 在文本里定位关键词并返回一条带上下文的预览片段。大小写不敏感。 */
export function makeSnippet(text: string, query: string): string {
  const lower = text.toLowerCase()
  const at = lower.indexOf(query.toLowerCase())
  if (at < 0) return previewText(text)
  const start = Math.max(0, at - 24)
  const end = Math.min(text.length, at + query.length + 40)
  return (start > 0 ? '…' : '') + previewText(text.slice(start, end)) + (end < text.length ? '…' : '')
}

/** 把片段按关键词切成 [前, 命中, 后] 三段，命中段单独高亮。 */
export function highlight(snippet: string, query: string): [string, string, string] | null {
  const at = snippet.toLowerCase().indexOf(query.toLowerCase())
  if (at < 0) return null
  return [snippet.slice(0, at), snippet.slice(at, at + query.length), snippet.slice(at + query.length)]
}

/**
 * 在一组消息里按关键词过滤。正文与思考任一命中即算一条；每条消息最多一条结果，
 * 按消息原始顺序返回。空关键词返回空数组。大小写不敏感。
 */
export function searchMessages(messages: SearchableMessage[], rawQuery: string): MessageHit[] {
  const query = rawQuery.trim()
  if (!query) return []
  const needle = query.toLowerCase()
  const hits: MessageHit[] = []
  for (const m of messages) {
    const inContent = (m.content ?? '').toLowerCase().includes(needle)
    const inThinking = (m.thinking ?? '').toLowerCase().includes(needle)
    if (!inContent && !inThinking) continue
    const source: 'content' | 'thinking' = inContent ? 'content' : 'thinking'
    const text = source === 'content' ? m.content : (m.thinking ?? '')
    hits.push({ id: m.id, role: m.role, snippet: makeSnippet(text, query), source })
  }
  return hits
}
