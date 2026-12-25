import { useCallback, useEffect, useMemo, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import type { ApprovalRecord } from '../../lib/types'
import {
  approvalClock,
  approvalDecisionLabel,
  approvalIsTerminal,
  approvalPreview,
  approvalScopeLabel,
  approvalStatusClass,
  approvalStatusLabel,
  approvalTarget,
  approvalToolLabel,
  mergeApprovalItems,
  splitApprovals,
} from '../../lib/taskApproval'
import { useSettingsStore } from '../../stores/settings'
import { AlertIcon, CheckIcon, ClockIcon, WrenchIcon, XIcon } from '../ui/icons'
import { ConfirmDialog } from '../ui/Dialog'
import { BaseButton } from "../ui/BaseButton"

/** 待审批倒计时：从请求时间起算，超时后端按拒绝处理；剩余 <30s 进入警告态。 */
function ApprovalCountdown({ requestedAt }: { requestedAt: number }) {
  const timeoutSecs = useSettingsStore((s) => s.settings.agentApprovalTimeoutSecs)
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(id)
  }, [])
  const remaining = Math.max(0, Math.ceil((requestedAt + timeoutSecs * 1000 - now) / 1000))
  return (
    <span
      className={`task-approval__countdown${remaining < 30 ? ' task-approval__countdown--urgent' : ''}`}
      title={`超时 ${timeoutSecs} 秒将按拒绝处理`}
    >
      <ClockIcon size={12} /> 剩余 {remaining}s
    </span>
  )
}

const PAGE_SIZE = 100

const DECISIONS: Array<{
  key: 'allow' | 'allow_session' | 'deny'
  label: string
  className: string
}> = [
  { key: 'allow', label: '批准本次', className: 'task-approval__btn--allow' },
  { key: 'allow_session', label: '本会话允许', className: 'task-approval__btn--relax' },
  { key: 'deny', label: '拒绝', className: 'task-approval__btn--deny' },
]

export interface TaskApprovalPanelViewProps {
  items: ApprovalRecord[]
  loading: boolean
  error: string | null
  olderError?: string | null
  hasMore: boolean
  loadingOlder: boolean
  /** 正在处理决策的审批 id；非空时对应卡片展示加载态并禁用所有按钮（防重复点击）。 */
  decidingId: string | null
  decisionError: string | null
  onDecide: (approvalId: string, decision: 'allow' | 'allow_session' | 'deny') => void
  onLoadOlder: () => void
  onRetry: () => void
}

/** 单条审批卡（纯渲染）。pending 可操作，终态只展示状态与决策结果。 */
function ApprovalCard({
  record,
  busy,
  onDecide,
}: {
  record: ApprovalRecord
  busy: boolean
  onDecide: TaskApprovalPanelViewProps['onDecide']
}) {
  const terminal = approvalIsTerminal(record.status)
  const target = approvalTarget(record)
  const preview = approvalPreview(record)
  const decidedTs = record.decidedAt ?? record.requestedAt

  return (
    <li className={`task-approval__card task-approval__card--${record.status}`}>
      <div className="task-approval__card-head">
        <div className="task-approval__card-title">
          <WrenchIcon size={12} />
          <strong>{approvalToolLabel(record)}</strong>
          <span className={`task-approval__badge ${approvalStatusClass(record.status)}`}>
            {approvalStatusLabel(record.status)}
          </span>
        </div>
        <span className="muted mono">{approvalClock(record.requestedAt)}</span>
        {!terminal ? <ApprovalCountdown requestedAt={record.requestedAt} /> : null}
      </div>

      <div className="task-approval__card-meta">
        <span>权限范围：{approvalScopeLabel(record.permissionScope)}</span>
        {target ? <span className="mono task-approval__target">目标：{target}</span> : null}
        {record.turnId ? (
          <span className="mono muted">轮次：{record.turnId.slice(0, 12)}</span>
        ) : null}
      </div>

      {preview ? <pre className="task-approval__preview">{preview}</pre> : null}

      {terminal ? (
        <div className="task-approval__decision">
          <span>决策：{approvalDecisionLabel(record.decision)}</span>
          {record.decisionReason ? (
            <span className="muted"> · {record.decisionReason}</span>
          ) : null}
          <span className="muted"> · {approvalClock(decidedTs)}</span>
        </div>
      ) : (
        <div className="task-approval__actions">
          {busy ? (
            <span className="task-approval__busy">处理中…</span>
          ) : (
            DECISIONS.map((d) => (
              <BaseButton
                type="button"
                key={d.key}
                className={`task-approval__btn ${d.className}`}
                disabled={busy}
                title={d.key === 'allow_session'
                  ? '放宽授权：本任务后续同类操作将不再逐次确认，请确认可信后再用'
                  : undefined}
                onClick={() => onDecide(record.approvalId, d.key)}
              >
                {d.key === 'allow' ? <CheckIcon size={12} /> : d.key === 'deny' ? <XIcon size={12} /> : <ClockIcon size={12} />}
                {d.label}
              </BaseButton>
            ))
          )}
        </div>
      )}
    </li>
  )
}

