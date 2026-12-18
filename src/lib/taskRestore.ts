/**
 * P3.2 B6：任务安全恢复的纯展示逻辑。
 * 所有安全判定由服务端完成；前端只做标签、样式与默认勾选，不自行判断可否恢复。
 */

import type {
  RestoreDecision,
  RestoreExecution,
  RestoreFileResult,
  RestorePreview,
  RestoreRecord,
  RestoreSafety,
} from './types'

/** 安全等级 → 中文标签。 */
export function safetyLabel(safety: RestoreSafety | string): string {
  switch (safety) {
    case 'already_restored':
      return '已处于目标状态'
    case 'restorable':
      return '可恢复'
    case 'conflict':
      return '外部修改冲突'
    case 'skip':
      return '已跳过'
    default:
      return safety || '未知'
  }
}

/** 安全等级 → 样式后缀（用于 task-restore__status--*）。 */
export function safetyClass(safety: RestoreSafety | string): string {
  switch (safety) {
    case 'restorable':
      return 'restorable'
    case 'already_restored':
      return 'already'
    case 'conflict':
      return 'conflict'
    default:
      return 'skip'
  }
}

/** 默认仅勾选明确可恢复、且非推断记录的文件（冲突文件绝不默认选中）。 */
export function defaultSelectedPaths(preview: RestorePreview | null | undefined): string[] {
  if (!preview) return []
  return preview.decisions
    .filter((d) => d.canRestore && d.safety === 'restorable' && d.confidence === 'exact')
    .map((d) => d.filePath)
}

/** 该决策是否允许用户在二次确认后被勾选。 */
export function isSelectable(decision: RestoreDecision): boolean {
  return decision.canRestore && decision.confidence === 'exact'
}

/** 把选中的路径转换成执行请求项（携带预览时的当前 hash 以检测 TOCTOU）。 */
export function toExecuteItems(
  preview: RestorePreview,
  selected: ReadonlySet<string>,
): { filePath: string; previewCurrentHash: string | null }[] {
  return preview.decisions
    .filter((d) => selected.has(d.filePath))
    .map((d) => ({ filePath: d.filePath, previewCurrentHash: d.currentHash }))
}

/** 恢复执行结果 → 汇总文案。 */
export function executionSummary(exec: RestoreExecution | null | undefined): string {
  if (!exec) return ''
  return `成功 ${exec.restoredCount} · 跳过 ${exec.skippedCount} · 冲突 ${exec.conflictCount} · 失败 ${exec.failedCount}`
}

/** 结果状态 → 中文标签。 */
export function resultStatusLabel(status: string): string {
  switch (status) {
    case 'restored':
      return '已恢复'
    case 'already_restored':
      return '已是目标状态'
    case 'skipped':
      return '已跳过'
    case 'conflict':
      return '冲突/已阻止'
    case 'failed':
      return '失败'
    default:
      return status || '未知'
  }
}

/** hash 短显示（前 10 位）；无 hash 显示占位符。 */
export function shortHash(hash: string | null | undefined): string {
  if (!hash) return '—'
  return hash.length > 12 ? `${hash.slice(0, 12)}…` : hash
}

/** 恢复记录是否代表一次成功写回。 */
export function isRecordSuccess(record: RestoreRecord): boolean {
  return record.restoreStatus === 'restored'
}

/** 单文件结果是否真正改变了工作区。 */
export function isResultRestored(result: RestoreFileResult): boolean {
  return result.restoreStatus === 'restored' && !result.blocked
}
