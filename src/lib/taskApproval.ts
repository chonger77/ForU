// P3.2 B3：任务审批面板的纯展示逻辑。
// 全部为无副作用函数，便于定向单测；不在这里做 IPC 或 DB 操作。

import type { ApprovalRecord, ApprovalStatus } from './types'

/** 状态 → 中文标签。未知值回退为「未知状态」，绝不把终态误标为待处理。 */
export function approvalStatusLabel(status: ApprovalStatus | string): string {
  switch (status) {
    case 'pending':
      return '待审批'
    case 'approved':
      return '已批准'
    case 'rejected':
      return '已拒绝'
    case 'cancelled':
      return '已取消'
    case 'expired':
      return '已过期'
    default:
      return '未知状态'
  }
}

/** 状态 → CSS 修饰类（复用液态玻璃令牌的配色）。 */
export function approvalStatusClass(status: ApprovalStatus | string): string {
  switch (status) {
    case 'pending':
      return 'task-approval__badge--pending'
    case 'approved':
      return 'task-approval__badge--approved'
    case 'rejected':
      return 'task-approval__badge--rejected'
    case 'cancelled':
      return 'task-approval__badge--cancelled'
    case 'expired':
      return 'task-approval__badge--expired'
    default:
      return 'task-approval__badge--unknown'
  }
}

/** 是否为终态（不可再操作）。 */
export function approvalIsTerminal(status: ApprovalStatus | string): boolean {
  return status !== 'pending'
}

/** 权限范围 → 中文标签。 */
export function approvalScopeLabel(scope: string): string {
  return scope === 'run' ? '命令执行' : scope === 'write' ? '写入 / 改动' : scope || '未知'
}

/** 决策字符串 → 可读说明。 */
export function approvalDecisionLabel(decision: string | null | undefined): string {
  switch (decision) {
    case 'allow':
      return '本次允许'
    case 'allow_session':
      return '本会话允许'
    case 'deny':
      return '拒绝'
    case 'timeout':
      return '等待超时'
    case 'cancel':
      return '任务取消'
    case 'restart':
      return '进程重启失效'
    default:
      return decision || '—'
  }
}

/** 从审批载荷里取工具显示名（优先 meta.displayName，其次 toolName）。 */
export function approvalToolLabel(record: ApprovalRecord): string {
  const meta = record.requestPayload?.meta
  if (meta && typeof meta === 'object') {
    const display = (meta as unknown as Record<string, unknown>).displayName
    if (typeof display === 'string' && display) return display
  }
  return record.toolName || '未知工具'
}

/** 从审批载荷里取影响目标（path / command / from→to）。 */
export function approvalTarget(record: ApprovalRecord): string {
  const args = record.requestPayload?.args
  if (!args || typeof args !== 'object') return ''
  const a = args as Record<string, unknown>
  const path = typeof a.path === 'string' ? a.path : ''
  const command = typeof a.command === 'string' ? a.command : ''
  const from = typeof a.from === 'string' ? a.from : ''
  const to = typeof a.to === 'string' ? a.to : ''
  if (from || to) return [from, to].filter(Boolean).join(' → ')
  if (path) return path
  if (command) return command
  return ''
}

/** 审批请求内容预览（载荷 preview，截断保护）。 */
export function approvalPreview(record: ApprovalRecord, maxChars = 1200): string {
  const preview = record.requestPayload?.preview
  if (typeof preview !== 'string') return ''
  return preview.length <= maxChars ? preview : `${preview.slice(0, maxChars)}…`
}

/** 时间格式化为 HH:MM:SS。 */
export function approvalClock(ts: number): string {
  if (!ts) return '--:--:--'
  const d = new Date(ts)
  const pad = (v: number) => String(v).padStart(2, '0')
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
}

/**
 * 合并审批列表：按 approvalId 去重（后到覆盖先到），按 requestedAt 正序。
 * 实时轮询与本地决策更新可能带来重复项，必须幂等。
 */
export function mergeApprovalItems(
  existing: ApprovalRecord[],
  incoming: ApprovalRecord[],
): ApprovalRecord[] {
  if (incoming.length === 0) return existing
  const byId = new Map<string, ApprovalRecord>()
  for (const item of existing) byId.set(item.approvalId, item)
  for (const item of incoming) byId.set(item.approvalId, item)
  return [...byId.values()].sort((a, b) => {
    if (a.requestedAt !== b.requestedAt) return a.requestedAt - b.requestedAt
    return a.approvalId.localeCompare(b.approvalId)
  })
}

/** 拆分待处理与历史：pending 在前，其余按时间倒序（最近决策优先）。 */
export function splitApprovals(items: ApprovalRecord[]): {
  pending: ApprovalRecord[]
  history: ApprovalRecord[]
} {
  const pending = items.filter((item) => item.status === 'pending')
  const history = items
    .filter((item) => item.status !== 'pending')
    .slice()
    .sort((a, b) => (b.decidedAt ?? b.requestedAt) - (a.decidedAt ?? a.requestedAt))
  return { pending, history }
}

/** 统计待审批数量。 */
export function countPending(items: ApprovalRecord[]): number {
  return items.reduce((n, item) => n + (item.status === 'pending' ? 1 : 0), 0)
}
