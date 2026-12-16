import { useCallback, useEffect, useState } from 'react'
import { errorMessage, ipc } from '../lib/ipc'
import type {
  AgentPermission,
  SessionConfig,
  TaskDetail,
  TaskStatus,
  TaskSummary,
} from '../lib/types'
import { useChatStore } from '../stores/chat'
import { useUiStore } from '../stores/ui'
import {
  AlertIcon,
  CheckIcon,
  ChevronRightIcon,
  FolderIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  StopIcon,
  ZapIcon,
} from '../components/ui/icons'
import { Button, Field, IconButton } from '../components/ui/primitives'
import { Dialog } from '../components/ui/Dialog'

const STATUS_META: Record<TaskStatus, { label: string; className: string }> = {
  pending: { label: '待执行', className: 'task-badge--pending' },
  running: { label: '执行中', className: 'task-badge--running' },
  waiting_approval: { label: '等待审批', className: 'task-badge--approval' },
  completed: { label: '已完成', className: 'task-badge--completed' },
  failed: { label: '失败', className: 'task-badge--failed' },
  cancelled: { label: '已取消', className: 'task-badge--cancelled' },
}

const STATUS_FILTERS: Array<{ value: TaskStatus | ''; label: string }> = [
  { value: '', label: '全部' },
  { value: 'running', label: '执行中' },
  { value: 'waiting_approval', label: '等待审批' },
  { value: 'completed', label: '已完成' },
  { value: 'failed', label: '失败' },
  { value: 'cancelled', label: '已取消' },
  { value: 'pending', label: '待执行' },
]

