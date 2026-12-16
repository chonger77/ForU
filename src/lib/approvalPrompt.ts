/** 审批卡的纯展示逻辑；从组件中拆出以便定向测试，并保持组件文件只导出组件。 */

import type { AgentApprovalRequest } from './types'

/** category 是后端已有的真实字段（'write' | 'run'），这里只做展示文案。 */
export function categoryLabel(category: AgentApprovalRequest['category']): string {
  return category === 'run' ? '命令执行' : '写入 / 改动'
}

function argsOf(request: AgentApprovalRequest): Record<string, unknown> {
  return request.args && typeof request.args === 'object'
    ? (request.args as Record<string, unknown>)
    : {}
}

/** 影响范围：只从后端已下发的参数里取真实目标，不推断、不补造。 */
export function affectedTargets(request: AgentApprovalRequest): string[] {
  const args = argsOf(request)
  const targets: string[] = []
  const path = typeof args.path === 'string' ? args.path : request.path
  const from = typeof args.from === 'string' ? args.from : ''
  const to = typeof args.to === 'string' ? args.to : ''
  const name = typeof args.name === 'string' ? args.name : ''
  if (from || to) {
    targets.push([from, to].filter(Boolean).join(' → '))
  } else if (path) {
    targets.push(path)
  } else if (name) {
    targets.push(name)
  }
  // 多文件补丁：后端 preview 已列出「写入/修改 + 路径」，这里再从真实参数补一份结构化列表。
  const patches = Array.isArray(args.patches) ? args.patches : []
  for (const patch of patches) {
    if (!patch || typeof patch !== 'object') continue
    const p = (patch as Record<string, unknown>).path
    if (typeof p === 'string' && p && !targets.includes(p)) targets.push(p)
  }
  return targets
}
