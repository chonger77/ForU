import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode, type RefObject } from 'react'
import { createPortal } from 'react-dom'
import { cn } from '../../lib/utils'
import { pushEscHandler } from '../../stores/ui'
import { BaseButton } from "./BaseButton"

/**
 * 浮层菜单：贴着触发器展开的轻量下拉。
 *
 * 用 portal 渲染到 body：输入框在滚动容器里，绝对定位的菜单会被裁掉，
 * 靠近窗口边缘时也点不到后半段。菜单本体用 fixed 定位 + 视口内收边。
 */
export function Popover({
  open,
  onClose,
  anchorRef,
  at,
  children,
  align = 'start',
  width,
  className,
}: {
  open: boolean
  onClose: () => void
  /** 触发元素：菜单贴着它的下沿（或上沿）展开。用 ref 传入，避免在渲染期读 ref。 */
  anchorRef?: RefObject<HTMLElement | null>
  /** 右键菜单：在鼠标位置弹出。给了它就忽略 anchorRef。 */
  at?: { x: number; y: number }
  children: ReactNode
  align?: 'start' | 'end'
  width?: number
  className?: string
}) {
  const menuRef = useRef<HTMLDivElement>(null)
  const [style, setStyle] = useState<CSSProperties | null>(null)

  useLayoutEffect(() => {
    if (!open) return
    const update = () => {
      const margin = 10
      const w = width ?? 240
      if (at) {
        // 右键位置：先贴着光标往下摆，放不下时下一帧再上移（菜单高度要量过才知道）。
        const left = Math.min(Math.max(at.x, margin), Math.max(margin, window.innerWidth - w - margin))
        const maxHeight = Math.max(180, window.innerHeight - at.y - margin)
        setStyle({ top: at.y, left, width: w, maxHeight })
        return
      }
      const anchor = anchorRef?.current
      if (!anchor) return
      const rect = anchor.getBoundingClientRect()
      const raw = align === 'end' ? rect.right - w : rect.left
      const left = Math.min(Math.max(raw, margin), Math.max(margin, window.innerWidth - w - margin))
      const below = window.innerHeight - rect.bottom - margin
      const above = rect.top - margin
      // 下方放不下时改到上方展开；两个方向都不够就压缩高度。
      const openUp = below < 240 && above > below
      const maxHeight = Math.max(180, Math.min(420, openUp ? above : below))
      // 向上展开时用 bottom 贴住触发器：若用 top + 固定高度，
      // 内容不足 maxHeight 就会在触发器上方留出一段空白。
      setStyle(
        openUp
          ? { bottom: Math.max(margin, window.innerHeight - rect.top + 6), left, width: w, maxHeight }
          : { top: rect.bottom + 6, left, width: w, maxHeight },
      )
    }
    update()
    window.addEventListener('resize', update)
    window.addEventListener('scroll', update, true)
    return () => {
      window.removeEventListener('resize', update)
      window.removeEventListener('scroll', update, true)
    }
  }, [open, anchorRef, align, width, at])

  // 右键菜单贴着光标往下弹时若顶出屏幕，就整体上移。
  useEffect(() => {
    if (!open || !at) return
    const raf = requestAnimationFrame(() => {
      const el = menuRef.current
      if (!el) return
      const margin = 10
      const overflow = el.getBoundingClientRect().bottom - (window.innerHeight - margin)
      if (overflow > 0) {
        setStyle((prev) => {
          if (!prev) return prev
          const top = typeof prev.top === 'number' ? prev.top : 0
          return { ...prev, top: Math.max(margin, top - overflow - 4) }
        })
      }
    })
    return () => cancelAnimationFrame(raf)
  }, [open, at])

  // 菜单内的可聚焦项（button / input / select），用于方向键导航与首项聚焦。
  const focusableItems = () =>
    Array.from(
      menuRef.current?.querySelectorAll<HTMLElement>('button:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])') ?? [],
    )

  // onClose 常由父组件内联传入：用 ref 稳定引用，避免父组件重渲染就重绑
  // 监听器并把焦点反复抢回菜单首项。
  const onCloseRef = useRef(onClose)
  onCloseRef.current = onClose

  useEffect(() => {
    if (!open) return
    const onDown = (event: MouseEvent) => {
      const target = event.target as Node
      if (menuRef.current?.contains(target)) return
      if (anchorRef?.current?.contains(target)) return
      onCloseRef.current()
    }
    // 打开时聚焦首项，让键盘用户无需 Tab 穿过整页即可操作。
    const focusTimer = window.setTimeout(() => focusableItems()[0]?.focus(), 0)
    // Esc 只关菜单，不让全局 Esc（停止生成）被连带触发；方向键在菜单内移动焦点。
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp' && event.key !== 'Home' && event.key !== 'End') return
      const items = focusableItems()
      if (items.length === 0) return
      event.preventDefault()
      const index = items.indexOf(document.activeElement as HTMLElement)
      const next =
        event.key === 'Home' ? 0
        : event.key === 'End' ? items.length - 1
        : event.key === 'ArrowDown' ? (index + 1) % items.length
        : (index - 1 + items.length) % items.length
      items[next]?.focus()
    }
    // Esc 统一交由 ui store 的 Esc 栈按打开顺序派发；这里只处理方向键。
    const popEsc = pushEscHandler(() => { onCloseRef.current(); return true })
    window.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey, true)
    return () => {
      window.clearTimeout(focusTimer)
      popEsc()
      window.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKey, true)
    }
  }, [open, anchorRef])

  // 关闭时把焦点还给触发器，避免焦点丢失到 body（只在 open→closed 跳变时）。
  const prevOpenRef = useRef(false)
  useEffect(() => {
    if (prevOpenRef.current && !open) anchorRef?.current?.focus()
    prevOpenRef.current = open
  }, [open, anchorRef])

  if (!open) return null

  return createPortal(
    <>
      <div className="popover__scrim" onClick={onClose} aria-hidden />
      <div
        ref={menuRef}
        className={cn('popover', className)}
        style={style ?? { visibility: 'hidden' }}
        role="menu"
      >
        {children}
      </div>
    </>,
    document.body,
  )
}

