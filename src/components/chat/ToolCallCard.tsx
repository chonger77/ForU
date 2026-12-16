import { useEffect, useRef, useState } from 'react'
import type { ToolCallEntry } from '../../lib/types'
import { toolCategoryLabel, toolCategoryOf, toolDisplayName } from '../../lib/agentTools'
import { errorMessage, ipc } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ChevronRightIcon, SearchIcon, WrenchIcon } from '../ui/icons'

interface SearchHit {
  title: string
  url: string
  snippet: string
}

interface PlanStep {
  title: string
  status: 'pending' | 'in_progress' | 'completed'
}

interface FileToolResult {
  path?: string
  error?: string
  preview?: string
  diff?: string
  stdout?: string
  stderr?: string
  action?: string
  replacements?: number
  exitCode?: number | null
  timedOut?: boolean
  added?: number
  removed?: number
  backup?: string
  edits?: number
  fallback?: string | null
  count?: number
  startLine?: number
  endLine?: number
  totalLines?: number
  truncated?: boolean
  /** find_references：定义处 / 调用处数量。 */
  references?: number
  definitions?: number
  total?: number
  completed?: number
  steps?: PlanStep[]
  /** 子智能体：任务描述、轮次、读过的文件与结论。 */
  task?: string
  rounds?: number
  filesRead?: string[]
  summary?: string
  files?: {
    path?: string
    action?: string
    added?: number
    removed?: number
    backup?: string
    startLine?: number
    endLine?: number
    totalLines?: number
    truncated?: boolean
  }[]
  errors?: { path?: string; error?: string }[]
  commits?: string[]
  from?: string
  finalUrl?: string
  chars?: number
  /** MCP 工具返回内容。 */
  content?: string
  isError?: boolean
  server?: string
  tool?: string
}

const TOOL_LABELS: Record<string, string> = {
  update_plan: '更新计划',
  list_files: '浏览目录',
  read_file: '读取文件',
  search_files: '搜索代码',
  code_index: '查看符号',
  find_references: '查找引用',
  read_many_files: '批量读取',
  git_status: 'Git 状态',
  git_diff: 'Git Diff',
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
  delegate_task: '子智能体',
}

/** 智能体工具集合：这些调用会归入「智能体活动」时间线。 */
function searchHits(value: unknown): { query: string; results: SearchHit[] } | null {
  if (!value || typeof value !== 'object' || !Array.isArray((value as { results?: unknown }).results)) {
    return null
  }
  const data = value as { query?: unknown; results: unknown[] }
  return {
    query: typeof data.query === 'string' ? data.query : '',
    results: data.results.filter((item): item is SearchHit =>
      !!item && typeof item === 'object' &&
      typeof (item as SearchHit).title === 'string' &&
      typeof (item as SearchHit).url === 'string',
    ),
  }
}

function pretty(value: unknown): string {
  if (value === null || value === undefined) return '—'
  if (typeof value === 'string') return value
  try {
    return JSON.stringify(value, null, 2)
  } catch {
    return String(value)
  }
}

function argsOf(call: ToolCallEntry): Record<string, unknown> {
  return call.arguments && typeof call.arguments === 'object'
    ? call.arguments as Record<string, unknown>
    : {}
}

