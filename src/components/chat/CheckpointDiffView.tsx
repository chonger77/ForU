import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import { inlineHighlights, toSplitRows } from '../../lib/diffView'
import type {
  CheckpointDiff,
  CheckpointDiffHunk,
  CheckpointFileDiff,
  CheckpointMeta,
} from '../../lib/types'
import { ArrowRightIcon, ChevronRightIcon, RefreshIcon, XIcon } from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

const WORKING = 'working'

const KIND_LABEL: Record<string, string> = {
  modified: '修改',
  added: '新增',
  removed: '删除',
}

function formatTime(ms: number): string {
  const date = new Date(ms)
  if (Number.isNaN(date.getTime())) return ''
  return date.toLocaleString(undefined, {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
  })
}

function optionLabel(cp: CheckpointMeta): string {
  return `${formatTime(cp.createdAtMs)} · ${cp.label || '无标签'}`
}

/** 字符级变化区间用细下划线标出，保留行内其他文字的可读性。 */
function Marked({ text, range }: { text: string; range: [number, number] | null }) {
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

function UnifiedLines({ hunk, compact }: { hunk: CheckpointDiffHunk; compact: boolean }) {
  const marks = useMemo(() => inlineHighlights(hunk.lines), [hunk.lines])
  const lines = compact
    ? hunk.lines.map((line, index) => ({ line, index })).filter(({ line }) => line.kind !== 'ctx')
    : hunk.lines.map((line, index) => ({ line, index }))
  return (
    <div className="cp-diff__lines">
      {lines.map(({ line, index }) => (
        <div className={`cp-diff__line cp-diff__line--${line.kind}`} key={index}>
          <span className="cp-diff__num" title="起点行号">{line.oldLine ?? ''}</span>
          <span className="cp-diff__num" title="终点行号">{line.newLine ?? ''}</span>
          <span className="cp-diff__sign">{line.kind === 'add' ? '+' : line.kind === 'del' ? '−' : ' '}</span>
          <span className="cp-diff__text">
            <Marked text={line.text} range={marks[index]} />
          </span>
        </div>
      ))}
    </div>
  )
}

function SplitLines({ hunk, compact }: { hunk: CheckpointDiffHunk; compact: boolean }) {
  const rows = useMemo(() => toSplitRows(hunk.lines), [hunk.lines])
  const visible = compact ? rows.filter((row) => row.kind !== 'ctx') : rows
  return (
    <div className="cp-diff__split">
      <div className="cp-diff__split-head">
        <span>起点：{hunk.oldStart}</span>
        <span>终点：{hunk.newStart}</span>
      </div>
      {visible.map((row) => (
        <div className={`cp-diff__srow cp-diff__srow--${row.kind}`} key={row.key}>
          <div className={`cp-diff__scell${row.left ? '' : ' cp-diff__scell--empty'}`}>
            {row.left ? (
              <>
                <span className="cp-diff__num">{row.left.oldLine ?? ''}</span>
                <span className="cp-diff__text">
                  <Marked text={row.left.text} range={row.leftMark} />
                </span>
              </>
            ) : null}
          </div>
          <div className={`cp-diff__scell${row.right ? '' : ' cp-diff__scell--empty'}`}>
            {row.right ? (
              <>
                <span className="cp-diff__num">{row.right.newLine ?? ''}</span>
                <span className="cp-diff__text">
                  <Marked text={row.right.text} range={row.rightMark} />
                </span>
              </>
            ) : null}
          </div>
        </div>
      ))}
    </div>
  )
}

interface Props {
  sessionId: string
  checkpoints: CheckpointMeta[]
  initialFromId?: string
  initialToId?: string
  onClose?: () => void
}

/**
 * 检查点之间的可视化 diff。
 * 两端都可以选任意检查点或「当前工作区」，既能看历史回合之间的变化，
 * 也能看某个检查点之后又改了什么。默认起点是列表中更早的检查点。
 */
export function CheckpointDiffView({
  sessionId,
  checkpoints,
  initialFromId,
  initialToId,
  onClose,
}: Props) {
  const [fromId, setFromId] = useState(() => initialFromId ?? checkpoints[1]?.id ?? WORKING)
  const [toId, setToId] = useState(() => initialToId ?? checkpoints[0]?.id ?? WORKING)
  const [data, setData] = useState<CheckpointDiff | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState('')
  const [mode, setMode] = useState<'unified' | 'split'>('unified')
  const [compact, setCompact] = useState(false)
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set())
  const aliveRef = useRef(true)

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  // 从时间线里点某个检查点的「对比」时，跳到以它为重点的一组对比。
  useEffect(() => {
    queueMicrotask(() => {
      if (initialFromId) setFromId(initialFromId)
      if (initialToId) setToId(initialToId)
    })
  }, [initialFromId, initialToId])

  const load = useCallback(() => {
    if (!sessionId || !fromId || !toId || fromId === toId) {
      setData(null)
      setError('')
      return
    }
    setLoading(true)
    setError('')
    void ipc
      .checkpointDiff(sessionId, fromId, toId)
      .then((result) => {
        if (aliveRef.current) setData(result)
      })
      .catch((err) => {
        if (aliveRef.current) {
          setData(null)
          setError(errorMessage(err))
        }
      })
      .finally(() => {
        if (aliveRef.current) setLoading(false)
      })
  }, [sessionId, fromId, toId])

  useEffect(() => {
    queueMicrotask(() => { load() })
  }, [load])

  const toggleFile = (path: string) => {
    setCollapsed((previous) => {
      const next = new Set(previous)
      if (next.has(path)) next.delete(path)
      else next.add(path)
      return next
    })
  }

  const options = useMemo(
    () => [
      ...checkpoints.map((cp) => ({ id: cp.id, label: optionLabel(cp) })),
      { id: WORKING, label: '当前工作区' },
    ],
    [checkpoints],
  )
  const same = fromId === toId

  return (
    <section className="cp-diff">
      <header className="cp-diff__head">
        <strong>检查点对比</strong>
        <span className="cp-diff__head-hint">对比两个快照，或快照与当前工作区</span>
        <span className="cp-diff__spacer" />
        {onClose ? (
          <BaseButton type="button" className="panel-link" onClick={onClose} title="收起对比">
            <XIcon size={12} />
          </BaseButton>
        ) : null}
      </header>

      <div className="cp-diff__controls">
        <label className="cp-diff__picker">
          <span>起点</span>
          <select
            className="cp-diff__select"
            value={fromId}
            onChange={(event) => setFromId(event.target.value)}
          >
            {options.map((item) => (
              <option key={item.id} value={item.id}>{item.label}</option>
            ))}
          </select>
        </label>
        <ArrowRightIcon size={12} className="cp-diff__arrow" />
        <label className="cp-diff__picker">
          <span>终点</span>
          <select
            className="cp-diff__select"
            value={toId}
            onChange={(event) => setToId(event.target.value)}
          >
            {options.map((item) => (
              <option key={item.id} value={item.id}>{item.label}</option>
            ))}
          </select>
        </label>
      </div>

      <div className="cp-diff__toolbar">
        <BaseButton
          type="button"
          className={`cp-diff__mode${mode === 'unified' ? ' cp-diff__mode--active' : ''}`}
          onClick={() => setMode('unified')}
        >
          统一
        </BaseButton>
        <BaseButton
          type="button"
          className={`cp-diff__mode${mode === 'split' ? ' cp-diff__mode--active' : ''}`}
          onClick={() => setMode('split')}
        >
          并排
        </BaseButton>
        <label className="cp-diff__compact">
          <input
            type="checkbox"
            checked={compact}
            onChange={(event) => setCompact(event.target.checked)}
          />
          只看改动行
        </label>
        <span className="cp-diff__spacer" />
        <BaseButton type="button" className="panel-link" disabled={loading} onClick={() => load()}>
          <RefreshIcon size={12} className={loading ? 'spin' : undefined} />
        </BaseButton>
      </div>

      {same ? (
        <div className="cp-diff__empty">起点和终点相同，请选择两个不同的状态。</div>
      ) : error ? (
        <div className="cp-diff__error" role="alert">对比失败：{error}</div>
      ) : !data ? (
        <div className="cp-diff__empty">正在计算差异…</div>
      ) : data.files.length === 0 ? (
        <div className="cp-diff__empty">两个状态之间没有文本文件差异。</div>
      ) : (
        <>
          <div className="cp-diff__summary">
            <span>{data.fromLabel}</span>
            <ArrowRightIcon size={12} />
            <span>{data.toLabel}</span>
            <span className="cp-diff__spacer" />
            <span>{data.fileCount} 文件</span>
            <span className="commit-check__add">+{data.added}</span>
            <span className="commit-check__del">−{data.removed}</span>
          </div>
          {data.truncated ? (
            <div className="cp-diff__note">差异过多，已只展示前 400 个文件；大文件降级为整段替换。</div>
          ) : null}
          <div className="cp-diff__files">
            {data.files.map((file: CheckpointFileDiff) => {
              const isCollapsed = collapsed.has(file.path)
              return (
                <section className="cp-diff__file" key={file.path}>
                  <BaseButton
                    type="button"
                    className="cp-diff__filehead"
                    onClick={() => toggleFile(file.path)}
                    title={isCollapsed ? '展开文件' : '收起文件'}
                  >
                    <ChevronRightIcon
                      size={12}
                      className={isCollapsed ? undefined : 'spin-180'}
                    />
                    <span className={`cp-diff__filekind cp-diff__filekind--${file.kind}`}>
                      {KIND_LABEL[file.kind] ?? file.kind}
                    </span>
                    <span className="cp-diff__path" title={file.path}>{file.path}</span>
                    {file.added > 0 ? <span className="commit-check__add">+{file.added}</span> : null}
                    {file.removed > 0 ? <span className="commit-check__del">−{file.removed}</span> : null}
                  </BaseButton>
                  {!isCollapsed ? (
                    <>
                      {file.note ? <div className="cp-diff__note">{file.note}</div> : null}
                      {file.truncated ? (
                        <div className="cp-diff__note">文件过大或差异过多，只展示部分内容。</div>
                      ) : null}
                      {file.hunks.length === 0 ? (
                        <div className="cp-diff__empty">没有可展示的行级变化。</div>
                      ) : (
                        file.hunks.map((hunk, index) => (
                          <div className="cp-diff__hunk" key={`${file.path}-${index}`}>
                            <div className="cp-diff__hunkhead">
                              <span className="cp-diff__hunk-header">{hunk.header}</span>
                              <span className="cp-diff__spacer" />
                              <span className="commit-check__add">+{hunk.added}</span>
                              <span className="commit-check__del">−{hunk.removed}</span>
                            </div>
                            {mode === 'unified' ? (
                              <UnifiedLines hunk={hunk} compact={compact} />
                            ) : (
                              <SplitLines hunk={hunk} compact={compact} />
                            )}
                          </div>
                        ))
                      )}
                    </>
                  ) : null}
                </section>
              )
            })}
          </div>
        </>
      )}
    </section>
  )
}
