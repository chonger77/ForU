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
  children?: ReactNode
}

export function Button({
  variant = 'ghost',
  size = 'md',
  loading = false,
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
      className={cn('btn', `btn--${variant}`, `btn--${size}`, className)}
      transition={springPress}
      whileHover={inactive ? undefined : pressMotion.button.whileHover}
      whileTap={inactive ? undefined : pressMotion.button.whileTap}
    >
      {loading ? <Spinner size={14} /> : null}
      {children}
    </motion.button>
  )
}

interface IconButtonProps extends Omit<HTMLMotionProps<'button'>, 'children'> {
  children?: ReactNode
  label: string
  active?: boolean
  /** 兼容旧调用；现在默认就没有 title，无需再传。 */
  noTitle?: boolean
  /** 极少数需要原生提示的场景显式开启；默认关闭以避免悬浮色块。 */
  showTitle?: boolean
}

export function IconButton({ label, active, className, children, noTitle, showTitle, disabled, ...rest }: IconButtonProps) {
  return (
    <motion.button
      {...rest}
      disabled={disabled}
      aria-label={label}
      title={showTitle && !noTitle ? label : undefined}
      className={cn('btn btn--ghost btn--icon', active && 'btn--active', className)}
      transition={springPress}
      whileHover={disabled ? undefined : pressMotion.icon.whileHover}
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

export function StatusDot({ state }: { state: 'ready' | 'loading' | 'error' | 'idle' }) {
  return <span className={cn('status-dot', `status-dot--${state}`)} />
}

export function ProgressBar({
  value,
  tone = 'accent',
}: {
  value: number
  tone?: 'accent' | 'success' | 'danger' | 'warning'
}) {
  return (
    <div className="progress" role="progressbar" aria-valuenow={Math.round(value)}>
      <div
        className={cn('progress__bar', `progress__bar--${tone}`)}
        style={{ width: `${Math.max(0, Math.min(100, value))}%` }}
      />
    </div>
  )
}

export function Field({
  label,
  hint,
  children,
  className,
}: {
  label: string
  hint?: string
  children: ReactNode
  className?: string
}) {
  return (
    <div className={cn('field', className)}>
      <div className="field__head">
        <span className="field__label">{label}</span>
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
}: {
  icon?: ReactNode
  title: string
  description?: string
  action?: ReactNode
}) {
  return (
    <div className="empty-state">
      {icon ? <div className="empty-state__icon">{icon}</div> : null}
      <div className="empty-state__title">{title}</div>
      {description ? <div className="empty-state__desc">{description}</div> : null}
      {action ? <div className="empty-state__action">{action}</div> : null}
    </div>
  )
}
