/**
 * 工具展示元数据的前端消费层。
 *
 * 唯一数据源是后端 `infra/tool_metadata.rs`：工具名、显示名、类别、是否进入活动面板
 * 都由后端随事件/历史记录的 `meta` 下发。这里只做「校验 + 降级」，不再维护第二份
 * 工具名清单；`meta === null` 表示动态工具（MCP），`meta === undefined` 表示旧数据。
 */

import type { ToolMeta } from './types'

export type ToolCategory =
  | 'read'
  | 'write'
  | 'run'
  | 'plan'
  | 'delegate'
  | 'web'
  | 'memory'
  | 'lsp'
  | 'worktree'
  | 'mcp'
  | 'other'

const BACKEND_CATEGORIES: ToolCategory[] = [
  'read',
  'write',
  'run',
  'plan',
  'delegate',
  'web',
  'memory',
  'lsp',
  'worktree',
]

export const TOOL_CATEGORY_LABELS: Record<ToolCategory, string> = {
  read: '读取',
  write: '写入',
  run: '命令',
  plan: '计划',
  delegate: '委派',
  web: '联网',
  memory: '记忆',
  lsp: '语义查询',
  worktree: '工作树',
  mcp: 'MCP 工具',
  other: '工具调用',
}

/** 后端 category 是字符串；未知值统一降级，不抛错。 */
export function toolCategoryLabel(category: string): string {
  return TOOL_CATEGORY_LABELS[category as ToolCategory] ?? TOOL_CATEGORY_LABELS.other
}

/**
 * 校验后端下发的 meta。字段缺失时按安全值降级，绝不补造工具调用或工具名。
 * - undefined → 旧数据（没有 meta 字段）
 * - null → 动态工具（后端明确返回 null）
 */
export function parseToolMeta(raw: unknown): ToolMeta | null | undefined {
  if (raw === undefined) return undefined
  if (raw === null || typeof raw !== 'object') return null
  const value = raw as Record<string, unknown>
  const name = typeof value.name === 'string' ? value.name : ''
  const displayName = typeof value.displayName === 'string' ? value.displayName : ''
  const category = BACKEND_CATEGORIES.includes(value.category as ToolCategory)
    ? (value.category as ToolCategory)
    : 'other'
  return {
    name,
    displayName: displayName || name,
    category,
    mutates: value.mutates === true,
    requiresApproval: value.requiresApproval === true,
    // 字段缺失时保留展示，避免把旧工具调用整条丢掉。
    inActivity: typeof value.inActivity === 'boolean' ? value.inActivity : true,
  }
}

export interface MetaBearing {
  name: string
  meta?: ToolMeta | null
}

function metaOf(call: MetaBearing): ToolMeta | null {
  return call.meta && typeof call.meta === 'object' ? call.meta : null
}

/** 是否进入活动面板：新数据听后端 inActivity；MCP/未知工具/旧数据一律保留，不丢弃。 */
export function isActivityTool(call: MetaBearing): boolean {
  const meta = metaOf(call)
  if (meta) return meta.inActivity !== false
  return true
}

/**
 * 显示名：优先后端 meta.displayName；旧数据用调用方给出的既有标签兜底；
 * 再退到 MCP 工具名 / 原始工具名。这里不新增任何工具名映射。
 */
export function toolDisplayName(
  call: MetaBearing,
  legacyLabel?: string,
): string {
  const meta = metaOf(call)
  if (meta?.displayName) return meta.displayName
  if (legacyLabel) return legacyLabel
  const raw = typeof call.name === 'string' ? call.name : ''
  if (raw.startsWith('mcp__')) {
    const tool = raw.split('__').slice(2).join('__')
    return tool ? `MCP · ${tool}` : 'MCP 工具'
  }
  return raw || '工具调用'
}

/**
 * 类别：新数据直接用 meta.category；MCP 按前缀；旧数据只从真实结果字段推断，
 * 不维护第二份工具名清单，推断不出就归入 other（仍可正常展示）。
 */
export function toolCategoryOf(
  call: MetaBearing & { result?: unknown },
): ToolCategory {
  const meta = metaOf(call)
  if (meta && BACKEND_CATEGORIES.includes(meta.category as ToolCategory)) {
    return meta.category as ToolCategory
  }
  const raw = typeof call.name === 'string' ? call.name : ''
  if (raw.startsWith('mcp__')) return 'mcp'
  const result = call.result && typeof call.result === 'object'
    ? (call.result as Record<string, unknown>)
    : {}
  if (
    result.exitCode !== undefined ||
    typeof result.stdout === 'string' ||
    typeof result.stderr === 'string'
  ) {
    return 'run'
  }
  if (Array.isArray(result.steps)) return 'plan'
  if (
    typeof result.diff === 'string' ||
    result.added !== undefined ||
    result.removed !== undefined ||
    (Array.isArray(result.files) &&
      result.files.some(
        (file) =>
          !!file &&
          typeof file === 'object' &&
          typeof (file as Record<string, unknown>).action === 'string',
      ))
  ) {
    return 'write'
  }
  if (typeof result.preview === 'string' && result.startLine !== undefined) {
    return 'read'
  }
  return 'other'
}
