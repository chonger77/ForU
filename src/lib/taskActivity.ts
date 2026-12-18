// P3.2 B2：任务活动（Activity）时间线的纯逻辑。
//
// 全部为无副作用函数，便于单测覆盖分类、合并与格式化规则。

import type { TaskActivity, TaskActivityEventType } from './types'

/** 活动大类：决定时间线上的图标、分组与配色。 */
export type ActivityKind = 'lifecycle' | 'phase' | 'tool' | 'approval' | 'file' | 'restore'

/** 按事件类型归类。 */
export function activityKind(eventType: TaskActivityEventType | string): ActivityKind {
  switch (eventType) {
    case 'task_started':
    case 'task_completed':
    case 'task_failed':
    case 'task_cancelled':
      return 'lifecycle'
    case 'agent_phase':
      return 'phase'
    case 'tool_call_started':
    case 'tool_call_succeeded':
    case 'tool_call_failed':
      return 'tool'
    case 'approval_waiting':
    case 'approval_resolved':
    case 'approval_requested':
    case 'approval_approved':
    case 'approval_rejected':
    case 'approval_expired':
    case 'approval_cancelled':
      return 'approval'
    case 'file_created':
    case 'file_modified':
    case 'file_deleted':
    case 'file_moved':
    case 'file_copied':
      return 'file'
    case 'restore_started':
    case 'restore_file_restored':
    case 'restore_file_already':
    case 'restore_file_skipped':
    case 'restore_file_conflict':
    case 'restore_file_failed':
    case 'restore_completed':
    case 'restore_partial_failure':
      return 'restore'
    default:
      return 'phase'
  }
}

/** 事件的分组标题（时间线按段展示）。 */
export function activityKindLabel(kind: ActivityKind): string {
  switch (kind) {
    case 'lifecycle':
      return '任务状态'
    case 'phase':
      return '执行阶段'
    case 'tool':
      return '工具调用'
    case 'approval':
      return '审批'
    case 'file':
      return '文件变更'
    case 'restore':
      return '安全恢复'
  }
}

/** 从 metadata 里取工具名（没有就返回空串）。 */
export function activityToolName(activity: TaskActivity): string {
  const tool = activity.metadata?.tool
  return typeof tool === 'string' ? tool : ''
}

/** 从 metadata 里取工具耗时（毫秒）；没有就返回 null。 */
export function activityDurationMs(activity: TaskActivity): number | null {
  const value = activity.metadata?.durationMs
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

/** 失败事件的可读错误摘要：优先 detail，其次 metadata.error。 */
export function activityErrorSummary(activity: TaskActivity): string {
  if (activity.detail) return activity.detail
  const error = activity.metadata?.error
  return typeof error === 'string' ? error : ''
}

/** 事件是否代表失败。 */
export function activityIsFailure(activity: TaskActivity): boolean {
  return activity.status === 'error' || activity.eventType === 'tool_call_failed'
}

/** 事件是否可展开查看详情。 */
export function activityExpandable(activity: TaskActivity): boolean {
  return Boolean(activity.detail) || activityKind(activity.eventType) === 'tool'
}

/** 格式化为 HH:MM:SS（时间线按发生时刻展示）。 */
export function formatActivityClock(ts: number): string {
  if (!ts) return '--:--:--'
  const date = new Date(ts)
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`
}

/** 相对时间（多久之前）。 */
export function formatActivityAgo(ts: number, now: number = Date.now()): string {
  if (!ts) return ''
  const diff = Math.max(0, now - ts)
  if (diff < 60_000) return '刚刚'
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`
  return `${Math.floor(diff / 86_400_000)} 天前`
}

/** 工具耗时格式化。 */
export function formatActivityDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return ''
  if (ms < 1000) return `${Math.max(1, Math.round(ms))}ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`
  const minutes = Math.floor(ms / 60_000)
  const seconds = Math.round((ms % 60_000) / 1000)
  return `${minutes}m ${seconds}s`
}

/**
 * 合并活动列表：按 id 去重（后到的覆盖先到的），并按时间正序排列。
 *
 * 实时推送与分页加载都可能带来同一条记录，必须幂等，否则时间线会出现重复项。
 */
export function mergeActivityItems(
  existing: TaskActivity[],
  incoming: TaskActivity[],
): TaskActivity[] {
  if (incoming.length === 0) return existing
  const byId = new Map<string, TaskActivity>()
  for (const item of existing) byId.set(item.id, item)
  for (const item of incoming) byId.set(item.id, item)
  return [...byId.values()].sort((a, b) => {
    if (a.createdAt !== b.createdAt) return a.createdAt - b.createdAt
    return a.id.localeCompare(b.id)
  })
}

/**
 * 把「更早一页」接到已有列表前面。
 *
 * 后端返回的更早记录按时间正序，接在前面即可保持整体正序。
 */
export function prependActivityItems(
  existing: TaskActivity[],
  older: TaskActivity[],
): TaskActivity[] {
  return mergeActivityItems(older, existing)
}

/** 统计各类型活动数量（用于时间线头部概览）。 */
export function summarizeActivities(items: TaskActivity[]): {
  tools: number
  failures: number
  approvals: number
} {
  let tools = 0
  let failures = 0
  let approvals = 0
  for (const item of items) {
    if (item.eventType === 'tool_call_succeeded' || item.eventType === 'tool_call_failed') {
      tools += 1
    }
    if (activityIsFailure(item)) failures += 1
    if (
      item.eventType === 'approval_waiting' ||
      item.eventType === 'approval_requested'
    ) approvals += 1
  }
  return { tools, failures, approvals }
}
