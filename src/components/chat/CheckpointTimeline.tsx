import { useCallback, useEffect, useRef, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import { formatBytes } from '../../lib/utils'
import type { CheckpointMeta } from '../../lib/types'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ClockIcon, PlusIcon, RefreshIcon, TrashIcon } from '../ui/icons'
import { Button } from '../ui/primitives'
import { CheckpointDiffView } from './CheckpointDiffView'

interface Props {
  sessionId: string
  hasWorkspace: boolean
  canWrite: boolean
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

/**
 * 工作区检查点时间线。
 *
 * 每个含写操作的 Agent 回合开始前，后端自动对整个工作区文本快照一次；
 * 这里列出这些检查点，允许整体回退到任意回合之前，补上单文件撤销覆盖不到的
 * shell / MCP 写入与跨回合回滚。
 */
export function CheckpointTimeline({ sessionId, hasWorkspace, canWrite }: Props) {
  const toast = useUiStore((s) => s.toast)
  const streaming = useChatStore((s) => s.streaming)
  const [checkpoints, setCheckpoints] = useState<CheckpointMeta[]>([])
  const [busy, setBusy] = useState(false)
  const [open, setOpen] = useState(false)
  /** 正在对比的两个端点；任一端可以是当前工作区 `working`。 */
  const [diffSelection, setDiffSelection] = useState<{ from: string; to: string } | null>(null)
  const aliveRef = useRef(true)

  const load = useCallback(() => {
    if (!sessionId || !hasWorkspace) {
      setCheckpoints([])
      return
    }
    void ipc.checkpointList(sessionId)
      .then((items) => { if (aliveRef.current) setCheckpoints(items) })
      .catch(() => { if (aliveRef.current) setCheckpoints([]) })
  }, [sessionId, hasWorkspace])

  useEffect(() => {
    aliveRef.current = true
    return () => { aliveRef.current = false }
  }, [])

  useEffect(() => {
    queueMicrotask(() => { load() })
  }, [load])

  // 一轮生成结束时刷新：自动检查点是在写工具执行前建立的，此时列表才有新项。
  const wasStreaming = useRef(false)
  useEffect(() => {
    if (wasStreaming.current && !streaming) {
      queueMicrotask(() => { load() })
    }
    wasStreaming.current = streaming
  }, [streaming, load])

  const create = async () => {
    if (!sessionId || busy) return
    setBusy(true)
    try {
      const cp = await ipc.checkpointCreate(sessionId, '手动检查点')
      if (cp) {
        toast('success', `已建立检查点（${cp.fileCount} 个文件）`)
        load()
      } else {
        toast('info', '工作区没有可快照的文本文件')
      }
    } catch (error) {
      toast('error', `建立检查点失败：${errorMessage(error)}`)
    } finally {
      setBusy(false)
    }
  }

  const restore = async (cp: CheckpointMeta) => {
    if (!sessionId || busy) return
    if (!window.confirm(
      `把整个工作区回退到「${cp.label || formatTime(cp.createdAtMs)}」之前？\n\n` +
      `将恢复快照中的 ${cp.fileCount} 个文件，并删除这之后新增的文本文件。` +
      `所有改动都会先自动备份，可再次撤销。`,
    )) return
    setBusy(true)
    try {
      const result = await ipc.checkpointRestore(sessionId, cp.id)
      const parts = [`已回退：恢复 ${result.restored} 个文件`]
      if (result.removed > 0) parts.push(`删除新增 ${result.removed} 个`)
      if (result.errors.length > 0) parts.push(`${result.errors.length} 项失败`)
      toast(result.errors.length > 0 ? 'error' : 'success', parts.join('，'))
      load()
    } catch (error) {
      toast('error', `回退失败：${errorMessage(error)}`)
    } finally {
      setBusy(false)
    }
  }

  const remove = async (cp: CheckpointMeta) => {
    if (!sessionId || busy) return
    setBusy(true)
    try {
      await ipc.checkpointDelete(sessionId, cp.id)
      load()
    } catch (error) {
      toast('error', `删除检查点失败：${errorMessage(error)}`)
    } finally {
      setBusy(false)
    }
  }

  const clearAll = async () => {
    if (!sessionId || busy || checkpoints.length === 0) return
    if (!window.confirm(`清空全部 ${checkpoints.length} 个检查点？此操作不可撤销。`)) return
    setBusy(true)
    try {
      const n = await ipc.checkpointClear(sessionId)
      toast('success', `已清空 ${n} 个检查点`)
      load()
    } catch (error) {
      toast('error', `清空失败：${errorMessage(error)}`)
    } finally {
      setBusy(false)
    }
  }

  if (!hasWorkspace) return null

  return (
    <div className="panel-field cp-timeline">
      <button
        type="button"
        className="panel-link cp-timeline__toggle"
        onClick={() => setOpen((value) => !value)}
      >
        <ClockIcon size={13} /> 检查点时间线 · {checkpoints.length}
        {open ? '（收起）' : '（展开）'}
      </button>
      <div className="field-hint">
        写操作前自动快照整个工作区，可一键回退到任意回合之前（覆盖 shell / MCP 写入）。
      </div>

      {open ? (
        <div className="cp-timeline__body">
          <div className="cp-timeline__actions">
            <Button size="sm" variant="outline" disabled={busy || !canWrite} onClick={() => void create()}>
              <PlusIcon size={13} /> 建立检查点
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={busy || checkpoints.length === 0}
              onClick={() => setDiffSelection({
                from: checkpoints[1]?.id ?? 'working',
                to: checkpoints[0]?.id ?? 'working',
              })}
            >
              对比
            </Button>
            <Button size="sm" variant="outline" disabled={busy || checkpoints.length === 0} onClick={() => void load()}>
              <RefreshIcon size={13} /> 刷新
            </Button>
            <Button size="sm" variant="outline" disabled={busy || checkpoints.length === 0} onClick={() => void clearAll()}>
              <TrashIcon size={12} /> 清空
            </Button>
          </div>

          {checkpoints.length === 0 ? (
            <div className="cp-timeline__empty">还没有检查点。开启智能体并执行写操作后会自动建立。</div>
          ) : (
            <ol className="cp-timeline__list">
              {checkpoints.map((cp, index) => (
                <li className="cp-timeline__item" key={cp.id}>
                  <div className="cp-timeline__info">
                    <span className="cp-timeline__label" title={cp.label}>{cp.label || '（无标签）'}</span>
                    <span className="cp-timeline__meta">
                      {formatTime(cp.createdAtMs)} · {cp.fileCount} 文件 · {formatBytes(cp.bytes)}
                      {cp.truncated ? ' · 已截断' : ''}
                    </span>
                  </div>
                  <div className="cp-timeline__item-actions">
                    <button
                      type="button"
                      className="panel-link"
                      disabled={busy}
                      onClick={() => setDiffSelection({
                        from: checkpoints[index + 1]?.id ?? 'working',
                        to: cp.id,
                      })}
                      title="与上一个检查点对比这一回合的改动"
                    >
                      对比
                    </button>
                    <button
                      type="button"
                      className="panel-link"
                      disabled={busy || !canWrite}
                      onClick={() => void restore(cp)}
                      title="把整个工作区回退到这个检查点之前"
                    >
                      回退
                    </button>
                    <button
                      type="button"
                      className="panel-link"
                      disabled={busy}
                      onClick={() => void remove(cp)}
                      title="删除这个检查点"
                    >
                      删除
                    </button>
                  </div>
                </li>
              ))}
            </ol>
          )}

          {diffSelection && checkpoints.length > 0 &&
          (diffSelection.from === 'working' || checkpoints.some((item) => item.id === diffSelection.from)) &&
          (diffSelection.to === 'working' || checkpoints.some((item) => item.id === diffSelection.to)) ? (
            <CheckpointDiffView
              sessionId={sessionId}
              checkpoints={checkpoints}
              initialFromId={diffSelection.from}
              initialToId={diffSelection.to}
              onClose={() => setDiffSelection(null)}
            />
          ) : null}
        </div>
      ) : null}
    </div>
  )
}
