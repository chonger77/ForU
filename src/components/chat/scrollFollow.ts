/** 距底部多少像素内视为「贴底」：自动跟随与回到底部按钮共用同一阈值。 */
export const BOTTOM_THRESHOLD = 80

/** 用户向下滚回底部时，距底部该范围即恢复自动跟随：流式正文不断变高，鼠标不必逐像素追底。 */
export const RESUME_THRESHOLD = 64

/**
 * 上滑暂停后是否恢复自动跟随。
 * - 向下滚动：进入 RESUME_THRESHOLD 即恢复，滚轮手感宽松；
 * - 非向下滚动（含流式内容增长顶动滚动条）：仍要求真正贴底 2px，避免误把视口抢走。
 */
export function shouldResumeFollow(distance: number, scrollingDown: boolean): boolean {
  return distance <= (scrollingDown ? RESUME_THRESHOLD : 2)
}
