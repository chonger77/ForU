import { useMemo, useState } from 'react'
import type { Diagnostic, DiagnosticReport } from '../../lib/types'
import { errorMessage, ipc } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { AlertIcon, ChevronRightIcon, PlayIcon, RefreshIcon } from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

/** 预览一次读取的上下文行数（目标行上下各 4 行）。 */
const PREVIEW_RADIUS = 4
/** 回灌模型的诊断条数上限：再多会挤掉真正要修的上下文。 */
const FIX_LINES = 20

const SEVERITY_LABEL: Record<string, string> = {
  error: '错误',
  warning: '警告',
  info: '提示',
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${Math.max(1, Math.round(ms))}ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`
  const minutes = Math.floor(ms / 60_000)
  const seconds = Math.round((ms % 60_000) / 1000)
  return `${minutes}m ${seconds}s`
}

function keyOf(item: Diagnostic, index: number): string {
  return `${item.file}:${item.line}:${item.column}:${index}`
}

/** 把结构化诊断整理成给模型的修复指令：位置 + 代码 + 消息，不带整段日志。 */
function buildFixPrompt(report: DiagnosticReport): string {
  const errors = report.diagnostics.filter((item) => item.severity === 'error')
  const warnings = report.diagnostics.filter((item) => item.severity === 'warning')
  const picked = [...errors, ...warnings].slice(0, FIX_LINES)
  const lines = [
    `自动诊断没有通过（${report.label}）：`,
    '```',
    `$ ${report.command}`,
    report.timedOut ? '命令超时被终止' : `退出码 ${report.exitCode ?? '未知'}`,
    '```',
    `共 ${report.counts.error} 个错误、${report.counts.warning} 个警告${
      report.total > report.diagnostics.length
        ? `（前 ${report.diagnostics.length} 条已解析，仅列出前 ${picked.length} 条）`
        : ''
    }：`,
    '```',
    ...picked.map(
      (item) =>
        `${item.file}:${item.line}:${item.column}${item.code ? ` [${item.code}]` : ''} ${item.severity}: ${item.message}`,
    ),
    '```',
  ]
  if (picked.length === 0 && report.rawExcerpt.trim()) {
    lines.push('原始输出摘要：', '```', report.rawExcerpt.slice(0, 3000), '```')
  }
  lines.push('请按上面的 `文件:行:列` 定位并直接修改工作区文件修复这些问题；修完不用自己再跑检查，会自动复验。')
  return lines.join('\n')
}

interface Snippet {
  /** 报告签名：报告更新后旧预览自动失效，不必用 effect 同步清理。 */
  sig: string
  key: string
  startLine: number
  lines: string[]
}

/**
 * 结构化诊断面板：按文件分组、按级别筛选，点击条目就地预览出错行，
 * 并可一键把结构化错误交给模型修复。
 *
 * 三处复用：执行过程里的自动诊断、提交前检查的失败结果、独立诊断入口。
 */
