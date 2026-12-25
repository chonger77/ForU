import { formatBytes } from './utils'

/**
 * 本地模型内存适配的单一计算口径。
 *
 * 历史问题：列表进度条按 GiB 算「占可用内存 74%」、摘要按十进制 GB 算
 * 「9.12 GB / 11.4 GB = 80%」、加载预估又给出「约需 10.0 GB（87.7%）」，
 * 三处数字互相打架。现在统一为：
 *   - 文件体积与可用内存均按十进制 GB（与 formatBytes / Finder 显示一致）；
 *   - 预估运行时开销按文件体积的 10%（基础 KV 缓存 + 引擎常驻）；
 *   - 百分比 = round((文件 + 运行时开销) / 可用内存 × 100)。
 *
 * 列表行进度条、百分比、适配文案与 Tooltip 明细全部读取本函数返回值，
 * 同出一源，不再出现多个口径。
 */
export const RUNTIME_OVERHEAD_RATIO = 0.1
const BYTES_PER_GB = 1_000_000_000

export interface LocalMemoryFit {
  /** 权重文件体积（字节）。 */
  fileBytes: number
  /** 预估基础运行时 / KV 开销（字节）。 */
  overheadBytes: number
  /** 预估总占用 = 文件 + 运行时开销（字节）。 */
  estimatedBytes: number
  /** 本机可用内存（字节，十进制 GB 口径）。 */
  usableBytes: number
  /** 预估总占可用的百分比（四舍五入，0–100；可用内存未知时为 0）。 */
  percent: number
  /** 语义色档：绿 / 琥珀 / 红。 */
  tone: 'ok' | 'warn' | 'danger'
  /** 行内展示的百分比文本。 */
  label: string
  /** 适配文案（充足 / 合适 / 偏紧 / 超限）。 */
  advice: string
  /** 悬停明细，与百分比共用同一组数值。 */
  detail: string
  /** 可用内存是否尚未探测到。 */
  usableUnknown: boolean
}

/** 估算单个本地模型在当前可用内存下的适配情况；所有 UI 展示共用此结果。 */
export function estimateLocalMemoryFit(
  model: { sizeBytes?: number | null },
  usableGb: number,
): LocalMemoryFit {
  const fileBytes = Math.max(0, model.sizeBytes ?? 0)
  const overheadBytes = Math.round(fileBytes * RUNTIME_OVERHEAD_RATIO)
  const estimatedBytes = fileBytes + overheadBytes
  const usableUnknown = !Number.isFinite(usableGb) || usableGb <= 0
  const usableBytes = usableUnknown ? 0 : usableGb * BYTES_PER_GB
  const percent = usableUnknown ? 0 : Math.round((estimatedBytes / usableBytes) * 100)
  const tone: LocalMemoryFit['tone'] = percent > 85 ? 'danger' : percent >= 65 ? 'warn' : 'ok'
  const advice = usableUnknown
    ? '待探测'
    : percent > 85
      ? '超限'
      : percent >= 65
        ? '偏紧'
        : percent >= 50
          ? '合适'
          : '充足'
  const label = usableUnknown ? '—' : `${percent}%`
  const detail = usableUnknown
    ? `文件 ${formatBytes(fileBytes)} + 预估运行时 ${formatBytes(overheadBytes)} = ${formatBytes(estimatedBytes)}；本机可用内存尚未探测`
    : `文件 ${formatBytes(fileBytes)} + 预估运行时 ${formatBytes(overheadBytes)} = ${formatBytes(estimatedBytes)} / 本机可用 ${usableGb.toFixed(1)} GB（${percent}%）`
  return { fileBytes, overheadBytes, estimatedBytes, usableBytes, percent, tone, label, advice, detail, usableUnknown }
}
