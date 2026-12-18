import { useEffect, useMemo, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import { inlineHighlights, toSplitRows } from '../../lib/diffView'
import {
  currentStateClass,
  currentStateLabel,
  diffCountLabel,
  diffStatusLabel,
  hasDiffContent,
  needsDiffNotice,
} from '../../lib/taskFileDiff'
import type { FileDiffDetail, FileDiffHunk, FileDiffLine } from '../../lib/types'
import { AlertIcon, EyeIcon, RefreshIcon, XIcon } from '../ui/icons'

function MarkedText({ text, range }: { text: string; range: [number, number] | null }) {
  if (!range || range[0] >= range[1]) return <>{text || ' '}</>
  const [start, end] = range
  return (
    <>
      {text.slice(0, start)}
      <mark className="cp-diff__mark">{text.slice(start, end)}</mark>
      {text.slice(end)}
    </>
  )
}

function UnifiedHunk({ hunk, compact }: { hunk: FileDiffHunk; compact: boolean }) {
  const marks = useMemo(() => inlineHighlights(hunk.lines), [hunk.lines])
  const rows = hunk.lines
    .map((line: FileDiffLine, index: number) => ({ line, index }))
    .filter(({ line }) => !compact || line.kind !== 'ctx')
  return (
    <div className="cp-diff__lines">
      {rows.map(({ line, index }) => (
        <div className={`cp-diff__line cp-diff__line--${line.kind}`} key={index}>
          <span className="cp-diff__num">{line.oldLine ?? ''}</span>
          <span className="cp-diff__num">{line.newLine ?? ''}</span>
          <span className="cp-diff__sign">{line.kind === 'add' ? '+' : line.kind === 'del' ? '−' : ' '}</span>
          <span className="cp-diff__text"><MarkedText text={line.text} range={marks[index]} /></span>
        </div>
      ))}
    </div>
  )
}

function SplitHunk({ hunk, compact }: { hunk: FileDiffHunk; compact: boolean }) {
  const rows = useMemo(() => toSplitRows(hunk.lines), [hunk.lines])
  const visible = compact ? rows.filter((row) => row.kind !== 'ctx') : rows
  return (
    <div className="cp-diff__split">
      <div className="cp-diff__split-head">
        <span>操作前：{hunk.oldStart}</span>
        <span>操作后：{hunk.newStart}</span>
      </div>
      {visible.map((row) => (
        <div className={`cp-diff__srow cp-diff__srow--${row.kind}`} key={row.key}>
          <div className={`cp-diff__scell${row.left ? '' : ' cp-diff__scell--empty'}`}>
            {row.left ? (
              <>
                <span className="cp-diff__num">{row.left.oldLine ?? ''}</span>
                <span className="cp-diff__text"><MarkedText text={row.left.text} range={row.leftMark} /></span>
              </>
            ) : null}
          </div>
          <div className={`cp-diff__scell${row.right ? '' : ' cp-diff__scell--empty'}`}>
            {row.right ? (
              <>
                <span className="cp-diff__num">{row.right.newLine ?? ''}</span>
                <span className="cp-diff__text"><MarkedText text={row.right.text} range={row.rightMark} /></span>
              </>
            ) : null}
          </div>
        </div>
      ))}
    </div>
  )
}

/** 纯展示视图：只渲染后端返回的 hunks，绝不自行拼接历史内容。 */
export function TaskFileDiffPanelView({
  detail,
  mode,
  compact,
}: {
  detail: FileDiffDetail
  mode: 'unified' | 'split'
  compact: boolean
}) {
  if (!hasDiffContent(detail.summary) || detail.hunks.length === 0) {
    return <div className="cp-diff__empty">没有可展示的行级变化（内容可能仅换行符不同）。</div>
  }
  return (
    <div className="task-fd__hunks">
      {detail.hunks.map((hunk, index) => (
        <div className="cp-diff__hunk" key={`${detail.summary.changeId}-${index}`}>
          <div className="cp-diff__hunkhead">
            <span className="cp-diff__hunk-header">{hunk.header}</span>
            <span className="cp-diff__spacer" />
            <span className="commit-check__add">+{hunk.added}</span>
            <span className="commit-check__del">−{hunk.removed}</span>
          </div>
          {mode === 'unified' ? <UnifiedHunk hunk={hunk} compact={compact} /> : <SplitHunk hunk={hunk} compact={compact} />}
        </div>
      ))}
    </div>
  )
}

export interface TaskFileDiffPanelProps {
  taskId: string
  changeId: string
  onClose?: () => void
}

/** 容器：按需加载单条差异，含加载 / 错误状态与当前文件一致性提示。 */
export function TaskFileDiffPanel({ taskId, changeId, onClose }: TaskFileDiffPanelProps) {
  const [detail, setDetail] = useState<FileDiffDetail | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [mode, setMode] = useState<'unified' | 'split'>('unified')
  const [compact, setCompact] = useState(false)
  const [reloadToken, setReloadToken] = useState(0)

  useEffect(() => {
    let alive = true
    setLoading(true)
    setError(null)
    void ipc
      .taskFileDiffDetail(taskId, changeId)
      .then((result) => {
        if (alive) setDetail(result)
      })
      .catch((err) => {
        if (alive) {
          setDetail(null)
          setError(errorMessage(err))
        }
      })
      .finally(() => {
        if (alive) setLoading(false)
      })
    return () => {
      alive = false
    }
  }, [taskId, changeId, reloadToken])

  const currentBadge = detail ? currentStateClass(detail.current) : null

  return (
    <section className="task-fd">
      <header className="task-fd__head">
        <EyeIcon size={13} />
        <strong>文件差异</strong>
        <span className="cp-diff__spacer" />
        <button type="button" className="panel-link" onClick={() => setReloadToken((v) => v + 1)} disabled={loading} title="重新加载">
          <RefreshIcon size={12} className={loading ? 'spin' : undefined} />
        </button>
        {onClose ? (
          <button type="button" className="panel-link" onClick={onClose} title="收起差异">
            <XIcon size={12} />
          </button>
        ) : null}
      </header>

      {error ? (
        <div className="task-fd__error"><AlertIcon size={13} /> 加载差异失败：{error}</div>
      ) : loading ? (
        <div className="task-fd__state"><span className="spin" /> 正在计算差异…</div>
      ) : !detail ? (
        <div className="task-fd__state">暂无差异数据</div>
      ) : (
        <>
          <div className="task-fd__meta">
            <span className="mono" title={detail.summary.filePath}>{detail.summary.filePath}</span>
            {detail.summary.oldPath && (
              <span className="muted mono" title={detail.summary.oldPath}>← {detail.summary.oldPath}</span>
            )}
            <span className={`task-fd__status task-fd__status--${detail.summary.status}`}>
              {diffStatusLabel(detail.summary.status)}
            </span>
            {hasDiffContent(detail.summary) && (
              <span className="task-fd__counts">{diffCountLabel(detail.summary)}</span>
            )}
            {currentBadge && (
              <span className={`task-fd__current task-fd__current--${currentBadge}`} title={detail.current.note}>
                {currentStateLabel(detail.current.state)}
              </span>
            )}
          </div>
          {detail.current.state === 'changed' && (
            <div className="task-fd__warning">
              <AlertIcon size={12} /> 当前文件已被再次修改，下方历史差异可能与当前内容不一致。
            </div>
          )}
          {needsDiffNotice(detail.summary) ? (
            <div className="task-fd__notice">
              <AlertIcon size={12} /> {detail.summary.note || '该记录没有可验证的历史差异内容。'}
            </div>
          ) : (
            <>
              <div className="cp-diff__toolbar">
                <button type="button" className={`cp-diff__mode${mode === 'unified' ? ' cp-diff__mode--active' : ''}`} onClick={() => setMode('unified')}>统一</button>
                <button type="button" className={`cp-diff__mode${mode === 'split' ? ' cp-diff__mode--active' : ''}`} onClick={() => setMode('split')}>并排</button>
                <label className="cp-diff__compact">
                  <input type="checkbox" checked={compact} onChange={(e) => setCompact(e.target.checked)} />
                  只看改动行
                </label>
                <span className="cp-diff__spacer" />
                <span className="muted">Turn {detail.summary.turnId ?? '—'} · {detail.summary.sourceName}</span>
              </div>
              <TaskFileDiffPanelView detail={detail} mode={mode} compact={compact} />
            </>
          )}
        </>
      )}
    </section>
  )
}

/**
 * 文件变更卡片中的「查看差异」按钮 + 展开面板。
 * 只展示后端下发的差异；不提供恢复 / 回滚按钮（属于 B6）。
 */
export function TaskFileDiffToggle({
  taskId,
  changeId,
  open,
  onToggle,
}: {
  taskId: string
  changeId: string
  open: boolean
  onToggle: () => void
}) {
  return (
    <>
      <button
        type="button"
        className="task-fc__diff-toggle"
        onClick={(event) => {
          event.stopPropagation()
          onToggle()
        }}
        title="查看该变更的文件差异（只读）"
      >
        <EyeIcon size={12} /> 差异
      </button>
      {open && <TaskFileDiffPanel taskId={taskId} changeId={changeId} onClose={onToggle} />}
    </>
  )
}
