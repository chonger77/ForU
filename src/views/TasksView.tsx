import { Fragment, useCallback, useEffect, useRef, useState } from 'react'
import { open as openDialog } from '@tauri-apps/plugin-dialog'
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
  ChevronDownIcon,
  ChevronRightIcon,
  FolderIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  StopIcon,
  XIcon,
  ZapIcon,
} from '../components/ui/icons'
import { Button, Field, IconButton } from '../components/ui/primitives'
import { Tooltip } from '../components/ui/Tooltip'
import { PageFrame } from '../components/layout/PageFrame'
import { Dialog } from '../components/ui/Dialog'
import { Pressable } from '../motion'
import { TaskActivityTimeline } from '../components/tasks/TaskActivityTimeline'
import { TaskApprovalPanel } from '../components/tasks/TaskApprovalPanel'
import { TaskFileChangesPanel } from '../components/tasks/TaskFileChangesPanel'
import { TaskRestorePanel } from '../components/tasks/TaskRestorePanel'

const STATUS_META: Record<TaskStatus, { label: string; className: string }> = {
  pending: { label: '待执行', className: 'task-badge--pending' },
  running: { label: '执行中', className: 'task-badge--running' },
  waiting_approval: { label: '等待审批', className: 'task-badge--approval' },
  completed: { label: '已完成', className: 'task-badge--completed' },
  failed: { label: '失败', className: 'task-badge--failed' },
  cancelled: { label: '已取消', className: 'task-badge--cancelled' },
}

type TaskCounts = Record<TaskStatus | 'all', number>

const EMPTY_COUNTS: TaskCounts = {
  all: 0,
  pending: 0,
  running: 0,
  waiting_approval: 0,
  completed: 0,
  failed: 0,
  cancelled: 0,
}

/** 进行中 / 已结束分组：需要人工介入的状态用数量强调，终态只做轻量计数。 */
const STATUS_FILTERS: Array<{
  value: TaskStatus | ''
  label: string
  countKey: TaskStatus | 'all'
  group?: 'done'
  tone?: 'urgent' | 'danger'
}> = [
  { value: '', label: '全部', countKey: 'all' },
  { value: 'running', label: '执行中', countKey: 'running' },
  { value: 'waiting_approval', label: '等待审批', countKey: 'waiting_approval', tone: 'urgent' },
  { value: 'pending', label: '待执行', countKey: 'pending' },
  { value: 'completed', label: '已完成', countKey: 'completed', group: 'done' },
  { value: 'failed', label: '失败', countKey: 'failed', group: 'done', tone: 'danger' },
  { value: 'cancelled', label: '已取消', countKey: 'cancelled', group: 'done' },
]

/** 空状态里可直接点选的示例目标，降低空白页的上手门槛。 */
const EXAMPLE_GOALS = [
  '为登录模块补充单元测试并全部通过',
  '审查 src/ 下的并发问题，附回归测试',
  '把 README 补成完整的新手上手指南',
]

/** 胶囊只显示末级目录名，完整路径放在 title 与菜单项里。 */
function folderLabel(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path
}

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

const emptyNewTask = (workspacePath = ''): NewTaskState => ({
  goal: '',
  workspacePath,
  permission: 'edit',
  autoApprove: false,
})

