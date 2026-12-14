import { useCallback, useEffect, useRef, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import { useUiStore } from '../../stores/ui'
import { BookIcon, PlusIcon, RefreshIcon, TrashIcon } from '../ui/icons'
import { Button } from '../ui/primitives'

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
  const [entries, setEntries] = useState<string[]>([])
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
        setEntries(result.entries)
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
        setEntries(next.split('\n').filter((line) => line.trimStart().startsWith('- ')).map((line) => line.trim().slice(2)))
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
    const header = headerOf(content) || '# 项目记忆'
    const next = `${header}\n\n${[line, ...entries].map((item) => `- ${item}`).join('\n')}\n`
    if (await save(next)) setNewText('')
  }

  const remove = async (raw: string) => {
    const next = content
      .split('\n')
      .filter((line) => line.trim() !== `- ${raw}`)
      .join('\n')
    await save(next)
  }

  if (!hasWorkspace) return null

  return (
    <div className="panel-field mem-panel">
      <button
        type="button"
        className="panel-link mem-panel__toggle"
        onClick={() => setOpen((value) => !value)}
      >
        <BookIcon size={13} /> 项目记忆 · {entries.length}
        {open ? '（收起）' : '（展开）'}
      </button>
      <div className="field-hint">
        跨会话沉淀的项目约定与决策；每轮自动注入，也可以在这里直接修改。
      </div>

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
                  {entries.map((raw, index) => {
                    const item = parseEntry(raw)
                    return (
                      <li className="mem-panel__item" key={`${raw}-${index}`}>
                        <span className={`mem-panel__kind mem-panel__kind--${item.category}`}>
                          {CATEGORY_LABEL[item.category] ?? item.category}
                        </span>
                        <span className="mem-panel__text" title={item.text}>{item.text}</span>
                        {item.time ? <span className="mem-panel__time">{item.time}</span> : null}
                        <button
                          type="button"
                          className="panel-link"
                          disabled={!canWrite || saving}
                          title="删除这条记忆"
                          onClick={() => void remove(raw)}
                        >
                          <TrashIcon size={11} />
                        </button>
                      </li>
                    )
                  })}
                </ul>
              )}
            </>
          )}
        </div>
      ) : null}
    </div>
  )
}
