import { estimatePromptTokens } from '../../lib/contextEstimate'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useSettingsStore } from '../../stores/settings'

/**
 * 上下文占用指示器：收在输入框工具栏左侧的一个紧凑胶囊。
 *
 * 生成前用「历史 + 草稿 + 附件 + 图片 + 系统提示」粗估，生成后切到引擎返回的
 * 精确 prompt tokens。这样用户按下发送前就能看到窗口压力，而不是事后才发现
 * 历史被静默截断。
 */
export function ContextMeter() {
  const promptTokens = useChatStore((s) => s.promptTokens)
  const messages = useChatStore((s) => s.messages)
  const draft = useChatStore((s) => s.draft)
  const attachments = useChatStore((s) => s.attachments)
  const stagedIds = useChatStore((s) => s.stagedAttachmentIds)
  const pendingImages = useChatStore((s) => s.pendingImages)
  const sessionConfig = useChatStore((s) => s.sessionConfig)
  const activeCtx = useModelsStore((s) => s.engine.activeCtx ?? 0)
  // MLX 等运行时的「对话上下文软上限」：发送前估算应以它为窗口。
  const ctxLimit = useModelsStore((s) => s.engine.ctxLimit ?? 0)
  const settings = useSettingsStore((s) => s.settings)

  // 窗口取值优先级：软上限 > 后端实际采用值 > 会话覆盖 > 全局设置。
  // 全都没配时按 8K 兜底，仅用于发送前估算；标题会注明「按默认估算」。
  const configuredCtx = ctxLimit || activeCtx || sessionConfig?.numCtx || settings.numCtx || 0
  const ctxAssumed = configuredCtx <= 0
  const ctx = configuredCtx || 8192

  const exact = promptTokens !== null && promptTokens > 0
  const behaviorMode = sessionConfig?.useGlobal === false
    ? (sessionConfig.behaviorMode || settings.behaviorMode)
    : settings.behaviorMode
  const systemPrompt = behaviorMode === 'custom'
    ? (sessionConfig?.useGlobal === false ? sessionConfig.systemPrompt : settings.systemPrompt)
    : ''
  const estimate = estimatePromptTokens({
    messages,
    draft,
    attachments,
    stagedAttachmentIds: stagedIds,
    pendingImages,
    systemPrompt,
    contextMessages: settings.contextMessages,
  })
  const tokens = exact ? (promptTokens ?? 0) : estimate
  if (tokens <= 0) return null

  const ratio = tokens / ctx
  const percent = Math.min(100, Math.max(0, Math.round(ratio * 100)))
  const warn = ratio > 0.85
  const danger = ratio > 0.97
  const label = exact ? '上下文' : '上下文 · 预估'

  return (
    <div
      className={`context-meter${warn ? ' context-meter--warn' : ''}${danger ? ' context-meter--danger' : ''}`}
      role="meter"
      aria-valuemin={0}
      aria-valuemax={ctx}
      aria-valuenow={tokens}
      aria-label="上下文占用"
      title={`${exact ? '本轮实际' : '发送前预估'}约 ${tokens.toLocaleString()} tokens / 窗口 ${ctx.toLocaleString()}${ctxAssumed ? '（未配置，按默认估算）' : ''}（${percent}%）。`
        + '包含历史消息、草稿、图片、待发送附件与系统提示；生成后按引擎返回的精确值显示。'
        + (danger ? '\n已接近上限：建议新建会话、减少历史消息或移除大附件。' : '')}
    >
      <span
        className="context-meter__ring"
        style={{ background: `conic-gradient(currentColor ${percent}%, var(--color-border-subtle) 0)` }}
        aria-hidden
      />
      <span className="context-meter__label">{label}</span>
      <span className="context-meter__value">{percent === 0 && tokens > 0 ? '<1%' : `${percent}%`}</span>
    </div>
  )
}
