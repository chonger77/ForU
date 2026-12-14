import { useState } from 'react'
import type { ToolCallEntry, UndoItem } from '../../lib/types'
import { AGENT_TOOL_NAMES } from '../../lib/agentTools'
import { errorMessage, ipc } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { ChevronRightIcon } from '../ui/icons'
import { CommitCheck } from './CommitCheck'
import { DiagnosticsPanel } from './DiagnosticsPanel'
import { RoundChanges } from './RoundChanges'
import { ToolCallCard } from './ToolCallCard'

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

/** 补丁类结果里的文件条目。 */
interface PatchFileResult {
  path?: string
  action?: string
  backup?: string
}

function patchFilesOf(result: Record<string, unknown>): PatchFileResult[] {
  return Array.isArray(result.files)
    ? (result.files as PatchFileResult[]).filter((file) => !!file && typeof file.path === 'string')
    : []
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

interface Stats {
  created: number
  edited: number
  read: number
  commands: number
  searches: number
  plans: number
  failed: number
  paths: Set<string>
}

function collectStats(calls: ToolCallEntry[]): Stats {
  const stats: Stats = {
    created: 0,
    edited: 0,
    read: 0,
    commands: 0,
    searches: 0,
    plans: 0,
    failed: 0,
    paths: new Set(),
  }
  for (const call of calls) {
    const result = (call.result && typeof call.result === 'object' ? call.result : {}) as Record<string, unknown>
    const path = typeof argsOf(call).path === 'string' ? String(argsOf(call).path) : targetOf(call)
    if (call.status === 'failed' || typeof result.error === 'string') stats.failed += 1
    if (call.name.startsWith('mcp__')) {
      stats.searches += 1
      continue
    }
    switch (call.name) {
      case 'write_file':
        stats.created += 1
        stats.paths.add(path)
        break
      case 'edit_file':
      case 'delete_file':
        stats.edited += 1
        stats.paths.add(path)
        break
      case 'apply_patch': {
        // 一次补丁可能新建 + 修改多个文件：按每个文件的实际动作分别计数。
        const files = patchFilesOf(result)
        if (files.length === 0) {
          stats.edited += 1
          break
        }
        for (const file of files) {
          if (file.action === 'created') stats.created += 1
          else stats.edited += 1
          if (file.path) stats.paths.add(file.path)
        }
        break
      }
      case 'read_file':
      case 'read_many_files':
      case 'git_status':
      case 'git_diff':
      case 'git_log':
        stats.read += 1
        break
      case 'run_command':
        stats.commands += 1
        break
      case 'search_files':
      case 'code_index':
      case 'find_references':
      case 'web_fetch':
      case 'delegate_task':
        stats.searches += 1
        break
      case 'move_file':
      case 'copy_file':
      case 'make_dir': {
        stats.edited += 1
        const target = typeof (call.result as Record<string, unknown> | undefined)?.path === 'string'
          ? String((call.result as Record<string, unknown>).path)
          : path
        if (target) stats.paths.add(target)
        break
      }
      case 'update_plan':
        stats.plans += 1
        break
      default:
        break
    }
  }
  return stats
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
  const agentCalls = calls.filter(
    (call) => AGENT_TOOL_NAMES.has(call.name) || call.name.startsWith('mcp__'),
  )
  const running = agentCalls.find((call) => call.status === 'running')
  const continueFor = useChatStore((s) => s.continueFor)
  /** 写操作后自动诊断的结果：非空时出现「诊断」入口。 */
  const diagnostics = useChatStore((s) => s.diagnostics)
  const [expanded, setExpanded] = useState(false)
  const [undoBusy, setUndoBusy] = useState(false)
  const [undone, setUndone] = useState(false)
  /** 提交前检查面板：git 改动 + 测试命令闭环。 */
  const [checkOpen, setCheckOpen] = useState(false)
  /** 自动诊断面板：按文件定位错误并可一键修复。 */
  const [diagOpen, setDiagOpen] = useState(false)
  const [diagBusy, setDiagBusy] = useState(false)

  if (agentCalls.length === 0) return null

  const undoItems = undoItemsOf(agentCalls)
  // 轮次耗尽提示只对「产生它的这条消息」生效；新一轮开始后自动失效。
  const canContinue = !running && !streaming && !!messageId && continueFor === messageId
  const continueRound = () => {
    const settings = useSettingsStore.getState().settings
    // 零宽前缀标记这是「从已有工具轨迹续跑」，后端据此注入续跑指令，
    // 避免模型把上一段读文件/跑测试的工作重做一遍。
    void useChatStore.getState().send('\u200Bforu:continue\u200B', settings)
  }
  const undoRound = async () => {
    const sessionId = useChatStore.getState().currentId
    if (!sessionId || undoItems.length === 0) return
    setUndoBusy(true)
    try {
      const outcome = await ipc.agentUndoBatch(sessionId, undoItems)
      if (outcome.errors.length > 0) {
        useUiStore.getState().toast('error', `部分文件未能撤销：${outcome.errors[0]}`)
      } else {
        setUndone(true)
        useUiStore.getState().toast(
          'success',
          `已撤销本轮修改：恢复 ${outcome.restored} 个文件${outcome.deleted > 0 ? `，删除 ${outcome.deleted} 个新建文件` : ''}`,
        )
      }
    } catch (error) {
      useUiStore.getState().toast('error', `撤销失败：${errorMessage(error)}`)
    } finally {
      setUndoBusy(false)
    }
  }

  const stats = collectStats(agentCalls)
  /** 手动重跑诊断：不改对话，只刷新面板里的结构化结果。 */
  const refreshDiagnostics = async () => {
    const sessionId = useChatStore.getState().currentId
    if (!sessionId || !diagnostics) return
    setDiagBusy(true)
    try {
      const report = await ipc.workspaceDiagnostics(sessionId, diagnostics.command)
      useChatStore.setState({ diagnostics: report })
    } catch (error) {
      useUiStore.getState().toast('error', `诊断失败：${errorMessage(error)}`)
    } finally {
      setDiagBusy(false)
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
  const done = agentCalls.filter((call) => call.status !== 'running').length
  const totalMs =
    elapsedMs ?? agentCalls.reduce((sum, call) => sum + (call.durationMs ?? 0), 0)
  const runningVerb = running
    ? VERB[running.name] ??
      (running.name.startsWith('mcp__')
        ? `MCP ${running.name.split('__').slice(2).join('__')}`
        : '处理')
    : ''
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
      <button
        type="button"
        className="agent-activity__head"
        aria-expanded={expanded}
        onClick={() => setExpanded((value) => !value)}
      >
        <span className="agent-activity__pulse" aria-hidden="true" />
        <strong>{running ? '正在执行' : '执行过程'}</strong>
        <span className="agent-activity__summary">
          {running ? current : streaming ? '准备下一步…' : chips[0] ?? '已完成'}
        </span>
        <span className="agent-activity__stats">
          {done}/{agentCalls.length} 步
          {totalMs > 0 ? ` · ${formatDuration(totalMs)}` : ''}
        </span>
        <ChevronRightIcon size={12} className={`agent-activity__chevron${expanded ? ' spin-180' : ''}`} />
      </button>

      <div className="agent-activity__chips">
        {chips.map((chip, index) => (
          <span
            className={`agent-chip${chip.includes('失败') ? ' agent-chip--danger' : ''}`}
            key={`${chip}-${index}`}
          >
            {chip}
          </span>
        ))}
        {!expanded && targetOf(agentCalls[agentCalls.length - 1]) ? (
          <span className="agent-chip agent-chip--muted" title={targetOf(agentCalls[agentCalls.length - 1])}>
            最近：{targetOf(agentCalls[agentCalls.length - 1])}
          </span>
        ) : null}
        {!running && undoItems.length > 0 ? (
          <button
            type="button"
            className="agent-chip agent-chip--action"
            disabled={undoBusy || undone}
            onClick={() => void undoRound()}
            title="用本轮操作前的备份恢复所有被修改的文件"
          >
            {undone ? '已撤销本轮修改' : undoBusy ? '撤销中…' : '撤销本轮修改'}
          </button>
        ) : null}
        {canContinue ? (
          <button
            type="button"
            className="agent-chip agent-chip--action agent-chip--accent"
            onClick={continueRound}
            title="工具轮次已用完。点一下让模型带着现有上下文继续，不必重新描述需求"
          >
            继续执行
          </button>
        ) : null}
        <button
          type="button"
          className={`agent-chip agent-chip--action${checkOpen ? ' agent-chip--active' : ''}`}
          onClick={() => setCheckOpen((value) => !value)}
          title="查看工作区 git 改动并运行测试，失败可让模型修复后自动复跑"
        >
          {checkOpen ? '收起检查' : '提交前检查'}
        </button>
        {diagnostics ? (
          <button
            type="button"
            className={`agent-chip agent-chip--action${diagOpen ? ' agent-chip--active' : ''}${
              diagnostics.counts.error > 0 ? ' agent-chip--danger' : ''
            }`}
            onClick={() => setDiagOpen((value) => !value)}
            title="写操作后自动运行项目诊断：按文件定位错误，可一键让模型修复"
          >
            {diagOpen
              ? '收起诊断'
              : diagnostics.counts.error > 0
                ? `诊断 · ${diagnostics.counts.error} 错误`
                : diagnostics.counts.warning > 0
                  ? `诊断 · ${diagnostics.counts.warning} 警告`
                  : '诊断 · 通过'}
          </button>
        ) : null}
      </div>

      {diagOpen && diagnostics ? (
        <DiagnosticsPanel
          report={diagnostics}
          busy={diagBusy || !!running}
          onRun={() => void refreshDiagnostics()}
        />
      ) : null}

      {checkOpen ? <CommitCheck onClose={() => setCheckOpen(false)} /> : null}

      <RoundChanges calls={agentCalls} />
      {expanded ? (
        <ol className="agent-steps">
          {agentCalls.map((call, index) => (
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
      ) : null}
    </section>
  )
}
