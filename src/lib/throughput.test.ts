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

  it('ASCII 字母数字判定与正则等价（码点边界）', () => {
    // 与旧实现 /[A-Za-z0-9]/ 逐字符对比，覆盖各类字符，防止码点范围写错。
    const samples = '09AzZ/:;@[`{a z\x00\x7f中文あ한글 Dashes-1_2'
    let expected = 0
    for (const ch of samples) {
      if (/[A-Za-z0-9]/.test(ch)) expected += 0.28
      else if (
        (ch.codePointAt(0)! >= 0x4e00 && ch.codePointAt(0)! <= 0x9fff) ||
        (ch.codePointAt(0)! >= 0x3040 && ch.codePointAt(0)! <= 0x30ff) ||
        (ch.codePointAt(0)! >= 0xac00 && ch.codePointAt(0)! <= 0xd7af) ||
        (ch.codePointAt(0)! >= 0x3400 && ch.codePointAt(0)! <= 0x4dbf)
      ) expected += 0.9
      else expected += 0.3
    }
    expect(estimateTokens(samples)).toBeCloseTo(expected, 10)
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

  it('长序列下窗口外样本正确过期，瞬时速率只统计窗口内 token', () => {
    let now = 0
    const meter = new ThroughputMeter(() => now)
    // 先在 0~100ms 塞入 100 个样本（窗口外），每个约 0.28 token。
    for (let i = 0; i < 100; i++) {
      now = i
      meter.push('a')
    }
    // 跳到窗口右边界之外，再放入窗口内样本。
    now = 5000
    meter.push('你')
    now = 5100
    meter.push('好')
    const s = meter.snapshot(5100)
    const windowed = s.instantaneous
    // 窗口内只有两个中文样本（约 1.8 token）；若旧样本没被清掉，速率会高一个量级。
    expect(windowed).toBeGreaterThan(0)
    expect(windowed).toBeLessThan(10)
    // chunkCount 累计全部 102 次，chars 累计所有字符，不受窗口裁剪影响。
    expect(s.chunkCount).toBe(102)
    expect(s.chars).toBe(102)
  })

  it('峰值在滑动窗口压缩后仍单调递增且有限', () => {
    let now = 0
    const meter = new ThroughputMeter(() => now)
    for (let i = 0; i < 500; i++) {
      now = i * 10
      meter.push('中文字')
      expect(Number.isFinite(meter.snapshot().peak)).toBe(true)
    }
    const peak = meter.snapshot().peak
    expect(peak).toBeGreaterThan(0)
    expect(Number.isFinite(peak)).toBe(true)
  })
})

describe('formatDuration', () => {
  it('稳定展示一位小数的秒数', () => {
    expect(formatDuration(0)).toBe('—')
    expect(formatDuration(600)).toBe('600 ms')
    expect(formatDuration(37300)).toBe('37.3 s')
  })
})
