import { useCallback, useEffect, useRef, useState, type MutableRefObject } from 'react'
import { useShallow } from 'zustand/react/shallow'
import { useVirtualizer } from '@tanstack/react-virtual'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ArrowDownIcon } from '../ui/icons'
import { MessageBubble } from './MessageBubble'
import { SummaryNotice } from './SummaryNotice'
import { WelcomeView } from './WelcomeView'

/** 超过该条数才启用虚拟化：小会话不必承担测量与定位开销。 */
const VIRTUALIZE_THRESHOLD = 60

/** 距底部多少像素内视为「贴底」：自动跟随与回到底部按钮共用同一阈值。 */
const BOTTOM_THRESHOLD = 80

/**
 * 贴底跟随调度器。所有自动滚动只走这一个 rAF：
 * 1. token 比帧更密时合并成一帧一次，不会攒着最后一下猛跳；
 * 2. 用户滚轮/触控一动手就 cancel，正在排队的跟随不会把视图抢回底部；
 * 3. paused 是「用户主动离开底部」的硬锁，直到他真正滚到底或点回到底部按钮，
 *    避免内容变高触发的 scroll 事件把 stick 错误地重新打开。
 */
interface FollowController {
  stickRef: MutableRefObject<boolean>
  pausedRef: MutableRefObject<boolean>
  cancel: () => void
  schedule: () => void
  resume: () => void
  toBottom: () => void
}

/**
 * 贴底跟随叶子组件：单独订阅「流式正文/思考的长度」，每次批量提交只重渲染
 * 自己，不触碰消息列表。父列表对 token 更新零响应，但滚动仍能跟随生成。
 */
function StreamScrollSignal({ controller }: { controller: FollowController }) {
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
    if (streamId && streamId !== lastStreamRef.current) controller.resume()
    lastStreamRef.current = streamId
  }, [streamId, controller])
  useEffect(() => {
    controller.schedule()
  }, [growth, controller])
  return null
}