export function DiagnosticsPanel({
  report,
  busy,
  onRun,
  onFix,
  defaultOpen = true,
}: {
  report: DiagnosticReport | null
  /** 重新运行诊断时的忙碌状态（由调用方控制）。 */
  busy?: boolean
  /** 重新诊断；不传则不显示按钮。 */
  onRun?: () => void
  /** 一键让模型修复；不传则用当前会话自行发送。 */
  onFix?: (report: DiagnosticReport) => void | Promise<void>
  /** 文件分组默认是否展开。 */
  defaultOpen?: boolean
}) {
  const sessionId = useChatStore((state) => state.currentId)
  const streaming = useChatStore((state) => state.streaming)
  const [filter, setFilter] = useState<'all' | 'error' | 'warning'>('all')
  /** 展开的行：带报告签名，报告更新后自动失效。 */
  const [expanded, setExpanded] = useState<{ sig: string; key: string } | null>(null)
  const [snippet, setSnippet] = useState<Snippet | null>(null)
  const [loadingKey, setLoadingKey] = useState<string | null>(null)
  const [fixing, setFixing] = useState(false)
  /** 文件分组的展开状态：用「报告签名|文件」做键，新报告自动回到默认状态。 */
  const [fileOpen, setFileOpen] = useState<Record<string, boolean>>({})

  const diagnostics = useMemo(() => report?.diagnostics ?? [], [report])
  const counts = report?.counts ?? { error: 0, warning: 0, info: 0 }
  /** 当前报告签名：命令 + 耗时 + 条数足以区分两次运行。 */
  const reportSig = `${report?.command ?? ''}|${report?.durationMs ?? 0}|${diagnostics.length}`

  const groups = useMemo(() => {
    const shown = diagnostics.filter((item) =>
      filter === 'all' ? true : item.severity === filter,
    )
    const byFile = new Map<string, Diagnostic[]>()
    for (const item of shown) {
      const list = byFile.get(item.file) ?? []
      list.push(item)
      byFile.set(item.file, list)
    }
    return [...byFile.entries()]
      .map(([file, items]) => ({
        file,
        items,
        errors: items.filter((item) => item.severity === 'error').length,
        warnings: items.filter((item) => item.severity === 'warning').length,
      }))
      .sort((a, b) => b.errors - a.errors || b.items.length - a.items.length || a.file.localeCompare(b.file))
  }, [diagnostics, filter])

  // 诊断内容变化后，已展开的预览不再对应当前条目：用报告签名让它自然失效，
  // 不在 effect 里同步 setState（那会触发级联渲染，也不利于 Hook 规则检查）。
  const isExpanded = (key: string) => expanded?.sig === reportSig && expanded.key === key
  /** 文件分组是否展开：用户手动切换过就用用户选择，否则用默认值。 */
  const isFileOpen = (file: string) => fileOpen[`${reportSig}|${file}`] ?? defaultOpen

  /** 点击一条诊断：展开/收起「文件:行:列」附近的代码片段。 */
  const toggleRow = async (item: Diagnostic, index: number) => {
    const key = keyOf(item, index)
    if (isExpanded(key)) {
      setExpanded(null)
      setSnippet(null)
      return
    }
    setExpanded({ sig: reportSig, key })
    if (!sessionId || item.line <= 0) {
      setSnippet(null)
      return
    }
    const offset = Math.max(1, item.line - PREVIEW_RADIUS)
    setLoadingKey(key)
    try {
      const file = await ipc.workspaceReadFile(
        sessionId,
        item.file,
        offset,
        PREVIEW_RADIUS * 2 + 1,
      )
      const lines = file.content.split('\n')
      setSnippet({
        sig: reportSig,
        key,
        startLine: file.startLine,
        lines: lines.map((text, i) => `${file.startLine + i}│ ${text}`),
      })
    } catch (error) {
      useUiStore.getState().toast('error', `读取文件失败：${errorMessage(error)}`)
      setSnippet(null)
    } finally {
      setLoadingKey(null)
    }
  }

  const fix = async () => {
    if (!report || fixing) return
    if (onFix) {
      setFixing(true)
      try {
        await onFix(report)
      } finally {
        setFixing(false)
      }
      return
    }
    if (!sessionId) {
      useUiStore.getState().toast('info', '先在右栏选择会话与工作区')
      return
    }
    setFixing(true)
    try {
      const result = await useChatStore
        .getState()
        .send(buildFixPrompt(report), useSettingsStore.getState().settings)
      if (!result.ok) {
        useUiStore.getState().toast('error', `模型修复失败：${result.error ?? '未知原因'}`)
      }
    } finally {
      setFixing(false)
    }
  }

  if (!report) {
    return (
      <div className="diagnostics diagnostics--empty">
        <span className="diagnostics__muted">还没有诊断结果。运行一次检查后，这里会按文件列出问题。</span>
      </div>
    )
  }

  const actionable = counts.error > 0 || counts.warning > 0
  const nothingParsed = diagnostics.length === 0

  return (
    <section className="diagnostics">
      <header className="diagnostics__head">
        <AlertIcon size={12} className="diagnostics__icon" />
        <strong className="diagnostics__title">{report.label}</strong>
        <span className={`diagnostics__status${report.ok ? ' diagnostics__status--ok' : ''}`}>
          {report.timedOut
            ? '超时终止'
            : report.ok
              ? '通过'
              : `退出码 ${report.exitCode ?? '未知'}`}
          {report.durationMs > 0 ? ` · ${formatDuration(report.durationMs)}` : ''}
        </span>
        <span className="diagnostics__spacer" />
        {report.parser !== 'none' ? (
          <span className="diagnostics__parser" title="命中的解析器">
            {report.parser}
          </span>
        ) : null}
        {onRun ? (
          <BaseButton
            type="button"
            className="diagnostics__action"
            onClick={onRun}
            disabled={busy || fixing}
            title="重新运行诊断"
          >
            <RefreshIcon size={12} />
            {busy ? '检查中…' : '重新诊断'}
          </BaseButton>
        ) : null}
        {actionable ? (
          <BaseButton
            type="button"
            className="diagnostics__action diagnostics__action--primary"
            onClick={() => void fix()}
            disabled={fixing || streaming || busy}
            title={streaming ? '先等当前这轮生成结束' : '把结构化错误交给模型，按文件与行号修复'}
          >
            {fixing ? '修复中…' : '让 Agent 修复'}
          </BaseButton>
        ) : null}
      </header>

      <div className="diagnostics__summary">
        <span className="diagnostics__count diagnostics__count--error">
          {counts.error} 错误
        </span>
        <span className="diagnostics__count diagnostics__count--warning">
          {counts.warning} 警告
        </span>
        {counts.info > 0 ? (
          <span className="diagnostics__count">{counts.info} 提示</span>
        ) : null}
        {report.total > diagnostics.length ? (
          <span className="diagnostics__count">共 {report.total} 条，已截断</span>
        ) : null}
        {report.newCount > 0 ? (
          <span className="diagnostics__delta diagnostics__delta--new">新增 {report.newCount}</span>
        ) : null}
        {report.fixedCount > 0 ? (
          <span className="diagnostics__delta diagnostics__delta--fixed">
            已修复 {report.fixedCount}
          </span>
        ) : null}
        <span className="diagnostics__spacer" />
        <div className="diagnostics__filters" role="group" aria-label="按级别筛选">
          {(
            [
              ['all', `全部 ${diagnostics.length}`],
              ['error', `错误 ${counts.error}`],
              ['warning', `警告 ${counts.warning}`],
            ] as const
          ).map(([value, label]) => (
            <BaseButton
              key={value}
              type="button"
              className={`diagnostics__filter${filter === value ? ' diagnostics__filter--active' : ''}`}
              onClick={() => setFilter(value)}
            >
              {label}
            </BaseButton>
          ))}
        </div>
      </div>

      {nothingParsed ? (
        <div className="diagnostics__empty">
          <span className="diagnostics__muted">
            没有解析出结构化诊断条目（命令可能没有输出标准错误格式）。
          </span>
          {report.rawExcerpt.trim() ? (
            <pre className="diagnostics__raw">{report.rawExcerpt}</pre>
          ) : null}
        </div>
      ) : groups.length === 0 ? (
        <div className="diagnostics__muted">当前筛选下没有条目。</div>
      ) : (
        <div className="diagnostics__files">
          {groups.map((group) => (
            <details
              className="diagnostics__file"
              key={group.file}
              open={isFileOpen(group.file)}
              onToggle={(event) => {
                const open = event.currentTarget.open
                const key = `${reportSig}|${group.file}`
                setFileOpen((prev) => (prev[key] === open ? prev : { ...prev, [key]: open }))
              }}
            >
              <summary className="diagnostics__file-summary">
                <ChevronRightIcon size={12} className="diagnostics__chevron" />
                <span className="diagnostics__file-path" title={group.file}>
                  {group.file}
                </span>
                <span className="diagnostics__file-counts">
                  {group.errors > 0 ? (
                    <span className="diagnostics__count diagnostics__count--error">
                      {group.errors}
                    </span>
                  ) : null}
                  {group.warnings > 0 ? (
                    <span className="diagnostics__count diagnostics__count--warning">
                      {group.warnings}
                    </span>
                  ) : null}
                  {group.errors === 0 && group.warnings === 0 ? (
                    <span className="diagnostics__count">{group.items.length}</span>
                  ) : null}
                </span>
              </summary>
              <ul className="diagnostics__rows">
                {group.items.map((item, index) => {
                  const key = keyOf(item, index)
                  const isOpen = isExpanded(key)
                  return (
                    <li className="diagnostics__row-wrap" key={key}>
                      <BaseButton
                        type="button"
                        className={`diagnostics__row diagnostics__row--${item.severity}`}
                        onClick={() => void toggleRow(item, index)}
                        title="点击查看这一行附近的代码"
                      >
                        <span className={`diagnostics__dot diagnostics__dot--${item.severity}`} />
                        <span className="diagnostics__loc">
                          {item.line > 0 ? `${item.file}:${item.line}` : item.file}
                          {item.column > 0 ? `:${item.column}` : ''}
                        </span>
                        {item.code ? (
                          <span className="diagnostics__code">{item.code}</span>
                        ) : null}
                        <span className="diagnostics__msg">{item.message}</span>
                      </BaseButton>
                      {isOpen ? (
                        <div className="diagnostics__preview">
                          {loadingKey === key ? (
                            <span className="diagnostics__muted">读取中…</span>
                          ) : snippet && snippet.sig === reportSig && snippet.key === key ? (
                            <pre className="diagnostics__preview-code">
                              {snippet.lines.map((line) => {
                                const lineNo = Number(line.split('│')[0])
                                return (
                                  <div
                                    key={line}
                                    className={`diagnostics__preview-line${
                                      lineNo === item.line ? ' diagnostics__preview-line--hit' : ''
                                    }`}
                                  >
                                    {line}
                                  </div>
                                )
                              })}
                            </pre>
                          ) : (
                            <span className="diagnostics__muted">
                              {SEVERITY_LABEL[item.severity] ?? item.severity} · 来源 {item.source}
                            </span>
                          )}
                        </div>
                      ) : null}
                    </li>
                  )
                })}
              </ul>
            </details>
          ))}
        </div>
      )}

      {report.rawExcerpt.trim() && !nothingParsed ? (
        <details className="diagnostics__raw-wrap">
          <summary>原始输出摘要</summary>
          <pre className="diagnostics__raw">{report.rawExcerpt}</pre>
        </details>
      ) : null}

      {onRun ? null : (
        <div className="diagnostics__hint">
          <PlayIcon size={12} />
          写操作后会自动诊断；也可在「提交前检查」里手动运行。
        </div>
      )}
    </section>
  )
}
