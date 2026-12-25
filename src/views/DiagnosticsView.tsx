import { useEffect, useMemo, useState } from 'react'
import { errorMessage, ipc } from '../lib/ipc'
import { phaseLabel } from '../lib/servicePhase'
import { formatGb } from '../lib/utils'
import type { CheckItem, DiagnosticsExport, RequestTrace, SelfCheck, ServiceStatus } from '../lib/types'
import { useModelsStore } from '../stores/models'
import { useUiStore } from '../stores/ui'
import {
  ActivityIcon,
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  ClockIcon,
  CpuIcon,
  DownloadIcon,
  InfoIcon,
  RefreshIcon,
  ServerIcon,
} from '../components/ui/icons'
import { Badge, Button, EmptyState, Spinner } from '../components/ui/primitives'
import { PageFrame } from '../components/layout/PageFrame'
import { Dialog } from '../components/ui/Dialog'
import { SegmentedTabs } from '../components/ui/SegmentedTabs'
import { BaseButton } from "../components/ui/BaseButton"

type CheckFilter = 'attention' | 'all'

function formatTime(value: string | number): string {
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return '时间未知'
  return new Intl.DateTimeFormat('zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  }).format(date)
}

function engineMessage(message: string | null): string {
  return (message ?? '').replace(/^引擎错误[:：]\s*/, '').trim()
}

function checkCopy(check: CheckItem, engineModel?: string | null, engineError?: string | null): { title: string; detail: string; hint?: string } {
  switch (check.name) {
    case '数据库可写':
      return check.ok
        ? { title: '本地数据', detail: '会话与消息可正常保存' }
        : { title: '本地数据', detail: '数据库暂时无法写入', hint: '请检查磁盘空间和数据目录权限，然后重新自检。' }
    case '模型目录':
      return check.ok
        ? { title: '模型文件', detail: '模型目录可正常访问' }
        : { title: '模型文件', detail: '无法访问模型目录', hint: '请检查目录是否存在，或重新选择一个模型目录。' }
    case '内置引擎':
      return check.ok
        ? { title: '内置引擎', detail: engineModel ? `已加载 ${engineModel}` : '模型已就绪' }
        : { title: '内置引擎', detail: '当前没有可用的推理模型', hint: engineMessage(engineError) || engineMessage(check.detail.split(' / ').slice(1).join(' / ')) || '请在模型库加载模型，或安装并启动 Ollama 外部服务。' }
    case 'Apple Silicon':
      return { title: '运行环境', detail: `${check.detail.toUpperCase()} 架构`, hint: '当前设备并非 Apple Silicon，部分 MLX 模型可能无法运行。' }
    case '本机 Ollama':
      return check.ok
        ? { title: 'Ollama', detail: '服务连接正常' }
        : { title: 'Ollama', detail: '可选服务未连接', hint: '安装并启动 Ollama 后，可直接使用服务内的模型。' }
    case '本机 LM Studio':
      return check.ok
        ? { title: 'LM Studio', detail: '服务连接正常' }
        : { title: 'LM Studio', detail: '可选服务未连接', hint: '安装并启动 LM Studio 后，可直接使用服务内的模型。' }
    default:
      return { title: check.name, detail: check.detail }
  }
}

function isOptionalCheck(check: CheckItem): boolean {
  return check.name === 'Apple Silicon' || check.name === '本机 Ollama' || check.name === '本机 LM Studio'
}

function serviceState(status: ServiceStatus | null, available: boolean): string {
  if (available) return '运行中'
  if (!status) return '未连接'
  return status.installed ? '已安装 · 未启动' : '未安装'
}

function traceStatus(trace: RequestTrace): { label: string; tone: 'success' | 'danger' | 'neutral' } {
  const value = trace.finished.toLowerCase()
  if (trace.error || ['error', 'failed', '失败'].some((item) => value.includes(item))) return { label: '请求失败', tone: 'danger' }
  if (['done', 'completed', 'finished', 'success', '完成'].some((item) => value.includes(item))) return { label: '已完成', tone: 'success' }
  return { label: trace.finished || '处理中', tone: 'neutral' }
}

function CheckResult({ check, engineModel, engineError }: { check: CheckItem; engineModel?: string | null; engineError?: string | null }) {
  const copy = checkCopy(check, engineModel, engineError)
  const optional = isOptionalCheck(check)
  const compatibility = check.name === 'Apple Silicon'
  const passed = check.ok
  return (
    <div className={`diag-result${!passed ? ' diag-result--attention' : ''}${optional ? ' diag-result--optional' : ''}`} data-check={check.name}>
      <span className={`diag-result__mark diag-result__mark--${passed ? 'ok' : optional ? 'info' : 'bad'}`}>
        {passed ? <CheckIcon size={12} /> : optional ? <InfoIcon size={12} /> : <AlertIcon size={12} />}
      </span>
      <div className="diag-result__text">
        <div className="diag-result__title">
          {copy.title}
          {optional && !passed ? <span>{compatibility ? '兼容性' : '可选'}</span> : null}
        </div>
        <div className="diag-result__detail">{copy.detail}</div>
        {!passed && copy.hint ? <div className="diag-result__hint">{copy.hint}</div> : null}
      </div>
      <Badge tone={passed ? 'success' : optional ? 'neutral' : 'danger'}>
        {passed ? '正常' : compatibility ? '提示' : '未连接'}
      </Badge>
    </div>
  )
}

function TraceRow({ trace }: { trace: RequestTrace }) {
  const status = traceStatus(trace)
  return (
    <details className="diag-trace">
      <summary className="diag-trace__summary">
        <span className="diag-trace__icon"><ActivityIcon size={14} /></span>
        <span className="diag-trace__identity">
          <strong title={trace.modelId}>{trace.modelId || '未知模型'}</strong>
          <span>{formatTime(trace.startedAtMs)} · {trace.messageCount} 条消息</span>
        </span>
        <span className="diag-trace__metrics">
          <span title="从按下发送到首个可见 token，含模型加载与提示词组装">
            <small>首字</small>{trace.ttftTotalMs === null ? '—' : `${trace.ttftTotalMs} ms`}
          </span>
          <span title="引擎就绪之后的 prefill + 首字，不含模型加载">
            <small>Prefill</small>{trace.ttftMs === null ? '—' : `${trace.ttftMs} ms`}
          </span>
          <span><small>耗时</small>{trace.durationMs} ms</span>
          <span><small>Tokens</small>{trace.promptTokens ?? '—'} / {trace.completionTokens ?? '—'}</span>
        </span>
        <Badge tone={status.tone}>{status.label}</Badge>
        <ChevronRightIcon size={14} className="diag-trace__chevron" />
      </summary>
      <div className="diag-trace__detail">
        <div className="diag-trace__config"><span>请求配置</span><code>{trace.optionsSummary}</code></div>
        <div className="diag-trace__flags">
          <span>系统提示词：{trace.hasSystem ? '有' : '无'}</span>
          <span>工具调用：{trace.hasTools ? '有' : '无'}</span>
          <span>思考内容：{trace.thinkingChars} 字</span>
        </div>
        {trace.error ? <div className="diag-trace__error">{trace.error}</div> : null}
      </div>
    </details>
  )
}

/** 日志块：支持关键词过滤与错误行高亮，最多展示最近 400 行。 */
function LogBlock({ title, lines, query, empty }: {
  title: string
  lines: string[]
  query: string
  empty: string
}) {
  const needle = query.trim().toLowerCase()
  const visible = lines.slice(-400).filter((line) => !needle || line.toLowerCase().includes(needle))
  return (
    <div className="diag-logs">
      <div className="diag-logs__label">
        {title}{lines.length > 400 ? ` · 仅显示最近 400 行（共 ${lines.length} 行）` : ''}
        {needle ? ` · 命中 ${visible.length} 行` : ''}
      </div>
      <div className="log-view">
        {visible.length === 0 ? (
          <div className="muted">{needle ? '没有匹配的日志行' : empty}</div>
        ) : visible.map((line, index) => (
          <div
            key={`${index}-${line.slice(0, 12)}`}
            className={`log-line${/error|warn|失败|panic|exception/i.test(line) ? ' log-line--error' : ''}`}
          >
            {line}
          </div>
        ))}
      </div>
    </div>
  )
}

export function DiagnosticsView() {
  const toast = useUiStore((s) => s.toast)
  const setDockHealth = useUiStore((s) => s.setDockHealth)
  const setView = useUiStore((s) => s.setView)
  const engine = useModelsStore((s) => s.engine)
  const services = useModelsStore((s) => s.services)
  const diagnosePhase = useModelsStore((s) => s.diagnosePhase)
  const [report, setReport] = useState<SelfCheck | null>(null)
  const [loading, setLoading] = useState(true)
  const [runError, setRunError] = useState('')
  const [exported, setExported] = useState<DiagnosticsExport | null>(null)
  const [engineLogs, setEngineLogs] = useState<string[]>([])
  const [traces, setTraces] = useState<RequestTrace[]>([])
  const [showTech, setShowTech] = useState(false)
  const [checkFilter, setCheckFilter] = useState<CheckFilter>('attention')
  const [logQuery, setLogQuery] = useState('')

  const run = async (showSpinner = true) => {
    if (showSpinner) setLoading(true)
    setRunError('')
    try {
      const next = await ipc.selfcheck()
      setReport(next)
      const [logs, recent] = await Promise.all([
        ipc.engineLogs().catch(() => []),
        ipc.traces().catch(() => []),
      ])
      setEngineLogs(logs)
      setTraces(recent)
    } catch (error) {
      // 保留旧报告（若有）并标记过期；无报告时渲染错误态，避免空白页。
      setRunError(errorMessage(error))
      toast('error', `自检失败：${errorMessage(error)}`)
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    const timer = window.setTimeout(() => void run(false), 0)
    return () => window.clearTimeout(timer)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const exportBundle = async () => {
    try {
      const bundle = await ipc.exportDiagnostics()
      setExported(bundle)
      toast('success', '诊断包已导出（已脱敏）')
    } catch (error) {
      toast('error', `导出失败：${errorMessage(error)}`)
    }
  }

  const reprobe = async () => {
    await diagnosePhase()
    await run(false)
  }

  const attentionChecks = useMemo(() => report?.checks.filter((check) => !check.ok && !isOptionalCheck(check)) ?? [], [report])
  const optionalChecks = useMemo(() => report?.checks.filter((check) => !check.ok && isOptionalCheck(check)) ?? [], [report])
  const optionalServiceCount = optionalChecks.filter((check) => check.name !== 'Apple Silicon').length
  const allOk = !!report && attentionChecks.length === 0
  // 自检结束后同步给侧栏：只有必须处理的检查项失败或引擎异常才点亮指示点，
  // 可选服务未连接（Ollama / LM Studio）不算故障。
  useEffect(() => {
    if (!report) return
    setDockHealth({
      diagnostics: attentionChecks.length > 0 || report.engine.state === 'error',
      runtimes: report.engine.state === 'error',
    })
  }, [report, attentionChecks.length, setDockHealth])
  // 「需关注」与顶部头条统一口径：只包含必须处理的检查项；可选服务未连接单独说明，
  // 且不再把用户选中的筛选强行改回「全部」。
  const visibleChecks = checkFilter === 'attention' ? attentionChecks : report?.checks ?? []
  const engineModel = report?.engine.modelName ?? report?.engine.modelId
  const engineLabel = phaseLabel(report?.engine.phase ?? engine.phase, report?.engine.state ?? engine.state)

  return (
    <PageFrame
      title="诊断中心"
      desc="检查运行环境，快速定位影响对话的问题。"
      actions={
        <>
          <Button variant="ghost" loading={loading} onClick={() => void run()}>
            <RefreshIcon size={14} />重新自检
          </Button>
          <Button variant="outline" onClick={() => void exportBundle()}>
            <DownloadIcon size={14} />导出诊断包
          </Button>
        </>
      }
    >

      {loading && !report ? (
        <EmptyState icon={<Spinner size={20} />} title="正在检查运行环境" description="读取数据库、内置引擎和外部服务状态…" />
      ) : null}

      {!loading && !report && runError ? (
        <EmptyState
          icon={<AlertIcon size={20} />}
          title="自检未完成"
          description={`读取诊断数据失败：${runError}`}
          action={<Button variant="primary" onClick={() => void run()}>重新检查</Button>}
        />
      ) : null}

      {runError && report ? (
        <div className="online-error" role="alert">
          <AlertIcon size={14} />
          <span>刷新失败，当前报告可能已过期：{runError}</span>
          <Button size="sm" variant="ghost" onClick={() => void run()}>重试</Button>
        </div>
      ) : null}

      {report ? (
        <div className="diag-view__body">
          <section className={`dg-summary${allOk ? ' is-ok' : ' is-bad'}`} aria-label="诊断摘要">
            <span className="dg-summary__mark">{allOk ? <CheckIcon size={14} /> : <AlertIcon size={14} />}</span>
            <h2>{allOk ? '一切正常，可以开始对话' : `${attentionChecks.length} 项需要处理`}</h2>
            <span className="dg-summary__facts">
              <span><strong>{report.sessions}</strong> 会话</span>
              <span><strong>{report.messages}</strong> 消息</span>
              <span><strong>{report.models}</strong> 模型</span>
            </span>
            <span className="dg-summary__meta"><ClockIcon size={12} />{formatTime(report.generatedAt)} 更新 · v{report.appVersion}</span>
          </section>

          {optionalServiceCount > 0 ? (
            <div className="diag-note">
              <InfoIcon size={14} />
              <span>{optionalServiceCount} 个可选服务未连接，不影响本地 GGUF / MLX 模型。</span>
            </div>
          ) : null}

          <div className="dg-layout">
            <section className="diag-panel dg-panel dg-panel--checks">
              <div className="dg-panel__head">
                <h3>检查结果</h3>
                <SegmentedTabs<CheckFilter>
                  items={[
                    { key: 'attention', label: '需关注', count: attentionChecks.length },
                    { key: 'all', label: '全部', count: report.checks.length },
                  ]}
                  value={checkFilter}
                  onChange={setCheckFilter}
                  ariaLabel="筛选检查结果"
                  size="sm"
                />
              </div>
              <div className="diag-results" role="tabpanel">
                {visibleChecks.length > 0 ? visibleChecks.map((check) => (
                  <CheckResult key={check.name} check={check} engineModel={engineModel} engineError={report.engine.message} />
                )) : (
                  <div className="diag-results__empty">
                    <CheckIcon size={14} />
                    <span>没有需要处理的问题，所有检查项均已通过。</span>
                  </div>
                )}
              </div>
            </section>

            <section className="diag-panel dg-panel dg-panel--environment">
              <div className="dg-panel__head">
                <h3>运行环境</h3>
                <Button size="sm" variant="ghost" onClick={() => void reprobe()}>重新探测</Button>
              </div>
              <div className="diag-engine">
                <CpuIcon size={14} className="diag-engine__icon" />
                <span className="diag-engine__label">当前模型</span>
                <strong className="diag-engine__name" title={engineModel ?? undefined}>{engineModel ?? '尚未加载模型'}</strong>
                <span className="diag-engine__meta">
                  {report.engine.backend ?? '未选择引擎'} · {engineLabel}
                  {report.engine.activeCtx ? ` · 窗口 ${Math.round(report.engine.activeCtx / 1024)}K` : ''}
                </span>
                <span className={`status-dot status-dot--${report.engine.state === 'ready' ? 'ready' : report.engine.state === 'error' ? 'error' : 'idle'}`} />
              </div>
              {/* 本机硬件概览：自检本来就采集了这些数据，此前没有展示。 */}
              <div className="diag-hw">
                <div className="diag-hw__row">
                  <span>芯片</span>
                  <strong title={report.hw.cpuBrand || undefined}>{report.hw.cpuBrand || report.arch}</strong>
                  <em>{report.hw.cpuCores} 核</em>
                </div>
                <div className="diag-hw__row">
                  <span>内存</span>
                  <strong>{formatGb(report.hw.totalMemoryBytes)}</strong>
                  <em>可用 {formatGb(report.hw.availableMemoryBytes)}</em>
                </div>
                <div className="diag-hw__row">
                  <span>可分配给模型</span>
                  <strong>{formatGb(report.hw.usableMemoryBytes)}</strong>
                  <em>推荐 {report.hw.recommendedTierGb}GB 档</em>
                </div>
              </div>
              <div className="diag-services">
                {([
                  { key: 'ollama' as const, name: 'Ollama', detail: '127.0.0.1:11434', available: report.ollamaAvailable },
                  { key: 'lmstudio' as const, name: 'LM Studio', detail: '127.0.0.1:1234', available: report.lmstudioAvailable },
                ]).map((service) => (
                  <div className="diag-service" key={service.key}>
                    <ServerIcon size={14} className="diag-service__icon" />
                    <strong className="diag-service__name">{service.name}</strong>
                    <span className="diag-service__addr">{service.detail}</span>
                    <Badge tone={service.available ? 'success' : 'neutral'}>{serviceState(services[service.key], service.available)}</Badge>
                  </div>
                ))}
              </div>
              <div className="diag-environment__foot">
                <span><CheckIcon size={12} />数据库{report.dbOk ? '可写' : '异常'}</span>
                <span><CpuIcon size={12} />{report.hw.appleSilicon ? 'Apple Silicon' : report.arch}</span>
                <span><InfoIcon size={12} />{report.hw.osName} {report.hw.osVersion}</span>
              </div>
            </section>
          </div>

          <section className="diag-panel dg-panel dg-panel--traces">
            <div className="dg-panel__head">
              <h3 title="仅展示脱敏后的性能与配置信息，不包含聊天正文。">最近请求</h3>
              {traces.length > 0 ? <Badge tone="neutral">最近 {traces.length} 次</Badge> : null}
            </div>
            {traces.length === 0 ? (
              <EmptyState
                compact
                icon={<ActivityIcon size={16} />}
                title="还没有对话请求"
                description="发送消息后可在这里查看响应速度。"
                action={<Button size="sm" variant="outline" onClick={() => setView('chat')}>去对话</Button>}
              />
            ) : (
              <div className="diag-trace-list">
                {traces.map((trace) => <TraceRow key={trace.id} trace={trace} />)}
              </div>
            )}
          </section>

          <section className="diag-tech">
            <BaseButton type="button" className="diag-tech__toggle" onClick={() => setShowTech((value) => !value)} aria-expanded={showTech}>
              {showTech ? <ChevronDownIcon size={14} /> : <ChevronRightIcon size={14} />}
              <span>技术信息与日志</span>
            </BaseButton>
            {showTech ? (
              <div className="diag-tech__body">
                <div className="diag-tech__info">
                  <div><span>数据目录</span><strong title={report.dataDir}>{report.dataDir}</strong></div>
                  <div><span>运行架构</span><strong>{report.arch}</strong></div>
                  <div><span>生成时间</span><strong>{formatTime(report.generatedAt)}</strong></div>
                </div>
                <div className="diag-tech__logs">
                  <div className="diag-logs__tools">
                    <input
                      className="input input--sm"
                      type="search"
                      value={logQuery}
                      placeholder="搜索日志关键词…"
                      aria-label="搜索日志"
                      onChange={(event) => setLogQuery(event.target.value)}
                    />
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => {
                        void navigator.clipboard.writeText([...report.logs, ...engineLogs].join('\n'))
                          .then(() => toast('success', '已复制全部日志'))
                          .catch((error) => toast('error', errorMessage(error)))
                      }}
                    >
                      复制全部日志
                    </Button>
                  </div>
                  <LogBlock title="应用日志" lines={report.logs} query={logQuery} empty="暂无日志" />
                  <LogBlock title="引擎日志" lines={engineLogs} query={logQuery} empty="尚未启动过内置引擎" />
                </div>
              </div>
            ) : null}
          </section>
        </div>
      ) : null}

      <Dialog
        open={exported !== null}
        onOpenChange={(open) => { if (!open) setExported(null) }}
        title="诊断包已导出"
        description="令牌、密钥和本机用户名路径已自动脱敏。"
        width={620}
        footer={
          <>
            <Button variant="ghost" onClick={() => setExported(null)}>关闭</Button>
            <Button
              variant="outline"
              disabled={!exported?.path}
              onClick={() => {
                if (!exported) return
                void ipc.revealExport(exported.path)
                  .catch((error) => toast('error', errorMessage(error)))
              }}
            >
              在 Finder 打开
            </Button>
            <Button variant="primary" onClick={() => {
              if (exported) {
                void navigator.clipboard.writeText(exported.preview)
                  .then(() => toast('success', '已复制预览内容'))
                  .catch((error) => toast('error', errorMessage(error)))
              }
            }}>复制预览</Button>
          </>
        }
      >
        <div className="mono muted diag-export__path">{exported?.path}</div>
        <pre className="log-view diag-export__preview">{exported?.preview}</pre>
      </Dialog>
    </PageFrame>
  )
}
