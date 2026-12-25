import { useCallback, useEffect, useRef, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import { useUiStore } from '../../stores/ui'
import { BookIcon, ChevronDownIcon, PlusIcon, RefreshIcon, TrashIcon } from '../ui/icons'
import { Button } from '../ui/primitives'
import { ConfirmDialog } from '../ui/Dialog'
import { BaseButton } from "../ui/BaseButton"

interface MemoryEntry {
  raw: string
  /** 在 MEMORY.md 中的真实行号：删除时按行操作，避免重复文本误删或多删。 */
  lineIndex: number
}

/** 按行号提取记忆条目，保留原文中的空行与子列表。 */
function parseEntries(content: string): MemoryEntry[] {
  return content.split('\n').reduce<MemoryEntry[]>((acc, line, lineIndex) => {
    if (line.trimStart().startsWith('- ')) acc.push({ raw: line.trim().slice(2), lineIndex })
    return acc
  }, [])
}

interface Props {
  sessionId: string
  hasWorkspace: boolean
  canWrite: boolean
}

const CATEGORY_LABEL: Record<string, string> = {
  convention: '约定',
  decision: '决策',
  bugfix: '踩坑',
  context: '背景',
}

function parseEntry(raw: string): { time: string; category: string; text: string } {
  const match = /^\[([^\]]+)\]\s*\[([^\]]+)\]\s*(.*)$/.exec(raw)
  if (!match) return { time: '', category: 'context', text: raw }
  return { time: match[1], category: match[2], text: match[3] }
}

