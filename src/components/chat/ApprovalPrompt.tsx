import { useEffect, useRef } from 'react'
import { useChatStore } from '../../stores/chat'
import { pushEscHandler } from '../../stores/ui'
import { parseToolMeta, toolCategoryLabel, toolDisplayName } from '../../lib/agentTools'
import { affectedTargets, categoryLabel } from '../../lib/approvalPrompt'
import type { AgentApprovalRequest } from '../../lib/types'
import { BaseButton } from "../ui/BaseButton"

// 现有三标签表：接口确定前保持不动，仅作为已知工具的展示名。
// 未命中的工具一律回退为后端真实工具名，不再误标为「修改文件」。
const TOOL_LABELS: Record<string, string> = {
  write_file: '写入文件',
  edit_file: '修改文件',
  run_command: '执行命令',
}

/** 编辑工具：把 old/new 参数渲染为红绿对照；写入工具：展示内容前若干行。 */
function DiffPreview({ request }: { request: AgentApprovalRequest }) {
  const args = request.args ?? {}
  if (request.tool === 'edit_file') {
    const oldText = typeof args.old_string === 'string' ? args.old_string : ''
    const newText = typeof args.new_string === 'string' ? args.new_string : ''
    const rows: Array<{ kind: 'add' | 'del'; text: string }> = []
    for (const line of oldText.split('\n').slice(0, 60)) rows.push({ kind: 'del', text: line })
    for (const line of newText.split('\n').slice(0, 60)) rows.push({ kind: 'add', text: line })
    return (
      <div className="approval-card__diff">
        {rows.map((row, index) => (
          <div
            className={`approval-card__line approval-card__line--${row.kind}`}
            key={`${row.kind}-${index}`}
          >
            {row.kind === 'add' ? '+ ' : '- '}
            {row.text || ' '}
          </div>
        ))}
      </div>
    )
  }
  const content = typeof args.content === 'string'
    ? args.content
    : request.preview
  const lines = content.split('\n')
  const shown = lines.slice(0, 40)
  return (
    <div className="approval-card__diff">
      {shown.map((line, index) => (
        <div className="approval-card__line approval-card__line--add" key={`${index}-${line.slice(0, 8)}`}>
          {'+ '}
          {line || ' '}
        </div>
      ))}
      {lines.length > shown.length ? (
        <div className="approval-card__more">… 还有 {lines.length - shown.length} 行</div>
      ) : null}
    </div>
  )
}