/**
 * P3.2 B3：任务审批面板展示层（纯渲染，便于单测）。
 * 待审批与历史分区：待审批优先展示且可操作，历史只读并标记终态。
 */
export function TaskApprovalPanelView({
  items,
  loading,
  error,
  olderError,
  hasMore,
  loadingOlder,
  decidingId,
  decisionError,
  onDecide,
  onLoadOlder,
  onRetry,
}: TaskApprovalPanelViewProps) {
  const { pending, history } = useMemo(() => splitApprovals(items), [items])
  const [confirmSession, setConfirmSession] = useState<ApprovalRecord | null>(null)
  const handleDecide = (approvalId: string, decision: 'allow' | 'allow_session' | 'deny') => {
    if (decision === 'allow_session') {
      const record = items.find((item) => item.approvalId === approvalId) ?? null
      setConfirmSession(record)
      return
    }
    onDecide(approvalId, decision)
  }

  if (loading && items.length === 0) {
    return (
      <section className="task-approval" aria-busy="true">
        <div className="task-approval__head">
          <WrenchIcon size={12} />
          <strong>审批管理</strong>
          <span className="muted">加载中…</span>
        </div>
      </section>
    )
  }

  return (
    <section className="task-approval">
      <div className="task-approval__head">
        <WrenchIcon size={12} />
        <strong>审批管理</strong>
        {pending.length > 0 ? (
          <span className="task-approval__count">{pending.length} 项待处理</span>
        ) : (
          <span className="muted">无待处理</span>
        )}
      </div>

      {/* 错误横幅不依赖 items 是否为空：已有数据时翻页/刷新失败也必须可见。 */}
      {error ? (
        <div className="task-approval__error" role="alert">
          <AlertIcon size={12} />
          <span>审批记录加载失败：{error}</span>
          <BaseButton type="button" className="task-approval__retry" onClick={onRetry}>
            重试
          </BaseButton>
        </div>
      ) : null}
      {olderError ? (
        <div className="task-approval__error" role="alert">
          <AlertIcon size={12} />
          <span>加载更早审批失败：{olderError}</span>
        </div>
      ) : null}

      {decisionError ? (
        <div className="task-approval__error" role="alert">
          <AlertIcon size={12} />
          <span>决策失败：{decisionError}</span>
        </div>
      ) : null}

      {items.length === 0 && !error ? (
        <div className="task-approval__empty muted">该任务还没有审批记录。</div>
      ) : (
        <>
          {pending.length > 0 ? (
            <div className="task-approval__section">
              <div className="task-approval__section-title">待审批</div>
              <ul className="task-approval__list">
                {pending.map((record) => (
                  <ApprovalCard
                    key={record.approvalId}
                    record={record}
                    busy={decidingId === record.approvalId}
                    onDecide={handleDecide}
                  />
                ))}
              </ul>
            </div>
          ) : null}

          {history.length > 0 ? (
            <div className="task-approval__section">
              <div className="task-approval__section-title">历史记录</div>
              <ul className="task-approval__list">
                {history.map((record) => (
                  <ApprovalCard
                    key={record.approvalId}
                    record={record}
                    busy={false}
                    onDecide={onDecide}
                  />
                ))}
              </ul>
            </div>
          ) : null}

          {hasMore ? (
            <BaseButton
              type="button"
              className="task-approval__more"
              onClick={onLoadOlder}
              disabled={loadingOlder}
            >
              {loadingOlder ? '加载中…' : '加载更早的记录'}
            </BaseButton>
          ) : null}
        </>
      )}

      <ConfirmDialog
        open={confirmSession !== null}
        onOpenChange={(open) => { if (!open) setConfirmSession(null) }}
        title="放宽为本会话允许？"
        description={confirmSession
          ? `将允许「${approvalToolLabel(confirmSession)}」在本任务会话内后续同类操作不再逐次询问。作用域仅限当前任务，但期间模型可执行多次写操作或命令，请确认本次请求可信。`
          : ''}
        confirmText="确认本会话允许"
        destructive={false}
        tone="warning"
        onConfirm={async () => {
          if (!confirmSession) return
          onDecide(confirmSession.approvalId, 'allow_session')
          setConfirmSession(null)
        }}
      />
    </section>
  )
}

