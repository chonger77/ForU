import { useEffect, useRef, useState } from 'react'
import { save } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc } from '../../lib/ipc'
import { previewText } from '../../lib/utils'
import { createNewSession } from '../../lib/newSession'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import {
  BranchIcon,
  ChatPlusIcon,
  CheckIcon,
  PanelLeftIcon,
  PanelRightIcon,
  DownloadIcon,
  PencilIcon,
} from '../ui/icons'
import { IconButton } from '../ui/primitives'
import { ChatModelPicker } from './ChatModelPicker'
import { BaseButton } from "../ui/BaseButton"

/**
 * 中间对话栏顶部：三段式布局。
 *
 *   - 左：收起态工具 + 会话标题（右侧编辑按钮单击重命名）+ 派生 / 分组徽标行；
 *   - 中：整条顶栏除交互控件外都是拖拽区（由外壳 startTopBarDrag 统一兜底）；
 *   - 右：模型胶囊 + 搜索/工具分段开关 + 会话查找 / 复制 / 检查器开关。
 *
 * 检查器收起时右栏不再留 52px 空洞占位，开合统一由这里的检查器按钮接管；
 * 分组归属从输入栏移到这里，输入栏的工作区胶囊只管目录。
 */
export function ChatHeader() {
  const sessions = useChatStore((s) => s.sessions)
  const currentId = useChatStore((s) => s.currentId)
  const jumpToParent = useChatStore((s) => s.jumpToParent)
  const renameSession = useChatStore((s) => s.renameSession)
  const sidebarOpen = useUiStore((s) => s.sidebarOpen)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const setView = useUiStore((s) => s.setView)
  const rightOpen = useUiStore((s) => s.rightOpen)
  const toggleRight = useUiStore((s) => s.toggleRight)
  const toast = useUiStore((s) => s.toast)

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

  // 切换会话时退出编辑态，避免把 A 会话的草稿写到 B 会话上。
  useEffect(() => { setEditing(false) }, [currentId])

  /** 中文按约 2 个字符宽估算，避免中文标题输入框偏窄。 */
  const titleInputSize = Math.min(40, Math.max(10,
    [...draft].reduce((sum, ch) => sum + (/[\u2E80-\u9FFF\uF900-\uFAFF\uFF00-\uFFEF]/.test(ch) ? 2 : 1), 0) + 2,
  ))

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

  // 分享：与侧栏「导出所选」同一套逻辑，只是固定针对当前会话。
  const shareCurrent = async () => {
    if (!currentId) return
    try {
      const target = await save({
        defaultPath: `${(title || '对话').replace(/[\\/:*?"<>|]/g, '_')}.md`,
        filters: [{ name: 'Markdown', extensions: ['md'] }],
      })
      if (target) {
        await ipc.exportSessionSave(currentId, target)
        toast('success', '对话已导出')
      }
    } catch (error) {
      toast('error', `导出失败：${errorMessage(error)}`)
    }
  }

  return (
    <header className="chat-header" data-tauri-drag-region>
      {/* 侧栏收起时，展开/新建入口并排放在顶栏左端，与展开态侧栏 chrome 左端的
          收起按钮同属一组（红绿灯让位区之后），避免按钮在左右两端来回跳。 */}
      {!sidebarOpen ? (
        <div className="chat-header__rail-tools">
          <IconButton
            label="展开侧栏"
            aria-expanded={sidebarOpen}
            className="chat-header__toggle"
            onClick={toggleSidebar}
          >
            <PanelLeftIcon size={16} />
          </IconButton>
          <IconButton
            label="新建对话"
            className="chat-header__icon-btn"
            onClick={() => { setView('chat'); void createNewSession() }}
          >
            <ChatPlusIcon size={16} />
          </IconButton>
        </div>
      ) : null}
      {/* 标题文字与空白同属顶部拖拽区；内联编辑框与按钮由 startWindowDrag 精确排除，
          因此这里不再整体阻断 mousedown，标题一带也能拖动窗口。 */}
      <div className="chat-header__title-group">
        {editing ? (
          <span className="chat-header__title-editbox">
            <input
              ref={editRef}
              className="chat-header__title-input"
              value={draft}
              aria-label="会话标题"
              size={titleInputSize}
              onChange={(event) => setDraft(event.target.value)}
              onBlur={commitEdit}
              onKeyDown={(event) => {
                if (event.key === 'Enter') { event.preventDefault(); commitEdit() }
                if (event.key === 'Escape') { event.preventDefault(); setEditing(false) }
              }}
            />
            <BaseButton
              type="button"
              className="chat-header__title-edit-confirm"
              title="保存标题"
              onMouseDown={(event) => event.preventDefault()}
              onClick={commitEdit}
            >
              <CheckIcon size={12} />
            </BaseButton>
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
                <PencilIcon size={12} />
              </IconButton>
            ) : null}
          </div>
        )}
        {isFork ? (
          <BaseButton
            type="button"
            className="chat-header__lineage"
            title="此会话由其它对话派生，点击跳回原会话"
            onClick={() => void jumpToParent()}
          >
            <BranchIcon size={12} />
            <span>派生自 {parent?.title ?? '原会话'}</span>
          </BaseButton>
        ) : null}
      </div>
      {/* 右侧只保留两组锚点：模型选择 + 检查器开关。
          查找(⌘F)/复制/会话查图标已收敛：查找走快捷键，复制在消息操作栏，
          本轮能力开关（搜索/工具）迁入输入器工具栏。 */}
      <div className="chat-header__controls">
        <ChatModelPicker />
      </div>
      <div className="chat-header__tools">
        <IconButton
          label="导出对话"
          showTitle
          className="chat-header__icon-btn"
          disabled={!currentId}
          onClick={() => void shareCurrent()}
        >
          <DownloadIcon size={16} />
        </IconButton>
        <IconButton
          label={rightOpen ? '收起检查器' : '展开检查器'}
          aria-expanded={rightOpen}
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
