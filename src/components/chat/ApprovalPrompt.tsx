import { useChatStore } from '../../stores/chat'
import type { AgentApprovalRequest } from '../../lib/types'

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
  const respond = useChatStore((s) => s.respondApproval)
  if (!request) return null

  const isCommand = request.category === 'run'
  const label = TOOL_LABELS[request.tool] ?? (isCommand ? '执行操作' : '修改文件')
  const bytes = typeof request.args?.content === 'string'
    ? new TextEncoder().encode(request.args.content as string).length
    : 0

  return (
    <section className="approval-card" role="dialog" aria-label="需要你的确认">
      <div className="approval-card__head">
        <span className="approval-card__title">需要你的确认</span>
        <span className="approval-card__tag">{label}</span>
        <span className="approval-card__hint">本轮执行已暂停，等待你选择</span>
      </div>

      {request.path ? (
        <div className="approval-card__target mono" title={request.path}>
          {request.path}
          {request.tool === 'write_file' && bytes > 0 ? (
            <span className="approval-card__meta"> · {bytes} 字节</span>
          ) : null}
        </div>
      ) : null}

      {isCommand ? (
        <>
          <pre className="approval-card__command mono">{request.command || request.preview}</pre>
          <div className="approval-card__warn">
            模型将在这台电脑上执行上述命令。请确认命令内容可信，拒绝不会中断整轮对话。
          </div>
        </>
      ) : (
        <DiffPreview request={request} />
      )}

      <div className="approval-card__actions">
        <button
          type="button"
          className="btn btn--ghost btn--sm"
          onClick={() => void respond('deny')}
        >
          拒绝
        </button>
        <button
          type="button"
          className="btn btn--outline btn--sm"
          onClick={() => void respond('allow_session')}
          title={isCommand ? '本会话内后续 20 次命令不再逐次确认，之后会重新询问' : '本会话内后续 20 次写文件不再逐次确认，之后会重新询问'}
        >
          本会话允许 20 次
        </button>
        <button
          type="button"
          className="btn btn--primary btn--sm"
          onClick={() => void respond('allow')}
        >
          仅本次允许
        </button>
      </div>
    </section>
  )
}
