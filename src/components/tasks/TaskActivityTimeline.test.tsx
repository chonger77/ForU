// P3.2 B2：任务 Activity 时间线的渲染与加载逻辑测试（无 jsdom，沿用 SSR 静态渲染）。
// 覆盖：分类、空/加载/错误态、工具名与耗时展示、失败摘要、展开详情、分页合并。

import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import type { TaskActivity } from '../../lib/types'
import {
  activityDurationMs,
  activityErrorSummary,
  activityExpandable,
  activityIsFailure,
  activityKind,
  activityKindLabel,
  activityToolName,
  formatActivityAgo,
  formatActivityClock,
  formatActivityDuration,
  mergeActivityItems,
  prependActivityItems,
  summarizeActivities,
} from '../../lib/taskActivity'
import { TaskActivityTimelineView } from './TaskActivityTimeline'

function activity(overrides: Partial<TaskActivity> = {}): TaskActivity {
  return {
    id: 'a1',
    sessionId: 'task-1',
    turnId: 'turn-1',
    eventType: 'agent_phase',
    title: '开始推理',
    detail: '',
    status: 'info',
    metadata: {},
    createdAt: new Date('2026-01-02T03:04:05').getTime(),
    ...overrides,
  }
}

function render(props: Partial<React.ComponentProps<typeof TaskActivityTimelineView>> = {}) {
  return renderToStaticMarkup(
    <TaskActivityTimelineView
      items={[]}
      loading={false}
      error={null}
      hasMore={false}
      loadingOlder={false}
      expanded={{}}
      onLoadOlder={() => {}}
      onToggle={() => {}}
      {...props}
    />,
  )
}

describe('Activity 事件分类', () => {
  it('把十类事件分到四个大类', () => {
    expect(activityKind('task_started')).toBe('lifecycle')
    expect(activityKind('task_completed')).toBe('lifecycle')
    expect(activityKind('task_failed')).toBe('lifecycle')
    expect(activityKind('task_cancelled')).toBe('lifecycle')
    expect(activityKind('agent_phase')).toBe('phase')
    expect(activityKind('tool_call_started')).toBe('tool')
    expect(activityKind('tool_call_succeeded')).toBe('tool')
    expect(activityKind('tool_call_failed')).toBe('tool')
    expect(activityKind('approval_waiting')).toBe('approval')
    expect(activityKind('approval_resolved')).toBe('approval')
    expect(activityKind('restore_started')).toBe('restore')
    expect(activityKind('restore_file_restored')).toBe('restore')
    expect(activityKind('restore_file_already')).toBe('restore')
    expect(activityKind('restore_file_skipped')).toBe('restore')
    expect(activityKind('restore_file_conflict')).toBe('restore')
    expect(activityKind('restore_file_failed')).toBe('restore')
    expect(activityKind('restore_completed')).toBe('restore')
    expect(activityKind('restore_partial_failure')).toBe('restore')
  })

  it('每个大类都有可读标签', () => {
    expect(activityKindLabel('lifecycle')).toBe('任务状态')
    expect(activityKindLabel('tool')).toBe('工具调用')
    expect(activityKindLabel('approval')).toBe('审批')
    expect(activityKindLabel('restore')).toBe('安全恢复')
    expect(activityKindLabel('phase')).toBe('执行阶段')
  })
})

describe('Activity 摘要提取', () => {
  it('从 metadata 取工具名与耗时', () => {
    const item = activity({ metadata: { tool: 'read_file', durationMs: 128 } })
    expect(activityToolName(item)).toBe('read_file')
    expect(activityDurationMs(item)).toBe(128)
  })

  it('缺少 metadata 时返回空值而不是崩溃', () => {
    const item = activity({ metadata: {} })
    expect(activityToolName(item)).toBe('')
    expect(activityDurationMs(item)).toBeNull()
  })

  it('失败事件给出可理解的错误摘要', () => {
    const item = activity({
      eventType: 'tool_call_failed',
      status: 'error',
      detail: '工作区未设置',
    })
    expect(activityIsFailure(item)).toBe(true)
    expect(activityErrorSummary(item)).toBe('工作区未设置')
    // 没有 detail 时回落到 metadata.error。
    const noDetail = activity({
      eventType: 'tool_call_failed',
      status: 'error',
      detail: '',
      metadata: { error: '命令超时' },
    })
    expect(activityErrorSummary(noDetail)).toBe('命令超时')
  })

  it('失败判定同时看状态与事件类型', () => {
    expect(activityIsFailure(activity({ status: 'error' }))).toBe(true)
    expect(activityIsFailure(activity({ eventType: 'tool_call_failed' }))).toBe(true)
    expect(activityIsFailure(activity({ status: 'success' }))).toBe(false)
  })

  it('工具事件始终可展开', () => {
    expect(activityExpandable(activity({ eventType: 'tool_call_started' }))).toBe(true)
    expect(activityExpandable(activity({ detail: '有点东西' }))).toBe(true)
    expect(activityExpandable(activity({ eventType: 'agent_phase' }))).toBe(false)
  })
})

