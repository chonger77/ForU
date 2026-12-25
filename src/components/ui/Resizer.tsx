import { useRef, useState } from 'react'
import { cn } from '../../lib/utils'

const KEY_STEP = 16
const KEY_STEP_LARGE = 48

interface ResizerProps {
  label: string
  value: number
  min: number
  max: number
  /** 分隔条位于被调宽面板的右侧（侧栏）还是左侧（检查器）。 */
  side: 'left' | 'right'
  onResize: (width: number) => void
  onReset: () => void
  onDragChange?: (dragging: boolean) => void
  className?: string
}

/**
 * 垂直面板分隔条：支持指针拖拽、方向键微调、双击复位。
 * 用 role="separator" 暴露当前宽度与范围，键盘用户与读屏均可操作。
 */
export function Resizer({
  label,
  value,
  min,
  max,
  side,
  onResize,
  onReset,
  onDragChange,
  className,
}: ResizerProps) {
  const [dragging, setDragging] = useState(false)
  const dragRef = useRef<{ startX: number; startWidth: number } | null>(null)

  const clamp = (next: number) => Math.round(Math.max(min, Math.min(max, next)))

  const onPointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return
    event.preventDefault()
    event.currentTarget.setPointerCapture(event.pointerId)
    dragRef.current = { startX: event.clientX, startWidth: value }
    setDragging(true)
    onDragChange?.(true)
  }

  const onPointerMove = (event: React.PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current
    if (!drag) return
    const sign = side === 'left' ? 1 : -1
    onResize(clamp(drag.startWidth + (event.clientX - drag.startX) * sign))
  }

  const endDrag = (event: React.PointerEvent<HTMLDivElement>) => {
    if (!dragRef.current) return
    dragRef.current = null
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId)
    }
    setDragging(false)
    onDragChange?.(false)
  }

  const onKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    const step = event.shiftKey ? KEY_STEP_LARGE : KEY_STEP
    // 分隔条在面板右侧时向右加宽，在面板左侧时向左加宽。
    const sign = side === 'left' ? 1 : -1
    if (event.key === 'ArrowRight') {
      event.preventDefault()
      onResize(clamp(value + sign * step))
    } else if (event.key === 'ArrowLeft') {
      event.preventDefault()
      onResize(clamp(value - sign * step))
    } else if (event.key === 'Home') {
      event.preventDefault()
      onResize(min)
    } else if (event.key === 'End') {
      event.preventDefault()
      onResize(max)
    } else if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault()
      onReset()
    }
  }

  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuenow={Math.round(value)}
      aria-valuemin={min}
      aria-valuemax={max}
      tabIndex={0}
      title={`${label}（拖拽调整，双击复位）`}
      data-side={side}
      className={cn('panel-resizer', dragging && 'panel-resizer--dragging', className)}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onKeyDown={onKeyDown}
      onDoubleClick={onReset}
    >
      <span className="panel-resizer__grip" aria-hidden="true" />
    </div>
  )
}