/** 回到底部按钮：纯展示组件，显隐由父列表唯一的一次滚动测量决定。 */
function ScrollToBottomButton({ visible, onClick }: { visible: boolean; onClick: () => void }) {
  if (!visible) return null
  return (
    <button
      type="button"
      className="scroll-bottom"
      onClick={onClick}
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
  onEdit: (messageId: string, newContent: string, images?: string[], attachmentIds?: string[]) => Promise<boolean>
  onResend: (messageId: string) => void
  onFork: (messageId: string) => void
  onDelete: (messageId: string) => void
}) {
  // 父列表只订阅稳定的 id 列表：token 提交只替换目标消息对象，id 数组引用不变，
  // useShallow 判定相等 → 整个列表对 token 更新零响应。正文由各气泡按 id 自订阅。
  const messageIds = useChatStore(useShallow((s) => s.messages.map((m) => m.id)))
  // 渲染键与业务 id 分开订阅。流式占位气泡在 done 时会被后端的落库主键替换：
  // 业务 id 必须换（后续编辑/删除/重发都靠它），但 React key 若跟着换，
  // 整颗气泡会在生成结束的瞬间被卸载重建——Markdown 子树、工具卡片、思考块
  // 全部重来一遍，虚拟列表的测量缓存也跟着失效。
  const messageKeys = useChatStore(useShallow((s) => s.messages.map((m) => m.localKey ?? m.id)))
  const count = messageIds.length
  const listRef = useRef<HTMLDivElement>(null)
  const stickRef = useRef(true)
  /** 用户主动上滑后的硬锁：内容继续变高也不允许自动跟随抢回视口。 */
  const pausedRef = useRef(false)
  const followFrameRef = useRef<number | null>(null)
  const [showBottom, setShowBottom] = useState(false)
  const currentId = useChatStore((s) => s.currentId)
  const virtualize = count > VIRTUALIZE_THRESHOLD
  const jumpTarget = useUiStore((s) => s.jumpTarget)
  // 已消费的跳转序号：jumpTarget 被清除前若因 messageIds 变化重跑，也要挡住重放。
  const consumedJumpSeq = useRef(0)

  // 虚拟列表的 key 用渲染键（不能用下标）：插入/删除消息时下标会整体位移，
  // 用下标会让 TanStack 把 A 的测量结果套到 B 上。渲染键在消息生命周期内不变，
  // 换成业务 id 会在 done 时让测量缓存整体失效。
  // key 数组放进 ref，getItemKey 的引用保持恒定——每 token 换一次引用会让
  // virtualizer 的测量缓存（getMeasurementOptions 依赖 getItemKey）整体失效。
  const keysRef = useRef(messageKeys)
  keysRef.current = messageKeys
  const getItemKey = useCallback((index: number) => keysRef.current[index] ?? index, [])

  // eslint-disable-next-line react-hooks/incompatible-library -- TanStack Virtual 返回的稳定实例不会造成 stale UI
  const rowVirtualizer = useVirtualizer({
    count,
    getScrollElement: () => listRef.current,
    estimateSize: useCallback(() => 120, []),
    overscan: 8,
    getItemKey,
  })

  // 执行跟随的闭包每帧都取最新值；controller 本身只创建一次，引用恒定，
  // 这样流式 token 不会让订阅它的叶子组件反复解绑/绑定。
  const performFollowRef = useRef<(smooth?: boolean) => void>(() => {})
  performFollowRef.current = (smooth = false) => {
    if (!stickRef.current || pausedRef.current) return
    if (virtualize) {
      rowVirtualizer.scrollToIndex(count - 1, { align: 'end' })
      return
    }
    const el = listRef.current
    if (!el) return
    if (smooth) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' })
    else el.scrollTop = el.scrollHeight
  }
  const controllerRef = useRef<FollowController | null>(null)
  if (!controllerRef.current) {
    controllerRef.current = {
      stickRef,
      pausedRef,
      cancel: () => {
        if (followFrameRef.current !== null) {
          window.cancelAnimationFrame(followFrameRef.current)
          followFrameRef.current = null
        }
      },
      schedule: () => {
        // 已有排队的帧就不再追加：token 比 60fps 更密时合并成一帧一次。
        if (followFrameRef.current !== null || pausedRef.current || !stickRef.current) return
        followFrameRef.current = window.requestAnimationFrame(() => {
          followFrameRef.current = null
          performFollowRef.current()
        })
      },
      resume: () => {
        pausedRef.current = false
        stickRef.current = true
        controllerRef.current?.schedule()
      },
      toBottom: () => {
        if (followFrameRef.current !== null) {
          window.cancelAnimationFrame(followFrameRef.current)
          followFrameRef.current = null
        }
        pausedRef.current = false
        stickRef.current = true
        performFollowRef.current(true)
      },
    }
  }
  const controller = controllerRef.current

  useEffect(() => () => controller.cancel(), [controller])

  // 空会话时列表是欢迎页分支（没有 listRef），有消息后才换成真正的滚动容器。
  const hasList = count > 0

  // 用户滚动意图必须在 scroll 事件之前记录：scroll 事件比 wheel/touch 晚一帧，
  // 若等到那时才解锁，上一帧排队的自动跟随已经把视口拉回底部了。
  useEffect(() => {
    const el = listRef.current
    if (!el) return
    const pause = () => {
      if (pausedRef.current) return
      pausedRef.current = true
      stickRef.current = false
      controller.cancel()
      setShowBottom(true)
    }
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY !== 0) pause()
    }
    const onTouchMove = () => pause()
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'ArrowUp' || event.key === 'PageUp' || event.key === 'Home') pause()
    }
    // 拖动滚动条：pointerdown 落在容器自身的右侧窄条区域。
    const onPointerDown = (event: PointerEvent) => {
      if (event.target !== el) return
      const rect = el.getBoundingClientRect()
      if (rect.right - event.clientX <= 20) pause()
    }
    el.addEventListener('wheel', onWheel, { passive: true })
    el.addEventListener('touchmove', onTouchMove, { passive: true })
    el.addEventListener('keydown', onKeyDown)
    el.addEventListener('pointerdown', onPointerDown, { passive: true })
    return () => {
      el.removeEventListener('wheel', onWheel)
      el.removeEventListener('touchmove', onTouchMove)
      el.removeEventListener('keydown', onKeyDown)
      el.removeEventListener('pointerdown', onPointerDown)
    }
  }, [controller, hasList])

  // 输入框变高（拖入文件、展开排队面板、窗口变窄导致卡片换行）会压缩列表高度：
  // 贴底时要重新把最后一条拉到底部。写 scrollTop 同样走统一调度，避免和 rAF 跟随抢同一帧。
  useEffect(() => {
    const el = listRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(() => {
      if (!stickRef.current || pausedRef.current) return
      controller.schedule()
    })
    observer.observe(el)
    return () => observer.disconnect()
  }, [controller, hasList])

  // 会话切换：重置暂停锁并回到最新消息。只依赖 currentId，流式 token 不触发。
  useEffect(() => {
    pausedRef.current = false
    stickRef.current = true
    controller.schedule()
    const el = listRef.current
    if (!el) return
    const frame = window.requestAnimationFrame(() => {
      setShowBottom(el.scrollHeight - el.scrollTop - el.clientHeight > BOTTOM_THRESHOLD)
    })
    return () => window.cancelAnimationFrame(frame)
  }, [currentId, controller, hasList])

  // 对话记录时间线跳转：虚拟化列表走 scrollToIndex，普通列表直接定位 DOM。
  // 一次性消费：跳完立刻 clear，否则发送新消息导致 messageIds 变化时 effect 会重放，
  // 把视图滚回这条旧消息（用户截图里的 bug）。seq 守卫挡住清除生效前的重复触发。
  useEffect(() => {
    if (!jumpTarget || consumedJumpSeq.current === jumpTarget.seq) return
    const index = messageIds.indexOf(jumpTarget.id)
    if (index < 0) return
    consumedJumpSeq.current = jumpTarget.seq
    useUiStore.getState().clearJumpTarget()
    // 跳转期间同样锁住自动跟随，否则生成中的 token 会把落点慢慢顶走。
    pausedRef.current = true
    stickRef.current = false
    controller.cancel()
    setShowBottom(true)
    if (virtualize) {
      rowVirtualizer.scrollToIndex(index, { align: 'start' })
      // 远距离跳转按估算高度定位，落点会随真实测量更新而漂移：稍后再校正一次。
      window.setTimeout(() => rowVirtualizer.scrollToIndex(index, { align: 'start' }), 140)
    } else {
      // 延后一帧：确保点击引发的重渲染先提交、布局稳定后再滚。
      // 用几何偏移直接 scrollTo，不用 scrollIntoView——后者在 WebKit 里
      // 会和祖先容器的滚动锚定互相干扰，出现「第一下没反应」的抖动。
      window.requestAnimationFrame(() => {
        const el = listRef.current
        const node = el?.querySelector<HTMLElement>(`[data-message-id="${jumpTarget.id}"]`)
        if (!el || !node) return
        const delta = node.getBoundingClientRect().top - el.getBoundingClientRect().top
        el.scrollTo({ top: Math.max(0, el.scrollTop + delta - 16), behavior: 'smooth' })
        node.classList.add('msg--jump')
        window.setTimeout(() => node.classList.remove('msg--jump'), 1600)
      })
    }
  }, [jumpTarget, messageIds, virtualize, rowVirtualizer, controller])

  // 全列表唯一一次滚动测量：同时驱动贴底状态与按钮显隐。之前按钮自带监听，
  // 每个 token 的自动滚动都会触发两次 scrollHeight 读取（强制同步布局）。
  const onScroll = useCallback(() => {
    const el = listRef.current
    if (!el) return
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight
    if (pausedRef.current) {
      // 用户主动离开底部后，只有真正滚到底才恢复跟随；80px 的宽松阈值会让
      // 稍微上滑也被判成「贴底」，表现为自动滚动一直在把内容往下拽。
      const atBottom = distance <= 2
      pausedRef.current = !atBottom
      stickRef.current = atBottom
    } else {
      stickRef.current = distance < BOTTOM_THRESHOLD
    }
    const away = distance > BOTTOM_THRESHOLD
    setShowBottom((prev) => (prev === away ? prev : away))
  }, [])

  // 贴底跟随放到独立叶子组件：它按长度指纹重渲染，父列表对 token 零响应。
  // 气泡高度变化交给 measureElement 的 ResizeObserver 自动重测（只重测那一条）。

  // 上下文压缩摘要卡：完整历史仍在下方，这里只说明「模型实际看到的是什么」。
  // 抽成自包含组件：自带关闭按钮 + 30 秒自动退场（见 SummaryNotice）。
  const summaryCard = <SummaryNotice />

  if (count === 0) {
    return (
      <div className="message-list message-list--welcome">
        <WelcomeView onPick={onPick} />
      </div>
    )
  }

  const bubble = (index: number) => (
    <MessageBubble
      key={messageKeys[index]}
      messageId={messageIds[index]}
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
  const scrollSignal = <StreamScrollSignal controller={controller} />
  const scrollButton = (
    <ScrollToBottomButton visible={showBottom} onClick={() => { controller.toBottom(); setShowBottom(false) }} />
  )

  if (virtualize) {
    return (
      <>
        {summaryCard}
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
                  {bubble(row.index)}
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
      <div className="message-list-frame">
        <div className="message-list" ref={listRef} onScroll={onScroll}>
          {messageIds.map((_, index) => bubble(index))}
        </div>
        {scrollButton}
      </div>
      {scrollSignal}
    </>
  )
}
