import type { ReactNode } from 'react'

/**
 * V12：全局关闭悬浮提示气泡。
 * 之前「收起侧栏」等提示框会在鼠标停留时突然盖住按钮，属于用户反馈的
 * 固定位置瞬色/色块问题。保留同名 API 让调用方无需改动，只渲染 children。
 * aria-label 仍由各按钮自身提供，屏幕阅读器不受影响。
 */
export function TooltipProvider({ children }: { children: ReactNode }) {
  return <>{children}</>
}

export function Tooltip({
  children,
}: {
  label: ReactNode
  children: ReactNode
  side?: 'top' | 'bottom' | 'left' | 'right'
}) {
  return <>{children}</>
}
