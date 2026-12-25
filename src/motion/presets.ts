import type { Transition, Variants } from 'motion/react'

/**
 * 克制的"果冻微弹性"动效预设。
 *
 * 物理手感目标：Q 弹、顺滑、有韧性，但只出现 1 次微弱过冲即收住，不来回乱晃。
 * 实现约定：
 *   · 所有变体只操作 transform / opacity，绝不触碰 width/height/top/left 等布局属性；
 *   · 弹簧阻尼比 ζ 控制在 0.72~0.85（临界阻尼为 1），因此过冲幅度小、一收即停；
 *   · 时长控制在 240~360ms，桌面端响应快、不拖泥带水。
 */

/** 分段 Tab 选中滑块：共享 layoutId 的弹性滑动，一次轻微过冲。 */
export const springTab: Transition = {
  type: 'spring',
  stiffness: 460,
  damping: 34,
  mass: 0.82,
}

/** 按钮 / 卡片按压与悬停：近临界阻尼，按下即时、释放快速回弹且不来回过冲。 */
export const springPress: Transition = {
  type: 'spring',
  stiffness: 620,
  damping: 38,
  mass: 0.7,
}

/** 浮层（弹窗 / 下拉 / 展开内容）进出场：轻微缩放 + 位移 + 渐入渐出。 */
export const springPop: Transition = {
  type: 'spring',
  stiffness: 420,
  damping: 32,
  mass: 0.8,
}

/** 徽标数值更新脉冲：短促放大后回弹。 */
export const springPulse: Transition = {
  type: 'spring',
  stiffness: 700,
  damping: 22,
  mass: 0.55,
}

/** 浮层内容变体：从轻微缩小 + 下方偏移处渐入，收起干脆。 */
export const popVariants: Variants = {
  hidden: { opacity: 0, scale: 0.965, y: 8 },
  visible: { opacity: 1, scale: 1, y: 0, transition: springPop },
  exit: { opacity: 0, scale: 0.98, y: 4, transition: { duration: 0.13, ease: 'easeIn' } },
}

/** 遮罩变体：纯透明度过渡。 */
export const fadeVariants: Variants = {
  hidden: { opacity: 0 },
  visible: { opacity: 1, transition: { duration: 0.16, ease: 'easeOut' } },
  exit: { opacity: 0, transition: { duration: 0.12, ease: 'easeIn' } },
}

/** 展开内容变体：从上方轻微偏移处渐入（下拉 / 折叠面板）。 */
export const revealVariants: Variants = {
  hidden: { opacity: 0, y: -6, scale: 0.98 },
  visible: { opacity: 1, y: 0, scale: 1, transition: springPop },
  exit: { opacity: 0, y: -4, scale: 0.985, transition: { duration: 0.12, ease: 'easeIn' } },
}

/** 按压/悬停的目标值常量（只含 transform 属性）。 */
export const pressMotion = {
  /** 可点选卡片：按下轻微缩小。 */
  card: { whileHover: { y: -2 }, whileTap: { scale: 0.985 } },
  /** 主按钮：按压缩小更明显一点，悬停轻微上浮。 */
  button: { whileHover: { y: -1 }, whileTap: { scale: 0.96 } },
  /** 图标按钮：悬停只走 CSS 背景/文字色反馈，不做 transform 缩放，
      避免小尺寸 SVG 在子像素重栅格化时闪烁颤动；仅按下给轻微回弹。 */
  icon: { whileHover: {}, whileTap: { scale: 0.96 } },
} as const
