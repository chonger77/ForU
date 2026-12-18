// P5.5-E：图片预览缩放钳制逻辑的纯函数测试（不依赖 DOM / portal）。

import { describe, expect, it } from 'vitest'
import { clampZoom } from '../../lib/imageZoom'

describe('clampZoom', () => {
  it('在步进后保留两位小数，避免浮点累加误差', () => {
    expect(clampZoom(1, 0.25)).toBe(1.25)
    expect(clampZoom(1.25, 0.25)).toBe(1.5)
  })

  it('放大不超过上限 4×', () => {
    expect(clampZoom(4, 0.25)).toBe(4)
    expect(clampZoom(3.9, 0.25)).toBe(4)
  })

  it('缩小不低于下限 0.5×', () => {
    expect(clampZoom(0.5, -0.25)).toBe(0.5)
    expect(clampZoom(0.6, -0.25)).toBe(0.5)
  })
})
