import { startWindowDrag } from '../../lib/ipc'
import { previewText } from '../../lib/utils'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { BranchIcon, ChatPlusIcon, CopyIcon, PanelLeftIcon, SearchIcon } from '../ui/icons'
import { IconButton } from '../ui/primitives'
import { ChatModelPicker } from './ChatModelPicker'
import { ModelControlBar } from './ModelControlBar'

/**
 * 中间对话栏顶部：当前会话标题 + 模型胶囊 + 本轮能力 + 会话级操作。
 *
 * 设计取舍：
 *   - 模型胶囊承担「模型 + 运行时」：当前模型、能力事实、卸载与一步关停都收在里面，
 *     不再与能力开关挤在同一条视觉层级里。
 *   - 能力条只保留每轮会切换的「搜索 / 工具」；不支持项常驻灰色而不是消失。
 *   - 思考档位放到输入框工具栏（发送前一屏可调），头部只保留模型与能力。
 *   - 顶栏动作是「复制会话」（整段副本）；真正的「派生分支」在每条消息的
 *     「分支」入口 — 两者语义不同，按钮文案与图标也明确区分。
 */
export function ChatHeader() {
  const sessions = useChatStore((s) => s.sessions)
  const currentId = useChatStore((s) => s.currentId)
  const copySession = useChatStore((s) => s.copySession)
  const jumpToParent = useChatStore((s) => s.jumpToParent)
  const createSession = useChatStore((s) => s.createSession)
  const sidebarOpen = useUiStore((s) => s.sidebarOpen)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const setView = useUiStore((s) => s.setView)
  const focusSearch = useUiStore((s) => s.focusSearch)
  const focusMessageSearch = useUiStore((s) => s.focusMessageSearch)

  const current = sessions.find((s) => s.id === currentId)
  const title = current?.title ?? '新对话'
  // 血缘：派生会话显示来源标题 + 跳回入口。父会话被删时仍能点（store 内提示）。
  const parent = current?.parentSessionId
    ? sessions.find((s) => s.id === current.parentSessionId)
    : null
  const isFork = !!current?.parentSessionId

  return (
    <header className="chat-header" data-tauri-drag-region onMouseDown={startWindowDrag}>
      {/* 侧栏收起时，展开/搜索/新建三个入口并排放在这里：
          展开按钮与侧栏内的收起按钮共用同一绝对坐标，另两个补齐收起后
          丢失的「搜索会话」「新建对话」能力。 */}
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
        <div
          className="chat-header__title"
          title={current?.lastMessage ? previewText(current.lastMessage) : title}
        >
          {title}
        </div>
        {isFork ? (
          <button
            type="button"
            className="chat-header__lineage"
            title="此会话由其它对话派生，点击跳回原会话"
            onClick={() => void jumpToParent()}
          >
            <BranchIcon size={12} />
            <span>派生自 {parent?.title ?? '原会话'}</span>
          </button>
        ) : null}
      </div>
      {/* 模型选择放在会话头部：输入区只负责输入/发送，生成时不再挤占状态行。 */}
      <ChatModelPicker />
      {/* 能力与运行时统一由右上角控制（LM Studio 式的一条胶囊）。 */}
      <ModelControlBar />
      <div className="chat-header__tools">
        {currentId ? (
          <IconButton
            label="在当前对话中查找"
            showTitle
            className="chat-header__icon-btn"
            onClick={focusMessageSearch}
          >
            <SearchIcon size={16} />
          </IconButton>
        ) : null}
        {currentId ? (
          <IconButton
            label="复制会话"
            showTitle={false}
            className="chat-header__icon-btn"
            title="复制当前会话为独立副本（含全部消息，原会话不变）"
            onClick={() => void copySession(currentId)}
          >
            <CopyIcon size={15} />
          </IconButton>
        ) : null}
      </div>
    </header>
  )
}
