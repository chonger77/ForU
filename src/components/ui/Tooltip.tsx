import { cloneElement, isValidElement, useState, type ReactElement, type ReactNode } from 'react'
import * as RadixTooltip from '@radix-ui/react-tooltip'

/**
 * Tooltip —— 基于已安装的 @radix-ui/react-tooltip 重新启用。
 *
 * 设计约束（UI/UX 重设计）：
 * - delayDuration=350 / skipDelayDuration=120：悬停 350ms 才出现，避免快速划过时闪烁；
 *   在多个按钮间移动时 120ms 内免延迟，连续操作不打断。
 * - 点击后立即关闭并在指针离开前保持关闭：防止 tooltip 悬停在按钮上挡住下一次点击。
 * - 保留原有 <Tooltip label side>{children}</Tooltip> API，13 处调用方无需改动。
 * - aria-label 仍由各按钮自身提供，屏幕阅读器不受影响。
 * - Portal 渲染到 body，配合 --z-tooltip(700) 处于最上层但永不遮挡交互。
 */
export function TooltipProvider({ children }: { children: ReactNode }) {
  return (
    <RadixTooltip.Provider delayDuration={350} skipDelayDuration={120}>
      {children}
    </RadixTooltip.Provider>
  )
}

export function Tooltip({
  label,
  children,
  side = 'top',
}: {
  label: ReactNode
  children: ReactNode
  side?: 'top' | 'bottom' | 'left' | 'right'
}) {
  // 受控 open：点击 / 指针按下时关闭，且本次悬停不再自动弹出（防止挡按钮）。
  const [open, setOpen] = useState(false)
  const close = () => setOpen(false)

  // 禁用按钮不会触发指针事件，需要外层 span 兜住 tooltip；
  // 普通元素直接作为 Trigger，避免多余的 span 破坏 flex/grid 布局。
  const childProps = isValidElement(children)
    ? (children.props as {
        disabled?: boolean
        onClick?: (event: React.MouseEvent) => void
        onPointerDown?: (event: React.PointerEvent) => void
      })
    : null
  const trigger = childProps && !childProps.disabled && isValidElement(children)
    ? cloneElement(children as ReactElement<typeof childProps>, {
        onClick: (event: React.MouseEvent) => { close(); childProps.onClick?.(event) },
        onPointerDown: (event: React.PointerEvent) => { close(); childProps.onPointerDown?.(event) },
      })
    : (
      <span className="tooltip-trigger" onClick={close} onPointerDown={close}>
        {children}
      </span>
    )

  return (
    <RadixTooltip.Root
      open={open}
      onOpenChange={setOpen}
    >
      <RadixTooltip.Trigger asChild>{trigger}</RadixTooltip.Trigger>
      <RadixTooltip.Portal>
        <RadixTooltip.Content
          className="tooltip-content"
          side={side}
          sideOffset={6}
          onPointerDownOutside={() => setOpen(false)}
        >
          {label}
          <RadixTooltip.Arrow className="tooltip-arrow" />
        </RadixTooltip.Content>
      </RadixTooltip.Portal>
    </RadixTooltip.Root>
  )
}
