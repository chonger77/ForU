/**
 * 生成吞吐量计算（纯前端，无副作用）。
 *
 * 口径（与 mlx-lm 终端输出对齐）：
 * - tok/s = completion_tokens / 解码耗时，其中解码耗时指「首字到达 → 末字到达」，
 *   不含首字延迟（prompt eval + 排队），也不含 usage 帧与 UI 提交耗时。
 * - 流式进行中还没有精确 token 计数，用文本增量估算；结束后由引擎 usage 覆盖。
 * - 峰值来自滑动窗口估算，结束后按 exact/estimated 比例校正，避免系统性虚高。
 */

/** 估算窗口：最近 N 毫秒内的 token 用于计算瞬时速率。 */
export const TPS_WINDOW_MS = 3000

/**
 * 估算一段文本的 token 数。
 *
 * 经验值（对 Gemma/SentencePiece 等主流分词器更贴近的近似）：
 * - 中文/日文/韩文：约 0.9 token/字（1 字通常 0.7~1.1 token，不是 1.5）
 * - 英文/数字：约 0.28 token/字符（≈3.6 字符/token）
 * - 标点/空白：约 0.3 token/字符
 *
 * 仅用于「生成中」的实时趋势；结束后一律以引擎返回的精确 token 数为准。
 */
/**
 * 仅用字符码范围判断，不调用正则：这是流式期每个 delta 都会走的热路径，
 * `/[A-Za-z0-9]/.test(ch)` 会对单个字符走一遍正则引擎（含状态机初始化），
 * 在高速输出下累积成可观的 JS 主线程开销。字符码直接比较无此成本。
 */
function isAsciiAlnum(cp: number): boolean {
  return (
    (cp >= 0x30 && cp <= 0x39) || // 0-9
    (cp >= 0x41 && cp <= 0x5a) || // A-Z
    (cp >= 0x61 && cp <= 0x7a)    // a-z
  )
}

export function estimateTokens(text: string): number {
  if (!text) return 0
  let cjk = 0
  let asciiWord = 0
  let other = 0
  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0
    if (cp >= 0x4e00 && cp <= 0x9fff) cjk++
    else if (
      (cp >= 0x3040 && cp <= 0x30ff) ||
      (cp >= 0xac00 && cp <= 0xd7af) ||
      (cp >= 0x3400 && cp <= 0x4dbf)
    ) cjk++
    else if (isAsciiAlnum(cp)) asciiWord++
    else other++
  }
  return cjk * 0.9 + asciiWord * 0.28 + other * 0.3
}

interface Sample {
  t: number
  n: number
}

/** 一次生成的实时统计快照。 */
export interface ThroughputSnapshot {
  /** 当前瞬时速率（滑动窗口，估算），tok/s；结束后为 0。 */
  instantaneous: number
  /** 全程平均速率，tok/s；结束后基于引擎精确 token 数。 */
  average: number
  /** 峰值瞬时速率，tok/s；结束后按精确 token 数比例校正。 */
  peak: number
  /** 累计输出 token（结束后为引擎精确值）。 */
  totalTokens: number
  /** 解码耗时（首字到达 → 末字到达），毫秒；不含首字延迟。 */
  elapsedMs: number
  /** 收到的流式增量次数（近似模型输出块数）。 */
  chunkCount: number
  /** 已收到的输出字符数。 */
  chars: number
  /** token 是否来自引擎精确计数。 */
  exact: boolean
}

export const EMPTY_THROUGHPUT: ThroughputSnapshot = {
  instantaneous: 0,
  average: 0,
  peak: 0,
  totalTokens: 0,
  elapsedMs: 0,
  chunkCount: 0,
  chars: 0,
  exact: false,
}

/**
 * 滑动窗口吞吐量追踪器。一次生成对应一个实例。
 */
export class ThroughputMeter {
  private startedAt: number | null = null
  /** 末字到达时刻；结束后冻结，避免 usage 帧 / UI 提交时间混入解码耗时。 */
  private endedAt: number | null = null
  private lastAt: number | null = null
  private samples: Sample[] = []
  /** 滑动窗口头指针：prune 只推进它，不再 shift（shift 是 O(n) 搬移）。 */
  private sampleHead = 0
  /** 窗口内 token 数的累加和：instantaneous 直接取用，不再全量 reduce。 */
  private windowSum = 0
  private chars = 0
  private total = 0
  private estimatedTotal = 0
  private peakRaw = 0
  private peak = 0
  private exact = false
  private chunkCount = 0
  private clock: () => number

  constructor(clock: () => number = () => performance.now()) {
    this.clock = clock
  }