function nowLabel(): string {
  const date = new Date()
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`
}

function headerOf(content: string): string {
  const lines = content.split('\n').filter((line) => line.trim() && !line.trimStart().startsWith('- '))
  return lines.join('\n')
}

/**
 * 项目记忆面板：查看 / 添加 / 删除 `.foru/MEMORY.md` 里的跨会话约定。
 * 智能体每轮会自动读取这份文件，因此用户在这里的修改会立刻影响后续会话。
 */
export function ProjectMemoryPanel({ sessionId, hasWorkspace, canWrite }: Props) {
  const toast = useUiStore((s) => s.toast)
  const [open, setOpen] = useState(false)
  const [loading, setLoading] = useState(false)
  const [saving, setSaving] = useState(false)
  const [content, setContent] = useState('')
  const [entries, setEntries] = useState<MemoryEntry[]>([])
  const [pendingDelete, setPendingDelete] = useState<MemoryEntry | null>(null)
  const [editing, setEditing] = useState(false)
  const [draft, setDraft] = useState('')
  const [newText, setNewText] = useState('')
  const [newCategory, setNewCategory] = useState('convention')
  const aliveRef = useRef(true)

  useEffect(() => {
    aliveRef.current = true
    return () => { aliveRef.current = false }
  }, [])

  const load = useCallback(() => {
    if (!sessionId || !hasWorkspace) {
      setContent('')
      setEntries([])
      return
    }
    setLoading(true)
    void ipc.workspaceMemoryGet(sessionId)
      .then((result) => {
        if (!aliveRef.current) return
        setContent(result.content)
        setEntries(parseEntries(result.content))
      })
      .catch(() => {
        if (!aliveRef.current) return
        setContent('')
        setEntries([])
      })
      .finally(() => { if (aliveRef.current) setLoading(false) })
  }, [sessionId, hasWorkspace])

  useEffect(() => {
    queueMicrotask(() => { load() })
  }, [load])

  const save = async (next: string): Promise<boolean> => {
    if (!sessionId || saving) return false
    setSaving(true)
    try {
      await ipc.workspaceMemorySet(sessionId, next)
      if (aliveRef.current) {
        setContent(next)
        setEntries(parseEntries(next))
      }
      toast('success', '项目记忆已保存，后续会话会自动参考')
      return true
    } catch (error) {
      toast('error', `保存项目记忆失败：${errorMessage(error)}`)
      return false
    } finally {
      if (aliveRef.current) setSaving(false)
    }
  }

  const add = async () => {
    const text = newText.trim()
    if (!text) return
    const line = `- [${nowLabel()}] [${newCategory}] ${text.replace(/[\n\r]+/g, ' ')}`
    const lines = content.split('\n')
    // 在现有条目之后插入，不重拼全文：保留子列表、空行与手工排版。
    const lastEntry = entries.reduce((max, entry) => Math.max(max, entry.lineIndex), -1)
    if (lastEntry >= 0) lines.splice(lastEntry + 1, 0, line)
    else {
      if (!headerOf(content)) lines.splice(0, 0, '# 项目记忆', '')
      const headerEnd = lines.reduce((last, current, index) =>
        current.trim() ? index : last, -1)
      lines.splice(headerEnd + 1, 0, '', line)
    }
    if (await save(lines.join('\n'))) setNewText('')
  }

  const remove = async (lineIndex: number) => {
    const lines = content.split('\n')
    if (lineIndex < 0 || lineIndex >= lines.length) return
    lines.splice(lineIndex, 1)
    await save(lines.join('\n'))
  }

  if (!hasWorkspace) return null

  return (
    <div className="panel-field mem-panel">
      <BaseButton
        type="button"
        className="panel-link panel-toggle mem-panel__toggle"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        <BookIcon size={12} />
        <span className="panel-toggle__title">项目记忆 · {entries.length}</span>
        <ChevronDownIcon size={12} className={`panel-toggle__chevron${open ? '' : ' is-collapsed'}`} />
      </BaseButton>

      {open ? (
        <div className="mem-panel__body">
          <div className="mem-panel__actions">
            <Button size="sm" variant="outline" disabled={loading || saving} onClick={() => load()}>
              <RefreshIcon size={12} /> 刷新
            </Button>
            {!editing ? (
              <Button
                size="sm"
                variant="outline"
                disabled={!canWrite || saving}
                title={!canWrite ? '当前会话没有可写工作区，无法编辑项目记忆' : undefined}
                onClick={() => {
                  setDraft(content)
                  setEditing(true)
                }}
              >
                编辑全文
              </Button>
            ) : null}
          </div>

          {editing ? (
            <>
              <textarea
                className="mem-panel__editor"
                value={draft}
                spellCheck={false}
                onChange={(event) => setDraft(event.target.value)}
              />
              <div className="mem-panel__actions">
                <Button
                  size="sm"
                  disabled={saving}
                  onClick={() => void save(draft).then((ok) => { if (ok) setEditing(false) })}
                >
                  保存
                </Button>
                <Button size="sm" variant="outline" disabled={saving} onClick={() => setEditing(false)}>
                  取消
                </Button>
              </div>
            </>
          ) : (
            <>
              <div className="mem-panel__add">
                <select
                  className="mem-panel__select"
                  value={newCategory}
                  onChange={(event) => setNewCategory(event.target.value)}
                  title="记忆分类"
                >
                  <option value="convention">约定</option>
                  <option value="decision">决策</option>
                  <option value="bugfix">踩坑</option>
                  <option value="context">背景</option>
                </select>
                <input
                  className="mem-panel__input"
                  value={newText}
                  placeholder="例如：构建产物统一输出到 dist"
                  disabled={!canWrite || saving}
                  onChange={(event) => setNewText(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter' && !saving) void add()
                  }}
                />
                <Button size="sm" variant="outline" disabled={!canWrite || saving || !newText.trim()} onClick={() => void add()}>
                  <PlusIcon size={12} /> 添加
                </Button>
              </div>

              {entries.length === 0 ? (
                <div className="mem-panel__empty">还没有记忆。智能体在完成任务时会写入长期约定，也可以手动添加。</div>
              ) : (
                <ul className="mem-panel__list">
                  {entries.map((entry) => {
                    const item = parseEntry(entry.raw)
                    return (
                      <li className="mem-panel__item" key={entry.lineIndex}>
                        <span className={`mem-panel__kind mem-panel__kind--${item.category}`}>
                          {CATEGORY_LABEL[item.category] ?? item.category}
                        </span>
                        <span className="mem-panel__text" title={item.text}>{item.text}</span>
                        {item.time ? <span className="mem-panel__time">{item.time}</span> : null}
                        <BaseButton
                          type="button"
                          className="panel-link"
                          disabled={!canWrite || saving}
                          title="删除这条记忆"
                          onClick={() => setPendingDelete(entry)}
                        >
                          <TrashIcon size={12} />
                        </BaseButton>
                      </li>
                    )
                  })}
                </ul>
              )}
            </>
          )}
        </div>
      ) : null}

      <ConfirmDialog
        open={pendingDelete !== null}
        onOpenChange={(next) => { if (!next) setPendingDelete(null) }}
        title="删除这条项目记忆？"
        description={pendingDelete ? `将删除「${parseEntry(pendingDelete.raw).text}」。智能体后续会话不再参考这条约定。` : ''}
        confirmText="删除"
        onConfirm={async () => {
          if (pendingDelete) await remove(pendingDelete.lineIndex)
          setPendingDelete(null)
        }}
      />
    </div>
  )
}
