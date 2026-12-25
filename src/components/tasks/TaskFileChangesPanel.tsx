import { useCallback, useEffect, useMemo, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import type { FileChangeRecord, FileOperation } from '../../lib/types'
import {
  countByOperation,
  fileBaseName,
  fileClock,
  fileConfidenceLabel,
  fileDirName,
  fileHashState,
  fileOperationLabel,
  fileSourceLabel,
  filterByOperation,
  filterByPath,
  hashShort,
  isInferred,
  mergeFileChangeItems,
} from '../../lib/taskFileChanges'
import {
  AlertIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CopyIcon,
  FileTextIcon,
  FolderIcon,
  RefreshIcon,
  TrashIcon,
  WrenchIcon,
} from '../ui/icons'
import { TaskFileDiffToggle } from './TaskFileDiffPanel'
import { BaseButton } from "../ui/BaseButton"

const PAGE_SIZE = 120

const OPERATION_FILTERS: Array<{ key: FileOperation | null; label: string }> = [
  { key: null, label: '全部' },
  { key: 'created', label: '新建' },
  { key: 'modified', label: '修改' },
  { key: 'deleted', label: '删除' },
  { key: 'moved', label: '移动' },
  { key: 'copied', label: '复制' },
]

function OperationIcon({ operation }: { operation: FileOperation }) {
  switch (operation) {
    case 'created':
      return <FileTextIcon size={12} />
    case 'deleted':
      return <TrashIcon size={12} />
    case 'moved':
      return <FolderIcon size={12} />
    case 'copied':
      return <CopyIcon size={12} />
    default:
      return <WrenchIcon size={12} />
  }
}

export interface TaskFileChangesPanelViewProps {
  taskId?: string
  items: FileChangeRecord[]
  loading: boolean
  error: string | null
  hasMore: boolean
  loadingOlder: boolean
  operationFilter: FileOperation | null
  pathQuery: string
  onOperationFilter: (op: FileOperation | null) => void
  onPathQuery: (query: string) => void
  onLoadOlder: () => void
  onRetry: () => void
}

/** 单条变更卡（纯渲染）。点击展开前后 hash 详情；差异查看按需加载。 */
function ChangeCard({
  record,
  expanded,
  onToggle,
  taskId,
}: {
  record: FileChangeRecord
  expanded: boolean
  onToggle: () => void
  taskId: string
}) {
  const before = fileHashState(record.beforeHash, record.hashError)
  const after = fileHashState(record.afterHash, record.hashError)
  const inferred = isInferred(record)
  const [diffOpen, setDiffOpen] = useState(false)

  return (
    <li
      className={`task-fc__card task-fc__card--${record.operation}${
        inferred ? ' task-fc__card--inferred' : ''
      }`}
    >
      <BaseButton
        type="button"
        className="task-fc__card-head"
        onClick={onToggle}
        aria-expanded={expanded}
      >
        <span className="task-fc__card-op">
          <OperationIcon operation={record.operation} />
        </span>
        <span className="task-fc__card-main">
          <span className="task-fc__card-path" title={record.filePath}>
            <strong>{fileBaseName(record.filePath)}</strong>
            {fileDirName(record.filePath) && (
              <span className="muted mono"> · {fileDirName(record.filePath)}</span>
            )}
          </span>
          <span className="task-fc__card-meta">
            <span className={`task-fc__badge task-fc__badge--${record.operation}`}>
              {fileOperationLabel(record.operation)}
            </span>
            <span
              className={`task-fc__badge ${
                inferred ? 'task-fc__badge--inferred' : 'task-fc__badge--exact'
              }`}
            >
              {fileConfidenceLabel(record.confidence)}
            </span>
            <span className="muted">{fileSourceLabel(record.sourceType)}</span>
            {record.hashError && (
              <span className="task-fc__badge task-fc__badge--hasherror" title={record.hashError}>
                Hash 读取失败
              </span>
            )}
            {record.oldPath && (
              <span className="muted mono" title={record.oldPath}>
                源：{fileBaseName(record.oldPath)}
              </span>
            )}
          </span>
        </span>
        <span className="task-fc__card-right">
          <span className="muted mono">{fileClock(record.createdAt)}</span>
          {expanded ? <ChevronDownIcon size={14} /> : <ChevronRightIcon size={14} />}
        </span>
      </BaseButton>
      {expanded && (
        <div className="task-fc__card-detail">
          <div className="task-fc__hash-row">
            <span className="task-fc__hash-label">操作前</span>
            <span
              className={`task-fc__hash-value task-fc__hash-value--${
                before.label === '不存在' ? 'missing' : 'present'
              }`}
            >
              {before.label === '不存在'
                ? '文件不存在'
                : before.label === '读取失败'
                  ? '读取失败'
                  : `${before.label} · ${hashShort(before.hash)}`}
            </span>
          </div>
          <div className="task-fc__hash-row">
            <span className="task-fc__hash-label">操作后</span>
            <span
              className={`task-fc__hash-value task-fc__hash-value--${
                after.label === '不存在' ? 'missing' : 'present'
              }`}
            >
              {after.label === '不存在'
                ? '文件不存在'
                : after.label === '读取失败'
                  ? '读取失败'
                  : `${after.label} · ${hashShort(after.hash)}`}
            </span>
          </div>
          {record.hashError && (
            <div className="task-fc__hash-error">
              <AlertIcon size={12} /> {record.hashError}
            </div>
          )}
          <div className="task-fc__card-detail-foot muted">
            来源工具 {record.sourceName} · Turn {record.turnId ?? '—'}
            {inferred && ' · 推断记录：由执行前后工作区快照差异得出'}
          </div>
        </div>
      )}
      <div className="task-fc__card-actions">
        <TaskFileDiffToggle
          taskId={taskId}
          changeId={record.changeId}
          open={diffOpen}
          onToggle={() => setDiffOpen((v) => !v)}
        />
      </div>
    </li>
  )
}

/** 纯展示视图。 */
export function TaskFileChangesPanelView({
  taskId = '',
  items,
  loading,
  error,
  hasMore,
  loadingOlder,
  operationFilter,
  pathQuery,
  onOperationFilter,
  onPathQuery,
  onLoadOlder,
  onRetry,
}: TaskFileChangesPanelViewProps) {
  const [expanded, setExpanded] = useState<Set<string>>(new Set())
  const counts = useMemo(() => countByOperation(items), [items])
  const filtered = useMemo(() => {
    const byOp = filterByOperation(items, operationFilter)
    return filterByPath(byOp, pathQuery)
  }, [items, operationFilter, pathQuery])

  const toggle = (id: string) => {
    setExpanded((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  return (
    <section className="task-fc">
      <header className="task-fc__header">
        <div className="task-fc__title">
          <FileTextIcon size={14} />
          <h3>文件变更</h3>
          <span className="task-fc__count">{items.length}</span>
        </div>
        <div className="task-fc__summary muted">
          {OPERATION_FILTERS.slice(1)
            .filter((f) => (counts[f.key as FileOperation] ?? 0) > 0)
            .map((f) => (
              <span key={f.key} className="task-fc__summary-item">
                {f.label} {counts[f.key as FileOperation]}
              </span>
            ))}
        </div>
      </header>

      <div className="task-fc__toolbar">
        <div
          className="task-fc__filters"
          role="tablist"
          aria-label="按变更类型筛选"
          onKeyDown={(event) => {
            if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return
            event.preventDefault()
            const idx = OPERATION_FILTERS.findIndex((f) => f.key === operationFilter)
            const next = event.key === 'Home' ? 0
              : event.key === 'End' ? OPERATION_FILTERS.length - 1
              : event.key === 'ArrowRight' ? (idx + 1) % OPERATION_FILTERS.length
              : (idx - 1 + OPERATION_FILTERS.length) % OPERATION_FILTERS.length
            onOperationFilter(OPERATION_FILTERS[next].key)
            event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus()
          }}
        >
          {OPERATION_FILTERS.map((f) => (
            <BaseButton
              key={f.key ?? 'all'}
              type="button"
              role="tab"
              aria-selected={operationFilter === f.key}
              tabIndex={operationFilter === f.key ? 0 : -1}
              className={`task-fc__filter ${
                operationFilter === f.key ? 'task-fc__filter--active' : ''
              }`}
              onClick={() => onOperationFilter(f.key)}
            >
              {f.label}
            </BaseButton>
          ))}
        </div>
        <label className="task-fc__search">
          <input
            type="text"
            value={pathQuery}
            onChange={(e) => onPathQuery(e.target.value)}
            placeholder="按文件路径筛选"
            aria-label="按文件路径筛选"
          />
        </label>
      </div>

      {error && (
        <div className="task-fc__error" role="alert">
          <AlertIcon size={14} /> <span>{error}</span>
          <BaseButton type="button" onClick={onRetry}>
            <RefreshIcon size={12} /> 重试
          </BaseButton>
        </div>
      )}

      {loading ? (
        <div className="task-fc__state" role="status">
          <span className="spin" /> 正在加载文件变更…
        </div>
      ) : filtered.length === 0 && !error ? (
        <div className="task-fc__state task-fc__state--empty">
          <FileTextIcon size={20} />
          <span>{items.length === 0 ? '本任务暂无文件变更记录' : '没有匹配的变更记录'}</span>
          <span className="muted">新建、修改、删除、移动或复制文件后会在这里显示</span>
        </div>
      ) : (
        <ul className="task-fc__list">
          {filtered.map((record) => (
            <ChangeCard
              key={record.changeId}
              record={record}
              expanded={expanded.has(record.changeId)}
              onToggle={() => toggle(record.changeId)}
              taskId={taskId}
            />
          ))}
        </ul>
      )}

      {!loading && hasMore && (
        <BaseButton
          type="button"
          className="task-fc__load-more"
          onClick={onLoadOlder}
          disabled={loadingOlder}
        >
          {loadingOlder ? '加载中…' : '加载更早的记录'}
        </BaseButton>
      )}
    </section>
  )
}

/** 容器：IPC 加载、分页、筛选与实时刷新（监听 task:file-change）。 */
export function TaskFileChangesPanel({ taskId }: { taskId: string }) {
  const [items, setItems] = useState<FileChangeRecord[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [hasMore, setHasMore] = useState(false)
  const [cursor, setCursor] = useState<string | null>(null)
  const [loadingOlder, setLoadingOlder] = useState(false)
  const [operationFilter, setOperationFilter] = useState<FileOperation | null>(null)
  const [pathQuery, setPathQuery] = useState('')
  const [reloadToken, setReloadToken] = useState(0)

  const loadFirstPage = useCallback(async () => {
    const page = await ipc.taskFileChangeList(taskId, null, null, PAGE_SIZE)
    setHasMore(page.hasMore)
    setCursor(page.nextCursor ?? null)
    return page.items ?? []
  }, [taskId])

  useEffect(() => {
    let cancelled = false
    setItems([])
    setError(null)
    setHasMore(false)
    setCursor(null)
    setLoading(true)
    void loadFirstPage()
      .then((pageItems) => {
        if (!cancelled) setItems(pageItems)
      })
      .catch((err) => {
        if (!cancelled) setError(errorMessage(err))
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [taskId, reloadToken, loadFirstPage])

  // 实时追加：后端写入 file_changes 后广播 task:file-change。
  useEffect(() => {
    let disposed = false
    let unlisten: (() => void) | undefined
    void import('@tauri-apps/api/event')
      .then(({ listen }) =>
        listen<{ sessionId: string }>('task:file-change', (event) => {
          if (disposed || event.payload.sessionId !== taskId) return
          void loadFirstPage()
            .then((pageItems) => {
              if (!disposed) {
                setItems((prev) => mergeFileChangeItems(pageItems, prev))
                setError(null)
              }
            })
            .catch(() => {
              /* 实时刷新失败保留现有列表，低频轮询/手动重试兜底 */
            })
        }),
      )
      .then((fn) => {
        if (disposed) fn?.()
        else unlisten = fn
      })
      .catch(() => {
        /* 非 Tauri 环境（测试）无事件总线，忽略 */
      })
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [taskId, loadFirstPage])

  // 低频轮询兜底（实时事件丢失时也能同步）。
  useEffect(() => {
    const timer = window.setInterval(() => {
      if (document.hidden) return
      void loadFirstPage()
        .then((pageItems) => {
          setItems((prev) => mergeFileChangeItems(pageItems, prev))
          setError(null)
        })
        .catch(() => {
          /* 保留现有列表 */
        })
    }, 8000)
    return () => window.clearInterval(timer)
  }, [loadFirstPage])

  const loadOlder = useCallback(async () => {
    if (!cursor || loadingOlder) return
    setLoadingOlder(true)
    try {
      const page = await ipc.taskFileChangeList(taskId, null, null, PAGE_SIZE, cursor)
      setItems((prev) => mergeFileChangeItems(page.items ?? [], prev))
      setHasMore(page.hasMore)
      setCursor(page.nextCursor ?? null)
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setLoadingOlder(false)
    }
  }, [cursor, loadingOlder, taskId])

  return (
    <TaskFileChangesPanelView
      taskId={taskId}
      items={items}
      loading={loading}
      error={error}
      hasMore={hasMore}
      loadingOlder={loadingOlder}
      operationFilter={operationFilter}
      pathQuery={pathQuery}
      onOperationFilter={setOperationFilter}
      onPathQuery={setPathQuery}
      onLoadOlder={() => void loadOlder()}
      onRetry={() => setReloadToken((value) => value + 1)}
    />
  )
}
