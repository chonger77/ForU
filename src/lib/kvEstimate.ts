/**
 * 模型加载前的 KV 缓存与总内存需求估算。
 * 口径与后端 `platform/mod.rs` 的 `estimate_kv_bytes_at` / `assess_fit` 对齐：
 * 36 层 × 128 head_dim × 2B × K/V 两路 × q8_0 折半，权重 ×1.3 余量。
 */

export const WEIGHT_OVERHEAD = 1.3
export const KV_BYTES_PER_TOKEN = 36 * 128 * 2 * 2 * 0.5 // 9216 B/token

export type LoadMemoryLevel = 'unknown' | 'easy' | 'comfortable' | 'tight' | 'impossible'

export interface LoadMemoryEstimate {
  level: LoadMemoryLevel
  /** KV 缓存估算（字节）。 */
  kvBytes: number
  /** 权重 ×1.3 + KV 缓存（字节）；体积未知时为 0。 */
  requiredBytes: number
}

/** 指定上下文长度下的 KV 字节估算（q8_0 口径）。 */
export function estimateKvBytes(ctx: number): number {
  if (!Number.isFinite(ctx) || ctx <= 0) return 0
  return Math.ceil(ctx * KV_BYTES_PER_TOKEN)
}

/** 按后端分级阈值评估当前权重 + 上下文窗口的内存风险。 */
export function estimateLoadMemory(
  weightBytes: number | null | undefined,
  ctx: number,
  totalMemoryBytes: number | null | undefined,
): LoadMemoryEstimate {
  const kvBytes = estimateKvBytes(ctx)
  if (!weightBytes || weightBytes <= 0) {
    return { level: 'unknown', kvBytes, requiredBytes: 0 }
  }
  const requiredBytes = Math.ceil(weightBytes * WEIGHT_OVERHEAD) + kvBytes
  const physical = totalMemoryBytes && totalMemoryBytes > 0 ? totalMemoryBytes : 0
  if (!physical) {
    return { level: 'comfortable', kvBytes, requiredBytes }
  }
  const level: LoadMemoryLevel =
    requiredBytes > physical
      ? 'impossible'
      : requiredBytes > physical * 0.65
        ? 'tight'
        : requiredBytes > physical * 0.35
          ? 'comfortable'
          : 'easy'
  return { level, kvBytes, requiredBytes }
}
