// P3.1-B：活动面板统计的定向测试。
// 覆盖 meta 分类、旧数据无 meta、MCP null、未知工具与失败计数，全部为纯函数断言。

import { describe, expect, it } from 'vitest'
import { collectStats } from './agentStats'
import type { ToolCallEntry, ToolMeta } from './types'

function metaOf(overrides: Partial<ToolMeta> = {}): ToolMeta {
  return {
    name: 'read_file',
    displayName: '读取文件',
    category: 'read',
    mutates: false,
    requiresApproval: false,
    inActivity: true,
    ...overrides,
  }
}

function call(overrides: Partial<ToolCallEntry> = {}): ToolCallEntry {
  return {
    id: 'c1',
    name: 'tool',
    arguments: {},
    result: {},
    status: 'done',
    ...overrides,
  }
}

describe('collectStats with backend meta', () => {
  it('按 meta.category 统计读取、写入、命令、计划、联网与记忆', () => {
    const stats = collectStats([
      call({ name: 'write_file', meta: metaOf({ name: 'write_file', category: 'write', mutates: true, displayName: '写入文件' }), result: { path: 'a.ts', action: 'created' } }),
      call({ name: 'edit_file', meta: metaOf({ name: 'edit_file', category: 'write', mutates: true, displayName: '修改文件' }), result: { path: 'b.ts' } }),
      call({ name: 'read_file', meta: metaOf(), result: { path: 'b.ts', preview: 'x' } }),
      call({ name: 'run_command', meta: metaOf({ name: 'run_command', category: 'run', mutates: true, displayName: '执行命令' }), result: { exitCode: 0 } }),
      call({ name: 'update_plan', meta: metaOf({ name: 'update_plan', category: 'plan', displayName: '更新计划' }) }),
      call({ name: 'web_search', meta: metaOf({ name: 'web_search', category: 'web', displayName: '联网搜索' }) }),
      call({ name: 'memory_write', meta: metaOf({ name: 'memory_write', category: 'memory', mutates: true, displayName: '写入项目记忆' }), result: { path: '.foru/MEMORY.md' } }),
    ])
    expect(stats.created).toBe(1)
    expect(stats.edited).toBe(2)
    expect(stats.read).toBe(1)
    expect(stats.commands).toBe(1)
    expect(stats.plans).toBe(1)
    expect(stats.searches).toBe(1)
    expect([...stats.paths].sort()).toEqual(['.foru/MEMORY.md', 'a.ts', 'b.ts'])
  })

  it('补丁按文件真实动作分别计数', () => {
    const stats = collectStats([
      call({
        name: 'apply_patch',
        meta: metaOf({ name: 'apply_patch', category: 'write', mutates: true, displayName: '应用补丁' }),
        result: {
          files: [
            { path: 'new.ts', action: 'created' },
            { path: 'old.ts', action: 'modified' },
          ],
        },
      }),
    ])
    expect(stats.created).toBe(1)
    expect(stats.edited).toBe(1)
  })

  it('只读的 worktree 工具按读取统计，mutates 的按修改统计', () => {
    const stats = collectStats([
      call({ name: 'worktree_list', meta: metaOf({ name: 'worktree_list', category: 'worktree' }) }),
      call({ name: 'worktree_create', meta: metaOf({ name: 'worktree_create', category: 'worktree', mutates: true }), result: { name: 'feature' } }),
    ])
    expect(stats.read).toBe(1)
    expect(stats.edited).toBe(1)
  })
})

describe('collectStats legacy compatibility', () => {
  it('旧数据无 meta 时按结果字段推断，不崩溃', () => {
    const stats = collectStats([
      call({ name: 'legacy_cmd', result: { exitCode: 1, error: 'boom' } }),
      call({ name: 'mcp__srv__tool', meta: null, result: { content: 'ok' } }),
      call({ name: 'future_tool', meta: null }),
    ])
    expect(stats.commands).toBe(1)
    expect(stats.searches).toBe(2)
    expect(stats.failed).toBe(1)
  })

  it('失败调用无论类别都计入失败数', () => {
    const stats = collectStats([
      call({ name: 'write_file', status: 'failed', meta: metaOf({ name: 'write_file', category: 'write', mutates: true }), result: { error: 'disk full' } }),
    ])
    expect(stats.failed).toBe(1)
  })
})
