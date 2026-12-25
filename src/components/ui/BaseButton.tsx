import { forwardRef, type ButtonHTMLAttributes, type ReactNode } from 'react'

interface BaseButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  /** 加载态：禁用按钮并标记 aria-busy；可替换文案。 */
  loading?: boolean
  loadingLabel?: string
  children?: ReactNode
}

/**
 * 原生 button 的统一收敛入口。
 *
 * 保留各业务既有 class 的视觉样式，集中兜底三件事：
 *   1. 默认 type="button"，避免无意中提交表单；
 *   2. loading / aria-busy 语义一致；
 *   3. data-button="base" 供全局 :focus-visible / :active 基线命中。
 *
 * 标准化新控件请优先使用 Button / IconButton；本组件用于已有一整套专属样式的
 * 业务按钮（侧栏行、诊断条目、代码块工具栏等），保证它们也走同一基础层。
 */
export const BaseButton = forwardRef<HTMLButtonElement, BaseButtonProps>(function BaseButton(
  { type = 'button', loading = false, loadingLabel, className, children, disabled, ...rest },
  ref,
) {
  return (
    <button
      {...rest}
      ref={ref}
      type={type}
      disabled={disabled || loading}
      aria-busy={loading || undefined}
      data-button="base"
      className={className}
    >
      {loading ? <span className="spinner spinner--sm" aria-hidden="true" /> : null}
      {loading && loadingLabel ? loadingLabel : children}
    </button>
  )
})
