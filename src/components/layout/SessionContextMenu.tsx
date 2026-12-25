import { useMemo, useRef, useState, type RefObject } from 'react'
import { CopyIcon, DownloadIcon, FolderIcon, PencilIcon, PlusIcon, TrashIcon } from '../ui/icons'
import { MenuItem, MenuLabel, MenuSeparator, Popover } from '../ui/Popover'
import type { SessionRecord } from '../../lib/types'
import { BaseButton } from "../ui/BaseButton"

type View = 'root' | 'groups'

/**
 * 会话右键菜单。
 *
 * 之前会话行右侧挂着四个行内图标（派生 / 导出 / 重命名 / 删除），鼠标一扫过去
 * 就可能点中「删除」——尤其是行窄、图标挨得近的时候，误触代价太高。
 * 现在把这些动作收进右键菜单：菜单在鼠标位置弹出，动作之间有文字说明，
 * 「删除」单独沉底并标红，多一步确认而不是一步到位。
 *
 * 菜单里只放 ForU 真能做的动作：重命名、导出、派生新会话、移动到分组、删除。
 * 参考设计里的置顶 / 标记未读 / 项目 / 工作树 / 在文件夹中显示 / 问题反馈
 * 在 ForU 里没有对应能力，因此不做空壳入口。
 */
export function SessionContextMenu({
  open,
  at,
  anchorRef,
  session,
  groups,
  currentGroup,
  onClose,
  onRename,
  onExport,
  onFork,
  onMoveToGroup,
  onCreateGroup,
  onDelete,
}: {
  open: boolean
  /** 右键位置；不传时贴着 anchorRef 弹出。 */
  at?: { x: number; y: number }
  anchorRef?: RefObject<HTMLElement | null>
  session: SessionRecord
  groups: string[]
  currentGroup: string | null
  onClose: () => void
  onRename: () => void
  onExport: () => void
  onFork: () => void
  /** 移动到分组；传 null 表示移出分组。 */
  onMoveToGroup: (name: string | null) => void
  onCreateGroup: (name: string) => void
  onDelete: () => void
}) {
  const [view, setView] = useState<View>('root')
  const [creating, setCreating] = useState(false)
  const [draft, setDraft] = useState('')
  const inputRef = useRef<HTMLInputElement>(null)

  const sortedGroups = useMemo(
    () => [...groups].sort((a, b) => a.localeCompare(b, 'zh-Hans-CN')),
    [groups],
  )

  const close = () => {
    setView('root')
    setCreating(false)
    setDraft('')
    onClose()
  }

  const createGroup = () => {
    const name = draft.trim()
    if (!name) return
    onCreateGroup(name)
    setDraft('')
    setCreating(false)
    close()
  }

  return (
    <Popover
      open={open}
      anchorRef={at ? undefined : anchorRef}
      at={at}
      onClose={close}
      width={216}
      className="popover--session"
    >
      {view === 'root' ? (
        <>
          <div className="popover__title" title={session.title}>{session.title}</div>
          <MenuItem
            icon={<PencilIcon size={14} />}
            label="重命名"
            onClick={() => { close(); onRename() }}
          />
          <MenuItem
            icon={<DownloadIcon size={14} />}
            label="导出…"
            hint="Markdown"
            onClick={() => { close(); onExport() }}
          />
          <MenuItem
            icon={<CopyIcon size={14} />}
            label="派生新会话"
            hint="带着上下文继续"
            onClick={() => { close(); onFork() }}
          />
          <MenuItem
            icon={<FolderIcon size={14} />}
            label="移动到分组"
            hint={currentGroup ?? '普通对话'}
            sub
            onClick={() => setView('groups')}
          />
          <MenuSeparator />
          <MenuItem
            icon={<TrashIcon size={14} />}
            label="删除"
            danger
            onClick={() => { close(); onDelete() }}
          />
        </>
      ) : null}

      {view === 'groups' ? (
        <>
          <MenuLabel>移动到分组</MenuLabel>
          <MenuItem
            label="普通对话"
            active={!currentGroup}
            onClick={() => { onMoveToGroup(null); close() }}
          />
          {sortedGroups.map((name) => (
            <MenuItem
              key={name}
              label={name}
              active={currentGroup === name}
              onClick={() => { onMoveToGroup(name); close() }}
            />
          ))}
          <MenuSeparator />
          {creating ? (
            <div className="popover__create">
              <input
                ref={inputRef}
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
              <BaseButton type="button" className="popover__create-confirm" onClick={createGroup}>创建</BaseButton>
            </div>
          ) : (
            <MenuItem
              icon={<PlusIcon size={14} />}
              label="新建分组"
              onClick={() => { setCreating(true); window.setTimeout(() => inputRef.current?.focus(), 0) }}
            />
          )}
          <MenuSeparator />
          <MenuItem label="返回" onClick={() => setView('root')} />
        </>
      ) : null}
    </Popover>
  )
}
