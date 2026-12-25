import { useMemo, useState } from 'react'
import type { ToolCallEntry } from '../../lib/types'
import { errorMessage, ipc } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { undoKey, useUndoStore } from '../../stores/undo'
import { ChevronRightIcon, FileTextIcon } from '../ui/icons'
import { DiffView } from './ToolCallCard'
import { needsUndoConfirm, UndoConfirmDialog } from './UndoConfirmDialog'
import { BaseButton } from "../ui/BaseButton"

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
  /** 删除新建文件前需要二次确认。 */
  const [pendingUndo, setPendingUndo] = useState<FileChange | null>(null)
  /** 逐文件撤销：与本轮一键撤销共享 useUndoStore 状态。 */
  const sessionId = useChatStore((s) => s.currentId)
  const undoneMap = useUndoStore((s) => s.undone)
  const busyMap = useUndoStore((s) => s.busy)
  const isUndone = (path: string) => !!sessionId && !!undoneMap[undoKey(sessionId, path)]
  const isUndoing = (path: string) => !!sessionId && !!busyMap[undoKey(sessionId, path)]

  /** 点击撤销：新建文件会删除，先确认；普通修改直接走备份恢复。 */
  const requestUndoFile = (file: FileChange) => {
    if (needsUndoConfirm([{ path: file.path, action: file.action }])) setPendingUndo(file)
    else void undoFile(file)
  }

  /** 单个文件撤销：复用整轮撤销的后端命令，条目只有一条。 */
  const undoFile = async (file: FileChange) => {
    const sid = useChatStore.getState().currentId
    if (!sid) return
    useUndoStore.getState().setBusy(sid, [file.path], true)
    try {
      const outcome = await ipc.agentUndoBatch(sid, [
        { path: file.path, backup: file.backup || null, action: file.action },
      ])
      if (outcome.errors.length > 0) {
        useUiStore.getState().toast('error', `撤销失败：${outcome.errors[0]}`)
      } else {
        useUndoStore.getState().markUndone(sid, [file.path])
        useUiStore.getState().toast(
          'success',
          outcome.deleted > 0 ? `已删除新建文件 ${file.path}` : `已恢复 ${file.path}`,
        )
      }
    } catch (error) {
      useUiStore.getState().toast('error', `撤销失败：${errorMessage(error)}`)
    } finally {
      useUndoStore.getState().setBusy(sid, [file.path], false)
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
      <BaseButton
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
      </BaseButton>

      {open ? (
        <ul className="round-changes__list">
          {changes.map((file) => {
            const isOpen = !!expanded[file.path]
            return (
              <li className="round-changes__file" key={file.path}>
                <div className="round-changes__row-wrap">
                <BaseButton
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
                      size={12}
                      className={`round-changes__chevron${isOpen ? ' spin-180' : ''}`}
                    />
                  ) : null}
                </BaseButton>
                {file.backup || file.action === 'created' ? (
                  <BaseButton
                    type="button"
                    className="round-changes__undo"
                    disabled={isUndone(file.path) || isUndoing(file.path)}
                    title={
                      file.action === 'created'
                        ? '删除这个新建文件'
                        : '用改动前的备份恢复这个文件'
                    }
                    onClick={() => requestUndoFile(file)}
                  >
                    {isUndone(file.path)
                      ? '已撤销'
                      : isUndoing(file.path)
                        ? '撤销中…'
                        : '撤销'}
                  </BaseButton>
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
      <UndoConfirmDialog
        open={!!pendingUndo}
        items={pendingUndo ? [{ path: pendingUndo.path, action: pendingUndo.action }] : []}
        onCancel={() => setPendingUndo(null)}
        onConfirm={() => { const file = pendingUndo; setPendingUndo(null); if (file) void undoFile(file) }}
      />
    </section>
  )
}
