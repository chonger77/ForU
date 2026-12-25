import { memo, useState } from 'react'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import {
  ChevronDownIcon,
  ImageIcon,
  PaperclipIcon,
  PencilIcon,
  RefreshIcon,
  TrashIcon,
} from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

/**
 * 排队面板。
 *
 * 生成中（或模型加载窗口期）按 Enter 发送的消息不会立刻发出，而是排在这里：
 * 本轮结束后由 store 自动按序补发。用户可以展开面板逐条查看与管理：
 * 插队（提到队首，下一轮先发）、编辑正文、删除单条、全部清空。
 *
 * 面板挂在输入框卡片的上方（与输入框同宽），而不是挤在输入框内部：
 * 排队条目可能有多行，放进输入框会把编辑区越压越矮。
 */
export const ComposerQueue = memo(function ComposerQueue() {
  const queued = useChatStore((s) => s.queuedSends)
  const promoteQueued = useChatStore((s) => s.promoteQueued)
  const removeQueued = useChatStore((s) => s.removeQueued)
  const updateQueued = useChatStore((s) => s.updateQueued)
  const cancelQueued = useChatStore((s) => s.cancelQueued)
  const retryQueued = useChatStore((s) => s.retryQueued)
  const [open, setOpen] = useState(false)
  const [editingId, setEditingId] = useState<string | null>(null)
  const [editText, setEditText] = useState('')

  if (queued.length === 0) return null

  const startEdit = (id: string, content: string) => {
    setEditingId(id)
    setEditText(content)
  }
  const commitEdit = () => {
    if (editingId) {
      // 改成空内容等于这条消息没了：直接删掉，并给轻提示，避免发出一句空话。
      if (editText.trim()) updateQueued(editingId, editText)
      else {
        removeQueued(editingId)
        useUiStore.getState().toast('info', '已删除该条排队消息')
      }
    }
    setEditingId(null)
    setEditText('')
  }

  return (
    <div className={`cqueue${open ? ' cqueue--open' : ''}`}>
      <div className="cqueue__head">
        <BaseButton
          type="button"
          className="cqueue__toggle"
          aria-expanded={open}
          title={open ? '收起排队列表' : '展开排队列表'}
          onClick={() => setOpen((value) => !value)}
        >
          <span className="cqueue__count">{queued.length}</span>
          <span className="cqueue__label">条排队中</span>
          {/* 收起态直接预览队首内容：多条排队时不用展开也知道下一条发的是哪句。 */}
          {!open ? (
            <span className="cqueue__preview">{queued[0]?.content || '（仅图片/附件）'}</span>
          ) : null}
          <ChevronDownIcon size={12} className="cqueue__chevron" />
        </BaseButton>
        <span className="cqueue__head-actions">
          <BaseButton
            type="button"
            className="cqueue__clear"
            title="立即尝试发送队列中的消息（引擎就绪且当前空闲时才会真正发出）"
            onClick={() => void retryQueued()}
          >
            <RefreshIcon size={12} />立即发送
          </BaseButton>
          <BaseButton type="button" className="cqueue__clear" title="清空全部排队消息" onClick={cancelQueued}>
            全部清空
          </BaseButton>
        </span>
      </div>

      {open ? (
        <div className="cqueue__list">
          {queued.map((item, index) => (
            <div className="cqueue__item" key={item.id}>
              <span className="cqueue__index">{index + 1}</span>
              {editingId === item.id ? (
                <textarea
                  className="cqueue__edit"
                  autoFocus
                  value={editText}
                  rows={2}
                  onChange={(event) => setEditText(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter' && !event.shiftKey) {
                      event.preventDefault()
                      commitEdit()
                    } else if (event.key === 'Escape') {
                      event.preventDefault()
                      setEditingId(null)
                      setEditText('')
                    }
                  }}
                  onBlur={commitEdit}
                />
              ) : (
                <span className="cqueue__body">
                  <span className="cqueue__text" title={item.content}>
                    {item.content || '（仅图片/附件）'}
                  </span>
                  <span className="cqueue__meta">
                    {item.imageNames.length > 0 ? (
                      <span title={item.imageNames.join('、')}>
                        <ImageIcon size={12} /> {item.imageNames.length} 张图
                      </span>
                    ) : null}
                    {item.attachmentNames.length > 0 ? (
                      <span title={item.attachmentNames.join('、')}>
                        <PaperclipIcon size={12} /> {item.attachmentNames.length} 个文件
                      </span>
                    ) : null}
                    {item.sessionTitle ? (
                      <span className="cqueue__session" title={`发给「${item.sessionTitle}」`}>
                        {item.sessionTitle}
                      </span>
                    ) : null}
                  </span>
                </span>
              )}

              <span className="cqueue__actions">
                <BaseButton
                  type="button"
                  className="cqueue__act"
                  title={index === 0 ? '已在队首' : '插队：提到队首，下一轮先发'}
                  disabled={index === 0}
                  onClick={() => promoteQueued(item.id)}
                >
                  <ArrowUpIcon />
                </BaseButton>
                <BaseButton
                  type="button"
                  className="cqueue__act"
                  title="编辑这条排队消息"
                  disabled={editingId === item.id}
                  onClick={() => startEdit(item.id, item.content)}
                >
                  <PencilIcon size={12} />
                </BaseButton>
                <BaseButton
                  type="button"
                  className="cqueue__act cqueue__act--danger"
                  title="删除这条排队消息"
                  onClick={() => removeQueued(item.id)}
                >
                  <TrashIcon size={12} />
                </BaseButton>
              </span>
            </div>
          ))}
        </div>
      ) : null}
    </div>
  )
})

/** 上箭头：插队图标（复用 ChevronDownIcon 旋转，避免再加一个图标资源）。 */
function ArrowUpIcon() {
  return <ChevronDownIcon size={12} className="cqueue__arrow-up" />
}
