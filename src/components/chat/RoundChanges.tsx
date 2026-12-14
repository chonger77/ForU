import { useMemo, useState } from 'react'
import type { ToolCallEntry } from '../../lib/types'
import { errorMessage, ipc } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ChevronRightIcon, FileTextIcon } from '../ui/icons'
import { DiffView } from './ToolCallCard'

/** 单个文件的聚合改动：同一文件被多步修改时合并统计，diff 取最近一次。 */
interface FileChange {
  path: string
  action: 'created' | 'edited'
  added: number
  removed: number
  count: number
  backup: string
  diff: string
}

function num(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0
}

function str(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

/** 从本轮工具调用里抽出文件改动，按路径聚合。 */
function collectChanges(calls: ToolCallEntry[]): FileChange[] {
  const map = new Map<string, FileChange>()
  for (const call of calls) {
    if (
      call.name !== 'write_file' &&
      call.name !== 'edit_file' &&
      call.name !== 'apply_patch' &&
      call.name !== 'delete_file'
    ) continue
    if (call.status === 'failed') continue
    const result = (call.result && typeof call.result === 'object'
      ? call.result
      : {}) as Record<string, unknown>
    if (typeof result.error === 'string') continue
    // apply_patch 的改动分布在 files 数组里：逐个文件纳入同一份聚合表。
    if (call.name === 'apply_patch') {
      const files = Array.isArray(result.files)
        ? (result.files as Record<string, unknown>[])
        : []
      const fallbackDiff = files.length === 1 ? str(result.diff) : ''
      for (const file of files) {
        const path = str(file.path)
        if (!path) continue
        const action: FileChange['action'] = file.action === 'created' ? 'created' : 'edited'
        const fileDiff = str(file.diff) || fallbackDiff
        const prev = map.get(path)
        if (!prev) {
          map.set(path, {
            path,
            action,
            added: num(file.added),
            removed: num(file.removed),
            count: 1,
            backup: str(file.backup),
            diff: fileDiff,
          })
        } else {
          prev.added += num(file.added)
          prev.removed += num(file.removed)
          prev.count += 1
          if (prev.action !== 'created') prev.action = action
          if (!prev.backup) prev.backup = str(file.backup)
          if (fileDiff) prev.diff = fileDiff
        }
      }
      continue
    }
    const path = str(result.path)
    if (!path) continue
    const action: FileChange['action'] =
      call.name === 'write_file' && result.action === 'created' ? 'created' : 'edited'
    const prev = map.get(path)
    if (!prev) {
      map.set(path, {
        path,
        action,
        added: num(result.added),
        removed: num(result.removed),
        count: 1,
        backup: str(result.backup),
        diff: str(result.diff),
      })
      continue
    }
    prev.added += num(result.added)
    prev.removed += num(result.removed)
    prev.count += 1
    // 新建后又被编辑：撤销语义仍应删除整个文件。
    if (prev.action !== 'created') prev.action = action
    if (!prev.backup) prev.backup = str(result.backup)
    if (str(result.diff)) prev.diff = str(result.diff)
  }
  return [...map.values()]
}

/**
 * 本轮变更总览：把散落在各步工具调用里的文件改动汇总成一张清单。
 * 收起时只显示「文件数 + 增删行数」，展开后每个文件可看具体 diff。
 */
export function RoundChanges({ calls }: { calls: ToolCallEntry[] }) {
  const changes = useMemo(() => collectChanges(calls), [calls])
  const [open, setOpen] = useState(false)
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  /** 逐文件撤销：按路径记录已撤销 / 撤销中的文件。 */
  const [undone, setUndone] = useState<Record<string, boolean>>({})
  const [undoing, setUndoing] = useState<string | null>(null)

  /** 单个文件撤销：复用整轮撤销的后端命令，条目只有一条。 */
  const undoFile = async (file: FileChange) => {
    const sessionId = useChatStore.getState().currentId
    if (!sessionId) return
    setUndoing(file.path)
    try {
      const outcome = await ipc.agentUndoBatch(sessionId, [
        { path: file.path, backup: file.backup || null, action: file.action },
      ])
      if (outcome.errors.length > 0) {
        useUiStore.getState().toast('error', `撤销失败：${outcome.errors[0]}`)
      } else {
        setUndone((state) => ({ ...state, [file.path]: true }))
        useUiStore.getState().toast(
          'success',
          outcome.deleted > 0 ? `已删除新建文件 ${file.path}` : `已恢复 ${file.path}`,
        )
      }
    } catch (error) {
      useUiStore.getState().toast('error', `撤销失败：${errorMessage(error)}`)
    } finally {
      setUndoing(null)
    }
  }

  if (changes.length === 0) return null

  const totalAdded = changes.reduce((sum, file) => sum + file.added, 0)
  const totalRemoved = changes.reduce((sum, file) => sum + file.removed, 0)
  const created = changes.filter((file) => file.action === 'created').length
  const edited = changes.length - created
  const withBackup = changes.filter((file) => file.backup).length

  return (
    <section className={`round-changes${open ? ' round-changes--open' : ''}`}>
      <button
        type="button"
        className="round-changes__head"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        <ChevronRightIcon
          size={12}
          className={`round-changes__chevron${open ? ' spin-180' : ''}`}
        />
        <strong>本轮变更</strong>
        <span className="round-changes__count">
          {changes.length} 个文件
          {created > 0 ? ` · 新建 ${created}` : ''}
          {edited > 0 ? ` · 修改 ${edited}` : ''}
        </span>
        <span className="round-changes__stat">
          <span className="round-changes__add">+{totalAdded}</span>
          <span className="round-changes__del">−{totalRemoved}</span>
        </span>
        {withBackup > 0 ? (
          <span className="round-changes__backup" title="改动前的原文件已备份到应用数据目录，可随时撤销">
            可撤销
          </span>
        ) : null}
      </button>

      {open ? (
        <ul className="round-changes__list">
          {changes.map((file) => {
            const isOpen = !!expanded[file.path]
            return (
              <li className="round-changes__file" key={file.path}>
                <div className="round-changes__row-wrap">
                <button
                  type="button"
                  className="round-changes__row"
                  aria-expanded={isOpen}
                  onClick={() =>
                    setExpanded((state) => ({ ...state, [file.path]: !state[file.path] }))
                  }
                >
                  <span
                    className={`round-changes__badge round-changes__badge--${file.action}`}
                  >
                    {file.action === 'created' ? '新建' : '修改'}
                  </span>
                  <FileTextIcon size={12} className="round-changes__icon" />
                  <span className="round-changes__path" title={file.path}>
                    {file.path}
                  </span>
                  {file.count > 1 ? (
                    <span className="round-changes__times">×{file.count}</span>
                  ) : null}
                  <span className="round-changes__stat">
                    {file.added > 0 ? (
                      <span className="round-changes__add">+{file.added}</span>
                    ) : null}
                    {file.removed > 0 ? (
                      <span className="round-changes__del">−{file.removed}</span>
                    ) : null}
                  </span>
                  {file.diff ? (
                    <ChevronRightIcon
                      size={11}
                      className={`round-changes__chevron${isOpen ? ' spin-180' : ''}`}
                    />
                  ) : null}
                </button>
                {file.backup || file.action === 'created' ? (
                  <button
                    type="button"
                    className="round-changes__undo"
                    disabled={undone[file.path] || undoing !== null}
                    title={
                      file.action === 'created'
                        ? '删除这个新建文件'
                        : '用改动前的备份恢复这个文件'
                    }
                    onClick={() => void undoFile(file)}
                  >
                    {undone[file.path]
                      ? '已撤销'
                      : undoing === file.path
                        ? '撤销中…'
                        : '撤销'}
                  </button>
                ) : null}
                </div>
                {isOpen && file.diff ? (
                  <div className="round-changes__diff">
                    {file.backup ? (
                      <div className="round-changes__hint">原文件已备份：{file.backup}</div>
                    ) : null}
                    <DiffView text={file.diff} />
                  </div>
                ) : null}
              </li>
            )
          })}
        </ul>
      ) : null}
    </section>
  )
}