/** P3.2 B1：Agent Task 产品入口。会话即任务，task_id 即 session_id。 */
export function TasksView() {
  const toast = useUiStore((s) => s.toast)
  const setView = useUiStore((s) => s.setView)
  const workspacePath = useUiStore((s) => s.tasksWorkspacePath)
  const recentWorkspaces = useUiStore((s) => s.tasksRecentWorkspaces)
  const setWorkspacePath = useUiStore((s) => s.setTasksWorkspacePath)
  const setDockTaskCounts = useUiStore((s) => s.setDockTaskCounts)
  const selectSession = useChatStore((s) => s.selectSession)
  const setDraft = useChatStore((s) => s.setDraft)

  const [tasks, setTasks] = useState<TaskSummary[]>([])
  const [counts, setCounts] = useState<TaskCounts>(EMPTY_COUNTS)
  const [query, setQuery] = useState('')
  const [statusFilter, setStatusFilter] = useState<TaskStatus | ''>('')
  const [loading, setLoading] = useState(false)
  const [detail, setDetail] = useState<TaskDetail | null>(null)
  const [detailLoading, setDetailLoading] = useState(false)
  const [createOpen, setCreateOpen] = useState(false)
  const [newTask, setNewTask] = useState<NewTaskState>(() => emptyNewTask(workspacePath))
  const [creating, setCreating] = useState(false)
  const [actionBusy, setActionBusy] = useState(false)
  const [workspaceMenuOpen, setWorkspaceMenuOpen] = useState(false)
  const searchRef = useRef<HTMLInputElement>(null)
  const workspaceMenuRef = useRef<HTMLDivElement>(null)
  /** 待审批任务打开详情时滚动到审批区，减少在长详情里找按钮的成本。 */
  const approvalScrollRef = useRef(false)

  // 无筛选的全量列表只为计数服务：搜索/筛选仍交给后端，不改原有查询语义。
  const load = useCallback(async () => {
    setLoading(true)
    try {
      const [list, all] = await Promise.all([
        ipc.taskList(query || undefined, statusFilter || undefined, 200, 0),
        ipc.taskList(undefined, undefined, 500, 0),
      ])
      setTasks(list)
      const next: TaskCounts = {
        ...EMPTY_COUNTS,
        all: all.length,
        pending: all.filter((item) => item.status === 'pending').length,
        running: all.filter((item) => item.status === 'running').length,
        waiting_approval: all.filter((item) => item.status === 'waiting_approval').length,
        completed: all.filter((item) => item.status === 'completed').length,
        failed: all.filter((item) => item.status === 'failed').length,
        cancelled: all.filter((item) => item.status === 'cancelled').length,
      }
      setCounts(next)
      setDockTaskCounts({ running: next.running, approval: next.waiting_approval })
    } catch (error) {
      toast('error', `加载任务失败：${errorMessage(error)}`)
    } finally {
      setLoading(false)
    }
  }, [query, statusFilter, toast, setDockTaskCounts])

  useEffect(() => {
    if (!workspaceMenuOpen) return
    const onDown = (event: MouseEvent) => {
      if (!workspaceMenuRef.current?.contains(event.target as Node)) setWorkspaceMenuOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    return () => document.removeEventListener('mousedown', onDown)
  }, [workspaceMenuOpen])

  // ⌘F / Ctrl+F 在任务页聚焦任务搜索；对话页的同名快捷键由 App 独占，互不干扰。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== 'f') return
      if (document.querySelector('[role="dialog"]')) return
      event.preventDefault()
      searchRef.current?.focus()
      searchRef.current?.select()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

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

  // 任务详情打开时，上面的列表轮询会让位（避免打断阅读），但详情头部的状态
  // 徽标 / 「取消执行」「继续执行」按钮不能因此冻结：后端状态转换
  // （running → waiting_approval → completed 等）没有全局事件，只靠 task_status
  // 查询暴露。这里用轻量状态查询只更新摘要里的可变字段，不重拉整份详情——
  // 后者会重建 messages/config 对象，让活动、审批、恢复等子面板的展开/翻页
  // 状态被重置。查询失败静默跳过，下一轮再试，不打扰用户。
  const openTaskId = detail?.summary.id ?? null
  useEffect(() => {
    if (!openTaskId) return
    let cancelled = false
    const tick = async () => {
      if (document.hidden) return
      try {
        const status = await ipc.taskStatus(openTaskId)
        if (cancelled) return
        setDetail((prev) => mergeTaskStatusIntoDetail(prev, status))
      } catch {
        // 状态查询失败不弹提示：低频轮询下一轮会重试，避免噪声。
      }
    }
    void tick()
    const timer = window.setInterval(() => void tick(), 4000)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [openTaskId])

  const openDetail = useCallback(async (id: string, focusApproval = false) => {
    setDetailLoading(true)
    if (focusApproval) approvalScrollRef.current = true
    try {
      setDetail(await ipc.taskDetail(id))
    } catch (error) {
      approvalScrollRef.current = false
      toast('error', `读取任务详情失败：${errorMessage(error)}`)
    } finally {
      setDetailLoading(false)
    }
  }, [toast])

  // 详情渲染后再滚动：审批面板按 taskId 异步加载，早一帧取不到节点。
  useEffect(() => {
    if (!approvalScrollRef.current || detailLoading || !detail) return
    approvalScrollRef.current = false
    requestAnimationFrame(() => {
      const section = document.querySelector('.task-approval')
      section?.scrollIntoView({ behavior: 'smooth', block: 'start' })
    })
  }, [detail, detailLoading])

  const pickWorkspace = async () => {
    try {
      const selected = await openDialog({ directory: true, multiple: false, title: '选择 Agent 任务工作目录' })
      if (typeof selected !== 'string') return
      setWorkspacePath(selected)
      setWorkspaceMenuOpen(false)
      setNewTask((prev) => ({ ...prev, workspacePath: selected }))
      toast('success', `任务工作目录已切换为 ${folderLabel(selected)}`)
    } catch (error) {
      toast('error', `选择目录失败：${errorMessage(error)}`)
    }
  }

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
      setNewTask(emptyNewTask(workspacePath))
      await load()
      await openDetail(task.id)
    } catch (error) {
      toast('error', `创建任务失败：${errorMessage(error)}`)
    } finally {
      setCreating(false)
    }
  }, [newTask, workspacePath, toast, load, openDetail])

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
    <PageFrame
      title="Agent 任务"
      className="page--tasks"
      desc="在本地工作目录中自主推进任务，记录目标、工具调用与文件改动。"
      headerMeta={
        <div className="tasks-ws" ref={workspaceMenuRef}>
          <span className="tasks-ws__mark" aria-hidden><FolderIcon size={12} /></span>
          <span className="tasks-ws__name" title={workspacePath || '尚未绑定工作目录'}>
            {workspacePath ? folderLabel(workspacePath) : '未绑定工作目录'}
          </span>
          <Tooltip label="切换或选择任务工作目录">
            <button
              type="button"
              className="tasks-ws__switch"
              aria-label="切换任务工作目录"
              aria-expanded={workspaceMenuOpen}
              onClick={() => setWorkspaceMenuOpen((v) => !v)}
            >
              <ChevronDownIcon size={12} />
            </button>
          </Tooltip>
          {workspaceMenuOpen ? (
            <div className="tasks-ws__menu" role="menu">
              <div className="tasks-ws__menu-title">任务工作目录</div>
              {recentWorkspaces.map((path) => (
                <button
                  key={path}
                  type="button"
                  role="menuitem"
                  className={`tasks-ws__menu-item${path === workspacePath ? ' is-current' : ''}`}
                  title={path}
                  onClick={() => {
                    setWorkspacePath(path)
                    setNewTask((prev) => ({ ...prev, workspacePath: path }))
                    setWorkspaceMenuOpen(false)
                  }}
                >
                  <FolderIcon size={13} />
                  <span className="truncate">{folderLabel(path)}</span>
                  {path === workspacePath ? <CheckIcon size={12} /> : null}
                </button>
              ))}
              <div className="tasks-ws__menu-sep" />
              <button type="button" role="menuitem" className="tasks-ws__menu-item" onClick={() => void pickWorkspace()}>
                <PlusIcon size={13} /> 选择其他目录…
              </button>
              {workspacePath ? (
                <button
                  type="button"
                  role="menuitem"
                  className="tasks-ws__menu-item"
                  onClick={() => {
                    setWorkspacePath('')
                    setNewTask((prev) => ({ ...prev, workspacePath: '' }))
                    setWorkspaceMenuOpen(false)
                  }}
                >
                  <XIcon size={13} /> 解除绑定
                </button>
              ) : null}
            </div>
          ) : null}
        </div>
      }
      actions={
        !loading && tasks.length === 0 ? null : (
          <Button variant="primary" onClick={() => setCreateOpen(true)}>
            <PlusIcon size={14} /> 新建任务
          </Button>
        )
      }
    >

      <div className="tasks-toolbar">
        <div className="tasks-search">
          <SearchIcon size={14} className="tasks-search__icon" />
          <input
            ref={searchRef}
            className="tasks-search__input"
            value={query}
            placeholder="搜索任务目标"
            aria-label="搜索任务目标"
            onChange={(e) => setQuery(e.target.value)}
          />
          {query ? (
            <button type="button" className="tasks-search__clear" aria-label="清空搜索" onClick={() => { setQuery(''); searchRef.current?.focus() }}>
              <XIcon size={12} />
            </button>
          ) : <kbd className="tasks-search__kbd">⌘F</kbd>}
        </div>
        <div className="tasks-toolbar__controls">
          <div className="tasks-filters" role="tablist" aria-label="任务状态筛选">
            {STATUS_FILTERS.map((f, index) => {
              const count = counts[f.countKey]
              const showDivider = f.group === 'done' && STATUS_FILTERS[index - 1]?.group !== 'done'
              const toneClass = f.tone ? ` is-${f.tone}` : ''
              return (
                <Fragment key={f.value}>
                  {showDivider ? <span className="tasks-filters__divider" role="separator" aria-orientation="vertical" /> : null}
                  <button
                    type="button"
                    role="tab"
                    aria-selected={statusFilter === f.value}
                    className={`tasks-filter${statusFilter === f.value ? ' tasks-filter--active' : ''}`}
                    onClick={() => setStatusFilter(f.value)}
                  >
                    {f.label}
                    {count > 0 ? <span className={`tasks-filter__count${toneClass}`}>{count > 99 ? '99+' : count}</span> : null}
                  </button>
                </Fragment>
              )
            })}
          </div>
          <Tooltip label="刷新任务状态（执行中每 4 秒自动刷新）">
            <IconButton label="刷新任务状态" onClick={() => void load()} disabled={loading}>
              <RefreshIcon size={14} />
            </IconButton>
          </Tooltip>
        </div>
      </div>

      {!loading && tasks.length === 0 ? (
        <div className="tasks-empty">
          <div className="tasks-empty__main">
            <div className="tasks-empty__mark"><ZapIcon size={26} /></div>
            <h2 className="tasks-empty__title">把一件事交给智能体</h2>
            <p className="tasks-empty__lead">
              智能体会在本地工作目录里自主拆解并执行，目标、工具调用与文件改动全程留痕。
            </p>
            <Button variant="primary" className="tasks-empty__cta" onClick={() => setCreateOpen(true)}>
              <PlusIcon size={15} /> 新建第一个任务
            </Button>
            <div className="tasks-empty__examples">
              <div className="tasks-empty__examples-label">试试这些目标</div>
              <div className="tasks-empty__example-grid">
                {EXAMPLE_GOALS.map((goal, index) => (
                  <Pressable
                    as="button"
                    key={goal}
                    className="tasks-empty__example"
                    onClick={() => { setNewTask({ ...emptyNewTask(workspacePath), goal }); setCreateOpen(true) }}
                  >
                    <span className="tasks-empty__example-index">{String(index + 1).padStart(2, '0')}</span>
                    <span className="tasks-empty__example-text">{goal}</span>
                    <span className="tasks-empty__example-action">填入 <ChevronRightIcon size={12} /></span>
                  </Pressable>
                ))}
              </div>
            </div>
            <div className="tasks-empty__hints">
              <span><CheckIcon size={13} /> 本地执行，代码不出机器</span>
              <span><CheckIcon size={13} /> 全程可追溯，关键操作可审批</span>
              <span><CheckIcon size={13} /> 完成后可在对话里继续追问</span>
            </div>
          </div>
        </div>
      ) : (
      <div className="tasks-body">
        <div className="tasks-list">
          <div className="tasks-list__head">
            <span>任务</span>
            <span className="tasks-list__count">{tasks.length}</span>
          </div>
          {loading && tasks.length === 0 ? (
            <div className="empty-state"><div className="empty-state__title">加载中…</div></div>
          ) : (
            tasks.map((task) => {
              const active = detail?.summary.id === task.id
              const needsApproval = task.status === 'waiting_approval'
              const step = needsApproval
                ? '等待你审批关键操作'
                : task.statusReason || task.lastMessage || (task.status === 'running' ? '智能体正在执行…' : '')
              return (
                <Pressable
                  key={task.id}
                  role="button"
                  tabIndex={0}
                  aria-current={active ? 'true' : undefined}
                  className={`task-card${active ? ' task-card--active' : ''}`}
                  onClick={() => void openDetail(task.id)}
                  onKeyDown={(event) => {
                    if (event.target instanceof HTMLElement && (event.target as HTMLElement).closest('button, a, input')) return
                    if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); void openDetail(task.id) }
                  }}
                >
                  <div className="task-card__head">
                    <StatusBadge status={task.status} />
                    <span className="task-card__time">{timeAgo(task.updatedAt)}</span>
                  </div>
                  <div className="task-card__goal">{task.goal}</div>
                  <div className="task-card__meta">
                    <span className="task-card__dir" title={workspacePath}>
                      <FolderIcon size={12} /> {workspacePath ? folderLabel(workspacePath) : '本地工作目录'}
                    </span>
                    <span>·</span>
                    <span>{task.messageCount} 条消息</span>
                  </div>
                  {step ? <div className={`task-card__step${needsApproval ? ' is-urgent' : ''}`}>{step}</div> : null}
                  <div className="task-card__actions" onClick={(event) => event.stopPropagation()}>
                    <button type="button" onClick={() => void openDetail(task.id)}>查看详情</button>
                    {needsApproval ? (
                      <button type="button" className="is-urgent" onClick={() => void openDetail(task.id, true)}>去审批</button>
                    ) : null}
                    <button type="button" onClick={() => void handleOpenInChat(task.id)}>回到对话</button>
                  </div>
                </Pressable>
              )
            })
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
      )}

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
          <Field label="工作目录" hint="默认使用顶部绑定的目录，可在此覆盖；Agent 工具需要一个工作目录。">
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
    </PageFrame>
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

      {/* P3.2 B3：审批管理 —— 待审批操作、权限范围、批准/拒绝、历史与终态。 */}
      <TaskApprovalPanel taskId={summary.id} />

      {/* P3.2 B4：文件变更 —— 精确到 hash 的变更事实账本（含 B5 Diff 查看入口）。 */}
      <TaskFileChangesPanel taskId={summary.id} />

      {/* P3.2 B6：安全恢复 —— 三方 Hash 校验的恢复预览 / 确认执行 / 历史。 */}
      <TaskRestorePanel taskId={summary.id} />

      {/* P3.2 B2：Activity 时间线 —— 任务什么时候开始、Agent 在做什么、调了哪些工具、结果如何。 */}
      <TaskActivityTimeline taskId={summary.id} />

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

/**
 * 把轻量 task_status 查询到的可变字段回填到任务详情摘要。
 * 只覆盖状态相关字段，保留 goal/title/时间戳等不变字段；id 不匹配时原样返回，
 * 防止详情已切换/关闭后过期查询回填错误任务。
 */
export function mergeTaskStatusIntoDetail(
  detail: TaskDetail | null,
  status: { taskId: string; status: TaskStatus; statusReason: string | null; statusUpdatedAt: number; activeTurnId: string | null },
): TaskDetail | null {
  if (!detail || detail.summary.id !== status.taskId) return detail
  return {
    ...detail,
    summary: {
      ...detail.summary,
      status: status.status,
      statusReason: status.statusReason,
      statusUpdatedAt: status.statusUpdatedAt,
      activeTurnId: status.activeTurnId,
    },
  }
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
