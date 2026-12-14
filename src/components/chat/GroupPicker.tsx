import { useMemo, useRef, useState } from 'react'
import { open as openDialog } from '@tauri-apps/plugin-dialog'
import { errorMessage } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { CheckIcon, ChevronDownIcon, FolderIcon, PlusIcon, SearchIcon } from '../ui/icons'
import { Popover } from '../ui/Popover'

/** 文件夹路径的最后一段，用作分组名。 */
function folderLabel(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean)
  return parts[parts.length - 1] || '未命名文件夹'
}

/**
 * 分组选择器：决定本轮对话（以及随它带上的文件）归到哪个文件夹。
 *
 * 之前的分组只能在「发文件夹附件」时被动产生，用户想给一段对话换个归属
 * 只能去侧栏绕一圈。现在输入框左下角直接给一个入口：
 * 搜索已有分组、新建分组、或直接挑一个本机文件夹当分组。
 */
export function GroupPicker() {
  const folderTags = useChatStore((s) => s.folderTags)
  const currentId = useChatStore((s) => s.currentId)
  const pendingFolderTag = useChatStore((s) => s.pendingFolderTag)
  const setPendingFolderTag = useChatStore((s) => s.setPendingFolderTag)
  const tagSessionFolder = useChatStore((s) => s.tagSessionFolder)
  const toast = useUiStore((s) => s.toast)

  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState('')
  const [creating, setCreating] = useState(false)
  const [draft, setDraft] = useState('')
  const anchorRef = useRef<HTMLButtonElement>(null)

  const groups = useMemo(() => {
    const names = new Set<string>()
    for (const name of Object.values(folderTags)) if (name) names.add(name)
    if (pendingFolderTag) names.add(pendingFolderTag)
    return [...names].sort((a, b) => a.localeCompare(b, 'zh-Hans-CN'))
  }, [folderTags, pendingFolderTag])

  const visible = groups.filter((name) => name.toLowerCase().includes(query.trim().toLowerCase()))
  const current = pendingFolderTag ?? (currentId ? folderTags[currentId] ?? null : null)

  const choose = (name: string) => {
    setPendingFolderTag(name)
    // 当前会话立即归组：侧栏的分组随之更新，不必等下一条消息发出。
    if (currentId) tagSessionFolder(currentId, name)
    setOpen(false)
    setCreating(false)
    setQuery('')
  }

  const createGroup = () => {
    const name = draft.trim()
    if (!name) return
    choose(name)
    setDraft('')
  }

  const addFolderAttachments = useChatStore((s) => s.addFolderAttachments)

  /**
   * 挑一个本机文件夹：把它设为当前会话的本地工作区（会开启智能体），
   * 模型可以直接读取、搜索和改写里面的文件，同时用它作为会话分组名。
   */
  const pickLocalFolder = async () => {
    try {
      const selected = await openDialog({ multiple: false, directory: true })
      if (typeof selected !== 'string') return
      choose(folderLabel(selected))
      await addFolderAttachments(selected)
    } catch (error) {
      toast('error', `选择文件夹失败：${errorMessage(error)}`)
    }
  }

  return (
    <>
      <button
        ref={anchorRef}
        type="button"
        className={`composer__group${current ? ' composer__group--on' : ''}`}
        aria-label="选择分组"
        title={current ? `当前分组：${current}` : '选择分组'}
        onClick={() => { setOpen((v) => !v); setCreating(false) }}
      >
        <FolderIcon size={13} />
        <span className="composer__group-name">{current ?? '选择分组'}</span>
        <ChevronDownIcon size={11} />
      </button>

      <Popover open={open} anchorRef={anchorRef} onClose={() => setOpen(false)} width={248} className="popover--groups">
        <label className="popover__search">
          <SearchIcon size={13} />
          <input
            value={query}
            placeholder="搜索分组"
            aria-label="搜索分组"
            onChange={(event) => setQuery(event.target.value)}
          />
        </label>

        {visible.length > 0 ? (
          visible.map((name) => (
            <button
              key={name}
              type="button"
              role="menuitemradio"
              aria-checked={current === name}
              className={`popover__item${current === name ? ' popover__item--active' : ''}`}
              onClick={() => choose(name)}
            >
              <span className="popover__item-icon"><FolderIcon size={13} /></span>
              <span className="popover__item-label">{name}</span>
              {current === name ? <CheckIcon size={13} className="popover__item-check" /> : null}
            </button>
          ))
        ) : (
          <div className="popover__empty">
            {query.trim() ? '没有匹配的分组' : '还没有分组，先新建一个或挑一个本机文件夹'}
          </div>
        )}

        <div className="popover__sep" role="separator" />

        {creating ? (
          <div className="popover__create">
            <input
              value={draft}
              placeholder="分组名称"
              aria-label="新分组名称"
              autoFocus
              onChange={(event) => setDraft(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') { event.preventDefault(); createGroup() }
                if (event.key === 'Escape') { event.preventDefault(); setCreating(false) }
              }}
            />
            <button type="button" className="popover__create-confirm" onClick={createGroup}>创建</button>
          </div>
        ) : (
          <button type="button" className="popover__item" onClick={() => setCreating(true)}>
            <span className="popover__item-icon"><PlusIcon size={13} /></span>
            <span className="popover__item-label">新建分组</span>
          </button>
        )}

        <button type="button" className="popover__item" onClick={() => void pickLocalFolder()}>
          <span className="popover__item-icon"><FolderIcon size={13} /></span>
          <span className="popover__item-label">选择本地文件夹作为工作区</span>
        </button>
      </Popover>
    </>
  )
}