/** 写文件/执行命令前的确认卡：悬浮在输入框上方，本轮工具会等待这里的选择。 */
export function ApprovalPrompt() {
  const request = useChatStore((s) => s.pendingApproval)
  const responding = useChatStore((s) => s.approvalResponding)
  const respond = useChatStore((s) => s.respondApproval)
  const cardRef = useRef<HTMLElement>(null)
  // 审批出现时只把焦点落到卡片容器，绝不聚焦「仅本次允许」——
  // 用户正在输入时按 Enter/Space 会直接误授权写文件或执行命令。
  // Esc 在审批层独立消费（仅拒绝本次请求），不冒泡到全局「停止生成」。
  useEffect(() => {
    if (!request) return
    cardRef.current?.focus()
    return pushEscHandler(() => {
      if (!responding) void respond('deny')
      return true
    })
  }, [request, responding, respond])
  if (!request) return null

  const isCommand = request.category === 'run'
  // 审批载荷当前不带 meta；若后端后续内嵌则消费，否则全部回退到真实 category/tool 字段。
  // requiresApproval 只描述工具默认配置，绝不当作本次授权状态，也不改变三个审批按钮。
  const meta = parseToolMeta(request.meta) ?? null
  const label = toolDisplayName({ name: request.tool, meta }, TOOL_LABELS[request.tool])
  const categoryText = meta ? toolCategoryLabel(meta.category) : categoryLabel(request.category)
  const natureText = meta
    ? `${meta.mutates ? '会修改数据' : '不修改数据'} · ${
        meta.requiresApproval ? '工具默认需要确认' : '工具默认无需确认'
      }`
    : ''
  const bytes = typeof request.args?.content === 'string'
    ? new TextEncoder().encode(request.args.content as string).length
    : 0
  const targets = affectedTargets(request)
  // 有结构化 diff 的工具走原有 diff 区；其余工具的 preview 是后端写好的中文说明，
  // 按原文展示，不再塞进绿色的 diff 行里冒充「新增内容」。
  const hasDiff = request.tool === 'edit_file' || request.tool === 'write_file'

  return (
    <section ref={cardRef} tabIndex={-1} className="approval-card" role="dialog" aria-modal="false" aria-label="需要你的确认">
      <div className="approval-card__head">
        <span className="approval-card__title">需要你的确认</span>
        <span className="approval-card__tag">{label}</span>
        <span className="approval-card__hint">本轮执行已暂停，等待你选择</span>
      </div>

      <div className="approval-card__meta-row">
        <span className="approval-card__meta-label">操作类别</span>
        <span className="approval-card__meta-value">{categoryText}</span>
        <span className="approval-card__meta-label">实际调用</span>
        <code className="approval-card__tool-name mono" title={request.tool}>{request.tool}</code>
      </div>

      {meta ? (
        <div className="approval-card__meta-row">
          <span className="approval-card__meta-label">操作性质</span>
          <span className="approval-card__meta-value">{natureText}</span>
        </div>
      ) : null}

      {isCommand ? (
        <div className="approval-card__targets">
          <span className="approval-card__meta-label">命令内容</span>
          <pre className="approval-card__command mono">{request.command || request.preview}</pre>
        </div>
      ) : targets.length > 0 ? (
        <div className="approval-card__targets">
          <span className="approval-card__meta-label">影响范围</span>
          <div className="approval-card__target-list">
            {targets.map((target, index) => (
              <div className="approval-card__target mono" title={target} key={`${target}-${index}`}>
                {target}
                {request.tool === 'write_file' && bytes > 0 && index === 0 ? (
                  <span className="approval-card__meta"> · {bytes} 字节</span>
                ) : null}
              </div>
            ))}
          </div>
        </div>
      ) : (
        <div className="approval-card__meta-row">
          <span className="approval-card__meta-label">影响范围</span>
          <span className="approval-card__meta-value">未提供具体文件目标</span>
        </div>
      )}

      {isCommand ? null : hasDiff ? (
        <DiffPreview request={request} />
      ) : request.preview ? (
        <div className="approval-card__description">{request.preview}</div>
      ) : null}

      {isCommand ? (
        <div className="approval-card__warn">
          模型将在这台电脑上执行上述命令。请确认命令内容可信，拒绝不会中断整轮对话。
        </div>
      ) : (
        <div className="approval-card__warn approval-card__warn--soft">
          批准后将按上面的操作类别与目标执行；拒绝不会中断整轮对话。
        </div>
      )}

      <div className="approval-card__actions">
        <BaseButton
          type="button"
          className="btn btn--ghost btn--sm"
          disabled={responding}
          onClick={() => void respond('deny')}
        >
          拒绝
        </BaseButton>
        <BaseButton
          type="button"
          className="btn btn--primary btn--sm"
          disabled={responding}
          onClick={() => void respond('allow')}
        >
          {responding ? '提交中…' : '仅本次允许'}
        </BaseButton>
      </div>
      {/* 放宽授权单独成行、弱化样式：与「仅本次」风险差一目了然，避免误点。 */}
      <div className="approval-card__actions approval-card__actions--relax">
        <BaseButton
          type="button"
          className="btn btn--outline btn--sm"
          disabled={responding}
          onClick={() => void respond('allow_session')}
          title={isCommand ? '本会话内后续 20 次命令不再逐次确认，之后会重新询问' : '本会话内后续 20 次写文件不再逐次确认，之后会重新询问'}
        >
          本会话允许 20 次（将放宽后续审批）
        </BaseButton>
      </div>
    </section>
  )
}
