import { AnimatePresence, motion } from 'motion/react'
import type { ReactNode } from 'react'
import { cn } from '../lib/utils'
import { fadeVariants, popVariants, revealVariants, springPop } from './presets'

type Preset = 'pop' | 'reveal' | 'fade'

const variantMap = { pop: popVariants, reveal: revealVariants, fade: fadeVariants } as const

export interface AnimatedPresenceProps {
  /** 是否挂载内容。 */
  show: boolean
  children: ReactNode
  /** 进场预设：pop（弹窗/卡片）、reveal（下拉/展开）、fade（遮罩/轻量提示）。 */
  preset?: Preset
  className?: string
  /** 弹出变换的原点，默认顶部居中（下拉/浮层更自然）。 */
  origin?: string
}

/**
 * 浮层 / 展开内容的进出场封装。进入带轻微缩放 + 位移 + 渐入，收起干脆利落。
 * 只在挂载/卸载时动画，常驻内容零开销；transform-origin 可按需覆盖。
 */
export function AnimatedPresence({
  show,
  children,
  preset = 'pop',
  className,
  origin = 'top center',
}: AnimatedPresenceProps) {
  return (
    <AnimatePresence initial={false}>
      {show ? (
        <motion.div
          className={cn('motion-presence', className)}
          style={{ transformOrigin: origin }}
          variants={variantMap[preset]}
          initial="hidden"
          animate="visible"
          exit="exit"
          transition={springPop}
        >
          {children}
        </motion.div>
      ) : null}
    </AnimatePresence>
  )
}
