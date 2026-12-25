import { useState } from 'react'
import type { ToolCallEntry, UndoItem } from '../../lib/types'
import { isActivityTool, toolDisplayName } from '../../lib/agentTools'
import { collectStats, patchFilesOf } from '../../lib/agentStats'
import { errorMessage, ipc } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { undoKey, useUndoStore } from '../../stores/undo'
import { ChevronRightIcon } from '../ui/icons'
import { CommitCheck } from './CommitCheck'
import { RoundChanges } from './RoundChanges'
import { ToolCallCard } from './ToolCallCard'
import { needsUndoConfirm, UndoConfirmDialog } from './UndoConfirmDialog'
import { BaseButton } from "../ui/BaseButton"

const VERB: Record<string, string> = {
  update_plan: '整理计划',
  delegate_task: '委派调查',
  list_files: '浏览目录',
  read_file: '读取文件',
  search_files: '搜索代码',
  code_index: '查看符号',
  find_references: '查找引用',
  read_many_files: '批量读取',
  git_status: '查看 Git 状态',
  git_diff: '查看 Git Diff',
  git_log: '提交历史',
  web_fetch: '抓取网页',
  move_file: '移动文件',
  copy_file: '复制文件',
  make_dir: '创建目录',
  write_file: '写入文件',
  edit_file: '修改文件',
  apply_patch: '应用补丁',
  delete_file: '删除文件',
  run_command: '执行命令',
}

function argsOf(call: ToolCallEntry): Record<string, unknown> {
  return (call.arguments && typeof call.arguments === 'object'
    ? call.arguments
    : {}) as Record<string, unknown>
}

