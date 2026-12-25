import { errorMessage } from './ipc'
import { useUiStore, type Toast } from '../stores/ui'

/**
 * 统一错误 toast 文案：`<prefix>：<detail>`，避免半角 `:`、全角 `：` 与无前缀混用。
 * 前缀不含冒号时不重复补；detail 已含前缀时也不叠加。
 */
export function formatErrorText(prefix: string, error: unknown): string {
  const detail = errorMessage(error)
  const cleanPrefix = prefix.replace(/[：:]\s*$/, '')
  if (!cleanPrefix) return detail
  if (detail.startsWith(`${cleanPrefix}：`) || detail.startsWith(`${cleanPrefix}:`)) return detail
  return `${cleanPrefix}：${detail}`
}

export function toastError(prefix: string, error: unknown, action?: Toast['action']) {
  useUiStore.getState().toast('error', formatErrorText(prefix, error), action)
}
