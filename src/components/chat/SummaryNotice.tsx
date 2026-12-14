import { useEffect, useRef, useState } from 'react'
import { useChatStore } from '../../stores/chat'
import { BrainIcon, ChevronDownIcon, XIcon } from '../ui/icons'
import { Markdown } from './Markdown'

/**
 * 上下文压缩摘要横幅。
 *
 * 设计原则：它是一条「一次性告知」，不是常驻通知——看完就该退场。
 *   · 手动关闭：右侧 ×；本次会话记住，切回不再冒出来。
 *   · 自动退场：停留 30 秒后淡出消失，无需用户操作。
 *   · 展开：点标题看模型实际收到的摘要全文（完整原文仍在下方列表）。
 * sessionStorage 按摘要指纹记忆关闭态：摘要内容更新（再次压缩）会重新提示一次。
 *
 * 结构用受控展开而不是 <details>：原生 summary 的三角标记与自定义布局叠加后
 * 容易出现「标题挤成竖排、正文飘到右边」的问题。
 */
const STORAGE_PREFIX = 'foru-summary-notice-dismissed:'
const AUTO_DISMISS_MS = 30_000

export function SummaryNotice() {
  const summary = useChatStore((s) => s.summary)
  const currentId = useChatStore((s) => s.currentId)
  const [leaving, setLeaving] = useState(false)
  const [open, setOpen] = useState(false)

  // 摘要指纹：同一摘要只提示一次；压缩出新版摘要时重新提示。
  const fingerprint = summary ? `${currentId ?? 'none'}:${summary.updatedAt}` : ''
  const storageKey = summary ? `${STORAGE_PREFIX}${fingerprint}` : ''

  const dismissedAtMount = (() => {
    if (!storageKey) return true
    try {
      return window.sessionStorage.getItem(storageKey) === '1'
    } catch {
      return false
    }
  })()
  const [visible, setVisible] = useState(!dismissedAtMount)

  const dismiss = () => {
    setLeaving(true)
    try {
      if (storageKey) window.sessionStorage.setItem(storageKey, '1')
    } catch {
      /* 隐私模式下 sessionStorage 不可用：本次挂载内仍然有效 */
    }
    window.setTimeout(() => setVisible(false), 220)
  }

  // 摘要切换（换会话 / 重新压缩）时重置内部状态。
  const prevKey = useRef(storageKey)
  useEffect(() => {
    if (prevKey.current === storageKey) return
    prevKey.current = storageKey
    let already = false
    try {
      already = !!storageKey && window.sessionStorage.getItem(storageKey) === '1'
    } catch {
      // 存储不可用时按未关闭处理，横幅仍会展示
    }
    setVisible(!already && !!summary)
    setLeaving(false)
    setOpen(false)
  }, [storageKey, summary])

  // 自动退场：30 秒后走同一条淡出逻辑，和手动关闭完全一致。
  useEffect(() => {
    if (!visible || leaving) return
    const timer = window.setTimeout(dismiss, AUTO_DISMISS_MS)
    return () => window.clearTimeout(timer)
    // dismiss 仅依赖渲染期稳定的 storageKey；用 ref 固化以免定时器被反复重建。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [visible, leaving, storageKey])

  if (!summary || !visible) return null

  return (
    <div className={`memnote${open ? ' memnote--open' : ''}${leaving ? ' memnote--leaving' : ''}`}>
      <div className="memnote__head">
        <button
          type="button"
          className="memnote__toggle"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
        >
          <span className="memnote__mark" aria-hidden><BrainIcon size={13} /></span>
          <span className="memnote__title">记忆摘要</span>
          <span className="memnote__meta">已凝练 {summary.compressedCount} 条早期对话</span>
          <ChevronDownIcon size={13} className="memnote__chevron" aria-hidden />
        </button>
        <button
          type="button"
          className="memnote__close"
          aria-label="关闭此提示"
          title="关闭此提示"
          onClick={dismiss}
        >
          <XIcon size={13} />
        </button>
      </div>
      {open ? (
        <>
          <div className="memnote__body">
            <Markdown content={summary.summary} />
          </div>
          <div className="memnote__foot">更早的内容仍随每轮对话提供给模型，完整原文永久保留</div>
        </>
      ) : null}
    </div>
  )
}
