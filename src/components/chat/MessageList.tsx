import { useCallback, useEffect, useRef, useState } from 'react'
import { useShallow } from 'zustand/react/shallow'
import { useVirtualizer } from '@tanstack/react-virtual'
import { useChatStore } from '../../stores/chat'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { ArrowDownIcon } from '../ui/icons'
import { MessageBubble } from './MessageBubble'
import { WelcomeView } from './WelcomeView'

/** 超过该条数才启用虚拟化：小会话不必承担测量与定位开销。 */
const VIRTUALIZE_THRESHOLD = 60

/** 距底部多少像素内视为「贴底」：自动跟随与回到底部按钮共用同一阈值。 */
const BOTTOM_THRESHOLD = 80

/**
 * 贴底跟随叶子组件：单独订阅「流式正文/思考的长度」，每次批量提交只重渲染
 * 自己，不触碰消息列表。父列表对 token 更新零响应，但滚动仍能跟随生成。
 */
function StreamScrollSignal({
  listRef,
  stickRef,
  virtualize,
  virtualizer,
  count,
}: {
  listRef: React.RefObject<HTMLDivElement | null>
  stickRef: React.MutableRefObject<boolean>
  virtualize: boolean
  virtualizer: ReturnType<typeof useVirtualizer>
  count: number
}) {
  // 指纹含最后一条 id + 正文长度 + 思考长度：done 用后端 id 替换占位、等长替换都能触发跟随。
  // 用 useShallow 比较元组，token 提交只在数值真正变化时重渲染本叶子组件。
  const growth = useChatStore(
    useShallow((s) => {
      const last = s.messages[s.messages.length - 1]
      return [last?.id ?? '', last?.content.length ?? 0, s.thinking.length] as const
    }),
  )
  // 发送新消息时强制恢复贴底：用户此前上滑或时间线跳转会把 stickRef 置 false，
  // 若不重置，新消息到来时视图停在旧位置，看起来像"滚动条跳到了上面"。
  const streamId = useChatStore((s) => s.streamId)
  const lastStreamRef = useRef(streamId)
  useEffect(() => {
    if (streamId && streamId !== lastStreamRef.current) stickRef.current = true
    lastStreamRef.current = streamId
  }, [streamId, stickRef])
  useEffect(() => {
    if (!virtualize) {
      const el = listRef.current
      if (el && stickRef.current) el.scrollTop = el.scrollHeight
      return
    }
    if (count === 0) return
    const frame = window.requestAnimationFrame(() => {
      if (!stickRef.current) return
      virtualizer.scrollToIndex(count - 1, { align: 'end' })
    })
    return () => window.cancelAnimationFrame(frame)
  }, [growth, virtualize, virtualizer, count, listRef, stickRef])
  return null
}

/**
 * 回到底部按钮：自带滚动监听的叶子组件，只在「是否远离底部」翻转时重渲染自己，
 * 不订阅 messages / token，父列表对流式更新依旧零响应。
 * 用户上滑离开贴底区时浮现；点击后回到最新消息并恢复自动跟随。
 */
function ScrollToBottomButton({
  listRef,
  stickRef,
  virtualize,
  virtualizer,
  count,
}: {
  listRef: React.RefObject<HTMLDivElement | null>
  stickRef: React.MutableRefObject<boolean>
  virtualize: boolean
  virtualizer: ReturnType<typeof useVirtualizer>
  count: number
}) {
  const [visible, setVisible] = useState(false)
  // 会话切换时补判一次：两个会话消息条数可能相同，光靠 count 不足以触发重算。
  // currentId 只在切会话时变化，不影响流式 token 下的零响应。
  const currentId = useChatStore((s) => s.currentId)

  useEffect(() => {
    const el = listRef.current
    if (!el) return
    const update = () => {
      const away = el.scrollHeight - el.scrollTop - el.clientHeight > BOTTOM_THRESHOLD
      setVisible((prev) => (prev === away ? prev : away))
    }
    el.addEventListener('scroll', update, { passive: true })
    // 挂载/会话切换后补判一次：列表可能停在上次的位置。
    update()
    return () => el.removeEventListener('scroll', update)
  }, [listRef, count, currentId])

  const jumpToBottom = () => {
    stickRef.current = true
    if (virtualize) {
      virtualizer.scrollToIndex(count - 1, { align: 'end' })
    } else {
      const el = listRef.current
      if (el) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' })
    }
    setVisible(false)
  }

  if (!visible) return null
  return (
    <button
      type="button"
      className="scroll-bottom"
      onClick={jumpToBottom}
      aria-label="回到底部"
      title="回到底部"
    >
      <ArrowDownIcon size={15} />
    </button>
  )
}

