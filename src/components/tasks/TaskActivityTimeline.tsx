import { useCallback, useEffect, useMemo, useState } from 'react'
import { listen } from '@tauri-apps/api/event'
import { errorMessage, ipc } from '../../lib/ipc'
import type { TaskActivity } from '../../lib/types'
import {
  activityDurationMs,
  activityErrorSummary,
  activityExpandable,
  activityIsFailure,
  activityKind,
  activityKindLabel,
  activityToolName,
  formatActivityAgo,
  formatActivityClock,
  formatActivityDuration,
  mergeActivityItems,
  prependActivityItems,
  summarizeActivities,
} from '../../lib/taskActivity'
import {
  ActivityIcon,
  AlertIcon,
  BrainIcon,
  CheckIcon,
  ChevronRightIcon,
  ClockIcon,
  FileTextIcon,
  InfoIcon,
  PlayIcon,
  RefreshIcon,
  StopIcon,
  WrenchIcon,
} from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"
import { EmptyState } from '../ui/primitives'

const PAGE_SIZE = 60

/** 事件类型 → 图标。 */
function ActivityIconFor({ eventType }: { eventType: string }) {
  switch (eventType) {
    case 'task_started':
      return <PlayIcon size={12} />
    case 'task_completed':
      return <CheckIcon size={12} />
    case 'task_failed':
      return <AlertIcon size={12} />
    case 'task_cancelled':
      return <StopIcon size={12} />
    case 'agent_phase':
      return <BrainIcon size={12} />
    case 'tool_call_started':
    case 'tool_call_succeeded':
    case 'tool_call_failed':
      return <WrenchIcon size={12} />
    case 'approval_waiting':
    case 'approval_resolved':
    case 'approval_requested':
    case 'approval_approved':
    case 'approval_rejected':
    case 'approval_expired':
    case 'approval_cancelled':
      return <ClockIcon size={12} />
    case 'file_created':
    case 'file_modified':
    case 'file_deleted':
    case 'file_moved':
    case 'file_copied':
      return <FileTextIcon size={12} />
    case 'restore_started':
    case 'restore_file_restored':
    case 'restore_file_already':
    case 'restore_file_skipped':
    case 'restore_file_conflict':
    case 'restore_file_failed':
    case 'restore_completed':
    case 'restore_partial_failure':
      return <RefreshIcon size={12} />
    default:
      return <InfoIcon size={12} />
  }
}

export interface TaskActivityTimelineViewProps {
  items: TaskActivity[]
  loading: boolean
  error: string | null
  olderError?: string | null
  hasMore: boolean
  loadingOlder: boolean
  expanded: Record<string, boolean>
  onLoadOlder: () => void
  onToggle: (id: string) => void
  onRetry?: () => void
}

/**
 * P3.2 B2：Activity 时间线的展示层（纯渲染，便于单测）。
 *
 * 区分四类内容：任务状态 / 执行阶段 / 工具调用 / 审批等待。
 */
export function TaskActivityTimelineView({
  items,
  loading,
  error,
  olderError,
  hasMore,
  loadingOlder,
  expanded,
  onLoadOlder,
  onToggle,
  onRetry,
}: TaskActivityTimelineViewProps) {
  const stats = useMemo(() => summarizeActivities(items), [items])

  if (loading) {
    return (
      <section className="task-activity" aria-busy="true">
        <div className="task-activity__head">
          <ActivityIcon size={12} />
          <strong>执行活动</strong>
          <span className="muted">加载中…</span>
        </div>
      </section>
    )
  }

  return (
    <section className="task-activity">
      <div className="task-activity__head">
        <ActivityIcon size={12} />
        <strong>执行活动</strong>
        <span className="task-activity__stats muted">
          {items.length} 条
          {stats.tools > 0 ? ` · ${stats.tools} 次工具` : ''}
          {stats.approvals > 0 ? ` · ${stats.approvals} 次审批` : ''}
          {stats.failures > 0 ? ` · ${stats.failures} 个失败` : ''}
        </span>
      </div>

      {/* 错误横幅不依赖 items 是否为空：已有数据时翻页/刷新失败也必须可见。 */}
      {error ? (
        <div className="task-activity__error" role="alert">
          <AlertIcon size={12} />
          <span>活动记录加载失败：{error}</span>
          {onRetry ? (
            <BaseButton type="button" className="task-activity__retry" onClick={onRetry}>
              重试
            </BaseButton>
          ) : null}
        </div>
      ) : null}
      {olderError ? (
        <div className="task-activity__error" role="alert">
          <AlertIcon size={12} />
          <span>加载更早记录失败：{olderError}</span>
        </div>
      ) : null}

      {items.length === 0 && !error ? (
        <EmptyState
          compact
          title="还没有执行活动"
          description="任务开始执行后，这里会记录 Agent 的每一步动作与结果。"
        />
      ) : (
        <>
          {hasMore ? (
            <BaseButton
              type="button"
              className="task-activity__more"
              onClick={onLoadOlder}
              disabled={loadingOlder}
            >
              {loadingOlder ? '加载中…' : '加载更早的记录'}
            </BaseButton>
          ) : null}

          <ol className="task-activity__list">
            {items.map((item) => {
              const kind = activityKind(item.eventType)
              const toolName = activityToolName(item)
              const duration = activityDurationMs(item)
              const failed = activityIsFailure(item)
              const open = Boolean(expanded[item.id])
              const expandable = activityExpandable(item)
              return (
                <li
                  key={item.id}
                  className={`task-activity__item task-activity__item--${kind}${
                    failed ? ' task-activity__item--error' : ''
                  }`}
                >
                  <span className="task-activity__rail" aria-hidden="true" />
                  <span className="task-activity__icon" aria-hidden="true">
                    <ActivityIconFor eventType={item.eventType} />
                  </span>
                  <div className="task-activity__body">
                    <div className="task-activity__row">
                      <span className="task-activity__kind muted">{activityKindLabel(kind)}</span>
                      <span
                        className="task-activity__time mono muted"
                        title={formatActivityAgo(item.createdAt)}
                      >
                        {formatActivityClock(item.createdAt)}
                      </span>
                    </div>
                    <div className="task-activity__title">{item.title}</div>
                    {toolName ? (
                      <div className="task-activity__tool mono">
                        {toolName}
                        {duration !== null ? ` · ${formatActivityDuration(duration)}` : ''}
                      </div>
                    ) : null}
                    {failed && activityErrorSummary(item) ? (
                      <div className="task-activity__error-text">{activityErrorSummary(item)}</div>
                    ) : null}
                    {/* 任务级事件（开始 / 结束）的摘要直接摊开：这是用户最想先看到的信息。 */}
                    {!failed && kind === 'lifecycle' && item.detail ? (
                      <div className="task-activity__note">{item.detail}</div>
                    ) : null}
                    {expandable && open ? (
                      <pre className="task-activity__detail">{item.detail || '（无附加详情）'}</pre>
                    ) : null}
                    {expandable ? (
                      <BaseButton
                        type="button"
                        className="task-activity__toggle"
                        onClick={() => onToggle(item.id)}
                        aria-expanded={open}
                      >
                        <ChevronRightIcon size={12} className={open ? 'spin-180' : ''} />
                        {open ? '收起详情' : '展开详情'}
                      </BaseButton>
                    ) : null}
                  </div>
                </li>
              )
            })}
          </ol>
        </>
      )}
    </section>
  )
}