describe('Activity 合并与分页', () => {
  it('按 id 去重并按时间正序排列', () => {
    const older = activity({ id: 'x', createdAt: 100 })
    const newer = activity({ id: 'y', createdAt: 200 })
    const merged = mergeActivityItems([newer], [older])
    expect(merged.map((i) => i.id)).toEqual(['x', 'y'])
  })

  it('重复推送同一条活动不会产生重复项', () => {
    const item = activity({ id: 'dup' })
    const merged = mergeActivityItems([item], [item])
    expect(merged).toHaveLength(1)
  })

  it('加载更早的记录时接在前面且保持正序', () => {
    const current = [activity({ id: 'c', createdAt: 300 })]
    const older = [
      activity({ id: 'a', createdAt: 100 }),
      activity({ id: 'b', createdAt: 200 }),
    ]
    const merged = prependActivityItems(current, older)
    expect(merged.map((i) => i.id)).toEqual(['a', 'b', 'c'])
  })

  it('统计工具 / 失败 / 审批次数', () => {
    const stats = summarizeActivities([
      activity({ id: '1', eventType: 'tool_call_succeeded' }),
      activity({ id: '2', eventType: 'tool_call_failed', status: 'error' }),
      activity({ id: '3', eventType: 'approval_waiting' }),
    ])
    expect(stats.tools).toBe(2)
    expect(stats.failures).toBe(1)
    expect(stats.approvals).toBe(1)
  })
})

describe('Activity 时间格式化', () => {
  it('按 HH:MM:SS 展示发生时刻', () => {
    expect(formatActivityClock(new Date('2026-01-02T03:04:05').getTime())).toBe('03:04:05')
    expect(formatActivityClock(0)).toBe('--:--:--')
  })

  it('相对时间按量级递减', () => {
    const now = 1_000_000_000
    expect(formatActivityAgo(now - 5_000, now)).toBe('刚刚')
    expect(formatActivityAgo(now - 120_000, now)).toBe('2 分钟前')
    expect(formatActivityAgo(now - 7_200_000, now)).toBe('2 小时前')
  })

  it('耗时按量级格式化', () => {
    expect(formatActivityDuration(12)).toBe('12ms')
    expect(formatActivityDuration(1500)).toBe('1.5s')
    expect(formatActivityDuration(65_000)).toBe('1m 5s')
  })
})

describe('Activity 时间线渲染', () => {
  it('加载中显示加载态', () => {
    const html = render({ loading: true })
    expect(html).toContain('加载中')
    expect(html).toContain('aria-busy="true"')
  })

  it('空状态给出明确说明', () => {
    const html = render({ items: [] })
    expect(html).toContain('还没有执行活动')
  })

  it('错误态展示可读错误信息', () => {
    const html = render({ error: '数据库锁异常' })
    expect(html).toContain('活动记录加载失败')
    expect(html).toContain('数据库锁异常')
  })

  it('区分任务状态、工具调用与审批等待', () => {
    const html = render({
      items: [
        activity({ id: '1', eventType: 'task_started', title: '任务开始执行' }),
        activity({
          id: '2',
          eventType: 'tool_call_succeeded',
          title: '工具完成：读取文件',
          metadata: { tool: 'read_file', durationMs: 42 },
        }),
        activity({ id: '3', eventType: 'approval_waiting', title: '等待审批：写入文件' }),
      ],
    })
    expect(html).toContain('任务状态')
    expect(html).toContain('工具调用')
    expect(html).toContain('审批')
    expect(html).toContain('任务开始执行')
    // 工具名与耗时都展示出来。
    expect(html).toContain('read_file')
    expect(html).toContain('42ms')
    expect(html).toContain('等待审批：写入文件')
  })

  it('失败事件显示错误摘要', () => {
    const html = render({
      items: [
        activity({
          id: '1',
          eventType: 'tool_call_failed',
          status: 'error',
          title: '工具失败：写入文件',
          detail: '磁盘已满',
        }),
      ],
    })
    expect(html).toContain('磁盘已满')
    expect(html).toContain('task-activity__item--error')
  })

  it('展开后显示详情正文', () => {
    const item = activity({ id: '1', detail: '读取了 src/main.rs' })
    const collapsed = render({ items: [item] })
    expect(collapsed).not.toContain('读取了 src/main.rs')
    const expanded = render({ items: [item], expanded: { '1': true } })
    expect(expanded).toContain('读取了 src/main.rs')
  })

  it('还有更早记录时展示加载入口', () => {
    const html = render({ items: [activity()], hasMore: true })
    expect(html).toContain('加载更早的记录')
  })

  it('任务级事件直接摊开摘要，不必展开', () => {
    const html = render({
      items: [
        activity({
          id: '1',
          eventType: 'task_started',
          title: '任务开始执行',
          detail: '为登录模块补充单元测试',
        }),
      ],
    })
    expect(html).toContain('为登录模块补充单元测试')
  })

  it('没有更早记录时不展示加载入口', () => {
    const html = render({ items: [activity()], hasMore: false })
    expect(html).not.toContain('加载更早的记录')
  })
})