  /** 收到一段文本增量。空增量不计数，避免 padding 帧膨胀「流式块」。 */
  push(text: string): void {
    if (!text) return
    const now = this.clock()
    if (this.startedAt === null) this.startedAt = now
    const tokens = estimateTokens(text)
    this.chars += text.length
    this.total += tokens
    this.lastAt = now
    this.chunkCount++
    this.samples.push({ t: now, n: tokens })
    this.windowSum += tokens
    this.prune(now)
    const inst = this.instantaneous(now)
    if (inst > this.peakRaw) this.peakRaw = inst
    this.peak = this.peakRaw
  }

  /** 结束后用引擎精确 token 数校正：平均速率重算，峰值按相同比例缩放。 */
  finalize(exactTokens: number | null, now = this.clock()): void {
    if (exactTokens !== null && exactTokens !== undefined && exactTokens >= 0) {
      this.estimatedTotal = this.total
      this.total = exactTokens
      this.exact = true
    }
    this.endedAt = this.lastAt ?? now
    if (this.startedAt === null) this.startedAt = this.endedAt
    // 按估算偏差等比例校正峰值；没有估算样本时保留原始峰值。
    if (this.exact && this.estimatedTotal > 0) {
      this.peak = (this.peakRaw * this.total) / this.estimatedTotal
    } else {
      this.peak = this.peakRaw
    }
    // 生成结束后瞬时速率不再有意义，清空窗口。
    this.clearWindow()
  }

  /** 标记取消：冻结计时，保留已有统计。 */
  stop(): void {
    if (this.endedAt === null) {
      this.endedAt = this.lastAt ?? this.clock()
      if (this.startedAt === null) this.startedAt = this.endedAt
      this.clearWindow()
    }
  }

  snapshot(now = this.clock()): ThroughputSnapshot {
    this.prune(now)
    const end = this.endedAt ?? now
    const elapsed = this.startedAt === null ? 0 : Math.max(0, end - this.startedAt)
    return {
      instantaneous: this.endedAt !== null ? 0 : this.instantaneous(now),
      average: elapsed > 0 ? (this.total / elapsed) * 1000 : 0,
      peak: this.peak,
      totalTokens: this.total,
      elapsedMs: elapsed,
      chunkCount: this.chunkCount,
      chars: this.chars,
      exact: this.exact,
    }
  }

  /** 清空滑动窗口并复位头指针/累加和，避免复用时残留旧样本。 */
  private clearWindow(): void {
    this.samples.length = 0
    this.sampleHead = 0
    this.windowSum = 0
  }

  private prune(now: number): void {
    const cutoff = now - TPS_WINDOW_MS
    const samples = this.samples
    let head = this.sampleHead
    // 只推进头指针并从累加和中扣除过期样本；不再 shift 搬移整个数组。
    while (head < samples.length && samples[head].t < cutoff) {
      this.windowSum -= samples[head].n
      head++
    }
    if (head === this.sampleHead) return
    this.sampleHead = head
    // 头指针走过一半就压缩一次：摊还后每次出窗仍是 O(1)，同时控制数组长度，
    // 避免长时间高速输出（数千 token）让已过期样本无限堆积。
    if (head * 2 >= samples.length) {
      samples.splice(0, head)
      this.sampleHead = 0
    }
  }

  private instantaneous(now: number): number {
    if (this.sampleHead >= this.samples.length) return 0
    // 用窗口左边界到 now 的真实跨度作为分母；首个样本后速率逐步收敛。
    const span = Math.max(now - this.samples[this.sampleHead].t, 250)
    return (this.windowSum / span) * 1000
  }
}

/**
 * 统一的「本次生成速率」取值口径 —— 气泡与右栏必须共用此函数。
 * 生成中用瞬时（滑动窗口），结束后用全程平均（精确 token 校正后）。
 */
export function displayTps(s: ThroughputSnapshot, streaming: boolean): number {
  if (s.elapsedMs <= 0) return 0
  return streaming ? s.instantaneous : s.average
}

/** 每 token 平均耗时，恒等于 1000 / 平均速率，不用瞬时速率避免跳变。 */
export function perTokenMs(s: ThroughputSnapshot): number {
  return s.average > 0 ? 1000 / s.average : 0
}

/** 格式化速率，保留 1 位小数。 */
export function formatTps(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return '0'
  return value >= 100 ? value.toFixed(0) : value.toFixed(1)
}

/** 格式化耗时：毫秒或秒。 */
export function formatDuration(ms: number): string {
  if (ms <= 0) return '—'
  if (ms < 1000) return `${Math.round(ms)} ms`
  const s = ms / 1000
  if (s < 60) return `${s.toFixed(1)} s`
  const m = Math.floor(s / 60)
  return `${m}m ${Math.round(s % 60)}s`
}
