/** 图片预览缩放的边界与步进。抽成独立模块以满足 react-refresh「文件只导出组件」约束。 */
export const ZOOM_STEP = 0.25
export const ZOOM_MIN = 0.5
export const ZOOM_MAX = 4

/** 缩放钳制到 [MIN, MAX] 并保留两位小数，避免浮点累加误差（0.1+0.2 问题）。 */
export function clampZoom(value: number, delta: number): number {
  return +Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, value + delta)).toFixed(2)
}
