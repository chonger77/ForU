import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { highlight, searchMessages } from '../../lib/messageSearch'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ArrowDownIcon, XIcon } from '../ui/icons'
import type { MessageRecord } from '../../lib/types'
import { BaseButton } from "../ui/BaseButton"

/** 面板关闭时订阅用的稳定空数组：引用恒定 → 关闭状态下不触发任何重渲染。 */
const NO_MESSAGES: MessageRecord[] = []

/**
 * 会话内消息搜索：在当前会话的正文与思考内容里定位，命中后复用时间线的
 * jumpTarget 机制滚动到对应消息并闪烁高亮。与侧栏的「搜索会话」互补。
 */
export function MessageSearchPanel() {
  const open = useUiStore((s) => s.messageSearchOpen)
  const setOpen = useUiStore((s) => s.setMessageSearchOpen)
  const focusTick = useUiStore((s) => s.messageSearchFocusTick)
  const requestJump = useUiStore((s) => s.requestJump)
  const requestThinkingSearch = useUiStore((s) => s.requestThinkingSearch)
  const clearThinkingSearch = useUiStore((s) => s.clearThinkingSearch)
  // 只订阅 store 里的原始数组引用（稳定），字段投影放到 useMemo 里做。
  // 不能在这里用 useShallow + map 生成新对象数组：浅比较只比元素引用，
  // 每次 getSnapshot 都是全新对象，React 19 会判定快照一直在变而无限重渲染
  // （Maximum update depth exceeded，空数组时不触发，第一条消息到来时引爆）。
  //
  // 面板关闭时订阅一个稳定的空数组：否则关闭状态下每次 store 通知（流式期间
  // 每 32ms 一次）都会让这个组件重渲染并重算一遍投影，纯属白费。
  const rawMessages = useChatStore((s) => (open ? s.messages : NO_MESSAGES))
  const currentId = useChatStore((s) => s.currentId)

  const [query, setQuery] = useState('')
  const [active, setActive] = useState(0)
  const inputRef = useRef<HTMLInputElement>(null)

  const trimmed = query.trim()
  const messages = useMemo(
    () => rawMessages.map((m) => ({
      id: m.id,
      role: m.role,
      content: m.content ?? '',
      thinking: m.thinking ?? '',
    })),
    [rawMessages],
  )
  const hits = useMemo(() => searchMessages(messages, query), [messages, query])
  // 关键词或会话变化可能让 active 越界；派生一个始终有效的值，无需 effect 兜底。
  const safeActive = hits.length === 0 ? 0 : Math.min(active, hits.length - 1)

  // 打开或收到聚焦tick时聚焦并全选，方便直接输入新词。
  useEffect(() => {
    if (!open) return
    const frame = window.requestAnimationFrame(() => {
      inputRef.current?.focus()
      inputRef.current?.select()
    })
    return () => window.cancelAnimationFrame(frame)
  }, [open, focusTick])

  const goTo = useCallback((hitIndex: number) => {
    const hit = hits[hitIndex]
    if (!hit) return
    setActive(hitIndex)
    requestJump(hit.id)
    if (hit.source === 'thinking') requestThinkingSearch(hit.id, trimmed)
    else clearThinkingSearch()
  }, [hits, requestJump, requestThinkingSearch, clearThinkingSearch, trimmed])

  const move = useCallback((delta: number) => {
    if (hits.length === 0) return
    // 取模实现首尾循环：最后一条按「下一条」回到第一条。
    const next = (safeActive + delta + hits.length) % hits.length
    goTo(next)
  }, [safeActive, hits.length, goTo])

  // 统一关闭入口：清空关键词与选中项，下次打开从干净状态开始。
  const close = useCallback(() => {
    setQuery('')
    setActive(0)
    clearThinkingSearch()
    setOpen(false)
  }, [setOpen, clearThinkingSearch])

  const onQueryChange = (value: string) => {
    setQuery(value)
    // 新关键词从头开始浏览；不放进 effect，避免同步 setState 的级联渲染。
    setActive(0)
  }

  const onKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'Enter') {
      event.preventDefault()
      move(event.shiftKey ? -1 : 1)
    } else if (event.key === 'Escape') {
      event.preventDefault()
      // 阻止冒泡：否则 App.tsx 的全局 Esc 会把本次按键当成「停止生成」。
      event.stopPropagation()
      close()
    }
  }

  if (!open) return null

  return (
    <div className="msg-search" role="dialog" aria-label="在对话中查找">
      <div className="msg-search__bar">
        <input
          ref={inputRef}
          className="msg-search__input"
          value={query}
          onChange={(e) => onQueryChange(e.target.value)}
          onKeyDown={onKeyDown}
          placeholder="在当前对话中查找…"
          aria-label="搜索当前对话消息"
        />
        <span className="msg-search__count" aria-live="polite">
          {trimmed ? (hits.length ? `${safeActive + 1} / ${hits.length}` : '无结果') : '输入关键词'}
        </span>
        <BaseButton
          type="button"
          className="msg-search__nav"
          disabled={hits.length === 0}
          title="上一条 (Shift+Enter)"
          aria-label="上一条"
          onClick={() => move(-1)}
        >
          <ArrowDownIcon size={14} style={{ transform: 'rotate(180deg)' }} />
        </BaseButton>
        <BaseButton
          type="button"
          className="msg-search__nav"
          disabled={hits.length === 0}
          title="下一条 (Enter)"
          aria-label="下一条"
          onClick={() => move(1)}
        >
          <ArrowDownIcon size={14} />
        </BaseButton>
        <BaseButton
          type="button"
          className="msg-search__nav msg-search__nav--close"
          title="关闭 (Esc)"
          aria-label="关闭搜索"
          onClick={close}
        >
          <XIcon size={14} />
        </BaseButton>
      </div>
      {trimmed && hits.length > 0 ? (
        <ul className="msg-search__results">
          {hits.map((hit, i) => {
            const parts = highlight(hit.snippet, trimmed)
            return (
              <li key={hit.id}>
                <BaseButton
                  type="button"
                  className={`msg-search__result${i === safeActive ? ' msg-search__result--active' : ''}`}
                  onClick={() => goTo(i)}
                >
                  <span className="msg-search__role">
                    {hit.role === 'user' ? '我' : 'AI'}{hit.source === 'thinking' ? '·思考' : ''}
                  </span>
                  <span className="msg-search__snippet">
                    {parts ? <>{parts[0]}<mark>{parts[1]}</mark>{parts[2]}</> : hit.snippet}
                  </span>
                </BaseButton>
              </li>
            )
          })}
        </ul>
      ) : null}
      {!currentId ? (
        <div className="msg-search__empty">当前没有打开的对话</div>
      ) : trimmed && hits.length === 0 ? (
        <div className="msg-search__empty">当前对话里没有包含「{trimmed}」的消息，试试更短的关键词</div>
      ) : null}
    </div>
  )
}