/**
 * P3.2 B2：任务 Activity 时间线容器。
 *
 * - 首屏按时间正序加载最新一页；「加载更早」用游标向前翻页。
 * - 后端每次写入活动都会广播 `task:activity`，这里增量追加，不做高频全量刷新。
 * - 空 / 加载 / 错误三态齐备。
 */
export function TaskActivityTimeline({ taskId }: { taskId: string }) {
  const [items, setItems] = useState<TaskActivity[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [hasMore, setHasMore] = useState(false)
  const [cursor, setCursor] = useState<string | null>(null)
  const [loadingOlder, setLoadingOlder] = useState(false)
  const [olderError, setOlderError] = useState<string | null>(null)
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  const [reloadToken, setReloadToken] = useState(0)

  // 切换任务（或点击重试）时清空并重新加载。
  useEffect(() => {
    let cancelled = false
    setItems([])
    setError(null)
    setOlderError(null)
    setHasMore(false)
    setCursor(null)
    setExpanded({})
    setLoading(true)
    void ipc
      .taskActivityList(taskId, PAGE_SIZE)
      .then((page) => {
        if (cancelled) return
        // 合并而不是覆盖：加载期间到达的实时事件不能被首屏结果抹掉。
        setItems((prev) => mergeActivityItems(page.items ?? [], prev))
        setHasMore(page.hasMore)
        setCursor(page.nextCursor ?? null)
      })
      .catch((err) => {
        if (cancelled) return
        setError(errorMessage(err))
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [taskId, reloadToken])

  // 实时增量：后端写入活动后广播，这里只追加一条，不重新拉全量。
  useEffect(() => {
    let off: (() => void) | null = null
    let disposed = false
    void listen<{ sessionId: string; activity: TaskActivity }>('task:activity', (event) => {
      const payload = event.payload
      if (!payload || payload.sessionId !== taskId || !payload.activity) return
      setItems((prev) => mergeActivityItems(prev, [payload.activity]))
    })
      .then((fn) => {
        if (disposed) fn()
        else off = fn
      })
      .catch(() => {
        // 事件订阅失败不影响历史加载，忽略即可。
      })
    return () => {
      disposed = true
      off?.()
    }
  }, [taskId])

  const loadOlder = useCallback(async () => {
    if (!cursor || loadingOlder) return
    setLoadingOlder(true)
    setOlderError(null)
    try {
      const page = await ipc.taskActivityList(taskId, PAGE_SIZE, cursor)
      setItems((prev) => prependActivityItems(prev, page.items ?? []))
      setHasMore(page.hasMore)
      setCursor(page.nextCursor ?? null)
    } catch (err) {
      setOlderError(errorMessage(err))
    } finally {
      setLoadingOlder(false)
    }
  }, [cursor, loadingOlder, taskId])

  const toggle = useCallback((id: string) => {
    setExpanded((prev) => ({ ...prev, [id]: !prev[id] }))
  }, [])

  return (
    <TaskActivityTimelineView
      items={items}
      loading={loading}
      error={error}
      olderError={olderError}
      hasMore={hasMore}
      loadingOlder={loadingOlder}
      expanded={expanded}
      onLoadOlder={() => void loadOlder()}
      onToggle={toggle}
      onRetry={() => setReloadToken((value) => value + 1)}
    />
  )
}
