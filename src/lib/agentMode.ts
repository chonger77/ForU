import type { SessionConfig } from './types'

/** Agent 批准方式：由工作区权限 + 自动批准组合而成，避免两套开关各说各的。 */
export type AgentApprovalMode = 'ask' | 'edit' | 'auto'

export interface AgentModeOption {
  mode: AgentApprovalMode
  label: string
  /** 状态条上的短标签：不再重复「Agent」前缀。 */
  chip: string
  hint: string
}

/** 对标 Codex 的三档批准方式：手动审批 / 自动审批 / 完全访问。 */
export const AGENT_MODE_OPTIONS: AgentModeOption[] = [
  {
    mode: 'ask',
    label: '请求审查',
    chip: '只读',
    hint: '在沙箱中运行；执行敏感操作前先询问，不改动任何文件',
  },
  {
    mode: 'edit',
    label: '手动审批',
    chip: '需确认',
    hint: '能新建和修改文件，每次写入或执行命令前由你确认',
  },
  {
    mode: 'auto',
    label: '完全访问',
    chip: '自动',
    hint: '不经审批，直接改文件并运行命令（危险命令仍被拦截）',
  },
]

export function resolveAgentMode(config: SessionConfig | null): AgentApprovalMode {
  if (!config) return 'edit'
  if (config.agentPermission === 'read') return 'ask'
  if (config.agentPermission === 'full' && config.agentAutoApprove) return 'auto'
  return 'edit'
}

export function agentModePatchOf(mode: AgentApprovalMode): Partial<SessionConfig> {
  if (mode === 'ask') return { agentMode: true, agentPermission: 'read', agentAutoApprove: false }
  if (mode === 'auto') return { agentMode: true, agentPermission: 'full', agentAutoApprove: true }
  return { agentMode: true, agentPermission: 'edit', agentAutoApprove: false }
}

/**
 * 短别名：输入框的分组选择器直接以 resolveMode / patchOf 调用，
 * 与 resolveAgentMode / agentModePatchOf 是同一套逻辑，不另起分支。
 */
export const resolveMode = resolveAgentMode
export const patchOf = agentModePatchOf
