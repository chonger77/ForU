import { describe, expect, it } from 'vitest'
import { estimateKvBytes, estimateLoadMemory, KV_BYTES_PER_TOKEN } from './kvEstimate'

const GIB = 1024 ** 3

describe('estimateKvBytes', () => {
  it('与后端 q8_0 口径一致：每 token 9 KiB', () => {
    expect(KV_BYTES_PER_TOKEN).toBe(9216)
    expect(estimateKvBytes(8192)).toBe(8192 * 9216)
  })

  it('非法或 0 上下文返回 0', () => {
    expect(estimateKvBytes(0)).toBe(0)
    expect(estimateKvBytes(-1024)).toBe(0)
    expect(estimateKvBytes(Number.NaN)).toBe(0)
  })
})

describe('estimateLoadMemory', () => {
  it('体积未知时返回 unknown，仍给出 KV 估算', () => {
    const result = estimateLoadMemory(null, 8192, 16 * GIB)
    expect(result.level).toBe('unknown')
    expect(result.requiredBytes).toBe(0)
    expect(result.kvBytes).toBeGreaterThan(0)
  })

  it('按权重与物理内存落在不同档位', () => {
    const physical = 16 * GIB
    expect(estimateLoadMemory(3 * GIB, 4096, physical).level).toBe('easy')
    expect(estimateLoadMemory(6 * GIB, 32768, physical).level).toBe('comfortable')
    expect(estimateLoadMemory(8.5 * GIB, 131072, physical).level).toBe('tight')
  })

  it('相同权重下窗口越大，总需求越高', () => {
    const small = estimateLoadMemory(4 * GIB, 4096, 16 * GIB)
    const large = estimateLoadMemory(4 * GIB, 131072, 16 * GIB)
    expect(large.kvBytes).toBeGreaterThan(small.kvBytes)
    expect(large.requiredBytes).toBeGreaterThan(small.requiredBytes)
  })

  it('超过物理内存判为 impossible', () => {
    expect(estimateLoadMemory(20 * GIB, 8192, 16 * GIB).level).toBe('impossible')
  })
})
