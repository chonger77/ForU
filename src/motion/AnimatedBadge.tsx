import { motion, useAnimationControls, type HTMLMotionProps } from 'motion/react'
import { useEffect, useRef, type ReactNode } from 'react'
import { cn } from '../lib/utils'
import { springPulse } from './presets'

export interface AnimatedBadgeProps extends Omit<HTMLMotionProps<'span'>, 'children'> {
  /** 变化会被监听的键（数字或其他可比较值）。 */
  value: string | number
  children?: ReactNode
}

/**
 * 数值/状态徽标：内容变化时播放一次微弱放大脉冲（1 → 1.2 → 1），
 * 首帧与 reduced-motion 场景保持安静。只动 transform，不影响排版。
 * 其余 span 属性（aria-label/title 等）原样透传。
 */
export function AnimatedBadge({ value, children, className, ...rest }: AnimatedBadgeProps) {
  const controls = useAnimationControls()
  const previous = useRef(value)

  useEffect(() => {
    if (previous.current === value) return
    previous.current = value
    void controls.start({ scale: [1, 1.2, 1], transition: springPulse })
  }, [value, controls])

  return (
    <motion.span className={cn('motion-badge', className)} animate={controls} {...rest}>
      {children ?? value}
    </motion.span>
  )
}