/** 菜单项：图标 + 文字 + 说明。 */
export function MenuItem({
  icon,
  label,
  hint,
  active,
  danger,
  sub,
  stacked,
  trailing,
  onClick,
}: {
  icon?: ReactNode
  label: string
  hint?: string
  active?: boolean
  /** 危险操作（删除）：文字标红，与普通项区分。 */
  danger?: boolean
  /** 有二级内容：右侧补一个箭头。 */
  sub?: boolean
  /** hint 是长说明时叠成两行，避免被单行省略号截断。 */
  stacked?: boolean
  /** 右侧固定内容（如选中勾选），与左侧 icon 解耦，两者可同时出现。 */
  trailing?: ReactNode
  onClick: () => void
}) {
  return (
    <BaseButton
      type="button"
      role="menuitem"
      className={cn(
        'popover__item',
        active && 'popover__item--active',
        danger && 'popover__item--danger',
        stacked && 'popover__item--stacked',
      )}
      onClick={onClick}
    >
      {icon ? <span className="popover__item-icon">{icon}</span> : null}
      <span className="popover__item-label">{label}</span>
      {hint ? <span className="popover__item-hint">{hint}</span> : null}
      {sub ? <span className="popover__item-sub" aria-hidden>›</span> : null}
      {trailing ? <span className="popover__item-trailing">{trailing}</span> : null}
    </BaseButton>
  )
}

/** 菜单分隔线。 */
export function MenuSeparator() {
  return <div className="popover__sep" role="separator" />
}

/** 菜单小标题。 */
export function MenuLabel({ children }: { children: ReactNode }) {
  return <div className="popover__label">{children}</div>
}
