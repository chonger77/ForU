import { useCallback, useEffect, useRef, useState } from 'react'
import type { DiagnosticReport, DiffHunk, FileHunks, GitHunks, GitOverview, TaskRun } from '../../lib/types'
import { errorMessage, ipc } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { BranchIcon, ChevronRightIcon, PlayIcon, RefreshIcon, StopIcon, XIcon } from '../ui/icons'
import { DiagnosticsPanel } from './DiagnosticsPanel'
import { BaseButton } from "../ui/BaseButton"

const CODE_LABEL: Record<string, string> = {
  M: '修改',
  A: '新增',
  D: '删除',
  R: '重命名',
  C: '复制',
  '??': '未跟踪',
  UU: '冲突',
}

/** 最多自动修复复跑次数：与后端 MAX_VERIFY_ATTEMPTS 一致，触顶后交给用户。 */
const MAX_FIX_ATTEMPTS = 3

/** 失败分类的展示文案。 */
const KIND_LABEL: Record<string, string> = {
  type: '类型错误',
  lint: '静态检查',
  test: '测试失败',
  build: '构建失败',
  timeout: '命令超时',
  unknown: '检查失败',
}

/** 文件改动类型的展示文案。 */
const CHANGE_KIND_LABEL: Record<string, string> = {
  modified: '修改',
  added: '新增',
  deleted: '删除',
  renamed: '重命名',
  binary: '二进制',
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${Math.max(1, Math.round(ms))}ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`
  const minutes = Math.floor(ms / 60_000)
  const seconds = Math.round((ms % 60_000) / 1000)
  return `${minutes}m ${seconds}s`
}

/** 把失败输出整理成给模型的修复指令：优先用结构化诊断，避免把整段日志塞进上下文。 */
function buildFixPrompt(run: TaskRun, attempt: number): string {
  const summary = run.errorSummary.trim() || run.stderr.slice(-3000) || run.stdout.slice(-3000)
  const exit = run.timedOut ? `超时（${run.timeoutSecs}s）被终止` : `退出码 ${run.exitCode ?? '未知'}`
  const lines = [
    `提交前检查没通过（第 ${attempt}/${MAX_FIX_ATTEMPTS} 次自动修复）：`,
    '```',
    `$ ${run.command}`,
    exit,
    '```',
  ]
  if (run.diagnostics.length > 0) {
    lines.push(
      `共 ${run.diagnosticCounts.error} 个错误、${run.diagnosticCounts.warning} 个警告：`,
      '```',
      ...run.diagnostics
        .slice(0, 24)
        .map(
          (item) =>
            `${item.file}:${item.line}:${item.column}${item.code ? ` [${item.code}]` : ''} ${item.severity}: ${item.message}`,
        ),
      '```',
    )
  } else {
    lines.push('失败输出摘要：', '```', summary || '（没有捕获到输出）', '```')
  }
  // 定向修复：先按分类告诉模型看哪里，避免它漫无目的地重读整个项目。
  const hint = run.repairHint || (run.kind ? `失败类型：${KIND_LABEL[run.kind] ?? run.kind}` : '')
  if (hint) lines.push(`修复方向：${hint}`)
  lines.push('请定位原因并直接修改工作区文件修复问题。修好后不用自己再跑测试，我会自动复跑验证。')
  return lines.join('\n')
}

/**
 * 提交前检查：工作区 git 改动概览 + 测试命令闭环。
 * 流程：查看改动 → 运行测试 → 失败时让模型定向修复 → 自动复跑（触顶后交给用户）。
 * 验证状态由后端落库，重启后仍能恢复「上次结果 + 已试次数」。
 */
