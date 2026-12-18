import { motion, type HTMLMotionProps } from 'motion/react'
import { cn } from '../lib/utils'
import { pressMotion, springPress } from './presets'

type Strength = keyof typeof pressMotion

export interface PressableProps extends HTMLMotionProps<'div'> {
  /** 渲染的原生元素。默认 div；button 用于语义化可点项。 */
  as?: 'div' | 'button'
  /** 反馈强度：card（卡片/列表项）、button（主按钮）、icon（图标按钮）。默认 card。 */
  strength?: Strength
  /** 关闭悬停/按压反馈（如禁用态、只读态）。 */
  staticMotion?: boolean
}

/**
 * 通用可按压容器：为任意卡片 / 列表项 / 自定义可点元素加统一的悬停与按压反馈。
 * 只作用于 transform（y 位移与 scale），不触发布局重排；配 springPress 弹簧一收即停。
 *
 * 用法：
 *   <Pressable className="model-card" onClick={...}>...</Pressable>
 *   <Pressable as="button" strength="button" className="tasks-empty__example">...</Pressable>
 *   <Pressable strength="icon" className="rail-dock__btn">...</Pressable>
 */
export function Pressable({
  as = 'div',
  strength = 'card',
  staticMotion = false,
  className,
  children,
  ...rest
}: PressableProps) {
  const feedback = staticMotion ? {} : pressMotion[strength]
  const shared = {
    className: cn('motion-pressable', className),
    transition: springPress,
    ...feedback,
  }

  if (as === 'button') {
    // div/button 的 Motion props 仅在拖拽事件类型上不同，这里静态收窄即可安全复用。
    const buttonProps = rest as unknown as HTMLMotionProps<'button'>
    return (
      <motion.button {...buttonProps} {...shared}>
        {children}
      </motion.button>
    )
  }
  return (
    <motion.div {...rest} {...shared}>
      {children}
    </motion.div>
  )
}
