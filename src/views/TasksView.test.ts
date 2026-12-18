// P4：任务详情状态回填的纯逻辑测试（无 DOM，直接验证合并函数）。
// 覆盖：状态字段更新、不变字段保留、详情为空/任务切换时丢弃过期回填。
import { describe, expect, it } from 'vitest'
import type { TaskDetail } from '../lib/types'
import { mergeTaskStatusIntoDetail } from './TasksView'

function detail(id = 'task-1', status: TaskDetail['summary']['status'] = 'running'): TaskDetail {
  return {
    summary: {
      id,
      title: '任务',
      createdAt: 100,
      updatedAt: 200,
      modelId: 'spark-4b',
      goal: '做一件事',
      status,
      statusReason: null,
      statusUpdatedAt: 150,
      activeTurnId: 'turn-1',
      messageCount: 6,
      lastMessage: 'hi',
    },
    messages: [],
    config: {} as TaskDetail['config'],
  }
}

describe('任务详情状态回填', () => {
  it('只覆盖状态相关字段，保留目标/消息数/时间等不变字段', () => {
    const before = detail()
    const after = mergeTaskStatusIntoDetail(before, {
      taskId: 'task-1',
      status: 'completed',
      statusReason: null,
      statusUpdatedAt: 999,
      activeTurnId: null,
    })
    expect(after?.summary.status).toBe('completed')
    expect(after?.summary.statusUpdatedAt).toBe(999)
    expect(after?.summary.activeTurnId).toBeNull()
    expect(after?.summary.goal).toBe('做一件事')
    expect(after?.summary.messageCount).toBe(6)
    expect(after?.summary.updatedAt).toBe(200)
    expect(after?.summary.modelId).toBe('spark-4b')
  })

  it('详情为空时不产生对象', () => {
    expect(mergeTaskStatusIntoDetail(null, {
      taskId: 'task-1', status: 'failed', statusReason: 'boom',
      statusUpdatedAt: 1, activeTurnId: null,
    })).toBeNull()
  })

  it('任务已切换/关闭时丢弃过期查询，不回填到别的任务', () => {
    const before = detail('task-2')
    const after = mergeTaskStatusIntoDetail(before, {
      taskId: 'task-1', status: 'completed', statusReason: null,
      statusUpdatedAt: 1, activeTurnId: null,
    })
    expect(after).toBe(before)
    expect(after?.summary.status).toBe('running')
  })
})
