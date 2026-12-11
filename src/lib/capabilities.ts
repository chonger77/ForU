import type { Capabilities } from './types'

/** 引擎报告的能力项。 */
export type CapabilityKey = 'tools' | 'vision' | 'reasoning' | 'streaming' | 'abort' | 'toolsExec'

/**
 * 模型「本身」是否支持某项能力（与用户开关无关）。
 *
 * 工具调用有两个互相独立的状态：
 *   - modelTools：探测结论，模型是否支持 tool_calls；
 *   - tools：当前会话是否启用（用户可关）。
 * 旧版后端没有 modelTools 字段，此时用 tools 兜底。
 */
export function modelSupports(
  caps: Capabilities | null | undefined,
  key: CapabilityKey,
): boolean {
  if (!caps) return false
  if (key === 'tools') return caps.modelTools ?? caps.tools
  return Boolean(caps[key])
}

/** 能力项的中文名（看板与徽章共用一份口径）。 */
export const CAPABILITY_LABELS: Record<CapabilityKey, string> = {
  tools: '工具',
  vision: '看图',
  reasoning: '思考',
  streaming: '流式',
  abort: '中断',
  toolsExec: '工具执行',
}
