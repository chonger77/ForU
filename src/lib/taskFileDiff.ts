/**
 * P3.2 B5：任务文件差异的纯展示逻辑。
 * 与 IPC / 组件解耦，便于单测；不做任何历史内容拼接或猜测。
 */

import type { FileCurrentState, FileDiffSummary } from './types'

/** 差异状态 → 中文标签。 */
export function diffStatusLabel(status: string): string {
  switch (status) {
    case 'ready':
      return '可查看'
    case 'empty':
      return '无变化'
    case 'binary':
      return '二进制不支持'
    case 'too_large':
      return '文件过大'
    case 'read_error':
      return '读取失败'
    case 'hash_mismatch':
      return 'Hash 不一致'
    case 'no_snapshot':
      return '无历史内容'
    default:
      return status || '未知'
  }
}

/** 该差异是否具备可渲染的真实历史内容。 */
export function hasDiffContent(summary: FileDiffSummary | null | undefined): boolean {
  return !!summary && summary.status === 'ready' && summary.hasContent
}

/** 是否应显示明确的「无法查看」原因。 */
export function needsDiffNotice(summary: FileDiffSummary | null | undefined): boolean {
  return !!summary && !hasDiffContent(summary)
}

/** 当前文件一致性 → 中文标签。 */
export function currentStateLabel(state: string): string {
  switch (state) {
    case 'matching':
      return '与 Agent 最后状态一致'
    case 'changed':
      return '已被再次修改'
    case 'missing':
      return '当前文件不存在'
    case 'no_workspace':
      return '无工作区'
    case 'read_error':
      return '读取失败'
    default:
      return state || '未知'
  }
}

/** 当前文件一致性徽标的样式后缀。 */
export function currentStateClass(current: FileCurrentState | null | undefined): string {
  if (!current) return 'unknown'
  switch (current.state) {
    case 'matching':
      return 'matching'
    case 'changed':
      return 'changed'
    case 'missing':
      return 'missing'
    default:
      return 'unknown'
  }
}

/** 汇总一行摘要：+added / −removed。 */
export function diffCountLabel(summary: FileDiffSummary): string {
  if (!hasDiffContent(summary)) return ''
  const parts: string[] = []
  if (summary.added > 0) parts.push(`+${summary.added}`)
  if (summary.removed > 0) parts.push(`−${summary.removed}`)
  return parts.join(' ')
}