export function MessageList({
  waitingLabel,
  onPick,
  onRegenerate,
  onSkipThinking,
  onEdit,
  onResend,
  onFork,
  onDelete,
}: {
  waitingLabel?: string
  onPick: (text: string) => void
  onRegenerate: (messageId: string) => void
  onSkipThinking?: (messageId: string) => void
  onEdit: (messageId: string, newContent: string, images?: string[]) => Promise<boolean>
  onResend: (messageId: string) => void
  onFork: (messageId: string) => void
  onDelete: (messageId: string) => void
}) {
  // 父列表只订阅稳定的 id 列表：token 提交只替换目标消息对象，id 数组引用不变，
  // useShallow 判定相等 → 整个列表对 token 更新零响应。正文由各气泡按 id 自订阅。
  const messageIds = useChatStore(useShallow((s) => s.messages.map((m) => m.id)))
  const count = messageIds.length
  // 提示条必须反映后端真实截断值（settings.contextMessages，默认 20），
  // 不能硬编码 60——否则用户以为模型看了 60 条，实际只有 20 条。
  // 与后端 chat.rs 的 clamp(4, 60) 保持一致。
  const contextMessages = useSettingsStore((s) =>
    Math.min(60, Math.max(4, s.settings.contextMessages)),
  )
  const listRef = useRef<HTMLDivElement>(null)
  const stickRef = useRef(true)
  const virtualize = count > VIRTUALIZE_THRESHOLD
  const jumpTarget = useUiStore((s) => s.jumpTarget)
  // 已消费的跳转序号：jumpTarget 被清除前若因 messageIds 变化重跑，也要挡住重放。
  const consumedJumpSeq = useRef(0)

  // 虚拟列表的 key 用消息 id（不能用下标）：插入/删除消息时下标会整体位移，
  // 用下标会让 TanStack 把 A 的测量结果套到 B 上。
  // id 数组放进 ref，getItemKey 的引用保持恒定——每 token 换一次引用会让
  // virtualizer 的测量缓存（getMeasurementOptions 依赖 getItemKey）整体失效。
  const idsRef = useRef(messageIds)
  idsRef.current = messageIds
  const getItemKey = useCallback((index: number) => idsRef.current[index] ?? index, [])

  // eslint-disable-next-line react-hooks/incompatible-library -- TanStack Virtual 返回的稳定实例不会造成 stale UI
  const rowVirtualizer = useVirtualizer({
    count,
    getScrollElement: () => listRef.current,
    estimateSize: useCallback(() => 120, []),
    overscan: 8,
    getItemKey,
  })

  // 输入框变高（拖入文件、展开排队面板、窗口变窄导致卡片换行）会压缩列表高度：
  // 贴底时要重新把最后一条拉到底部，否则最后一条消息会被输入框切掉半截。
  // 用列表自身的尺寸变化做触发点：输入框变高 → 列表变矮 → ResizeObserver 触发。
  const countRef = useRef(count)
  countRef.current = count
  // 空会话时列表是欢迎页分支（没有 listRef），有消息后才换成真正的滚动容器。
  // 观察者必须跟着这个切换重建，否则首次挂载时 listRef 还是 null。
  const hasList = count > 0
  useEffect(() => {
    const el = listRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(() => {
      if (!stickRef.current) return
      const total = countRef.current
      if (total === 0) return
      if (virtualize) {
        rowVirtualizer.scrollToIndex(total - 1, { align: 'end' })
        return
      }
      el.scrollTop = el.scrollHeight
    })
    observer.observe(el)
    return () => observer.disconnect()
  }, [listRef, virtualize, rowVirtualizer, hasList])

  // 对话记录时间线跳转：虚拟化列表走 scrollToIndex，普通列表直接定位 DOM。
  // 一次性消费：跳完立刻 clear，否则发送新消息导致 messageIds 变化时 effect 会重放，
  // 把视图滚回这条旧消息（用户截图里的 bug）。seq 守卫挡住清除生效前的重复触发。
  useEffect(() => {
    if (!jumpTarget || consumedJumpSeq.current === jumpTarget.seq) return
    const index = messageIds.indexOf(jumpTarget.id)
    if (index < 0) return
    consumedJumpSeq.current = jumpTarget.seq
    useUiStore.getState().clearJumpTarget()
    stickRef.current = false
    if (virtualize) {
      rowVirtualizer.scrollToIndex(index, { align: 'start' })
    } else {
      const node = listRef.current?.querySelector<HTMLElement>(`[data-message-id="${jumpTarget.id}"]`)
      node?.scrollIntoView({ block: 'start', behavior: 'smooth' })
      if (node) {
        node.classList.add('msg--jump')
        window.setTimeout(() => node.classList.remove('msg--jump'), 1600)
      }
    }
  }, [jumpTarget, messageIds, virtualize, rowVirtualizer])

  const onScroll = () => {
    const el = listRef.current
    if (!el) return
    stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < BOTTOM_THRESHOLD
  }

  // 贴底跟随放到独立叶子组件：它按长度指纹重渲染，父列表对 token 零响应。
  // 气泡高度变化交给 measureElement 的 ResizeObserver 自动重测（只重测那一条）。

  const contextHint =
    count > contextMessages ? (
      <div className="context-hint">
        对话较长：模型生成时仅参考最近 {contextMessages} 条消息，更早的内容不影响当前回答。
      </div>
    ) : null

  // 上下文压缩摘要卡：完整历史仍在下方，这里只说明「模型实际看到的是什么」。
  const summary = useChatStore((s) => s.summary)
  const summaryCard = summary ? (
    <details className="chat-summary-card">
      <summary>
        已压缩 {summary.compressedCount} 条早期对话
        <span>模型只看到摘要，完整记录仍保留在下方</span>
      </summary>
      <p>{summary.summary}</p>
    </details>
  ) : null

  if (count === 0) {
    return (
      <div className="message-list message-list--welcome">
        <WelcomeView onPick={onPick} />
      </div>
    )
  }

  const bubble = (id: string, index: number) => (
    <MessageBubble
      key={id}
      messageId={id}
      isLastAssistant={index === count - 1}
      waitingLabel={waitingLabel}
      onRegenerate={onRegenerate}
      onSkipThinking={onSkipThinking}
      onEdit={onEdit}
      onResend={onResend}
      onFork={onFork}
      onDelete={onDelete}
    />
  )

  // 提示条放在滚动容器外层：虚拟化按列表自身偏移定位，内部插入元素会破坏 scrollToIndex 对齐。
  // 回到底部按钮挂在滚动容器的相对定位框内，避免随消息一起滚动；
  // 非虚拟化列表内层不再需要额外 wrapper —— .message-list 自身即可作为定位参照。
  const scrollSignal = (
    <StreamScrollSignal
      listRef={listRef}
      stickRef={stickRef}
      virtualize={virtualize}
      virtualizer={rowVirtualizer}
      count={count}
    />
  )
  const scrollButton = (
    <ScrollToBottomButton
      listRef={listRef}
      stickRef={stickRef}
      virtualize={virtualize}
      virtualizer={rowVirtualizer}
      count={count}
    />
  )

  if (virtualize) {
    return (
      <>
        {summaryCard}
        {contextHint}
        <div className="message-list-frame">
          <div className="message-list message-list--virtual" ref={listRef} onScroll={onScroll}>
            <div className="message-list__spacer" style={{ height: rowVirtualizer.getTotalSize(), position: 'relative' }}>
              {rowVirtualizer.getVirtualItems().map((row) => (
                <div
                  key={row.key}
                  data-index={row.index}
                  ref={rowVirtualizer.measureElement}
                  className="message-list__row"
                  style={{ position: 'absolute', top: 0, left: 0, width: '100%', transform: `translateY(${row.start}px)` }}
                >
                  {bubble(String(row.key), row.index)}
                </div>
              ))}
            </div>
          </div>
          {scrollButton}
        </div>
        {scrollSignal}
      </>
    )
  }

  return (
    <>
      {summaryCard}
      {contextHint}
      <div className="message-list-frame">
        <div className="message-list" ref={listRef} onScroll={onScroll}>
          {messageIds.map((id, index) => bubble(id, index))}
        </div>
        {scrollButton}
      </div>
      {scrollSignal}
    </>
  )
}
