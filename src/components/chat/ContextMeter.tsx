import { useMemo, useRef, useState } from 'react'
import { estimatePromptBreakdown } from '../../lib/contextEstimate'
import { selectCanCompress, useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { BrainIcon, ChatIcon, ChevronRightIcon, FileTextIcon, InfoIcon, RefreshIcon, SettingsIcon, ZapIcon } from '../ui/icons'
import { Popover } from '../ui/Popover'
import { BaseButton } from "../ui/BaseButton"

/** 后端预算分项的展示配色映射；未知来源按草稿色处理，不丢数据。 */
function segmentPartKey(label: string): 'summary' | 'recent' | 'files' | 'draft' {
  switch (label) {
    case '系统提示':
    case '工具定义':
      return 'summary'
    case '历史对话':
      return 'recent'
    case '工具结果':
    case '图片':
      return 'files'
    default:
      return 'draft'
  }
}

/**
 * 上下文智能 HUD：工具栏里是一枚紧凑占用胶囊，点开是完整的「记忆面板」。
 *
 * 设计要点：
 * - 真实约束是 token 窗口，不是「消息条数」——所以主视图是窗口占用环。
 * - 历史不会被丢弃：最近 N 条原文 + 更早消息的压缩摘要（若存在）一起送入模型。
 * - 发送前分项预估、生成后切到引擎精确值；一键压缩把早期消息换成摘要腾出窗口。
 */
export function ContextMeter({ quietWhenEmpty = false }: { quietWhenEmpty?: boolean }) {
  const anchorRef = useRef<HTMLButtonElement>(null)
  const [open, setOpen] = useState(false)

  const promptTokens = useChatStore((s) => s.promptTokens)
  const cachedTokens = useChatStore((s) => s.cachedTokens)
  const contextTrend = useChatStore((s) => s.contextTrend)
  const contextUsage = useChatStore((s) => s.contextUsage)
  const messages = useChatStore((s) => s.messages)
  const draft = useChatStore((s) => s.draft)
  const attachments = useChatStore((s) => s.attachments)
  const stagedIds = useChatStore((s) => s.stagedAttachmentIds)
  const pendingImages = useChatStore((s) => s.pendingImages)
  const sessionConfig = useChatStore((s) => s.sessionConfig)
  const summary = useChatStore((s) => s.summary)
  const compressing = useChatStore((s) => s.compressing)
  const streaming = useChatStore((s) => s.streaming)
  const compressContext = useChatStore((s) => s.compressContext)
  const activeCtx = useModelsStore((s) => s.engine.activeCtx ?? 0)
  // MLX 等运行时的「对话上下文软上限」：发送前估算应以它为窗口。
  const ctxLimit = useModelsStore((s) => s.engine.ctxLimit ?? 0)
  const settings = useSettingsStore((s) => s.settings)
  const setView = useUiStore((s) => s.setView)

  // 窗口取值优先级：后端预算闸门解析出的真实窗口 > 软上限 > 引擎上报 > 会话/全局设置。
  // 之前 llama.cpp 的软上限恒为 0，面板会按 8192 假设计算，现在用后端预检值校正。
  const configuredCtx = contextUsage?.limit || ctxLimit || activeCtx || sessionConfig?.numCtx || settings.numCtx || 0
  const ctxAssumed = configuredCtx <= 0
  const ctx = configuredCtx || 8192

  const exact = promptTokens !== null && promptTokens > 0
  // 提示缓存命中：只有运行时真的回报了才有意义，没回报就老实显示「未提供」，
  // 不能拿本地估算冒充命中率（不同后端的缓存语义差异很大）。
  const cacheKnown = exact && cachedTokens !== null && cachedTokens > 0
  const cachePercent = cacheKnown && promptTokens
    ? Math.min(100, Math.round((cachedTokens! / promptTokens) * 100))
    : 0
  const behaviorMode = sessionConfig?.useGlobal === false
    ? (sessionConfig.behaviorMode || settings.behaviorMode)
    : settings.behaviorMode
  const systemPrompt = behaviorMode === 'custom'
    ? (sessionConfig?.useGlobal === false ? sessionConfig.systemPrompt : settings.systemPrompt)
    : ''
  // 预估只在相关输入变化时重算：面板开合、悬停等无关 re-render 不该再扫一遍
  // 最近 N 条消息全文（流式期间正文还在增长，扫的成本也跟着涨）。
  const breakdown = useMemo(
    () =>
      estimatePromptBreakdown({
        messages,
        draft,
        attachments,
        stagedAttachmentIds: stagedIds,
        pendingImages,
        systemPrompt,
        summaryText: summary?.summary ?? '',
        contextMessages: settings.contextMessages,
      }),
    [
      messages,
      draft,
      attachments,
      stagedIds,
      pendingImages,
      systemPrompt,
      summary?.summary,
      settings.contextMessages,
    ],
  )
  // Agent 模式的固定注入开销：发送前预估看不到它们，不补上就会严重低估——
  // 工具定义（20+ 个工具的 schema）+ 计划/规则/记忆块 + 工作区文件清单
  // （按文件数近似，每个文件贡献路径与大小约 12 tokens）。
  const workspacePath = sessionConfig?.workspacePath ?? ''
  const agentActive = (sessionConfig?.agentMode ?? false) && !!workspacePath
  const workspaceSummary = useChatStore((s) => s.workspaceSummary)
  const agentOverhead = agentActive
    ? 1800 + 600 + Math.min(2000, (workspaceSummary?.fileCount ?? 0) * 12)
    : 0
  // 不直接改 breakdown（它是 useMemo 的返回值）：改出来的新对象与依赖脱钩，
  // 也会让 hooks 规则判定为「修改传给 hook 的值」。
  const systemTokens = breakdown.system + agentOverhead
  const totalTokens = breakdown.total + agentOverhead
  const tokens = exact ? (promptTokens ?? 0) : totalTokens
  // 无数据时保留 0% 占位，不整块消失导致输入栏右侧布局跳动；点开仍可看记忆状态。

  const ratio = tokens / ctx
  const percent = Math.min(100, Math.max(0, Math.round(ratio * 100)))
  const status = ratio > 0.97 ? 'danger' : ratio > 0.85 ? 'warn' : 'ok'
  const statusLabel = status === 'danger' ? '接近上限' : status === 'warn' ? '开始吃紧' : '空间充足'
  const contextMessages = Math.min(60, Math.max(4, settings.contextMessages))

  // 分项占比按「预估总额」归一；精确值来自引擎时仍展示构成比例供理解。
  // 有后端上报的真实请求分段时优先用它：它把「工具结果」也算进来了，
  // 而发送前预估看不到工具返回值，长任务里这块往往才是吃掉窗口的大头。
  const parts = contextUsage
    ? contextUsage.segments
        .filter((segment) => segment.tokens > 0)
        .map((segment, index) => ({
          // tone 决定配色（系统/工具定义→摘要色，历史→近期消息色，
          // 工具结果/图片→资料色，本轮输入→草稿色）；key 必须唯一，
          // 后端可能同时上报多个同类别分段（如「系统提示」与「工具定义」）。
          key: `${segment.label}-${index}`,
          tone: segmentPartKey(segment.label),
          label: segment.label,
          value: segment.tokens,
        }))
    : ([
        { key: 'recent', tone: 'recent', label: '近期消息', value: breakdown.recent + breakdown.historyImages },
        { key: 'summary', tone: 'summary', label: '历史摘要', value: systemTokens },
        { key: 'draft', tone: 'draft', label: '草稿与图片', value: breakdown.draft + breakdown.pendingImages },
        { key: 'files', tone: 'files', label: '资料片段', value: breakdown.attachments },
      ] as Array<{ key: string; tone: string; label: string; value: number }>).filter((part) => part.value > 0)
  const partTotal = parts.reduce((sum, part) => sum + part.value, 0) || 1

  const canCompress = useChatStore(selectCanCompress)
  const compressedCount = summary?.compressedCount ?? 0

  const openSettings = () => {
    setOpen(false)
    setView('settings')
  }
  const runCompress = () => {
    if (!canCompress) return
    void compressContext()
  }

  // 空闲会话不占底栏空间：有实际上下文占用后才显示紧凑胶囊。
  if (quietWhenEmpty && percent === 0 && tokens === 0 && !open) return null

  return (
    <>
      <BaseButton
        ref={anchorRef}
        type="button"
        className={`context-meter context-meter--${status}${open ? ' context-meter--open' : ''}`}
        aria-label={`上下文占用 ${percent}%，点击查看记忆详情`}
        aria-expanded={open}
        title={`${exact ? '本轮实际' : '发送前预估'}约 ${tokens.toLocaleString()} tokens / 窗口 ${ctx.toLocaleString()}${ctxAssumed ? '（未配置，按默认估算）' : ''}（${percent}%）`}
        onClick={() => setOpen((v) => !v)}
      >
        {/* 只剩进度条 + 百分比：文字标签由悬停/点击展开的面板承担。 */}
        <span className="context-meter__bar" aria-hidden>
          <i style={{ width: `${Math.min(100, percent)}%` }} />
        </span>
        <span className="context-meter__value">{percent === 0 && tokens > 0 ? '<1%' : `${percent}%`}</span>
      </BaseButton>

      <Popover
        open={open}
        onClose={() => setOpen(false)}
        anchorRef={anchorRef}
        align="end"
        width={356}
        className="popover--context"
      >
        <div className="ctxpanel">
          <div className="ctxpanel__head">
            <span className="ctxpanel__title"><BrainIcon size={14} />上下文智能</span>
            <span className={`ctxpanel__state ctxpanel__state--${status}`}>{statusLabel}</span>
          </div>

          <div className="ctxpanel__gauge">
            <div className="ctxpanel__gauge-main">
              <span className="ctxpanel__gauge-value">{exact ? tokens.toLocaleString() : `≈ ${tokens.toLocaleString()}`}</span>
              <span className="ctxpanel__gauge-unit">/ {ctx.toLocaleString()} tokens</span>
            </div>
            <div className="ctxpanel__track" role="meter" aria-valuemin={0} aria-valuemax={ctx} aria-valuenow={tokens} aria-label="上下文窗口占用">
              <span className={`ctxpanel__track-fill ctxpanel__track-fill--${status}`} style={{ width: `${percent}%` }} />
            </div>
            <span className="ctxpanel__gauge-note">
              {exact ? '引擎精确统计' : ctxAssumed ? '发送前预估 · 窗口按默认值' : '发送前预估'}
            </span>
          </div>

          {parts.length > 0 ? (
            <div className="ctxpanel__section">
              <div className="ctxpanel__section-head">
                <span>窗口构成</span>
                <span>{contextUsage ? '本轮实际请求' : '发送前预估'}</span>
              </div>
              <div className="ctxpanel__parts">
                {parts.map((part) => (
                  <div className="ctxpanel__part" key={part.key}>
                    <span className="ctxpanel__part-dot" data-part={part.tone} aria-hidden />
                    <span className="ctxpanel__part-label">{part.label}</span>
                    <span className="ctxpanel__part-value">≈ {Math.round(part.value).toLocaleString()}</span>
                    <span className="ctxpanel__part-bar" aria-hidden>
                      <i data-part={part.tone} style={{ width: `${Math.max(2, (part.value / partTotal) * 100)}%` }} />
                    </span>
                  </div>
                ))}
              </div>
            </div>
          ) : null}

          {contextTrend.length > 1 ? (
            <div className="ctxpanel__section">
              <div className="ctxpanel__section-head">
                <span>占用趋势</span>
                <span>最近 {contextTrend.length} 轮</span>
              </div>
              <div className="ctxpanel__trend" aria-hidden>
                {contextTrend.map((value, index) => {
                  const peak = Math.max(...contextTrend, 1)
                  const height = Math.max(8, Math.round((value / peak) * 100))
                  const danger = value / ctx > 0.85
                  return (
                    <span
                      className={`ctxpanel__trend-bar${danger ? ' ctxpanel__trend-bar--warn' : ''}`}
                      key={`trend-${index}-${value}`}
                      style={{ height: `${height}%` }}
                      title={`第 ${index + 1} 轮：${value.toLocaleString()} tokens`}
                    />
                  )
                })}
              </div>
              <div className="ctxpanel__trend-note">
                首轮 {contextTrend[0].toLocaleString()} → 最近 {contextTrend[contextTrend.length - 1].toLocaleString()} tokens
                {contextTrend[contextTrend.length - 1] > contextTrend[0]
                  ? ` · 增长 ${(contextTrend[contextTrend.length - 1] - contextTrend[0]).toLocaleString()}`
                  : ' · 已回落'}
              </div>
            </div>
          ) : null}

          <div className="ctxpanel__section">
            <div className="ctxpanel__section-head">
              <span>记忆状态</span>
              <span>历史不会丢失</span>
            </div>
            <div className="ctxpanel__memory">
              <div className="ctxpanel__memory-card" title="全部保留在数据库">
                <span className="ctxpanel__memory-label"><ChatIcon size={12} />会话消息</span>
                <strong className="ctxpanel__memory-value">{messages.length} 条</strong>
                <em className="ctxpanel__memory-hint">全部保留在数据库</em>
              </div>
              <div className="ctxpanel__memory-card" title="原文输入模型">
                <span className="ctxpanel__memory-label"><FileTextIcon size={12} />本轮携带</span>
                <strong className="ctxpanel__memory-value">最近 {contextMessages} 条</strong>
                <em className="ctxpanel__memory-hint">原文输入模型</em>
              </div>
              <div className="ctxpanel__memory-card" title={compressedCount > 0 ? '更早内容仍参与推理' : '更早内容完整保留'}>
                <span className="ctxpanel__memory-label"><RefreshIcon size={12} />压缩摘要</span>
                <strong className="ctxpanel__memory-value">{compressedCount > 0 ? `${compressedCount} 条` : '未压缩'}</strong>
                <em className="ctxpanel__memory-hint">{compressedCount > 0 ? '更早内容仍参与推理' : '更早内容完整保留'}</em>
              </div>
              <div className="ctxpanel__memory-card" title={cacheKnown ? `命中 ${cachePercent}% · 这部分无需重新 prefill` : '当前运行时不回报命中数据'}>
                <span className="ctxpanel__memory-label"><ZapIcon size={12} />提示缓存</span>
                <strong className="ctxpanel__memory-value">{cacheKnown ? `${cachedTokens!.toLocaleString()} tokens` : '未提供'}</strong>
                <em className="ctxpanel__memory-hint">{cacheKnown ? `命中 ${cachePercent}% · 无需重新 prefill` : '运行时不回报命中'}</em>
              </div>
            </div>
          </div>

          {messages.length >= 8 || compressedCount > 0 ? (
            <div className="ctxpanel__note">
              <InfoIcon size={12} />
              <span>压缩仅把早期消息换成摘要送入模型，原始对话仍完整保存在数据库。</span>
            </div>
          ) : null}

          <div className="ctxpanel__actions">
            <BaseButton
              type="button"
              className="btn btn--ghost btn--sm"
              disabled={!canCompress}
              title={streaming ? '生成结束后可压缩' : messages.length < 8 ? '消息较少，暂不需要压缩' : '把早期消息压缩为摘要，腾出窗口'}
              onClick={runCompress}
            >
              <RefreshIcon size={12} />
              {compressing ? '压缩中…' : '压缩早期消息'}
            </BaseButton>
            <BaseButton type="button" className="btn btn--outline btn--sm" onClick={openSettings}>
              <SettingsIcon size={12} />
              调整窗口
              <ChevronRightIcon size={12} />
            </BaseButton>
          </div>
        </div>
      </Popover>
    </>
  )
}
