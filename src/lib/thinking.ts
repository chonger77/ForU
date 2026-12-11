import type { AppSettings, Capabilities, ReasoningEffort, SessionConfig } from './types'

/** 思考档位的统一口径：与后端 reasoning_effort 字段一致。 */
export const THINKING_LEVELS: ReasoningEffort[] = ['auto', 'off', 'low', 'medium', 'high']

export const THINKING_LABELS: Record<ReasoningEffort, string> = {
  auto: '默认',
  off: '关',
  low: '低',
  medium: '中',
  high: '高',
}

export const THINKING_DESCRIPTIONS: Record<ReasoningEffort, string> = {
  auto: '由模型自身的模板决定是否思考',
  off: '最快，适合闲聊、改写与简单问答',
  low: '快速思考，兼顾一点推理',
  medium: '均衡',
  high: '深度思考，首字更慢',
}

export type ThinkingSource = 'turn' | 'session' | 'global'

export interface ResolvedThinking {
  level: ReasoningEffort
  source: ThinkingSource
  /** 模型是否识别思考参数；false 时档位控件应禁用。 */
  available: boolean
}

/**
 * 解析本轮真正生效的思考档位。
 *
 * 优先级：本轮临时覆盖 > 本会话（关闭跟随全局时）> 全局设置。
 * 全局总开关关闭时直接视为 off，避免界面显示「高」但实际不思考。
 */
export function resolveThinking(
  settings: AppSettings,
  sessionConfig: SessionConfig | null,
  turnOverride: ReasoningEffort | null,
  capabilities: Capabilities | null | undefined,
): ResolvedThinking {
  const available = Boolean(capabilities?.reasoning)
  if (!settings.thinkingEnabled) {
    return { level: 'off', source: 'global', available }
  }
  if (turnOverride) {
    return { level: turnOverride, source: 'turn', available }
  }
  // 只有明确关闭「跟随全局」才读会话覆盖；字段缺失/空值时按跟随全局处理。
  if (sessionConfig?.useGlobal === false && sessionConfig.reasoningEffort) {
    return { level: sessionConfig.reasoningEffort, source: 'session', available }
  }
  // 空字符串是旧版本的「未设置」，语义与 auto 一致：交给模型自身决定。
  return { level: settings.reasoningEffort || 'auto', source: 'global', available }
}

export const THINKING_SOURCE_LABELS: Record<ThinkingSource, string> = {
  turn: '本轮',
  session: '本会话',
  global: '全局',
}

/**
 * 只认「思考开 / 关」的本地运行时。
 *
 * mlx_lm.server 仅接受 chat_template_kwargs.enable_thinking，会忽略
 * reasoning_effort；llama.cpp / Ollama / ONNX 同理。对这些后端，低 / 中 / 高
 * 在请求层完全等价，界面必须说明，避免用户以为档位失效。
 */
const BINARY_THINKING_BACKENDS = new Set([
  'mlx',
  'mlx-vlm',
  'mistralrs',
  'llama.cpp',
  'llamacpp',
  'onnx',
])

export function thinkingLevelsAreBinary(backend: string | null | undefined): boolean {
  return backend ? BINARY_THINKING_BACKENDS.has(backend.toLowerCase()) : false
}
