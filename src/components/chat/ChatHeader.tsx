import { useEffect, useRef, useState } from 'react'
import { startWindowDrag } from '../../lib/ipc'
import { previewText } from '../../lib/utils'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { BranchIcon, ChatPlusIcon, CheckIcon, CopyIcon, PanelLeftIcon, PanelRightIcon, PencilIcon, SearchIcon } from '../ui/icons'
import { IconButton } from '../ui/primitives'
import { ChatModelPicker } from './ChatModelPicker'
import { ModelControlBar } from './ModelControlBar'

/**
 * 中间对话栏顶部：三段式布局。
 *
 *   - 左：收起态工具 + 会话标题（右侧编辑按钮单击重命名）+ 派生 / 分组徽标行；
 *   - 中：留白即拖拽区（标题区 flex:1 天然承担）；
 *   - 右：模型胶囊 + 搜索/工具分段开关 + 会话查找 / 复制 / 检查器开关。
 *
 * 检查器收起时右栏不再留 52px 空洞占位，开合统一由这里的检查器按钮接管；
 * 分组归属从输入栏移到这里，输入栏的工作区胶囊只管目录。
 */
export function ChatHeader() {
  const sessions = useChatStore((s) => s.sessions)
  const currentId = useChatStore((s) => s.currentId)
  const copySession = useChatStore((s) => s.copySession)
  const jumpToParent = useChatStore((s) => s.jumpToParent)
  const renameSession = useChatStore((s) => s.renameSession)
  const createSession = useChatStore((s) => s.createSession)
  const sidebarOpen = useUiStore((s) => s.sidebarOpen)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const setView = useUiStore((s) => s.setView)
  const focusSearch = useUiStore((s) => s.focusSearch)
  const focusMessageSearch = useUiStore((s) => s.focusMessageSearch)
  const rightOpen = useUiStore((s) => s.rightOpen)
  const toggleRight = useUiStore((s) => s.toggleRight)

  const current = sessions.find((s) => s.id === currentId)
  const title = current?.title ?? '新对话'
  const parent = current?.parentSessionId
    ? sessions.find((s) => s.id === current.parentSessionId)
    : null
  const isFork = !!current?.parentSessionId

  // 标题右侧「编辑」按钮单击进入内联重命名（双击标题同样可用）；回车 / 失焦提交，Esc 取消。
  const [editing, setEditing] = useState(false)
  const [draft, setDraft] = useState('')
  const editRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (editing) editRef.current?.focus()
  }, [editing])

  const startEdit = () => {
    if (!currentId) return
    setDraft(title)
    setEditing(true)
  }

  const commitEdit = () => {
    if (!editing) return
    setEditing(false)
    const next = draft.trim()
    if (currentId && next && next !== title) void renameSession(currentId, next)
  }

  return (
    <header className="chat-header" data-tauri-drag-region onMouseDown={startWindowDrag}>
      {/* 侧栏收起时，展开/搜索/新建三个入口并排放在这里：
          展开按钮与侧栏内的收起按钮共用同一绝对坐标。 */}
      {!sidebarOpen ? (
        <div className="chat-header__rail-tools">
          <IconButton
            label="展开侧栏"
            className="chat-header__toggle"
            onClick={toggleSidebar}
          >
            <PanelLeftIcon size={17} />
          </IconButton>
          <IconButton
            label="搜索会话"
            className="chat-header__icon-btn"
            onClick={() => { setView('chat'); toggleSidebar(); focusSearch() }}
          >
            <SearchIcon size={17} />
          </IconButton>
          <IconButton
            label="新建对话"
            className="chat-header__icon-btn"
            onClick={() => { setView('chat'); void createSession() }}
          >
            <ChatPlusIcon size={17} />
          </IconButton>
        </div>
      ) : null}
      <div className="chat-header__title-group">
        {editing ? (
          <span className="chat-header__title-editbox">
            <input
              ref={editRef}
              className="chat-header__title-input"
              value={draft}
              aria-label="会话标题"
              size={Math.min(40, Math.max(10, draft.length + 2))}
              onChange={(event) => setDraft(event.target.value)}
              onBlur={commitEdit}
              onKeyDown={(event) => {
                if (event.key === 'Enter') { event.preventDefault(); commitEdit() }
                if (event.key === 'Escape') { event.preventDefault(); setEditing(false) }
              }}
            />
            <button
              type="button"
              className="chat-header__title-edit-confirm"
              title="保存标题"
              onMouseDown={(event) => event.preventDefault()}
              onClick={commitEdit}
            >
              <CheckIcon size={13} />
            </button>
          </span>
        ) : (
          <div className="chat-header__title-line">
            <div
              className="chat-header__title"
              title={current?.lastMessage ? `${title} — ${previewText(current.lastMessage)}` : title}
              onDoubleClick={startEdit}
            >
              {title}
            </div>
            {currentId ? (
              <IconButton
                label="重命名对话"
                showTitle
                className="chat-header__title-edit"
                onClick={startEdit}
              >
                <PencilIcon size={13} />
              </IconButton>
            ) : null}
          </div>
        )}
        {isFork ? (
          <button
            type="button"
            className="chat-header__lineage"
            title="此会话由其它对话派生，点击跳回原会话"
            onClick={() => void jumpToParent()}
          >
            <BranchIcon size={11} />
            <span>派生自 {parent?.title ?? '原会话'}</span>
          </button>
        ) : null}
      </div>
      {/* 右侧聚合：模型胶囊 → 能力分段开关 → 会话动作 + 检查器开关。 */}
      <ChatModelPicker />
      <ModelControlBar />
      <div className="chat-header__tools">
        {currentId ? (
          <IconButton
            label="在当前对话中查找（⌘F）"
            showTitle
            className="chat-header__icon-btn"
            onClick={focusMessageSearch}
          >
            <SearchIcon size={16} />
          </IconButton>
        ) : null}
        {currentId ? (
          <IconButton
            label="复制会话为独立副本"
            showTitle
            className="chat-header__icon-btn"
            onClick={() => void copySession(currentId)}
          >
            <CopyIcon size={15} />
          </IconButton>
        ) : null}
        <IconButton
          label={rightOpen ? '收起检查器' : '展开检查器'}
          showTitle
          className="chat-header__icon-btn"
          active={rightOpen}
          onClick={toggleRight}
        >
          <PanelRightIcon size={16} />
        </IconButton>
      </div>
    </header>
  )
}
