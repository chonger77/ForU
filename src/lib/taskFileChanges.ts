/**
 * P3.2 B4：任务文件变更的纯展示逻辑。
 * 与组件解耦，便于单测；不触碰 IPC 与状态管理。
 */

import type {
  FileChangeConfidence,
  FileChangeRecord,
  FileOperation,
} from './types'

/** 操作类型 → 中文标签。 */
export function fileOperationLabel(op: FileOperation): string {
  switch (op) {
    case 'created':
      return '新建'
    case 'modified':
      return '修改'
    case 'deleted':
      return '删除'
    case 'moved':
      return '移动'
    case 'copied':
      return '复制'
    default:
      return '变更'
  }
}

/** 采集可信度 → 中文标签。 */
export function fileConfidenceLabel(confidence: FileChangeConfidence): string {
  return confidence === 'exact' ? '精确采集' : '快照推断'
}

/** 来源类型 → 中文标签。 */
export function fileSourceLabel(sourceType: string): string {
  switch (sourceType) {
    case 'tool':
      return '文件工具'
    case 'shell':
      return 'Shell 命令'
    case 'mcp':
      return 'MCP 工具'
    default:
      return sourceType || '未知来源'
  }
}

/** 文件 basename（跨平台的正斜杠路径）。 */
export function fileBaseName(path: string): string {
  const parts = path.split('/')
  return parts[parts.length - 1] || path
}

/** 文件所在目录（正斜杠路径），无目录时返回空串。 */
export function fileDirName(path: string): string {
  const idx = path.lastIndexOf('/')
  return idx > 0 ? path.slice(0, idx) : ''
}

/** 历史时间格式：HH:mm:ss。 */
export function fileClock(ts: number): string {
  const d = new Date(ts)
  if (Number.isNaN(d.getTime())) return '—'
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
}

/** hash 摘要：完整 hash 太长，展示前 12 位。 */
export function hashShort(hash: string | null): string {
  if (!hash) return '—'
  return hash.length > 12 ? `${hash.slice(0, 12)}…` : hash
}

/**
 * 文件前后状态描述。明确区分「不存在」「空文件」「有 hash」「读取失败」。
 * 空文件的 hash 是固定的 sha256("")，因此用 hash 值判断，而不是把它当不存在。
 */
const EMPTY_HASH = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855'

export type HashStateLabel = '不存在' | '空文件' | '有内容' | '读取失败' | '未知'

export function fileHashState(
  hash: string | null,
  hashError: string | null,
): { label: HashStateLabel; hash: string | null } {
  if (hashError) return { label: '读取失败', hash: null }
  if (hash === null) return { label: '不存在', hash: null }
  if (hash === EMPTY_HASH) return { label: '空文件', hash }
  return { label: '有内容', hash }
}

/** 是否推断记录（展示上需明显区别于精确记录）。 */
export function isInferred(record: FileChangeRecord): boolean {
  return record.confidence === 'inferred'
}

/** 按操作类型筛选；null / 'all' 表示不过滤。 */
export function filterByOperation(
  items: FileChangeRecord[],
  operation: FileOperation | null,
): FileChangeRecord[] {
  if (!operation) return items
  return items.filter((item) => item.operation === operation)
}

/** 按文件路径子串筛选（大小写不敏感）；空串表示不过滤。 */
export function filterByPath(
  items: FileChangeRecord[],
  query: string,
): FileChangeRecord[] {
  const q = query.trim().toLowerCase()
  if (!q) return items
  return items.filter(
    (item) =>
      item.filePath.toLowerCase().includes(q) ||
      (item.oldPath ?? '').toLowerCase().includes(q),
  )
}

/** 合并两页记录（按 changeId 去重，保持传入顺序：先旧后新）。 */
export function mergeFileChangeItems(
  incoming: FileChangeRecord[],
  existing: FileChangeRecord[],
): FileChangeRecord[] {
  const seen = new Set(existing.map((item) => item.changeId))
  const merged = [...existing]
  for (const item of incoming) {
    if (seen.has(item.changeId)) continue
    seen.add(item.changeId)
    merged.push(item)
  }
  return merged
}

/** 统计各操作类型数量（用于区域概要）。 */
export function countByOperation(
  items: FileChangeRecord[],
): Record<FileOperation, number> {
  const counts: Record<FileOperation, number> = {
    created: 0,
    modified: 0,
    deleted: 0,
    moved: 0,
    copied: 0,
  }
  for (const item of items) counts[item.operation] += 1
  return counts
}
