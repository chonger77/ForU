import { useCallback, useEffect, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import type { WorktreeInfo } from '../../lib/types'
import { AlertIcon, BranchIcon, CheckIcon, ChevronDownIcon, PlusIcon, TrashIcon } from '../ui/icons'
import { Badge, Button, EmptyState, Field } from '../ui/primitives'
import { ConfirmDialog } from '../ui/Dialog'
import { BaseButton } from "../ui/BaseButton"

interface Props {
  sessionId: string
  hasWorkspace: boolean
  canWrite: boolean
  active: string
  onActiveChange: (name: string) => void
}

export function WorktreePanel({ sessionId, hasWorkspace, canWrite, active, onActiveChange }: Props) {
  const [items, setItems] = useState<WorktreeInfo[]>([])
  const [open, setOpen] = useState(false)
  const [draftName, setDraftName] = useState('')
  const [draftBase, setDraftBase] = useState('')
  const [activate, setActivate] = useState(true)
  const [detail, setDetail] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [pendingDelete, setPendingDelete] = useState<WorktreeInfo | null>(null)
  const [pendingMerge, setPendingMerge] = useState<WorktreeInfo | null>(null)
  const [notRepo, setNotRepo] = useState(false)

  const load = useCallback(async () => {
    if (!sessionId || !hasWorkspace) {
      setItems([])
      return
    }
    try {
      setItems(await ipc.worktreeList(sessionId))
      setNotRepo(false)
    } catch (cause) {
      const message = errorMessage(cause)
      setNotRepo(/not a git repository|不是.*git|未初始化.*git/i.test(message))
      setError(message)
    }
  }, [sessionId, hasWorkspace])

  useEffect(() => {
    queueMicrotask(() => { void load() })
  }, [load])

  const run = async (action: () => Promise<unknown>, refresh = true) => {
    setBusy(true)
    setError('')
    try {
      const outcome = await action()
      if (outcome && typeof outcome === 'object' && 'message' in outcome) {
        setDetail(String((outcome as { message: unknown }).message))
      }
      if (refresh) await load()
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  const create = () => {
    const name = draftName.trim()
    if (!name) {
      setError('请填写任务名。')
      return
    }
    void run(async () => {
      await ipc.worktreeCreate(sessionId, name, draftBase.trim() || undefined, activate)
      if (activate) onActiveChange(name)
      setDraftName('')
      setDraftBase('')
    })
  }

  if (!hasWorkspace) return null

  return (
    <div className="panel-field worktree-panel">
      {/* 折叠行头与检查点 / 项目记忆一致：图标 + 标题 + 计数 + 展开箭头。 */}
      <BaseButton
        type="button"
        className="panel-link panel-toggle wt-panel__toggle"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        <BranchIcon size={12} />
        <span className="panel-toggle__title">任务隔离 · Worktree · {items.length}</span>
        <ChevronDownIcon size={12} className={`panel-toggle__chevron${open ? '' : ' is-collapsed'}`} />
      </BaseButton>

      {open ? (
        <div className="wt-panel__body">
          {items.length === 0 ? (
            <EmptyState
              title={notRepo ? '当前目录不是 Git 仓库' : '还没有隔离目录'}
              description={notRepo
                ? '请先初始化 Git 仓库，再创建 Worktree 隔离任务。'
                : '工作区已就绪，可在下方新建隔离任务，互不干扰地并行试验。'}
            />
          ) : (
            <div className="worktree-list">
              {items.map((item) => (
            <div className={`worktree-item${item.active || active === item.name ? ' worktree-item--active' : ''}`} key={item.name}>
              <div className="worktree-item__head">
                <strong>{item.name}</strong>
                {item.active || active === item.name ? <Badge tone="success"><CheckIcon size={12} />当前</Badge> : null}
                {item.dirty ? <Badge tone="warning"><AlertIcon size={12} />未提交</Badge> : null}
                {item.locked ? <Badge>锁定</Badge> : null}
              </div>
              <code>{item.branch || 'detached'} · {item.head}</code>
              <div className="field-hint truncate" title={item.path}>{item.path}</div>
              <div className="worktree-item__actions">
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busy || !item.managed || item.active || active === item.name}
                  onClick={() => void run(async () => {
                    await ipc.worktreeSwitch(sessionId, item.name)
                    onActiveChange(item.name)
                  })}
                >
                  切换
                </Button>
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busy}
                  onClick={() => void run(async () => {
                    const outcome = await ipc.worktreeDiff(sessionId, item.name)
                    setDetail(outcome.output || outcome.message)
                  }, false)}
                >
                  差异
                </Button>
                {canWrite ? (
                  <>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={busy || item.dirty}
                      onClick={() => setPendingMerge(item)}
                    >
                      合并
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      aria-label={`删除 ${item.name}`}
                      title={item.dirty ? '该隔离目录有未提交改动，不能删除' : `删除隔离目录 ${item.name}`}
                      disabled={busy || item.dirty}
                      onClick={() => setPendingDelete(item)}
                    >
                      <TrashIcon size={12} />
                    </Button>
                  </>
                ) : null}
              </div>
                </div>
              ))}
            </div>
          )}

          {canWrite ? (
            <div className="worktree-create">
              <Field label="新任务名" hint="字母、数字、_ 或 -；创建后会得到独立分支">
                <input
                  className="input"
                  aria-label="隔离任务名"
                  placeholder="例如 refactor-auth"
                  spellCheck={false}
                  value={draftName}
                  onChange={(event) => setDraftName(event.target.value)}
                  onKeyDown={(event) => { if (event.key === 'Enter' && !busy) create() }}
                />
              </Field>
              <Field label="基线" hint="留空表示当前 HEAD">
                <input
                  className="input"
                  aria-label="隔离基线"
                  placeholder="HEAD / main / 提交号"
                  spellCheck={false}
                  value={draftBase}
                  onChange={(event) => setDraftBase(event.target.value)}
                />
              </Field>
              <label className="worktree-check">
                <input type="checkbox" checked={activate} onChange={(event) => setActivate(event.target.checked)} />
                创建后立即让本会话在这个目录工作
              </label>
              <Button variant="outline" size="sm" disabled={busy} onClick={create}>
                <PlusIcon size={14} /> 创建隔离目录
              </Button>
            </div>
          ) : null}

          {detail ? <pre className="worktree-detail">{detail}</pre> : null}
          {error ? <div className="mcp-panel__error"><AlertIcon size={14} />{error}</div> : null}
        </div>
      ) : null}

      <ConfirmDialog
        open={pendingMerge !== null}
        onOpenChange={(open) => { if (!open) setPendingMerge(null) }}
        title="合并隔离目录的改动？"
        description={pendingMerge
          ? `将 Worktree「${pendingMerge.name}」的改动合并回当前工作区。合并可能产生冲突，建议先查看差异。`
          : ''}
        confirmText="确认合并"
        destructive={false}
        tone="warning"
        onConfirm={async () => {
          if (!pendingMerge) return
          await run(() => ipc.worktreeMerge(sessionId, pendingMerge.name, false))
          setPendingMerge(null)
        }}
      />

      <ConfirmDialog
        open={pendingDelete !== null}
        onOpenChange={(open) => { if (!open) setPendingDelete(null) }}
        title="删除隔离目录"
        description={pendingDelete
          ? `将删除 Worktree「${pendingDelete.name}」及其独立分支。${
              pendingDelete.dirty ? '该目录有未提交改动，删除会丢失这些改动。' : '已合并或提交的改动不受影响。'
            }`
          : ''}
        confirmText="删除"
        onConfirm={async () => {
          if (!pendingDelete) return
          await run(async () => {
            await ipc.worktreeRemove(sessionId, pendingDelete.name, false)
            if (active === pendingDelete.name) onActiveChange('')
          })
          setPendingDelete(null)
        }}
      />
    </div>
  )
}
