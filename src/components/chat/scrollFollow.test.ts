import { describe, expect, it } from 'vitest'
import { BOTTOM_THRESHOLD, RESUME_THRESHOLD, shouldResumeFollow } from './scrollFollow'

describe('生成中自动跟随恢复', () => {
  it('向下滚到距底 64px 内即恢复跟随，鼠标无需逐像素追底', () => {
    expect(shouldResumeFollow(RESUME_THRESHOLD, true)).toBe(true)
    expect(shouldResumeFollow(RESUME_THRESHOLD - 1, true)).toBe(true)
    expect(shouldResumeFollow(RESUME_THRESHOLD + 1, true)).toBe(false)
  })

  it('流式内容增高顶动滚动条时不会误恢复，避免把视口抢回底部', () => {
    expect(shouldResumeFollow(40, false)).toBe(false)
    expect(shouldResumeFollow(2, false)).toBe(true)
    expect(shouldResumeFollow(0, false)).toBe(true)
  })

  it('回到底部按钮与跟随共用贴底阈值', () => {
    expect(BOTTOM_THRESHOLD).toBeGreaterThan(RESUME_THRESHOLD)
    expect(RESUME_THRESHOLD).toBe(64)
  })
})
