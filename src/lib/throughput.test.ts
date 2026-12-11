import { describe, expect, it } from 'vitest'

import {
  EMPTY_THROUGHPUT,
  estimateTokens,
  formatDuration,
  perTokenMs,
  ThroughputMeter,
} from './throughput'

describe('estimateTokens', () => {
  it('不再把中文字符当成 1.5 token', () => {
    const n = estimateTokens('你好世界')
    expect(n).toBeGreaterThan(2)
    expect(n).toBeLessThan(5)
  })

  it('英文约 3.6 字符一个 token', () => {
    expect(estimateTokens('hello world')).toBeCloseTo(3.08, 1)
  })
})

describe('ThroughputMeter', () => {
  it('解码耗时冻结在末字到达时刻，不把 usage 帧算进去', () => {
    let now = 1000
    const meter = new ThroughputMeter(() => now)
    meter.push('你')
    now = 3000
    meter.push('好')
    // usage 帧在 9 秒才到达，但解码在 3 秒已经结束。
    meter.finalize(20, 9000)
    const s = meter.snapshot(9000)
    expect(s.elapsedMs).toBe(2000)
    expect(s.average).toBe(10)
    expect(s.totalTokens).toBe(20)
    expect(s.chunkCount).toBe(2)
    expect(s.exact).toBe(true)
    expect(perTokenMs(s)).toBe(100)
  })

  it('结束时用精确 token 数校正平均值与峰值', () => {
    let now = 0
    const meter = new ThroughputMeter(() => now)
    meter.push('a'.repeat(100))
    now = 1000
    meter.push('b'.repeat(100))
    const before = meter.snapshot()
    expect(before.exact).toBe(false)
    expect(before.average).toBeGreaterThan(0)

    const estimated = before.totalTokens
    meter.finalize(Math.round(estimated / 2), 1000)
    const after = meter.snapshot(1000)
    expect(after.exact).toBe(true)
    expect(after.totalTokens).toBe(Math.round(estimated / 2))
    expect(after.average).toBeCloseTo(before.average / 2, 5)
    expect(after.peak).toBeCloseTo(before.peak / 2, 5)
    expect(after.instantaneous).toBe(0)
  })

  it('没有输出时保持空快照', () => {
    const now = 0
    const meter = new ThroughputMeter(() => now)
    meter.finalize(null, 0)
    expect(meter.snapshot(0)).toEqual(EMPTY_THROUGHPUT)
  })
})

describe('formatDuration', () => {
  it('稳定展示一位小数的秒数', () => {
    expect(formatDuration(0)).toBe('—')
    expect(formatDuration(600)).toBe('600 ms')
    expect(formatDuration(37300)).toBe('37.3 s')
  })
})
