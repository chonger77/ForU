import { motion } from 'motion/react'
import { useId, useRef } from 'react'
import { cn } from '../../lib/utils'
import { AnimatedBadge } from '../../motion'
import { springTab } from '../../motion/presets'
import { BaseButton } from "./BaseButton"

export type SegmentedBadgeTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger'
export type SegmentedVariant = 'default' | 'subtle'
export type SegmentedSize = 'sm' | 'md'

export interface SegmentedTabItem<K extends string = string> {
  key: K
  label: string
  /** 数量统计；仅当 > 0 时以紧凑徽标显示，0 不占位。 */
  count?: number | null
  badgeTone?: SegmentedBadgeTone
  disabled?: boolean
}

/**
 * 全站统一的分段胶囊切换器（Segmented Control）。
 *
 * 取代旧的下划线 Tab：暗色槽底 + 极细描边 + 浮起的选中面 + 弹性滑动指示块。
 * 标签默认不带图标，数字用紧凑圆角徽标包裹，避免「文字 + 空格 + 数字」的松散排布。
 *
 * 滑动实现：选中项内渲染一枚共享 layoutId 的 motion 滑块，切换时由 Motion 用
 * FLIP 做带一次微弱过冲的弹性位移；layoutId 用 useId 生成，因此同一页面并存多个
 * SegmentedTabs（模型库有 4 个）时滑块互不串台。各项宽度不等、窗口缩放、横向滚动
 * 时均由 Motion 自动重测，无需手动测量 offsetWidth。
 *
 * 用法：
 *   <SegmentedTabs items={[...]} value={tab} onChange={setTab} ariaLabel="模型来源" />
 */
export function SegmentedTabs<K extends string = string>({
  items,
  value,
  onChange,
  variant = 'default',
  size = 'md',
  className,
  ariaLabel,
}: {
  items: SegmentedTabItem<K>[]
  value: K
  onChange: (key: K) => void
  variant?: SegmentedVariant
  size?: SegmentedSize
  className?: string
  ariaLabel?: string
}) {
  // 每个实例唯一的滑块标识，避免多 Tab 组件之间共享元素串台。
  const layoutId = `seg-thumb-${useId().replace(/[^\w-]/g, '')}`
  const containerRef = useRef<HTMLDivElement>(null)

  // roving tabindex：方向键在 tab 间移动焦点并选中（WAI-ARIA tablist 模式）。
  const onKeyDown = (event: React.KeyboardEvent) => {
    if (event.key !== 'ArrowRight' && event.key !== 'ArrowLeft' && event.key !== 'Home' && event.key !== 'End') return
    const enabled = items.filter((item) => !item.disabled)
    if (enabled.length === 0) return
    event.preventDefault()
    const current = enabled.findIndex((item) => item.key === value)
    const next =
      event.key === 'Home' ? 0
      : event.key === 'End' ? enabled.length - 1
      : event.key === 'ArrowRight' ? (current + 1) % enabled.length
      : (current - 1 + enabled.length) % enabled.length
    const target = enabled[next]
    onChange(target.key)
    containerRef.current
      ?.querySelector<HTMLButtonElement>(`[data-seg-key="${target.key}"]`)
      ?.focus()
  }

  return (
    <div
      ref={containerRef}
      className={cn('seg-tabs', `seg-tabs--${variant}`, `seg-tabs--${size}`, className)}
      role="tablist"
      aria-label={ariaLabel}
      onKeyDown={onKeyDown}
    >
      {items.map((item) => {
        const active = item.key === value
        return (
          <BaseButton
            key={item.key}
            type="button"
            role="tab"
            aria-selected={active}
            tabIndex={active ? 0 : -1}
            data-seg-key={item.key}
            className={cn('seg-tabs__item', active && 'seg-tabs__item--active')}
            disabled={item.disabled}
            onClick={() => onChange(item.key)}
          >
            {active ? (
              <motion.span
                layoutId={layoutId}
                className="seg-tabs__thumb"
                transition={springTab}
                aria-hidden="true"
              />
            ) : null}
            <span className="seg-tabs__label">{item.label}</span>
            {item.count != null && item.count > 0 ? (
              <AnimatedBadge
                value={item.count}
                className={cn('seg-tabs__badge', item.badgeTone && `seg-tabs__badge--${item.badgeTone}`)}
              />
            ) : null}
          </BaseButton>
        )
      })}
    </div>
  )
}
