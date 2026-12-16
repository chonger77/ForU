/**
 * llama-server 附加启动参数的纯文本工具。
 *
 * 后端仍以字符串形式接收 extra_args（兼容用户手写、历史配置），这里只负责
 * 在设置页把它拆成 token 方便可视化编辑，再拼回等价字符串。解析规则与
 * `engine/manager.rs::split_extra_args` 保持一致：支持单/双引号与反斜杠转义。
 */

export type LaunchArgGroup = 'sampling' | 'generation' | 'memory'

export interface LaunchArgPreset {
  flag: string
  label: string
  default: string
  group: LaunchArgGroup
  hint?: string
}

/**
 * 可选参数清单。刻意排除 --model / --host / --port / --ctx-size / -ot 等
 * 由应用专用字段管理、或会破坏本地服务协议的开关（后端也会再拦一次）。
 */
export const LAUNCH_ARG_PRESETS: LaunchArgPreset[] = [
  { flag: '--temp', label: '温度', default: '1.0', group: 'sampling' },
  { flag: '--top-p', label: 'Top-P', default: '0.95', group: 'sampling' },
  { flag: '--top-k', label: 'Top-K', default: '20', group: 'sampling' },
  { flag: '--min-p', label: 'Min-P', default: '0.01', group: 'sampling' },
  { flag: '--presence-penalty', label: '存在惩罚', default: '1.5', group: 'sampling' },
  { flag: '--frequency-penalty', label: '频率惩罚', default: '0', group: 'sampling' },
  { flag: '--repeat-penalty', label: '重复惩罚', default: '1', group: 'sampling' },
  { flag: '--repeat-last-n', label: '重复窗口', default: '64', group: 'sampling' },
  { flag: '--seed', label: '随机种子', default: '-1', group: 'sampling', hint: '-1 表示每次随机' },
  { flag: '--dynatemp-range', label: '动态温度范围', default: '0', group: 'sampling' },
  { flag: '--dynatemp-exp', label: '动态温度指数', default: '1', group: 'sampling' },
  { flag: '--typical-p', label: 'Typical-P', default: '1', group: 'sampling' },
  { flag: '--top-n-sigma', label: 'Top-N Sigma', default: '0', group: 'sampling' },
  { flag: '--n-predict', label: '最大生成 token', default: '4096', group: 'generation', hint: '-1 表示不限制' },
  { flag: '--n-threads', label: '生成线程数', default: '4', group: 'memory' },
  { flag: '--n-threads-batch', label: '批处理线程数', default: '4', group: 'memory' },
  { flag: '--batch-size', label: '批处理大小', default: '512', group: 'memory' },
  { flag: '--ubatch-size', label: '微批处理大小', default: '512', group: 'memory' },
  { flag: '--parallel', label: '并发槽位', default: '1', group: 'memory' },
  { flag: '--cache-type-k', label: 'K 缓存精度', default: 'f16', group: 'memory' },
  { flag: '--cache-type-v', label: 'V 缓存精度', default: 'f16', group: 'memory' },
]

/** 首屏直接展示的高频参数，其余收进下拉框。 */
export const QUICK_LAUNCH_ARGS = LAUNCH_ARG_PRESETS.slice(0, 8)

const NEGATIVE_NUMBER = /^-\d+(?:\.\d+)?$/

/** 与 Rust split_extra_args 一致，按空格切分但保留引号内的空白。 */
export function parseLaunchArgs(raw: string): string[] {
  const out: string[] = []
  let current = ''
  let quote: '"' | "'" | null = null
  let escaping = false
  for (const ch of raw) {
    if (escaping) {
      current += ch
      escaping = false
      continue
    }
    if (ch === '\\' && quote !== "'") {
      escaping = true
      continue
    }
    if (quote) {
      if (ch === quote) quote = null
      else current += ch
      continue
    }
    if (ch === '"' || ch === "'") {
      quote = ch
      continue
    }
    if (/\s/.test(ch)) {
      if (current) out.push(current)
      current = ''
      continue
    }
    current += ch
  }
  if (current) out.push(current)
  return out
}

/** 拼回可直接填入输入框的字符串；含空白的取值自动加引号。 */
export function formatLaunchArgs(tokens: string[]): string {
  return tokens.map((token) => {
    const escaped = token.replace(/\\/g, '\\\\').replace(/"/g, '\\"')
    return /\s/.test(token) ? `"${escaped}"` : escaped
  }).join(' ')
}

/** 负数（如 --seed -1）也是合法取值，不能当作下一个开关。 */
function consumesValue(token: string | undefined): boolean {
  return token !== undefined && (!token.startsWith('-') || NEGATIVE_NUMBER.test(token))
}

/** 返回 undefined 表示未设置；已设置但没有取值时返回空字符串。 */
export function findLaunchArg(tokens: string[], flag: string): string | undefined {
  for (let index = 0; index < tokens.length; index += 1) {
    if (tokens[index] !== flag) continue
    const next = tokens[index + 1]
    return consumesValue(next) ? next : ''
  }
  return undefined
}

export function removeLaunchArg(tokens: string[], flag: string): string[] {
  const out: string[] = []
  for (let index = 0; index < tokens.length; index += 1) {
    if (tokens[index] === flag) {
      if (consumesValue(tokens[index + 1])) index += 1
      continue
    }
    out.push(tokens[index])
  }
  return out
}

export function setLaunchArg(tokens: string[], flag: string, value: string): string[] {
  const next = removeLaunchArg(tokens, flag)
  next.push(flag)
  const trimmed = value.trim()
  if (trimmed) next.push(trimmed)
  return next
}
