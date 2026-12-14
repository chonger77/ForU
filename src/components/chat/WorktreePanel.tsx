import { useCallback, useEffect, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import type { WorktreeInfo } from '../../lib/types'
import { AlertIcon, BranchIcon, CheckIcon, PlusIcon, RefreshIcon, TrashIcon } from '../ui/icons'
import { Badge, Button, Field } from '../ui/primitives'

interface Props {
  sessionId: string
  hasWorkspace: boolean
  canWrite: boolean
  active: string
  onActiveChange: (name: string) => void
}

export function WorktreePanel({ sessionId, hasWorkspace, canWrite, active, onActiveChange }: Props) {
  const [items, setItems] = useState<WorktreeInfo[]>([])
  const [draftName, setDraftName] = useState('')
  const [draftBase, setDraftBase] = useState('')
  const [activate, setActivate] = useState(true)
  const [detail, setDetail] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  const load = useCallback(async () => {
    if (!sessionId || !hasWorkspace) {
      setItems([])
      return
    }
    try {
      setItems(await ipc.worktreeList(sessionId))
    } catch (cause) {
      setError(errorMessage(cause))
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
    })
  }

  return (
    <div className="worktree-panel">
      <div className="panel-title">
        <span><BranchIcon size={13} />任务隔离 · Worktree</span>
        {items.length > 0 ? <span className="panel-title__hint">{items.length} 个目录</span> : null}
      </div>
      <div className="field-hint">
        每个隔离目录有独立分支与工作区。多任务并行或大改前先创建，完成后再合并回主线；主线不会被试错污染。
      </div>

      {!hasWorkspace ? (
        <div className="panel-empty">选择项目文件夹后才能使用任务隔离。</div>
      ) : items.length === 0 ? (
        <div className="panel-empty">当前项目还没有隔离目录，也不是 Git 仓库。</div>
      ) : (
        <div className="worktree-list">
          {items.map((item) => (
            <div className={`worktree-item${item.active || active === item.name ? ' worktree-item--active' : ''}`} key={item.name}>
              <div className="worktree-item__head">
                <strong>{item.name}</strong>
                {item.active || active === item.name ? <Badge tone="success"><CheckIcon size={11} />当前</Badge> : null}
                {item.dirty ? <Badge tone="warning"><AlertIcon size={11} />未提交</Badge> : null}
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
                      onClick={() => void run(() => ipc.worktreeMerge(sessionId, item.name, false))}
                    >
                      合并
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      aria-label={`删除 ${item.name}`}
                      disabled={busy || item.dirty}
                      onClick={() => void run(async () => {
                        await ipc.worktreeRemove(sessionId, item.name, false)
                        if (active === item.name) onActiveChange('')
                      })}
                    >
                      <TrashIcon size={13} />
                    </Button>
                  </>
                ) : null}
              </div>
            </div>
          ))}
        </div>
      )}

      {canWrite && hasWorkspace ? (
        <div className="worktree-create">
          <Field label="新任务名" hint="字母、数字、_ 或 -；创建后会得到独立分支">
            <input
              className="input"
              aria-label="隔离任务名"
              placeholder="例如 refactor-auth"
              spellCheck={false}
              value={draftName}
              onChange={(event) => setDraftName(event.target.value)}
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
            <PlusIcon size={14} /><RefreshIcon size={13} />创建隔离目录
          </Button>
        </div>
      ) : null}

      {detail ? <pre className="worktree-detail">{detail}</pre> : null}
      {error ? <div className="mcp-panel__error"><AlertIcon size={14} />{error}</div> : null}
    </div>
  )
}
