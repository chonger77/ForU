import { motion, type HTMLMotionProps } from 'motion/react'
import type { ReactNode } from 'react'
import { cn } from '../../lib/utils'
import { pressMotion, springPress } from '../../motion/presets'

type Variant = 'primary' | 'ghost' | 'outline' | 'danger' | 'subtle'
type Size = 'sm' | 'md' | 'icon'

interface ButtonProps extends Omit<HTMLMotionProps<'button'>, 'children'> {
  variant?: Variant
  size?: Size
  loading?: boolean
  /** 加载时替换按钮文案；不传则保留原文案，只显示 spinner。 */
  loadingLabel?: string
  children?: ReactNode
}

export function Button({
  variant = 'ghost',
  size = 'md',
  loading = false,
  loadingLabel,
  className,
  children,
  disabled,
  ...rest
}: ButtonProps) {
  const inactive = disabled || loading
  return (
    <motion.button
      {...rest}
      disabled={inactive}
      aria-busy={loading || undefined}
      className={cn('btn', `btn--${variant}`, `btn--${size}`, className)}
      transition={springPress}
      whileHover={inactive ? undefined : pressMotion.button.whileHover}
      whileTap={inactive ? undefined : pressMotion.button.whileTap}
    >
      {loading ? <Spinner size={14} /> : null}
      {loading && loadingLabel ? loadingLabel : children}
    </motion.button>
  )
}

interface IconButtonProps extends Omit<HTMLMotionProps<'button'>, 'children'> {
  children?: ReactNode
  label: string
  active?: boolean
  /** 极少数需要原生提示的场景显式开启；默认关闭以避免悬浮色块。 */
  showTitle?: boolean
}

export function IconButton({ label, active, className, children, showTitle, disabled, ...rest }: IconButtonProps) {
  return (
    <motion.button
      {...rest}
      disabled={disabled}
      aria-label={label}
      title={showTitle ? label : undefined}
      className={cn('btn btn--ghost btn--icon', active && 'btn--active', className)}
      transition={springPress}
      whileTap={disabled ? undefined : pressMotion.icon.whileTap}
    >
      {children}
    </motion.button>
  )
}

export function Badge({
  children,
  tone = 'neutral',
  className,
  title,
}: {
  children: ReactNode
  tone?: 'neutral' | 'accent' | 'success' | 'warning' | 'danger'
  className?: string
  title?: string
}) {
  return <span className={cn('badge', `badge--${tone}`, className)} title={title}>{children}</span>
}

export function Spinner({ size = 16 }: { size?: number }) {
  return (
    <span
      className="spinner"
      style={{ width: size, height: size }}
      role="status"
      aria-label="加载中"
    />
  )
}

const STATUS_DOT_LABELS = {
  ready: '就绪',
  loading: '加载中',
  error: '异常',
  idle: '空闲',
} as const

export function StatusDot({ state }: { state: 'ready' | 'loading' | 'error' | 'idle' }) {
  const label = STATUS_DOT_LABELS[state]
  return <span className={cn('status-dot', `status-dot--${state}`)} role="img" aria-label={label} title={label} />
}

export function ProgressBar({
  value,
  tone = 'accent',
  label = '进度',
}: {
  value: number
  tone?: 'accent' | 'success' | 'danger' | 'warning'
  label?: string
}) {
  return (
    <div
      className="progress"
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={Math.round(Math.max(0, Math.min(100, value)))}
    >
      <div
        className={cn('progress__bar', `progress__bar--${tone}`)}
        style={{ width: `${Math.max(0, Math.min(100, value))}%` }}
      />
    </div>
  )
}

export function Field({
  id,
  label,
  hint,
  children,
  className,
}: {
  id?: string
  label: string
  hint?: string
  children: ReactNode
  className?: string
}) {
  return (
    <div className={cn('field', className)}>
      <div className="field__head">
        {id ? (
          <label className="field__label" htmlFor={id}>{label}</label>
        ) : (
          <span className="field__label">{label}</span>
        )}
        {hint ? <span className="field__hint">{hint}</span> : null}
      </div>
      {children}
    </div>
  )
}

export function EmptyState({
  icon,
  title,
  description,
  action,
  compact = false,
  className,
}: {
  icon?: ReactNode
  title: string
  description?: string
  action?: ReactNode
  /** 嵌在卡片/面板内的紧凑空态，减少四周留白。 */
  compact?: boolean
  className?: string
}) {
  return (
    <div className={cn('empty-state', compact && 'empty-state--compact', className)}>
      {icon ? <div className="empty-state__icon">{icon}</div> : null}
      <div className="empty-state__title">{title}</div>
      {description ? <div className="empty-state__desc">{description}</div> : null}
      {action ? <div className="empty-state__action">{action}</div> : null}
    </div>
  )
}

/** 加载态共享骨架：与 EmptyState 同构，避免各页手写「加载中…」空块。 */
export function LoadingState({
  label = '加载中…',
  compact = false,
  className,
}: {
  label?: string
  compact?: boolean
  className?: string
}) {
  return (
    <EmptyState
      compact={compact}
      className={cn('empty-state--loading', className)}
      icon={<Spinner size={18} />}
      title={label}
    />
  )
}