function timeAgo(ts: number): string {
  if (!ts) return ''
  const diff = Date.now() - ts
  if (diff < 60_000) return '刚刚'
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`
  return `${Math.floor(diff / 86_400_000)} 天前`
}

function StatusBadge({ status }: { status: TaskStatus }) {
  const meta = STATUS_META[status] ?? STATUS_META.pending
  return <span className={`task-badge ${meta.className}`}>{meta.label}</span>
}

interface NewTaskState {
  goal: string
  workspacePath: string
  permission: AgentPermission
  autoApprove: boolean
}

const emptyNewTask = (): NewTaskState => ({
  goal: '',
  workspacePath: '',
  permission: 'edit',
  autoApprove: false,
})

/** P3.2 B1：Agent Task 产品入口。会话即任务，task_id 即 session_id。 */
export function TasksView() {
  const toast = useUiStore((s) => s.toast)
  const setView = useUiStore((s) => s.setView)
  const selectSession = useChatStore((s) => s.selectSession)
  const setDraft = useChatStore((s) => s.setDraft)

  const [tasks, setTasks] = useState<TaskSummary[]>([])
  const [query, setQuery] = useState('')
  const [statusFilter, setStatusFilter] = useState<TaskStatus | ''>('')
  const [loading, setLoading] = useState(false)
  const [detail, setDetail] = useState<TaskDetail | null>(null)
  const [detailLoading, setDetailLoading] = useState(false)
  const [createOpen, setCreateOpen] = useState(false)
  const [newTask, setNewTask] = useState<NewTaskState>(emptyNewTask)
  const [creating, setCreating] = useState(false)
  const [actionBusy, setActionBusy] = useState(false)

  const load = useCallback(async () => {
    setLoading(true)
    try {
      const list = await ipc.taskList(query || undefined, statusFilter || undefined, 200, 0)
      setTasks(list)
    } catch (error) {
      toast('error', `加载任务失败：${errorMessage(error)}`)
    } finally {
      setLoading(false)
    }
  }, [query, statusFilter, toast])

  useEffect(() => {
    void load()
  }, [load])

  // 任务执行状态变化时，列表需要刷新。这里用低频轮询覆盖后端状态转换
  // （waiting_approval → running → completed 等），不打断用户操作。
  useEffect(() => {
    const timer = window.setInterval(() => {
      if (detail || document.hidden) return
      void load()
    }, 4000)
    return () => window.clearInterval(timer)
  }, [detail, load])

  const openDetail = useCallback(async (id: string) => {
    setDetailLoading(true)
    try {
      setDetail(await ipc.taskDetail(id))
    } catch (error) {
      toast('error', `读取任务详情失败：${errorMessage(error)}`)
    } finally {
      setDetailLoading(false)
    }
  }, [toast])

  const handleCreate = useCallback(async () => {
    if (!newTask.goal.trim()) {
      toast('info', '请先填写任务目标')
      return
    }
    setCreating(true)
    try {
      const config: Partial<SessionConfig> = {
        workspacePath: newTask.workspacePath.trim(),
        agentMode: true,
        agentPermission: newTask.permission,
        agentAutoApprove: newTask.autoApprove,
      }
      const task = await ipc.taskCreate(
        newTask.goal.trim(),
        null,
        config as SessionConfig,
      )
      toast('success', '任务已创建，现在可以委托智能体执行')
      setCreateOpen(false)
      setNewTask(emptyNewTask())
      await load()
      await openDetail(task.id)
    } catch (error) {
      toast('error', `创建任务失败：${errorMessage(error)}`)
    } finally {
      setCreating(false)
    }
  }, [newTask, toast, load, openDetail])

  const handleContinue = useCallback(async (taskId: string) => {
    setActionBusy(true)
    try {
      const view = await ipc.taskContinue(taskId)
      await selectSession(taskId)
      // 预填续跑指令到输入框，由用户确认后手动发送（不自动发送）。
      setDraft(view.continuePrompt)
      toast('info', '已载入任务上下文，请确认输入框内容后点击发送继续执行')
      setView('chat')
    } catch (error) {
      toast('error', `继续任务失败：${errorMessage(error)}`)
    } finally {
      setActionBusy(false)
    }
  }, [selectSession, setDraft, setView, toast])

  const handleCancel = useCallback(async (taskId: string) => {
    setActionBusy(true)
    try {
      await ipc.taskCancel(taskId)
      toast('success', '已请求取消当前执行')
      await load()
      if (detail?.summary.id === taskId) await openDetail(taskId)
    } catch (error) {
      toast('error', `取消失败：${errorMessage(error)}`)
    } finally {
      setActionBusy(false)
    }
  }, [detail, load, openDetail, toast])

  const handleOpenInChat = useCallback(async (taskId: string) => {
    await selectSession(taskId)
    setView('chat')
  }, [selectSession, setView])

  return (
    <div className="tasks-view">
      <div className="tasks-head">
        <div className="tasks-head__text">
          <strong className="tasks-head__title">Agent 任务</strong>
          <span className="tasks-head__desc">
            委托智能体在本地项目完成一件事。任务与普通对话分开管理，但共用同一套消息与执行引擎。
          </span>
        </div>
        <Button variant="primary" onClick={() => setCreateOpen(true)}>
          <PlusIcon size={14} /> 新建任务
        </Button>
      </div>

      <div className="tasks-toolbar">
        <div className="tasks-search">
          <SearchIcon size={14} />
          <input
            className="input input--sm"
            value={query}
            placeholder="搜索目标或标题…"
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
        <div className="tasks-filters">
          {STATUS_FILTERS.map((f) => (
            <button
              type="button"
              key={f.value}
              className={`tasks-filter${statusFilter === f.value ? ' tasks-filter--active' : ''}`}
              onClick={() => setStatusFilter(f.value)}
            >
              {f.label}
            </button>
          ))}
        </div>
        <IconButton label="刷新" onClick={() => void load()} disabled={loading}>
          <RefreshIcon size={14} />
        </IconButton>
      </div>

      <div className="tasks-body">
        <div className="tasks-list">
          {loading && tasks.length === 0 ? (
            <div className="empty-state"><div className="empty-state__title">加载中…</div></div>
          ) : tasks.length === 0 ? (
            <div className="empty-state">
              <div className="empty-state__icon"><ZapIcon size={22} /></div>
              <div className="empty-state__title">还没有 Agent 任务</div>
              <div className="empty-state__desc">点「新建任务」，描述你希望智能体完成的事。</div>
            </div>
          ) : (
            tasks.map((task) => (
              <button
                type="button"
                key={task.id}
                className={`task-row${detail?.summary.id === task.id ? ' task-row--active' : ''}`}
                onClick={() => void openDetail(task.id)}
              >
                <div className="task-row__top">
                  <StatusBadge status={task.status} />
                  <span className="task-row__time muted">{timeAgo(task.updatedAt)}</span>
                </div>
                <div className="task-row__goal">{task.goal}</div>
                <div className="task-row__meta muted">
                  {task.modelId ? <span className="mono" title="最近执行模型">{task.modelId}</span> : <span>尚未执行</span>}
                  <span>·</span>
                  <span>{task.messageCount} 条消息</span>
                </div>
              </button>
            ))
          )}
        </div>

        <div className="tasks-detail">
          {detailLoading ? (
            <div className="empty-state"><div className="empty-state__title">加载详情中…</div></div>
          ) : !detail ? (
            <div className="empty-state">
              <div className="empty-state__icon"><ChevronRightIcon size={20} /></div>
              <div className="empty-state__title">选择一个任务查看详情</div>
              <div className="empty-state__desc">查看目标、执行轨迹与文件变更，或继续执行。</div>
            </div>
          ) : (
            <TaskDetailPanel
              detail={detail}
              actionBusy={actionBusy}
              onOpenInChat={() => void handleOpenInChat(detail.summary.id)}
              onContinue={() => void handleContinue(detail.summary.id)}
              onCancel={() => void handleCancel(detail.summary.id)}
              onRefresh={() => void openDetail(detail.summary.id)}
            />
          )}
        </div>
      </div>

      <Dialog
        open={createOpen}
        onOpenChange={(open) => { if (!open) setCreateOpen(false) }}
        title="新建 Agent 任务"
        footer={
          <>
            <Button onClick={() => setCreateOpen(false)} disabled={creating}>取消</Button>
            <Button variant="primary" onClick={() => void handleCreate()} disabled={creating}>
              {creating ? '创建中…' : '创建任务'}
            </Button>
          </>
        }
      >
        <div className="task-form">
          <Field label="任务目标" hint="清楚描述你希望智能体完成的事，例如「为登录模块补充单元测试并全部通过」。">
            <textarea
              className="input task-form__goal"
              value={newTask.goal}
              placeholder="例如：审查并修复 src/ 下的并发问题，附 regression 测试"
              onChange={(e) => setNewTask((s) => ({ ...s, goal: e.target.value }))}
              rows={4}
            />
          </Field>
          <Field label="工作目录" hint="留空表示在对话中再选择；Agent 工具需要一个工作目录。">
            <input
              className="input"
              value={newTask.workspacePath}
              placeholder="/path/to/project（可选，稍后可在右栏选择）"
              onChange={(e) => setNewTask((s) => ({ ...s, workspacePath: e.target.value }))}
            />
          </Field>
          <Field label="执行权限">
            <select
              className="input"
              value={newTask.permission}
              onChange={(e) => setNewTask((s) => ({ ...s, permission: e.target.value as AgentPermission }))}
            >
              <option value="read">只读 · 仅查看与分析</option>
              <option value="edit">可改写文件</option>
              <option value="full">可改写文件并执行命令</option>
            </select>
          </Field>
          <label className="task-form__check">
            <input
              type="checkbox"
              checked={newTask.autoApprove}
              onChange={(e) => setNewTask((s) => ({ ...s, autoApprove: e.target.checked }))}
            />
            <span>自动批准工具操作（不再逐次确认）</span>
          </label>
        </div>
      </Dialog>
    </div>
  )
}

function TaskDetailPanel({
  detail,
  actionBusy,
  onOpenInChat,
  onContinue,
  onCancel,
  onRefresh,
}: {
  detail: TaskDetail
  actionBusy: boolean
  onOpenInChat: () => void
  onContinue: () => void
  onCancel: () => void
  onRefresh: () => void
}) {
  const { summary, config } = detail
  const running = summary.status === 'running' || summary.status === 'waiting_approval'
  const canContinue = summary.status === 'completed' || summary.status === 'failed' || summary.status === 'cancelled' || summary.status === 'pending'

  return (
    <div className="task-detail-panel">
      <div className="task-detail__head">
        <div>
          <div className="task-detail__title">{summary.goal}</div>
          <div className="task-detail__sub muted">
            <StatusBadge status={summary.status} />
            {summary.statusReason ? <span className="task-detail__reason">{summary.statusReason}</span> : null}
          </div>
        </div>
        <IconButton label="刷新" onClick={onRefresh}><RefreshIcon size={14} /></IconButton>
      </div>

      <div className="task-detail__meta">
        <div className="task-detail__meta-item">
          <span className="muted">最近执行模型</span>
          <span className="mono">{summary.modelId || '尚未执行（显示当前引擎模型）'}</span>
        </div>
        <div className="task-detail__meta-item">
          <span className="muted">工作目录</span>
          <span className="mono task-detail__path">
            <FolderIcon size={13} /> {config.workspacePath || '未选择（对话中可设置）'}
          </span>
        </div>
        <div className="task-detail__meta-item">
          <span className="muted">执行模式</span>
          <span>{config.agentMode ? 'Agent' : '普通'} · {permissionLabel(config.agentPermission)}</span>
        </div>
        <div className="task-detail__meta-item">
          <span className="muted">消息</span>
          <span>{summary.messageCount} 条 · 更新于 {timeAgo(summary.updatedAt)}</span>
        </div>
      </div>

      <div className="task-detail__actions">
        <Button variant="primary" onClick={onOpenInChat}>
          <ChevronRightIcon size={14} /> 打开对话
        </Button>
        {running ? (
          <Button onClick={onCancel} disabled={actionBusy}>
            <StopIcon size={14} /> 取消执行
          </Button>
        ) : null}
        {canContinue ? (
          <Button onClick={onContinue} disabled={actionBusy}>
            <ZapIcon size={14} /> 继续执行
          </Button>
        ) : null}
      </div>

      {summary.statusReason === 'approval_lost_after_restart' || summary.statusReason === 'process_interrupted' ? (
        <div className="task-detail__notice">
          <AlertIcon size={14} />
          <span>上次执行因应用退出而中断，可点击「继续执行」从已有上下文续跑。</span>
        </div>
      ) : null}

      {detail.messages.length === 0 ? (
        <div className="empty-state">
          <div className="empty-state__title">还没有执行记录</div>
          <div className="empty-state__desc">打开对话，描述第一步要做什么，智能体会开始执行。</div>
        </div>
      ) : (
        <div className="task-detail__timeline">
          {detail.messages.slice(-30).map((m) => (
            <div key={m.id} className={`task-msg task-msg--${m.role}`}>
              <div className="task-msg__head">
                <span className="task-msg__role">{m.role === 'user' ? '你' : m.role === 'assistant' ? '智能体' : m.role}</span>
                <span className="muted">{timeAgo(m.createdAt)}</span>
                {m.model ? <span className="mono muted">{m.model}</span> : null}
              </div>
              <div className="task-msg__body">{m.content || (m.toolCallsJson ? '（工具调用）' : '')}</div>
              {m.toolCallsJson ? (
                <div className="task-msg__tools"><CheckIcon size={12} /> 含工具执行轨迹</div>
              ) : null}
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

function permissionLabel(p: AgentPermission): string {
  switch (p) {
    case 'read': return '只读'
    case 'plan': return '计划'
    case 'edit': return '可改写'
    case 'full': return '完全'
    default: return p
  }
}
