import { useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { CSSProperties } from 'react'
import { useShallow } from 'zustand/react/shallow'
import { answeredUserMessages } from '../../lib/timelineTurns'
import { previewText } from '../../lib/utils'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { BaseButton } from "../ui/BaseButton"

/**
 * 对话记录时间线。
 * 收起时只保留轻量触达区域，悬浮后展示可跳转的问题列表。
 */
export function ConversationTimeline() {
  // 时间线只记录「有回复」的用户问题：取消/失败的提问没有可跳转的内容，
  // 留在刻度里只会变成一串点过去空空如也的悬空项。筛选返回原消息引用，
  // 流式 token 不会改变已回复集合，useShallow 据此跳过重渲染。
  const userMessages = useChatStore(
    useShallow((s) => answeredUserMessages(s.messages)),
  )
  const currentId = useChatStore((s) => s.currentId)
  const requestJump = useUiStore((s) => s.requestJump)

  const [open, setOpen] = useState(false)
  const [activeId, setActiveId] = useState<string | null>(null)
  const measureRef = useRef<HTMLDivElement>(null)
  // 卡片宽度由内容决定：短问题窄、长问题宽，上限 320px；用 px 变量驱动动画。
  const [panelWidth, setPanelWidth] = useState(160)

  // 时间线只记录用户问题；助手回复不占据列表项，数量直接减半。
  const turns = useMemo(
    () => userMessages
      .map((m, index) => ({
        id: m.id,
        index,
        label: previewText(m.content) || '（图片）',
      })),
    [userMessages],
  )

  // 消息成百时刻度自动加密，避免时间线被拉得过长。
  const dense = turns.length > 60
  const turnCount = turns.length

  // 量出最长一行所需宽度，限制在 [140, 320]px，避免短问题撑出空旷卡片。
  // 依赖「刻度数量」而不是 turns 数组：标签文字变化时测量层宽度会变，
  // ResizeObserver 自己会触发重测，无需重建观察者（旧实现每个 token 重建一次）。
  useLayoutEffect(() => {
    const el = measureRef.current
    if (!el || turnCount === 0) return
    const measure = () => {
      // 隐藏测量层按内容自然宽度排布，不受卡片宽度影响。
      const needed = el.scrollWidth + 46
      const clamped = Math.max(140, Math.min(320, Math.ceil(needed)))
      setPanelWidth(clamped)
    }
    measure()
    const ro = new ResizeObserver(measure)
    ro.observe(el)
    return () => ro.disconnect()
  }, [turnCount])

  // 只有两三个问题时，时间线收起态就是右侧两三条孤立短线，看起来像渲染残留，
  // 而且此时滚动本身就能看到全部内容，导航价值为零。少于 3 条直接不渲染。
  if (turns.length < 3) return null

  return (
    <aside
      className={`ctimeline${open ? ' ctimeline--open' : ''}${dense ? ' ctimeline--dense' : ''}`}
      aria-label="对话记录"
    >
      {/* 隐藏测量层：让每行按内容自然宽度排布，用于计算卡片宽度 */}
      <div className="ctimeline__measure" ref={measureRef} aria-hidden="true">
        {turns.map((turn) => <span key={turn.id}>{turn.label}</span>)}
      </div>
      <div
        className="ctimeline__panel"
        style={{ '--ctimeline-width': `${panelWidth}px` } as CSSProperties}
        onMouseLeave={() => { setOpen(false); setActiveId(null) }}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
            setOpen(false)
            setActiveId(null)
          }
        }}
      >
        {/* 收起态把手：每条用户消息一条横线，竖排均匀铺开，末条深色代表最新。
            只在刻度线把手上触发悬浮展开，避免整条右边缘误触；点击 / 聚焦同样可展开。
            面板是它的父节点，鼠标移入展开后的列表（子节点）不会触发 panel 的 mouseleave。 */}
        <BaseButton
          type="button"
          className="ctimeline__handle"
          aria-label="展开对话记录"
          aria-expanded={open}
          onMouseEnter={() => setOpen(true)}
          onClick={() => setOpen(true)}
          onFocus={() => setOpen(true)}
        >
          {turns.slice(-40).map((turn) => (
            <span
              key={turn.id}
              className={`ctimeline__handle-line${turn.id === turns[turns.length - 1]?.id ? ' ctimeline__handle-line--last' : ''}`}
            />
          ))}
        </BaseButton>
        <div className="ctimeline__list" key={currentId ?? 'none'}>
          {turns.map((turn, i) => (
            <BaseButton
              key={turn.id}
              type="button"
              style={{ '--i': i } as CSSProperties}
              className={`ctimeline__item${activeId === turn.id ? ' ctimeline__item--active' : ''}`}
              onMouseEnter={() => setActiveId(turn.id)}
              onClick={() => requestJump(turn.id)}
              aria-label={`跳转到：${turn.label}`}
            >
              <span className="ctimeline__item-label">{turn.label}</span>
              <span className="ctimeline__item-tick" />
            </BaseButton>
          ))}
        </div>
      </div>
    </aside>
  )
}
