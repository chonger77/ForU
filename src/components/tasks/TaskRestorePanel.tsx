/**
 * Task 安全恢复面板。
 *
 * 流程：选择 Checkpoint → 生成服务端预览（只读）→ 用户逐一勾选 → 二次确认 → 执行 → 结果 + 历史。
 * 安全判定全部由服务端完成；本组件不自行判断可否恢复，冲突文件默认不勾选。
 */
import { useCallback, useEffect, useMemo, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import type {
  CheckpointMeta,
  RestoreDecision,
  RestoreExecution,
  RestoreFileResult,
  RestorePreview,
  RestoreRecord,
} from '../../lib/types'
import {
  defaultSelectedPaths,
  executionSummary,
  isSelectable,
  resultStatusLabel,
  safetyClass,
  safetyLabel,
  shortHash,
  toExecuteItems,
} from '../../lib/taskRestore'
import { ConfirmDialog } from '../ui/Dialog'
import { Button, EmptyState } from '../ui/primitives'
import {
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  ClockIcon,
  RefreshIcon,
} from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

const PAGE_SIZE = 120

export interface TaskRestorePanelProps {
  taskId: string
}

/** 单条判定行的纯展示组件。 */
export function RestoreDecisionRow({
  decision,
  selected,
  onToggle,
}: {
  decision: RestoreDecision
  selected: boolean
  onToggle: () => void
}) {
  const selectable = isSelectable(decision)
  return (
    <li className={`task-restore__row task-restore__row--${safetyClass(decision.safety)}`}>
      <label className="task-restore__row-main">
        <input
          type="checkbox"
          checked={selected}
          disabled={!selectable}
          onChange={onToggle}
          aria-label={`恢复 ${decision.filePath}`}
        />
        <span className="task-restore__path" title={decision.filePath}>
          {decision.filePath}
        </span>
        <span className={`task-restore__badge task-restore__badge--${safetyClass(decision.safety)}`}>
          {safetyLabel(decision.safety)}
        </span>
        {decision.confidence === 'inferred' ? (
          <span className="task-restore__badge task-restore__badge--inferred">推断</span>
        ) : null}
      </label>
      <div className="task-restore__hashes muted">
        <span title={decision.restoreTargetHash ?? ''}>A {shortHash(decision.restoreTargetHash)}</span>
        <span title={decision.afterHash ?? ''}>B {shortHash(decision.afterHash)}</span>
        <span title={decision.currentHash ?? ''}>C {shortHash(decision.currentHash)}</span>
      </div>
      <div className="task-restore__reason muted">{decision.reason}</div>
    </li>
  )
}

/** 单条执行结果的纯展示组件。 */
export function RestoreResultRow({ result }: { result: RestoreFileResult }) {
  const ok = result.restoreStatus === 'restored' && !result.blocked
  return (
    <li className={`task-restore__row task-restore__row--${ok ? 'restorable' : 'conflict'}`}>
      <div className="task-restore__row-main">
        {ok ? <CheckIcon size={12} /> : <AlertIcon size={12} />}
        <span className="task-restore__path" title={result.filePath}>
          {result.filePath}
        </span>
        <span className="task-restore__status-text">{resultStatusLabel(result.restoreStatus)}</span>
      </div>
      <div className="task-restore__hashes muted">
        <span>A {shortHash(result.targetHash)}</span>
        <span>C {shortHash(result.originalCurrentHash)}</span>
        <span>写回 {shortHash(result.restoredHash)}</span>
      </div>
      {result.conflictReason ? (
        <div className="task-restore__reason muted">{result.conflictReason}</div>
      ) : null}
    </li>
  )
}

export function TaskRestorePanel({ taskId }: TaskRestorePanelProps) {
  const [open, setOpen] = useState(false)
  const [checkpoints, setCheckpoints] = useState<CheckpointMeta[]>([])
  const [checkpointId, setCheckpointId] = useState<string>('')
  const [preview, setPreview] = useState<RestorePreview | null>(null)
  const [selected, setSelected] = useState<Set<string>>(new Set())
  const [loadingPreview, setLoadingPreview] = useState(false)
  const [executing, setExecuting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [historyError, setHistoryError] = useState<string | null>(null)
  const [execution, setExecution] = useState<RestoreExecution | null>(null)
  const [history, setHistory] = useState<RestoreRecord[]>([])
  const [confirmOpen, setConfirmOpen] = useState(false)
  const [historyOpen, setHistoryOpen] = useState(false)

  const loadCheckpoints = useCallback(async () => {
    setError(null)
    try {
      const list = await ipc.checkpointList(taskId)
      setCheckpoints(list)
      setCheckpointId((prev) => prev || list[0]?.id || '')
    } catch (e) {
      setError(errorMessage(e))
    }
  }, [taskId])

  const loadHistory = useCallback(async () => {
    setHistoryError(null)
    try {
      setHistory(await ipc.taskRestoreHistory(taskId, PAGE_SIZE, null))
    } catch (e) {
      // 历史加载失败不覆盖主流程错误，单独在历史区展示。
      setHistoryError(errorMessage(e))
    }
  }, [taskId])

  useEffect(() => {
    if (!open) return
    void loadCheckpoints()
    void loadHistory()
  }, [open, loadCheckpoints, loadHistory])

  const doPreview = useCallback(async () => {
    if (!checkpointId) {
      setError('请先选择一个检查点')
      return
    }
    setLoadingPreview(true)
    setError(null)
    setExecution(null)
    setPreview(null)
    try {
      const p = await ipc.taskRestorePreview(taskId, checkpointId)
      setPreview(p)
      setSelected(new Set(defaultSelectedPaths(p)))
    } catch (e) {
      setError(errorMessage(e))
    } finally {
      setLoadingPreview(false)
    }
  }, [taskId, checkpointId])

  const toggle = useCallback((path: string) => {
    setSelected((prev) => {
      const next = new Set(prev)
      if (next.has(path)) next.delete(path)
      else next.add(path)
      return next
    })
  }, [])

  const doExecute = useCallback(async () => {
    if (!preview) return
    setExecuting(true)
    setError(null)
    try {
      const items = toExecuteItems(preview, selected)
      const exec = await ipc.taskRestoreExecute(taskId, checkpointId, items)
      setExecution(exec)
      setConfirmOpen(false)
      // 文件已变化，旧预览不再有效；但必须保留执行结果明细，
      // 不能调用会立刻 setExecution(null) 的 doPreview()。
      setPreview(null)
      void loadHistory()
    } catch (e) {
      setError(errorMessage(e))
      setConfirmOpen(false)
    } finally {
      setExecuting(false)
    }
  }, [preview, selected, taskId, checkpointId, loadHistory])

  const selectedCount = selected.size
  const confirmDescription = useMemo(
    () =>
      `将把 ${selectedCount} 个文件恢复到检查点内容（覆盖当前内容）。已跳过与冲突文件不会改动；执行前会再次校验 Hash。`,
    [selectedCount],
  )

  return (
    <section className="task-restore">
      <BaseButton
        type="button"
        className="task-restore__toggle"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
      >
        {open ? <ChevronDownIcon size={14} /> : <ChevronRightIcon size={14} />}
        <RefreshIcon size={14} />
        安全恢复
        {history.length > 0 ? (
          <span className="task-restore__count">{history.length}</span>
        ) : null}
      </BaseButton>

      {open ? (
        <div className="task-restore__body">
          <p className="task-restore__hint muted">
            恢复基于三方 Hash 校验：A = 检查点快照，B = Agent 最近写入，C = 当前文件。冲突文件默认跳过，绝不自动覆盖或删除快照外新增文件。
          </p>

          <div className="task-restore__controls">
            <select
              className="task-restore__select"
              value={checkpointId}
              onChange={(e) => {
                setCheckpointId(e.target.value)
                setPreview(null)
                setExecution(null)
              }}
              aria-label="选择检查点"
            >
              <option value="">选择检查点…</option>
              {checkpoints.map((cp) => (
                <option key={cp.id} value={cp.id}>
                  {cp.label || cp.id} · {new Date(cp.createdAtMs).toLocaleString()}
                  {cp.truncated ? '（已截断）' : ''}
                </option>
              ))}
            </select>
            <Button onClick={() => void doPreview()} disabled={!checkpointId || loadingPreview}>
              {loadingPreview ? '分析中…' : '生成恢复预览'}
            </Button>
            <Button onClick={() => void loadHistory()}>刷新历史</Button>
          </div>

          {error ? (
            <div className="task-restore__error" role="alert">
              <AlertIcon size={14} /> {error}
            </div>
          ) : null}

          {preview ? (
            <div className="task-restore__preview">
              <div className="task-restore__summary">
                <span className="task-restore__badge task-restore__badge--restorable">
                  可恢复 {preview.restorableCount}
                </span>
                <span className="task-restore__badge task-restore__badge--already">
                  已就位 {preview.alreadyRestoredCount}
                </span>
                <span className="task-restore__badge task-restore__badge--conflict">
                  冲突 {preview.conflictCount}
                </span>
                <span className="task-restore__badge task-restore__badge--skip">
                  跳过 {preview.skippedCount}
                </span>
                <BaseButton
                  type="button"
                  className="task-restore__select-all"
                  disabled={!preview.decisions.some(isSelectable)}
                  onClick={() => {
                    const selectable = preview.decisions.filter(isSelectable).map((d) => d.filePath)
                    const allSelected = selectable.length > 0 && selectable.every((p) => selected.has(p))
                    setSelected(new Set(allSelected ? [] : selectable))
                  }}
                >
                  {preview.decisions.filter(isSelectable).length > 0
                    && preview.decisions.filter(isSelectable).every((d) => selected.has(d.filePath))
                    ? '取消全选'
                    : '全选可恢复项'}
                </BaseButton>
              </div>
              <p className="task-restore__note muted">{preview.note}</p>
              {preview.decisions.length > 0 ? (
                <ul className="task-restore__list">
                  {preview.decisions.map((d) => (
                    <RestoreDecisionRow
                      key={d.filePath}
                      decision={d}
                      selected={selected.has(d.filePath)}
                      onToggle={() => toggle(d.filePath)}
                    />
                  ))}
                </ul>
              ) : (
                <EmptyState compact className="task-restore__empty" title="该检查点没有可预览的文件" />
              )}
              <div className="task-restore__actions">
                <Button
                  variant="primary"
                  onClick={() => setConfirmOpen(true)}
                  disabled={selectedCount === 0 || executing}
                >
                  恢复选中的 {selectedCount} 个文件
                </Button>
              </div>
            </div>
          ) : null}

          {executing ? (
            <div className="task-restore__progress" role="status">正在执行恢复，请稍候…</div>
          ) : null}

          {execution ? (
            <div className="task-restore__execution">
              <div className={`task-restore__exec-head ${execution.partialFailure ? 'is-partial' : 'is-done'}`}>
                {execution.partialFailure ? <AlertIcon size={14} /> : <CheckIcon size={14} />}
                {execution.partialFailure ? '恢复部分失败' : '恢复完成'} · {executionSummary(execution)}
              </div>
              <ul className="task-restore__list">
                {execution.results.map((r) => (
                  <RestoreResultRow key={r.filePath} result={r} />
                ))}
              </ul>
              <div className="task-restore__actions">
                <Button variant="outline" onClick={() => void doPreview()} disabled={!checkpointId || loadingPreview}>
                  {loadingPreview ? '分析中…' : '重新分析并生成新预览'}
                </Button>
              </div>
            </div>
          ) : null}

          <BaseButton
            type="button"
            className="task-restore__history-toggle"
            aria-expanded={historyOpen}
            onClick={() => setHistoryOpen((v) => !v)}
          >
            <ClockIcon size={12} />
            恢复历史（{history.length}）
          </BaseButton>
          {historyError ? (
            <div className="task-restore__error" role="alert">
              <AlertIcon size={14} /> 恢复历史加载失败：{historyError}
            </div>
          ) : null}
          {historyOpen ? (
            history.length > 0 ? (
              <ul className="task-restore__list task-restore__history">
                {history.map((rec) => (
                  <li key={rec.id} className="task-restore__row">
                    <div className="task-restore__row-main">
                      <span className="task-restore__path">{rec.filePath}</span>
                      <span className="muted">{resultStatusLabel(rec.restoreStatus)}</span>
                      <span className="muted">{new Date(rec.createdAt).toLocaleString()}</span>
                    </div>
                    <div className="task-restore__hashes muted">
                      <span>{shortHash(rec.restoreId)}</span>
                      <span>A {shortHash(rec.targetHash)}</span>
                      <span>写回 {shortHash(rec.restoredHash)}</span>
                    </div>
                  </li>
                ))}
              </ul>
            ) : (
              <EmptyState compact className="task-restore__empty" title="还没有恢复记录" />
            )
          ) : null}
        </div>
      ) : null}

      <ConfirmDialog
        open={confirmOpen}
        onOpenChange={setConfirmOpen}
        title="确认恢复文件"
        description={confirmDescription}
        confirmText="确认恢复"
        cancelText="取消"
        destructive
        loading={executing}
        onConfirm={() => void doExecute()}
      />
    </section>
  )
}