function targetOf(call: ToolCallEntry): string {
  const args = argsOf(call)
  if (call.name === 'apply_patch') {
    const patches = Array.isArray(args.patches) ? args.patches.length : 0
    return patches > 0 ? `${patches} 个文件` : ''
  }
  if (call.name === 'code_index') {
    const path = typeof args.path === 'string' ? args.path : ''
    const query = typeof args.query === 'string' ? args.query : ''
    return path || (query ? `“${query}”` : '工作区符号')
  }
  if (call.name === 'find_references') {
    return typeof args.symbol === 'string' ? `“${args.symbol}”` : ''
  }
  if (call.name === 'delegate_task') {
    return typeof args.task === 'string' ? args.task : ''
  }
  if (call.name === 'read_many_files') {
    const paths = Array.isArray(args.paths) ? args.paths.length : 0
    return paths > 0 ? `${paths} 个文件` : ''
  }
  if (call.name === 'git_status' || call.name === 'git_diff' || call.name === 'git_log') {
    return typeof args.path === 'string' && args.path ? args.path : '工作区'
  }
  if (call.name === 'web_fetch') {
    return typeof args.url === 'string' ? args.url : ''
  }
  if (call.name === 'move_file' || call.name === 'copy_file') {
    const from = typeof args.from === 'string' ? args.from : ''
    const to = typeof args.to === 'string' ? args.to : ''
    return from && to ? `${from} → ${to}` : from || to
  }
  const value =
    call.name === 'run_command'
      ? args.command
      : call.name === 'search_files'
        ? args.query
        : args.path
  return typeof value === 'string' ? value : ''
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${Math.max(1, Math.round(ms))}ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`
  const minutes = Math.floor(ms / 60_000)
  const seconds = Math.round((ms % 60_000) / 1000)
  return `${minutes}m ${seconds}s`
}

/** 本轮撤销条目：同一文件只取第一次操作（created 无备份 → 删除；其余用首次备份恢复）。 */
function undoItemsOf(calls: ToolCallEntry[]): UndoItem[] {
  const seen = new Map<string, UndoItem>()
  for (const call of calls) {
    if (call.name !== 'write_file' && call.name !== 'edit_file' && call.name !== 'apply_patch' && call.name !== 'delete_file') continue
    if (call.status === 'failed') continue
    const result = (call.result && typeof call.result === 'object'
      ? call.result
      : {}) as Record<string, unknown>
    if (typeof result.error === 'string') continue
    if (call.name === 'apply_patch') {
      for (const file of patchFilesOf(result)) {
        const path = typeof file.path === 'string' ? file.path : ''
        if (!path || seen.has(path)) continue
        seen.set(path, {
          path,
          backup: typeof file.backup === 'string' ? file.backup : null,
          action: file.action === 'created' ? 'created' : 'edited',
        })
      }
      continue
    }
    const path = typeof result.path === 'string' ? result.path : ''
    if (!path || seen.has(path)) continue
    const backup = typeof result.backup === 'string' ? result.backup : null
    const created = call.name === 'write_file' && result.action === 'created'
    seen.set(path, { path, backup, action: created ? 'created' : 'edited' })
  }
  return [...seen.values()]
}

/** 把一串智能体工具调用组织成「任务摘要 + 可展开的完整执行记录」。 */
export function AgentActivity({
  calls,
  streaming,
  elapsedMs,
  messageId,
}: {
  calls: ToolCallEntry[]
  streaming?: boolean
  elapsedMs?: number | null
  /** 所属助手消息 id：用于判断「继续执行」是否挂在这一轮上。 */
  messageId?: string
}) {
  // 统计/撤销只看后端标记 inActivity 的工具；MCP/未知工具/旧数据仍完整进入执行时间线。
  const agentCalls = calls.filter(isActivityTool)
  const running = calls.find((call) => call.status === 'running')
  const continueFor = useChatStore((s) => s.continueFor)
  /** 写操作后自动诊断的结果：非空时出现「诊断」入口。 */
  const diagnostics = useChatStore((s) => s.diagnostics)
  const lastAssistantId = useChatStore((s) => {
    for (let i = s.messages.length - 1; i >= 0; i--) {
      if (s.messages[i].role === 'assistant') return s.messages[i].id
    }
    return ''
  })
  const [expanded, setExpanded] = useState(false)
  /** 提交前检查与自动诊断合并到同一个面板：git 改动 + 结构化诊断 + 测试闭环。 */
  const [checkOpen, setCheckOpen] = useState(false)
  /** 撤销涉及新建文件删除时先弹确认，其余走备份恢复。 */
  const [pendingUndo, setPendingUndo] = useState<UndoItem[] | null>(null)
  const sessionId = useChatStore((s) => s.currentId)
  const undoneMap = useUndoStore((s) => s.undone)
  const busyMap = useUndoStore((s) => s.busy)

  if (calls.length === 0) return null

  const undoItems = undoItemsOf(agentCalls)
  const undoKeys = sessionId ? undoItems.map((item) => undoKey(sessionId, item.path)) : []
  const undone = undoKeys.length > 0 && undoKeys.every((key) => undoneMap[key])
  const undoBusy = undoKeys.some((key) => busyMap[key])
  // 诊断报告是当前工作区的全局状态：只有最新一轮且含写操作的消息才显示错误/警告徽标，
  // 否则所有历史轮次的「检查」按钮都会错误地挂上同一个错误数。
  const showDiagnosticsBadge = Boolean(
    diagnostics && messageId && messageId === lastAssistantId && undoItems.length > 0,
  )
  // 轮次耗尽提示只对「产生它的这条消息」生效；新一轮开始后自动失效。
  const canContinue = !running && !streaming && !!messageId && continueFor === messageId
  const continueRound = () => {
    const settings = useSettingsStore.getState().settings
    // 零宽前缀标记这是「从已有工具轨迹续跑」，后端据此注入续跑指令，
    // 避免模型把上一段读文件/跑测试的工作重做一遍。
    void useChatStore.getState().send('\u200Bforu:continue\u200B', settings)
  }
  const requestUndoRound = () => {
    const sid = useChatStore.getState().currentId
    // 已由逐文件入口撤销过的文件不再重复提交。
    const items = sid ? undoItems.filter((item) => !undoneMap[undoKey(sid, item.path)]) : []
    if (!sid || items.length === 0) return
    if (needsUndoConfirm(items)) setPendingUndo(items)
    else void undoRound(items)
  }

  const undoRound = async (items: UndoItem[]) => {
    const sid = useChatStore.getState().currentId
    if (!sid || items.length === 0) return
    const paths = items.map((item) => item.path)
    useUndoStore.getState().setBusy(sid, paths, true)
    try {
      const outcome = await ipc.agentUndoBatch(sid, items)
      if (outcome.errors.length > 0) {
        useUiStore.getState().toast('error', `部分文件未能撤销：${outcome.errors[0]}`)
      } else {
        useUndoStore.getState().markUndone(sid, paths)
        useUiStore.getState().toast(
          'success',
          `已撤销本轮修改：恢复 ${outcome.restored} 个文件${outcome.deleted > 0 ? `，删除 ${outcome.deleted} 个新建文件` : ''}`,
        )
      }
    } catch (error) {
      useUiStore.getState().toast('error', `撤销失败：${errorMessage(error)}`)
    } finally {
      useUndoStore.getState().setBusy(sid, paths, false)
    }
  }

  const stats = collectStats(agentCalls)
  /** 手动重跑诊断：不改对话，只刷新检查面板里的结构化结果。 */
  const refreshDiagnostics = async () => {
    const sid = useChatStore.getState().currentId
    if (!sid || !diagnostics) return
    try {
      const report = await ipc.workspaceDiagnostics(sid, diagnostics.command)
      useChatStore.setState({ diagnostics: report })
    } catch (error) {
      useUiStore.getState().toast('error', `诊断失败：${errorMessage(error)}`)
    }
  }
  // 本轮工具步骤的推理消耗：同一轮并行调用的 usage 相同，按元组去重后累加，
  // 避免把一次推理重复计到每个并行工具上。
  const tokenTotal = (() => {
    const seen = new Set<string>()
    let sum = 0
    for (const call of agentCalls) {
      const usage = call.usage
      if (!usage) continue
      const key = `${usage.promptTokens ?? 0}:${usage.completionTokens ?? 0}`
      if (key === '0:0' || seen.has(key)) continue
      seen.add(key)
      sum += (usage.promptTokens ?? 0) + (usage.completionTokens ?? 0)
    }
    return sum
  })()
  const done = calls.filter((call) => call.status !== 'running').length
  const totalMs =
    elapsedMs ?? calls.reduce((sum, call) => sum + (call.durationMs ?? 0), 0)
  // 优先显示后端 displayName；VERB 只服务没有 meta 的旧历史数据。
  const runningVerb = running ? toolDisplayName(running, VERB[running.name]) : ''
  const current = running ? `${runningVerb}${targetOf(running) ? ` ${targetOf(running)}` : ''}…` : ''

  const chips = [
    stats.created > 0 ? `创建 ${stats.created} 个文件` : '',
    stats.edited > 0 ? `编辑 ${stats.edited} 个文件` : '',
    stats.read > 0 ? `读取 ${stats.read} 个文件` : '',
    stats.commands > 0 ? `执行 ${stats.commands} 条命令` : '',
    stats.searches > 0 ? `搜索 ${stats.searches} 次` : '',
    stats.plans > 0 ? `更新计划 ${stats.plans} 次` : '',
    stats.failed > 0 ? `${stats.failed} 个失败` : '',
    tokenTotal > 0
      ? `推理 ${tokenTotal >= 1000 ? `${(tokenTotal / 1000).toFixed(1)}k` : tokenTotal} tokens`
      : '',
  ].filter(Boolean)

  return (
    <section className={`agent-activity${running ? ' agent-activity--running' : ''}`}>
      <BaseButton
        type="button"
        className="agent-activity__head"
        aria-expanded={expanded}
        onClick={() => setExpanded((value) => !value)}
      >
        <span className="agent-activity__pulse" aria-hidden="true" />
        <strong>{running ? '正在执行' : '执行过程'}</strong>
        <span className="agent-activity__summary">
          {running ? current : streaming ? '准备下一步…' : '已完成'}
        </span>
        <span className="agent-activity__stats">
          {done}/{calls.length} 步
          {totalMs > 0 ? ` · ${formatDuration(totalMs)}` : ''}
        </span>
        <ChevronRightIcon size={12} className={`agent-activity__chevron${expanded ? ' spin-180' : ''}`} />
      </BaseButton>

      <div className="agent-activity__chips">
        {chips.map((chip, index) => (
          <span
            className={`agent-chip${chip.includes('失败') ? ' agent-chip--danger' : ''}`}
            key={`${chip}-${index}`}
          >
            {chip}
          </span>
        ))}
        {!expanded && targetOf(calls[calls.length - 1]) ? (
          <span className="agent-chip agent-chip--muted" title={targetOf(calls[calls.length - 1])}>
            最近：{targetOf(calls[calls.length - 1])}
          </span>
        ) : null}
        {!running && undoItems.length > 0 ? (
          <BaseButton
            type="button"
            className="agent-chip agent-chip--action"
            disabled={undoBusy || undone}
            onClick={requestUndoRound}
            title="用本轮操作前的备份恢复所有被修改的文件"
          >
            {undone ? '已撤销本轮修改' : undoBusy ? '撤销中…' : '撤销本轮修改'}
          </BaseButton>
        ) : null}
        {canContinue ? (
          <BaseButton
            type="button"
            className="agent-chip agent-chip--action agent-chip--accent"
            onClick={continueRound}
            title="工具轮次已用完。点一下让模型带着现有上下文继续，不必重新描述需求"
          >
            继续执行
          </BaseButton>
        ) : null}
        <BaseButton
          type="button"
          className={`agent-chip agent-chip--action${checkOpen ? ' agent-chip--active' : ''}${
            !checkOpen && showDiagnosticsBadge && diagnostics && diagnostics.counts.error > 0 ? ' agent-chip--danger' : ''
          }`}
          onClick={() => setCheckOpen((value) => !value)}
          title="查看工作区诊断、git 改动并运行测试，失败可让模型修复后自动复跑"
        >
          {checkOpen
            ? '收起检查'
            : showDiagnosticsBadge && diagnostics && diagnostics.counts.error > 0
              ? `检查 · ${diagnostics.counts.error} 错误`
              : showDiagnosticsBadge && diagnostics && diagnostics.counts.warning > 0
                ? `检查 · ${diagnostics.counts.warning} 警告`
                : '提交前检查'}
        </BaseButton>
      </div>

      {checkOpen ? (
        <CommitCheck
          onClose={() => setCheckOpen(false)}
          autoDiagnostics={diagnostics}
          onRerunDiagnostics={refreshDiagnostics}
        />
      ) : null}

      <UndoConfirmDialog
        open={!!pendingUndo}
        items={pendingUndo ?? []}
        bulk
        onCancel={() => setPendingUndo(null)}
        onConfirm={() => { const items = pendingUndo ?? []; setPendingUndo(null); void undoRound(items) }}
      />

      <RoundChanges calls={calls} />
      {expanded ? (
        <div className="agent-steps__section">
          <div className="agent-steps__label">完整执行记录 · {calls.length} 步</div>
          <ol className="agent-steps">
            {calls.map((call, index) => (
              <li
                className={`agent-step${call.status === 'running' ? ' agent-step--running' : ''}${call.status === 'failed' ? ' agent-step--failed' : ''}`}
                key={call.id || `${call.name}-${index}`}
              >
                <span className="agent-step__rail" aria-hidden="true" />
                <span className="agent-step__index">{index + 1}</span>
                <div className="agent-step__body">
                  <ToolCallCard call={call} />
                </div>
              </li>
            ))}
          </ol>
        </div>
      ) : null}
    </section>
  )
}