/** 容器：负责 IPC 加载、分页、轮询刷新与决策动作。 */
export function TaskApprovalPanel({ taskId }: { taskId: string }) {
  const [items, setItems] = useState<ApprovalRecord[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [hasMore, setHasMore] = useState(false)
  const [cursor, setCursor] = useState<string | null>(null)
  const [loadingOlder, setLoadingOlder] = useState(false)
  const [olderError, setOlderError] = useState<string | null>(null)
  const [decidingId, setDecidingId] = useState<string | null>(null)
  const [decisionError, setDecisionError] = useState<string | null>(null)
  const [reloadToken, setReloadToken] = useState(0)

  const refresh = useCallback(async () => {
    try {
      const page = await ipc.taskApprovalList(taskId, null, null, PAGE_SIZE)
      setItems((prev) => mergeApprovalItems(page.items ?? [], prev))
      setHasMore(page.hasMore)
      setCursor(page.nextCursor ?? null)
      setError(null)
    } catch (err) {
      setError(errorMessage(err))
    }
  }, [taskId])

  // 切换任务 / 重试时清空并重新加载。
  useEffect(() => {
    let cancelled = false
    setItems([])
    setError(null)
    setOlderError(null)
    setDecisionError(null)
    setHasMore(false)
    setCursor(null)
    setLoading(true)
    void ipc
      .taskApprovalList(taskId, null, null, PAGE_SIZE)
      .then((page) => {
        if (cancelled) return
        setItems(page.items ?? [])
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

  // 低频轮询覆盖后端状态变化（超时/取消从其它入口发生时 UI 也能同步）。
  useEffect(() => {
    const timer = window.setInterval(() => {
      if (document.hidden || decidingId) return
      void refresh()
    }, 4000)
    return () => window.clearInterval(timer)
  }, [refresh, decidingId])

  const loadOlder = useCallback(async () => {
    if (!cursor || loadingOlder) return
    setLoadingOlder(true)
    setOlderError(null)
    try {
      const page = await ipc.taskApprovalList(taskId, null, null, PAGE_SIZE, cursor)
      setItems((prev) => {
        const existingIds = new Set(prev.map((item) => item.approvalId))
        return [...prev, ...(page.items ?? []).filter((item) => !existingIds.has(item.approvalId))]
      })
      setHasMore(page.hasMore)
      setCursor(page.nextCursor ?? null)
    } catch (err) {
      setOlderError(errorMessage(err))
    } finally {
      setLoadingOlder(false)
    }
  }, [cursor, loadingOlder, taskId])

  const handleDecide = useCallback(
    async (approvalId: string, decision: 'allow' | 'allow_session' | 'deny') => {
      // 处理中禁止再次决策（防重复点击）。
      if (decidingId) return
      setDecidingId(approvalId)
      setDecisionError(null)
      try {
        const applied = await ipc.agentApprovalRespond(approvalId, decision)
        if (!applied) {
          setDecisionError('该审批已被处理或已过期，请刷新后重试')
        }
        await refresh()
      } catch (err) {
        setDecisionError(errorMessage(err))
      } finally {
        setDecidingId(null)
      }
    },
    [decidingId, refresh],
  )

  return (
    <TaskApprovalPanelView
      items={items}
      loading={loading}
      error={error}
      olderError={olderError}
      hasMore={hasMore}
      loadingOlder={loadingOlder}
      decidingId={decidingId}
      decisionError={decisionError}
      onDecide={(id, decision) => void handleDecide(id, decision)}
      onLoadOlder={() => void loadOlder()}
      onRetry={() => setReloadToken((value) => value + 1)}
    />
  )
}
