import { MotionConfig } from 'motion/react'
import type { PropsWithChildren } from 'react'

/**
 * 全站动效根部配置。放在 React 树最外层，一次接入、全局生效。
 *
 * reducedMotion="user"：读取系统「减少动态效果」偏好——开启后 Motion 会自动把
 * transform 位移/缩放降级为瞬时完成，仅保留必要的 opacity 过渡，尊重无障碍设置。
 * 这是唯一需要挂在根部的动效开关，其余交互按各组件预设独立声明。
 */
export function MotionProvider({ children }: PropsWithChildren) {
  return <MotionConfig reducedMotion="user">{children}</MotionConfig>
}
