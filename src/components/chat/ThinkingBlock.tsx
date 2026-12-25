import { useState } from 'react'
import type { ReactNode } from 'react'
import { highlight } from '../../lib/messageSearch'
import { ChevronDownIcon, ChevronRightIcon, CopyIcon, CheckIcon, SparklesIcon } from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

/** 把思考正文中的搜索关键词高亮，大小写不敏感。 */
function renderHighlighted(text: string, query?: string): ReactNode {
  if (!query) return text
  const parts = highlight(text, query)
  if (!parts) return text
  return <>{parts[0]}<mark className="thinking-block__mark">{parts[1]}</mark>{parts[2]}</>
}

/**
 * 思考过程：默认折叠的独立区块，与正式回答视觉分离。
 * 生成中自动展开以展示运行状态；生成结束后用户可自主展开回看。
 */
export function ThinkingBlock({
  text,
  active,
  durationMs,
  onSkip,
  forceExpand = false,
  highlightQuery,
  children,
}: {
  text: string
  active?: boolean
  /** 思考阶段耗时（毫秒）；有值时在标题右侧展示「用时 X.Xs」。 */
  durationMs?: number | null
  /** 思考中跳过：停止本轮，关闭思考后重发同一条消息。 */
  onSkip?: () => void
  /** 会话内搜索命中思考内容时强制展开。 */
  forceExpand?: boolean
  /** 会话内搜索关键词，在思考正文里高亮。 */
  highlightQuery?: string
  children?: ReactNode
}) {
  const [open, setOpen] = useState(false)
  /** 流式期间默认展开，但用户手动收起后必须尊重其选择。 */
  const [manualCollapsed, setManualCollapsed] = useState(false)
  const [copied, setCopied] = useState(false)
  const expanded = forceExpand || (!manualCollapsed && (open || !!active))

  const durationLabel = durationMs != null && durationMs > 0
    ? `用时 ${formatThinkingDuration(durationMs)}`
    : null

  const copyThinking = async (event: React.MouseEvent) => {
    // 阻止冒泡：避免点击复制按钮同时触发展开/折叠。
    event.stopPropagation()
    if (!text) return
    try {
      await navigator.clipboard.writeText(text)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    } catch {
      setCopied(false)
    }
  }

  return (
    <div className={`thinking-block${active ? ' thinking-block--active' : ''}`}>
      {/* 跳过入口与标题同一行：不再单独占一行，避免标题与思考内容之间空出一整条。 */}
      <div className="thinking-block__head">
        <BaseButton
          type="button"
          className="thinking-block__toggle"
          onClick={() => {
            if (expanded && active) setManualCollapsed(true)
            else {
              setManualCollapsed(false)
              setOpen((value) => !value)
            }
          }}
          aria-expanded={expanded}
        >
          {expanded ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
          <SparklesIcon size={12} />
          <span>{active ? '正在思考…' : '思考过程'}</span>
          {active ? <span className="thinking-block__pulse" aria-hidden /> : null}
          {durationLabel ? <span className="thinking-block__duration">{durationLabel}</span> : null}
          {!active ? <span className="thinking-block__len">{text.length} 字</span> : null}
        </BaseButton>
        {!active ? (
          <BaseButton
            type="button"
            className="thinking-block__copy"
            title="复制思考过程"
            aria-label="复制思考过程"
            onClick={(event) => void copyThinking(event)}
          >
            {copied ? <CheckIcon size={12} /> : <CopyIcon size={12} />}
          </BaseButton>
        ) : null}
        {active && onSkip ? (
          <BaseButton
            type="button"
            className="thinking-block__skip"
            title="停止本轮思考，关闭思考后重新生成"
            onClick={(event) => { event.stopPropagation(); onSkip() }}
          >
            跳过思考，直接回答
          </BaseButton>
        ) : null}
      </div>
      {expanded ? <div className="thinking-block__body">{renderHighlighted(text, highlightQuery)}</div> : null}
      {children}
    </div>
  )
}

/** 思考耗时格式：<1s 显示毫秒，否则显示秒（保留一位小数）。 */
function formatThinkingDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`
  return `${(ms / 1000).toFixed(1)}s`
}