export function CommitCheck({
  onClose,
  autoDiagnostics = null,
  onRerunDiagnostics,
}: {
  onClose?: () => void
  /** 写操作后自动诊断的结果：与测试失败诊断共用同一个 DiagnosticsPanel。 */
  autoDiagnostics?: DiagnosticReport | null
  onRerunDiagnostics?: () => void | Promise<void>
}) {
  const sessionId = useChatStore((state) => state.currentId)
  const savedCommand = useSettingsStore((state) => state.settings.agentTestCommand)
  const [overview, setOverview] = useState<GitOverview | null>(null)
  const [refreshing, setRefreshing] = useState(false)
  const [error, setError] = useState('')
  const [command, setCommand] = useState(savedCommand || '')
  const [run, setRun] = useState<TaskRun | null>(null)
  const [running, setRunning] = useState(false)
  const [fixing, setFixing] = useState(false)
  const [attempts, setAttempts] = useState(0)
  const [showOutput, setShowOutput] = useState(false)
  const [diagBusy, setDiagBusy] = useState(false)
  /** 逐 hunk 审阅视图：工作区 / 已暂存区。 */
  const [hunks, setHunks] = useState<GitHunks | null>(null)
  const [hunksLoading, setHunksLoading] = useState(false)
  /** 正在撤销的块，key = 路径#序号。 */
  const [reverting, setReverting] = useState<string | null>(null)
  /** Git 提交操作：暂存全部 / 用填写的说明提交。 */
  const [commitMessage, setCommitMessage] = useState('')
  const [committing, setCommitting] = useState(false)
  /** 组件卸载后不再写状态，避免切会话时向已卸载组件 setState。 */
  const aliveRef = useRef(true)
  /** 用户主动点「停止自动修复」时置位，循环在下一个检查点立即退出。 */
  const stopRequestedRef = useRef(false)
  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  const load = useCallback(async () => {
    if (!sessionId) return
    try {
      const data = await ipc.workspaceGitCheck(sessionId)
      if (aliveRef.current) {
        setOverview(data)
        setError('')
      }
    } catch (err) {
      if (aliveRef.current) setError(errorMessage(err))
    }
  }, [sessionId])

  useEffect(() => {
    // 延后一拍再拉取：面板挂载往往紧跟在一轮生成结束之后，
    // 同步 setState 会与消息列表重渲染叠加成级联渲染。
    const timer = window.setTimeout(() => void load(), 0)
    return () => window.clearTimeout(timer)
  }, [load])

  /**
   * 恢复验证状态机：重启应用后，上一次的失败结论与已试次数不该凭空消失。
   * 只按当前输入框里的命令匹配，换命令就换成那条命令自己的状态。
   */
  const restoreCheck = useCallback(async () => {
    if (!sessionId) return
    const cmd = command.trim()
    if (!cmd) return
    try {
      const records = await ipc.agentCheckState(sessionId)
      if (!aliveRef.current) return
      const record = records.find((item) => item.command === cmd)
      if (!record || record.status === 'passed') {
        setAttempts(0)
        return
      }
      setAttempts(record.attempts)
      setRun({
        command: record.command,
        ok: false,
        exitCode: record.exitCode,
        timedOut: record.kind === 'timeout',
        durationMs: 0,
        timeoutSecs: 0,
        stdout: '',
        stderr: '',
        errorSummary: record.failureSummary,
        kind: record.kind,
        repairHint: '',
        status: record.status,
        attempts: record.attempts,
        exhausted: record.status === 'exhausted',
        // 恢复时没有原始输出，结构化条目也拿不到；下次运行会自动补齐。
        diagnostics: [],
        diagnosticCounts: { error: 0, warning: 0, info: 0 },
        parser: 'none',
      })
    } catch {
      // 恢复失败不影响正常跑检查，静默忽略。
    }
  }, [sessionId, command])

  useEffect(() => {
    // 输入框每敲一个字符都会触发：加一点防抖，避免逐字请求后端。
    const timer = window.setTimeout(() => void restoreCheck(), 350)
    return () => window.clearTimeout(timer)
  }, [restoreCheck])

  /** 展开/收起逐 hunk 审阅：staged=true 看已暂存区，否则看工作区。 */
  const loadHunks = async (staged: boolean) => {
    if (!sessionId) return
    if (hunks && hunks.staged === staged) {
      setHunks(null)
      return
    }
    setHunksLoading(true)
    try {
      const data = await ipc.workspaceGitHunks(sessionId, staged)
      if (aliveRef.current) setHunks(data)
    } catch (err) {
      if (aliveRef.current) setError(errorMessage(err))
    } finally {
      if (aliveRef.current) setHunksLoading(false)
    }
  }

  /**
   * 撤销单个改动块：只把这一块反向应用回去，同文件其它块保留。
   * 撤销后必须重新拉取——块序号会随剩余改动变化，不能就地改状态。
   */
  const revertHunk = async (file: FileHunks, hunk: DiffHunk) => {
    if (!sessionId || !hunks) return
    const key = `${file.path}#${hunk.index}`
    setReverting(key)
    try {
      await ipc.workspaceRevertHunk(sessionId, file.path, hunk.index, hunks.staged)
      useUiStore
        .getState()
        .toast('success', `已撤销 ${file.path} 第 ${hunk.index + 1} 块改动`)
      const data = await ipc.workspaceGitHunks(sessionId, hunks.staged)
      if (aliveRef.current) setHunks(data)
      await load()
    } catch (err) {
      useUiStore.getState().toast('error', `撤销失败：${errorMessage(err)}`)
    } finally {
      if (aliveRef.current) setReverting(null)
    }
  }

  /** 暂存全部改动；逐块审阅后也可以先撤销不想要的 hunk 再暂存。 */
  const stageAll = async () => {
    if (!sessionId) return
    setCommitting(true)
    try {
      await ipc.workspaceGitStage(sessionId, [])
      await load()
      useUiStore.getState().toast('success', '已暂存工作区全部改动')
    } catch (err) {
      useUiStore.getState().toast('error', `暂存失败：${errorMessage(err)}`)
    } finally {
      setCommitting(false)
    }
  }

  /** 提交：无暂存内容时后端会自动暂存全部，所以这里只需检查提交说明。 */
  const commitAll = async () => {
    if (!sessionId) return
    const message = commitMessage.trim()
    if (!message) {
      useUiStore.getState().toast('info', '请先填写提交说明')
      return
    }
    setCommitting(true)
    try {
      const result = await ipc.workspaceGitCommit(sessionId, message)
      setCommitMessage('')
      setHunks(null)
      await load()
      useUiStore.getState().toast('success', `已提交 ${String(result.hash || '').slice(0, 8)}`)
    } catch (err) {
      useUiStore.getState().toast('error', `提交失败：${errorMessage(err)}`)
    } finally {
      setCommitting(false)
    }
  }

  const runTests = async () => {
    if (!sessionId) return
    const cmd = command.trim()
    if (!cmd) {
      useUiStore.getState().toast('info', '先填写测试命令，例如 pnpm test / cargo test')
      return
    }
    setRunning(true)
    setError('')
    try {
      const result = await ipc.workspaceTaskRun(sessionId, cmd)
      if (!aliveRef.current) return
      setRun(result)
      // 尝试次数以后端状态机为准：跨重启也连续累计，不因重开面板而重置。
      setAttempts(result.ok ? 0 : result.attempts)
      if (result.ok) {
        useUiStore.getState().toast('success', `检查通过（${formatDuration(result.durationMs)}）`)
      }
    } catch (err) {
      if (aliveRef.current) setError(errorMessage(err))
    } finally {
      if (aliveRef.current) setRunning(false)
    }
  }

  /** 等待修复这一轮生成完成，或用户中止；返回 false 表示被中止。 */
  const waitForFixStream = (abortBaseline: number, targetSession: string) =>
    new Promise<boolean>((resolve) => {
      const check = () => {
        const state = useChatStore.getState()
        if (stopRequestedRef.current || state.abortTick !== abortBaseline || state.currentId !== targetSession) return false
        return !state.streaming
      }
      const unsub = useChatStore.subscribe(() => {
        const done = check()
        if (done || stopRequestedRef.current || useChatStore.getState().abortTick !== abortBaseline) {
          unsub()
          resolve(done)
        }
      })
      const immediate = check()
      if (immediate || stopRequestedRef.current || useChatStore.getState().abortTick !== abortBaseline) {
        unsub()
        resolve(immediate)
      }
    })

  /** 失败 → 让模型定向修复 → 自动复跑，触顶（后端 attempts）或用户停止就停。 */
  const fixAndRerun = async () => {
    if (!sessionId || !run || run.ok || fixing) return
    stopRequestedRef.current = false
    const abortBaseline = useChatStore.getState().abortTick
    setFixing(true)
    setError('')
    let last: TaskRun = run
    let attempt = Math.max(0, last.attempts)
    try {
      while (!last.ok && !last.exhausted && attempt < MAX_FIX_ATTEMPTS && !stopRequestedRef.current) {
        attempt += 1
        if (aliveRef.current) setAttempts(attempt)
        const result = await useChatStore
          .getState()
          .send(buildFixPrompt(last, attempt), useSettingsStore.getState().settings)
        if (!result.ok) {
          useUiStore.getState().toast('error', `模型修复失败：${result.error ?? '未知原因'}`)
          break
        }
        // 修复轮次里用户可能切走会话或点停止生成：识别中止信号并立即退出。
        if (stopRequestedRef.current || useChatStore.getState().abortTick !== abortBaseline
          || useChatStore.getState().currentId !== sessionId) break
        const settled = await waitForFixStream(abortBaseline, sessionId)
        if (!settled) break
        const next = await ipc.workspaceTaskRun(sessionId, run.command)
        if (stopRequestedRef.current || useChatStore.getState().abortTick !== abortBaseline) break
        last = next
        if (aliveRef.current) {
          setRun(next)
          setAttempts(next.ok ? 0 : next.attempts)
        }
        if (next.ok) break
      }
      if (stopRequestedRef.current || useChatStore.getState().abortTick !== abortBaseline) {
        useUiStore.getState().toast('info', '已停止自动修复循环')
      } else if (last.ok) {
        useUiStore.getState().toast('success', `修复后检查通过（第 ${attempt} 次）`)
      } else if (last.exhausted || attempt >= MAX_FIX_ATTEMPTS) {
        useUiStore
          .getState()
          .toast('info', `已自动修复 ${attempt} 次仍未通过，先停下让你判断（可改命令或手动排查）`)
      }
      await load()
    } catch (err) {
      if (aliveRef.current) setError(errorMessage(err))
    } finally {
      if (aliveRef.current) setFixing(false)
    }
  }

  /** 用户想重新开始一轮验证：清掉后端状态，计数归零。 */
  const resetCheck = async () => {
    if (!sessionId) return
    const cmd = command.trim()
    try {
      await ipc.agentCheckClear(sessionId, cmd || null)
      setAttempts(0)
      setRun(null)
      useUiStore.getState().toast('info', '已重置验证状态，下次运行从第 1 次开始计数')
    } catch (err) {
      useUiStore.getState().toast('error', `重置失败：${errorMessage(err)}`)
    }
  }

  const busy = running || fixing || committing
  const changes = overview?.changes ?? []
  const visible = changes.slice(0, 40)
  // 把 TaskRun 里的结构化诊断适配成诊断面板的报告结构：
  // 提交前检查与自动诊断因此共用同一套「分组 / 定位 / 一键修复」交互。
  const diagReport: DiagnosticReport | null = run
    ? {
        command: run.command,
        label: run.kind ? (KIND_LABEL[run.kind] ?? run.kind) : '检查',
        ok: run.ok,
        exitCode: run.exitCode,
        timedOut: run.timedOut,
        durationMs: run.durationMs,
        parser: run.parser,
        diagnostics: run.diagnostics,
        counts: run.diagnosticCounts,
        total: run.diagnostics.length,
        truncated: false,
        newCount: 0,
        fixedCount: 0,
        rawExcerpt: run.errorSummary,
      }
    : autoDiagnostics
  const runDiagnostics = () => {
    if (run) {
      void runTests()
    } else if (onRerunDiagnostics) {
      setDiagBusy(true)
      void Promise.resolve(onRerunDiagnostics()).finally(() => setDiagBusy(false))
    }
  }

  return (
    <section className="commit-check">
      <header className="commit-check__head">
        <BranchIcon size={12} className="commit-check__icon" />
        <strong>提交前检查</strong>
        {overview?.isRepo ? (
          <span className="commit-check__branch" title="当前分支">
            {overview.branch || '未知分支'}
          </span>
        ) : null}
        {overview?.isRepo ? (
          <span className="commit-check__scope">
            {changes.length} 个改动
            <span className="commit-check__add">+{overview.added}</span>
            <span className="commit-check__del">−{overview.removed}</span>
          </span>
        ) : null}
        <span className="commit-check__spacer" />
        <BaseButton
          type="button"
          className="commit-check__ghost"
          onClick={() => {
            setRefreshing(true)
            void load().finally(() => setRefreshing(false))
          }}
          disabled={refreshing || busy}
          title="重新读取工作区状态"
        >
          <RefreshIcon size={12} className={refreshing ? 'spin' : undefined} />
        </BaseButton>
        {onClose ? (
          <BaseButton
            type="button"
            className="commit-check__ghost"
            onClick={onClose}
            title="收起提交前检查"
          >
            <XIcon size={12} />
          </BaseButton>
        ) : null}
      </header>

      {error ? <div className="commit-check__error">{error}</div> : null}

      {diagReport && !run?.ok ? (
        <DiagnosticsPanel
          report={diagReport}
          busy={busy || diagBusy}
          onRun={run || onRerunDiagnostics ? runDiagnostics : undefined}
          onFix={run ? () => { void fixAndRerun() } : undefined}
          defaultOpen={(run ? run.diagnostics.length : autoDiagnostics.diagnostics.length) <= 12}
        />
      ) : null}

      {!overview ? (
        <div className="commit-check__muted">正在读取工作区状态…</div>
      ) : !overview.isRepo ? (
        <div className="commit-check__muted">{overview.message}</div>
      ) : changes.length === 0 ? (
        <div className="commit-check__muted">工作区干净：没有未提交的改动。</div>
      ) : (
        <ul className="commit-check__files">
          {visible.map((change) => (
            <li className="commit-check__file" key={change.path}>
              <span className={`commit-check__code commit-check__code--${change.code === '??' ? 'untracked' : change.code.toLowerCase()}`}>
                {CODE_LABEL[change.code] ?? change.code}
              </span>
              <span className="commit-check__path" title={change.path}>
                {change.path}
              </span>
              {change.staged ? <span className="commit-check__staged">已暂存</span> : null}
              <span className="commit-check__digits">
                {change.added > 0 ? <span className="commit-check__add">+{change.added}</span> : null}
                {change.removed > 0 ? <span className="commit-check__del">−{change.removed}</span> : null}
              </span>
            </li>
          ))}
          {changes.length > visible.length || overview.truncated ? (
            <li className="commit-check__muted">
              还有 {Math.max(0, changes.length - visible.length)} 个文件未展示…
            </li>
          ) : null}
        </ul>
      )}

      {overview?.isRepo && changes.length > 0 ? (
        <div className="commit-check__diffbar">
          <BaseButton
            type="button"
            className={`commit-check__diffbtn${hunks && !hunks.staged ? ' commit-check__diffbtn--active' : ''}`}
            onClick={() => void loadHunks(false)}
            disabled={hunksLoading}
          >
            {hunksLoading ? '读取中…' : '工作区改动'}
          </BaseButton>
          <BaseButton
            type="button"
            className={`commit-check__diffbtn${hunks?.staged ? ' commit-check__diffbtn--active' : ''}`}
            onClick={() => void loadHunks(true)}
            disabled={hunksLoading}
          >
            已暂存改动
          </BaseButton>
          {hunks ? (
            <BaseButton
              type="button"
              className="commit-check__diffbtn"
              onClick={() => setHunks(null)}
              title="收起逐块审阅"
            >
              收起
            </BaseButton>
          ) : null}
        </div>
      ) : null}

      {overview?.isRepo && changes.length > 0 ? (
        <div className="commit-check__run">
          <input
            className="commit-check__input"
            value={commitMessage}
            placeholder="提交说明，例如 fix: 修复工具调用参数解析"
            spellCheck={false}
            disabled={busy}
            onChange={(event) => setCommitMessage(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !busy) void commitAll()
            }}
          />
          <BaseButton
            type="button"
            className="commit-check__ghost"
            onClick={() => void stageAll()}
            disabled={busy}
          >
            {committing ? '处理中…' : '暂存全部'}
          </BaseButton>
          <BaseButton
            type="button"
            className="commit-check__action"
            onClick={() => void commitAll()}
            disabled={busy}
          >
            提交
          </BaseButton>
        </div>
      ) : null}

      {hunks ? (
        !hunks.isRepo ? (
          <div className="commit-check__muted">{hunks.message}</div>
        ) : hunks.files.length === 0 ? (
          <div className="commit-check__muted">
            {hunks.message || '这个范围没有可审阅的改动。'}
          </div>
        ) : (
          <div className="commit-check__hunks">
            {hunks.files.map((file) => (
              <section className="commit-check__hunk-file" key={`${file.path}-${file.kind}`}>
                <header className="commit-check__hunk-filehead">
                  <span className="commit-check__hunk-path" title={file.path}>
                    {file.path}
                  </span>
                  <span className="commit-check__hunk-kind">
                    {CHANGE_KIND_LABEL[file.kind] ?? file.kind}
                  </span>
                  <span className="commit-check__digits">
                    {file.added > 0 ? (
                      <span className="commit-check__add">+{file.added}</span>
                    ) : null}
                    {file.removed > 0 ? (
                      <span className="commit-check__del">−{file.removed}</span>
                    ) : null}
                  </span>
                </header>
                {!file.revertible && file.note ? (
                  <div className="commit-check__hunk-note">{file.note}</div>
                ) : null}
                {file.hunks.map((hunk) => {
                  const key = `${file.path}#${hunk.index}`
                  return (
                    <div className="commit-check__hunk" key={key}>
                      <div className="commit-check__hunk-head">
                        <span className="commit-check__hunk-title">{hunk.header}</span>
                        {hunk.section ? (
                          <span className="commit-check__hunk-section" title={hunk.section}>
                            {hunk.section}
                          </span>
                        ) : null}
                        <span className="commit-check__spacer" />
                        <span className="commit-check__digits">
                          <span className="commit-check__add">+{hunk.added}</span>
                          <span className="commit-check__del">−{hunk.removed}</span>
                        </span>
                        <BaseButton
                          type="button"
                          className="commit-check__revert"
                          disabled={!file.revertible || reverting !== null}
                          title={
                            file.revertible
                              ? '只把这一块改动撤回，同文件其它块保留'
                              : file.note || '该文件不支持逐块撤销'
                          }
                          onClick={() => void revertHunk(file, hunk)}
                        >
                          {reverting === key ? '撤销中…' : '撤销此块'}
                        </BaseButton>
                      </div>
                      <div className="commit-check__hunk-lines">
                        {hunk.lines.map((line, index) => {
                          const kind = line.startsWith('+')
                            ? 'add'
                            : line.startsWith('-')
                              ? 'del'
                              : line.startsWith('\\')
                                ? 'note'
                                : 'ctx'
                          return (
                            <div
                              className={`commit-check__line commit-check__line--${kind}`}
                              key={`${index}-${line.slice(0, 12)}`}
                            >
                              {line || ' '}
                            </div>
                          )
                        })}
                      </div>
                    </div>
                  )
                })}
              </section>
            ))}
          </div>
        )
      ) : null}

      <div className="commit-check__run">
        <input
          className="commit-check__input"
          value={command}
          placeholder="测试命令，例如 pnpm test / cargo test"
          spellCheck={false}
          disabled={busy}
          onChange={(event) => setCommand(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !busy) void runTests()
          }}
        />
        <BaseButton
          type="button"
          className="commit-check__action"
          onClick={() => void runTests()}
          disabled={busy || !sessionId}
        >
          <PlayIcon size={12} />
          {running ? '运行中…' : '运行测试'}
        </BaseButton>
      </div>

      {fixing ? (
        <div className="commit-check__fix" role="status">
          <span className="commit-check__muted commit-check__inline">
            自动修复进行中（第 {attempts}/{MAX_FIX_ATTEMPTS} 次），可随时停止
          </span>
          <BaseButton
            type="button"
            className="commit-check__ghost"
            onClick={() => { stopRequestedRef.current = true }}
          >
            <StopIcon size={12} />停止自动修复
          </BaseButton>
        </div>
      ) : null}

      {run ? (
        <div className={`commit-check__result${run.ok ? ' commit-check__result--ok' : ' commit-check__result--fail'}`}>
          <div className="commit-check__result-head">
            <span className="commit-check__verdict">
              {run.ok
                ? `通过 · ${formatDuration(run.durationMs)}`
                : run.timedOut
                  ? `超时终止（${run.timeoutSecs}s）`
                  : `${run.kind ? (KIND_LABEL[run.kind] ?? '检查失败') : '失败'} · 退出码 ${run.exitCode ?? '未知'}`}
            </span>
            <span className="commit-check__cmd" title={run.command}>
              {run.command}
            </span>
            {run.attempts > 0 && !run.ok ? (
              <span className="commit-check__attempt">
                已尝试 {run.attempts}/{MAX_FIX_ATTEMPTS}
                {run.exhausted ? ' · 已触顶' : ''}
              </span>
            ) : null}
            <span className="commit-check__spacer" />
            <BaseButton
              type="button"
              className="commit-check__ghost"
              onClick={() => setShowOutput((value) => !value)}
              title={showOutput ? '收起完整输出' : '查看完整输出'}
            >
              <ChevronRightIcon size={12} className={showOutput ? 'spin-180' : undefined} />
            </BaseButton>
          </div>
          {!run.ok ? (
            <>
              <div className="commit-check__fix">
                {run.attempts > 0 ? (
                  <BaseButton
                    type="button"
                    className="commit-check__ghost"
                    onClick={() => void resetCheck()}
                    disabled={busy}
                    title="清空这条命令的验证状态，下次运行重新从第 1 次计数"
                  >
                    重置验证状态
                  </BaseButton>
                ) : null}
                <span className="commit-check__muted commit-check__inline">
                  已尝试 {attempts}/{MAX_FIX_ATTEMPTS} · 结构化错误会回灌模型并自动复跑
                </span>
              </div>
            </>
          ) : null}
          {showOutput ? (
            <pre className="commit-check__output">
              {[run.stdout, run.stderr].filter((part) => part.trim()).join('\n') || '（无输出）'}
            </pre>
          ) : null}
        </div>
      ) : null}
    </section>
  )
}
