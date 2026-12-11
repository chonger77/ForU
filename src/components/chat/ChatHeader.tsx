import { startWindowDrag } from '../../lib/ipc'
import { previewText } from '../../lib/utils'
import { useChatStore } from '../../stores/chat'
import { BranchIcon } from '../ui/icons'
import { Button } from '../ui/primitives'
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
 *   - 「派生对话」补上文字：纯图标按钮用户无从判断它会做什么。
 */
export function ChatHeader() {
  const sessions = useChatStore((s) => s.sessions)
  const currentId = useChatStore((s) => s.currentId)
  const forkSession = useChatStore((s) => s.forkSession)

  const current = sessions.find((s) => s.id === currentId)
  const title = current?.title ?? '新对话'

  return (
    <header className="chat-header" data-tauri-drag-region onMouseDown={startWindowDrag}>
      <div
        className="chat-header__title"
        title={current?.lastMessage ? previewText(current.lastMessage) : title}
      >
        {title}
      </div>
      {/* 模型选择放在会话头部：输入区只负责输入/发送，生成时不再挤占状态行。 */}
      <ChatModelPicker />
      {/* 能力与运行时统一由右上角控制（LM Studio 式的一条胶囊）。 */}
      <ModelControlBar />
      <div className="chat-header__tools">
        {currentId ? (
          <Button
            size="sm"
            variant="ghost"
            className="chat-header__fork"
            title="从当前对话派生一个新会话，保留已有上下文"
            onClick={() => void forkSession(currentId)}
          >
            <BranchIcon size={14} />派生
          </Button>
        ) : null}
      </div>
    </header>
  )
}