function str(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

/** 折叠状态下的一行摘要：动词 + 目标 + 关键结果。 */
function summarize(call: ToolCallEntry, result: FileToolResult): { target: string; meta: string } {
  const args = argsOf(call)
  if (call.name.startsWith('mcp__')) {
    return { target: result.server || call.name.split('__')[1] || '', meta: result.tool || '' }
  }
  switch (call.name) {
    case 'update_plan': {
      const steps = result.steps ?? []
      const done = result.completed ?? steps.filter((s) => s.status === 'completed').length
      return { target: '任务步骤', meta: `${done}/${result.total ?? steps.length} 已完成` }
    }
    case 'list_files':
      return { target: str(args.path) || '工作区根目录', meta: result.count != null ? `${result.count} 项` : '' }
    case 'read_file': {
      const end = typeof result.preview === 'string' ? result.preview.split('\n').length : 0
      return { target: str(args.path), meta: end > 0 ? `${end} 行` : '' }
    }
    case 'search_files':
      return {
        target: `“${str(args.query)}”`,
        meta: result.count != null ? `${result.count} 处命中` : '',
      }
    case 'code_index': {
      const path = str(args.path)
      const query = str(args.query)
      return {
        target: path || (query ? `“${query}”` : '工作区符号'),
        meta: result.count != null ? `${result.count} 个符号` : '',
      }
    }
    case 'find_references': {
      const refs = typeof result.references === 'number' ? result.references : 0
      return {
        target: `“${str(args.symbol)}”`,
        meta: result.count != null ? `${result.count} 处（定义 ${result.definitions ?? 0} / 调用 ${refs}）` : '',
      }
    }
    case 'read_many_files':
      return {
        target: `${result.count ?? result.files?.length ?? 0} 个文件`,
        meta: `${result.errors?.length ? `${result.errors.length} 个失败` : ''}${result.truncated ? ' · 已截断' : ''}`,
      }
    case 'git_log':
      return {
        target: str(args.path) || '提交历史',
        meta: result.count != null ? `${result.count} 条` : '',
      }
    case 'web_fetch':
      return {
        target: str(result.finalUrl ?? args.url),
        meta: result.chars != null ? `${result.chars} 字` : '',
      }
    case 'move_file':
    case 'copy_file':
      return {
        target: `${str(result.from ?? args.from)} → ${str(result.path ?? args.to)}`,
        meta: result.backup ? '原目标已备份' : '',
      }
    case 'make_dir':
      return {
        target: str(result.path ?? args.path),
        meta: result.action === 'created' ? '新建' : '已存在',
      }
    case 'write_file':
    case 'edit_file':
    case 'delete_file': {
      const added = result.added ?? 0
      const removed = result.removed ?? 0
      const delta = added || removed ? `+${added} −${removed}` : ''
      const batch = (result.edits ?? 0) > 1 ? ` · ${result.edits} 处编辑` : ''
      return { target: str(args.path), meta: `${delta}${batch}` }
    }
    case 'git_status':
      return {
        target: str((result as { branch?: unknown }).branch) || '工作区',
        meta: result.count != null ? `${result.count} 处改动` : '',
      }
    case 'git_diff':
      return {
        target: str(args.path) || (args.staged ? '已暂存区' : '工作区'),
        meta: result.truncated ? '已截断' : '',
      }
    case 'run_command': {
      const code = result.exitCode
      const meta = result.timedOut
        ? '超时终止'
        : code == null
          ? ''
          : code === 0
            ? '退出码 0'
            : `退出码 ${code}`
      return { target: str(args.command), meta }
    }
    case 'delegate_task': {
      const rounds = result.rounds ?? 0
      const read = result.filesRead?.length ?? 0
      return {
        target: result.task ?? str(args.task),
        meta: rounds > 0 ? `${rounds} 轮 · 查阅 ${read} 个文件` : '',
      }
    }
    case 'apply_patch': {      const files = result.files ?? []
      const added = result.added ?? 0
      const removed = result.removed ?? 0
      const created = files.filter((file) => file.action === 'created').length
      const delta = added || removed ? ` · +${added} −${removed}` : ''
      return {
        target: `${result.total ?? files.length} 个文件`,
        meta: `${created > 0 ? `新建 ${created} · ` : ''}${files.length - created} 修改${delta}`,
      }
    }
    default:
      return { target: '', meta: '' }
  }
}

/** token 数的紧凑写法：1234 → 1.2k。 */
function formatTokens(value: number): string {
  if (value >= 1000) return `${(value / 1000).toFixed(1)}k`
  return String(value)
}

/** 本步所在轮次的推理消耗：prompt + completion。 */
function stepTokens(call: ToolCallEntry): string {
  const usage = call.usage
  if (!usage) return ''
  const total = (usage.promptTokens ?? 0) + (usage.completionTokens ?? 0)
  return total > 0 ? `${formatTokens(total)} tok` : ''
}

function openLink(url: string) {  void ipc.openExternal(url).catch((error) => {
    useUiStore.getState().toast('error', `打开链接失败：${errorMessage(error)}`)
  })
}

/** 统一 diff 渲染：以 `+ `/`- ` 前缀区分增删行，供工具卡片与「本轮变更」复用。 */
export function DiffView({ text }: { text: string }) {
  const lines = text.split('\n')
  return (
    <div className="agent-diff">
      {lines.map((line, index) => {
        const kind = line.startsWith('+ ') ? 'add' : line.startsWith('- ') ? 'del' : 'ctx'
        return (
          <div className={`agent-diff__line agent-diff__line--${kind}`} key={`${index}-${line.slice(0, 12)}`}>
            {line || ' '}
          </div>
        )
      })}
    </div>
  )
}

function PlanView({ steps }: { steps: PlanStep[] }) {
  return (
    <ol className="agent-plan">
      {steps.map((step, index) => (
        <li className={`agent-plan__item agent-plan__item--${step.status}`} key={`${index}-${step.title}`}>
          <span className="agent-plan__mark">
            {step.status === 'completed' ? '✓' : step.status === 'in_progress' ? '▶' : '○'}
          </span>
          <span className="agent-plan__title">{step.title}</span>
        </li>
      ))}
    </ol>
  )
}

export function ToolCallCard({ call }: { call: ToolCallEntry }) {
  const [expanded, setExpanded] = useState(false)
  const failed =
    call.status === 'failed' ||
    (!!call.result &&
      typeof call.result === 'object' &&
      typeof (call.result as { error?: unknown }).error === 'string')
  const running = call.status === 'running'
  const hits = call.name === 'web_search' ? searchHits(call.result) : null
  const result = (call.result && typeof call.result === 'object' ? call.result : {}) as FileToolResult
  const mcpTool = call.name.startsWith('mcp__') ? call.name.split('__').slice(2).join('__') : ''
  const meta = call.meta && typeof call.meta === 'object' ? call.meta : null
  const category = toolCategoryOf(call)
  // 优先后端 displayName；TOOL_LABELS 只服务无 meta 的旧历史数据，不是第二份名单。
  const label = toolDisplayName(call, TOOL_LABELS[call.name] ?? (hits ? '联网搜索' : undefined))
  // 类别标签只在有真实依据（后端 meta 或 mcp__ 前缀）时出现，不凭猜测给旧数据贴标签。
  const categoryText = meta || mcpTool ? toolCategoryLabel(category) : ''
  const summary = summarize(call, result)
  const hasBody =
    !!result.error ||
    !!result.preview ||
    !!result.diff ||
    !!result.stdout ||
    !!result.stderr ||
    !!result.steps ||
    !!result.summary ||
    call.result !== undefined

  const statusText = running ? '执行中' : failed ? '失败' : '完成'
  const tokens = stepTokens(call)
  const duration = call.durationMs != null
    ? call.durationMs >= 1000
      ? `${(call.durationMs / 1000).toFixed(1)}s`
      : `${Math.max(1, Math.round(call.durationMs))}ms`
    : ''

  // 单步撤销：写/改/删文件成功后可用备份恢复；新建文件则删除。
  const canUndo =
    !running &&
    !failed &&
    (call.name === 'write_file' || call.name === 'edit_file' || call.name === 'delete_file') &&
    typeof result.path === 'string' &&
    result.path.length > 0
  const [undoBusy, setUndoBusy] = useState(false)
  const [undone, setUndone] = useState(false)

  // 命令实时输出：结果到达前持续展示（取消时也保留已产出的部分日志）。
  const live = call.liveOutput
  const liveText = live
    ? [live.stdout, live.stderr.trim() ? `[stderr]\n${live.stderr}` : '']
        .filter((part) => part.trim().length > 0)
        .join('\n')
    : ''
  const liveRef = useRef<HTMLPreElement | null>(null)
  useEffect(() => {
    const node = liveRef.current
    if (node) node.scrollTop = node.scrollHeight
  }, [liveText])

  const undo = async () => {
    const sessionId = useChatStore.getState().currentId
    if (!sessionId || !result.path) return
    setUndoBusy(true)
    try {
      const outcome = await ipc.agentUndoBatch(sessionId, [{
        path: result.path,
        backup: typeof result.backup === 'string' ? result.backup : null,
        action: call.name === 'write_file' && result.action === 'created' ? 'created' : 'edited',
      }])
      if (outcome.errors.length > 0) {
        useUiStore.getState().toast('error', outcome.errors[0])
      } else {
        setUndone(true)
        useUiStore.getState().toast(
          'success',
          outcome.deleted > 0 ? '已删除这次新建的文件' : '已恢复这次修改前的文件内容',
        )
      }
    } catch (error) {
      useUiStore.getState().toast('error', `撤销失败：${errorMessage(error)}`)
    } finally {
      setUndoBusy(false)
    }
  }

  return (
    <div className={`tool-card tool-card--agent tool-card--cat-${category}${failed ? ' tool-card--error' : ''}${running ? ' tool-card--running' : ''}`}>
      <button
        type="button"
        className="tool-card__head"
        aria-expanded={expanded}
        onClick={() => hasBody && setExpanded((v) => !v)}
      >
        <span className={`tool-card__icon${running ? ' tool-card__icon--spin' : ''}`}>
          {hits ? <SearchIcon size={13} /> : <WrenchIcon size={13} />}
        </span>
        <span className="tool-card__label">{label}</span>
        {categoryText ? <span className="tool-card__kind" title={`操作类别：${toolCategoryLabel(category)}`}>{categoryText}</span> : null}
        <span className="tool-card__name" title={`实际调用：${call.name}`}>{call.name}</span>
        {summary.target ? <span className="tool-card__target" title={summary.target}>{summary.target}</span> : null}
        {summary.meta ? <span className="tool-card__meta">{summary.meta}</span> : null}
        <span className="tool-card__status">{statusText}</span>
        {tokens ? (
          <span
            className="tool-card__tokens"
            title={`本步推理消耗：prompt ${call.usage?.promptTokens ?? '—'} · completion ${call.usage?.completionTokens ?? '—'}${
              call.usage?.cachedTokens != null ? ` · 缓存命中 ${call.usage.cachedTokens}` : ''
            }`}
          >
            {tokens}
          </span>
        ) : null}
        {duration ? <span className="tool-card__duration">{duration}</span> : null}
        {hasBody ? (
          <ChevronRightIcon
            size={12}
            className={`tool-card__chevron${expanded ? ' spin-180' : ''}`}
          />
        ) : null}
      </button>

      {liveText ? (
        <pre className="tool-card__live" ref={liveRef}>
          {liveText}
        </pre>
      ) : null}

      {canUndo || undone ? (
        <div className="tool-card__actions">
          <button
            type="button"
            className="tool-card__undo"
            disabled={undoBusy || undone}
            onClick={() => void undo()}
            title={undone ? '这次修改已撤销' : '用操作前的备份恢复这个文件'}
          >
            {undone ? '已撤销' : undoBusy ? '撤销中…' : '撤销'}
          </button>
        </div>
      ) : null}

      {!expanded && result.error ? (
        <div className="tool-card__error">{result.error}</div>
      ) : null}

      {expanded ? (
        hits ? (
          <div className="tool-card__search">
            {hits.query ? <div className="tool-card__query">搜索词：{hits.query}</div> : null}
            {hits.results.map((hit, index) => (
              <div className="tool-card__hit" key={`${hit.url}-${index}`}>
                <a
                  href={hit.url}
                  onClick={(event) => {
                    event.preventDefault()
                    openLink(hit.url)
                  }}
                >
                  <span className="tool-card__hit-index">[{index + 1}]</span> {hit.title}
                </a>
                {hit.snippet ? <small>{hit.snippet}</small> : null}
              </div>
            ))}
          </div>
        ) : call.name === 'read_many_files' && result.files ? (
          <div className="tool-card__body tool-card__body--pad">
            <div className="tool-card__note">
              批量读取 {result.count ?? result.files.length} 个文件
              {result.truncated ? '（按预算截断）' : ''}
            </div>
            {result.files.map((file, index) => (
              <div className="tool-card__note" key={`${file.path}-${index}`}>
                {file.path} · 第 {file.startLine}–{file.endLine ?? file.startLine} 行 / 共{' '}
                {file.totalLines} 行{file.truncated ? '（截断）' : ''}
              </div>
            ))}
            {result.errors?.length ? (
              <div className="tool-card__error">
                {result.errors.map((item) => `${item.path ?? ''}：${item.error ?? ''}`).join('\n')}
              </div>
            ) : null}
          </div>
        ) : call.name === 'git_log' && result.commits ? (
          <div className="tool-card__body tool-card__body--pad">
            {result.commits.length === 0 ? (
              <div className="tool-card__note">没有提交记录</div>
            ) : (
              result.commits.map((line, index) => (
                <div className="tool-card__note" key={`${index}-${line}`}>
                  {line}
                </div>
              ))
            )}
          </div>
        ) : typeof result.content === 'string' ? (
          <div className="tool-card__body tool-card__body--pad">
            <pre className="tool-card__pre">{result.content}</pre>
          </div>
        ) : result.steps ? (
          <div className="tool-card__body tool-card__body--pad">
            <PlanView steps={result.steps} />
          </div>
        ) : result.summary ? (
          <div className="tool-card__body tool-card__body--pad">
            <div className="tool-card__note">
              任务：{result.task ?? str(argsOf(call).task)}
              {result.filesRead && result.filesRead.length > 0
                ? ` · 查阅：${result.filesRead.join('、')}`
                : ''}
            </div>
            <pre className="tool-card__pre">{result.summary}</pre>
          </div>
        ) : result.diff ? (
          <div className="tool-card__body tool-card__body--pad">
            {result.backup ? <div className="tool-card__note">原文件已备份：{String(result.backup)}</div> : null}
            {result.fallback ? (
              <div className="tool-card__note">原文空白与文件不一致，已按实际内容定位（{result.fallback}）</div>
            ) : null}
            <DiffView text={result.diff} />
          </div>
        ) : result.preview ? (
          <div className="tool-card__body tool-card__body--pad">
            <div className="tool-card__args">
              参数：<span className="mono">{pretty(call.arguments)}</span>
            </div>
            {result.startLine && result.totalLines ? (
              <div className="tool-card__note">
                第 {result.startLine}–{result.endLine ?? result.startLine} 行 / 共 {result.totalLines} 行
                {result.truncated ? '（已截断，可用 offset/limit 继续读取）' : ''}
              </div>
            ) : null}
            <pre className="tool-card__pre">{result.preview}</pre>
          </div>
        ) : result.stdout || result.stderr ? (
          <pre className="tool-card__body">
            {result.stdout?.trim() ? result.stdout : ''}
            {result.stderr?.trim() ? `\n[stderr]\n${result.stderr}` : ''}
          </pre>
        ) : result.error ? (
          <div className="tool-card__error">{result.error}</div>
        ) : (
          <pre className="tool-card__body">
            {`参数\n${pretty(call.arguments)}\n\n结果\n${call.result === undefined ? '（执行中…）' : pretty(call.result)}`}
          </pre>
        )
      ) : null}
    </div>
  )
}
