// P3.1-B：工具卡片的定向渲染测试（无 jsdom，沿用 SSR 静态渲染）。
// 覆盖：meta 显示名、MCP meta=null、旧数据无 meta、未知工具降级，均不依赖真实后端。

import { describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import type { ToolCallEntry, ToolMeta } from '../../lib/types'

vi.mock('../../stores/chat', () => {
  const state = { currentId: 'session-1' }
  return {
    useChatStore: Object.assign(
      (selector: (s: typeof state) => unknown) => selector(state),
      { getState: () => state },
    ),
  }
})
vi.mock('../../stores/ui', () => ({
  useUiStore: { getState: () => ({ toast: vi.fn() }) },
}))
vi.mock('../../lib/ipc', () => ({
  errorMessage: (error: unknown) => String(error),
  ipc: { agentUndoBatch: vi.fn(), openExternal: vi.fn() },
}))

import { ToolCallCard } from './ToolCallCard'

function metaOf(overrides: Partial<ToolMeta> = {}): ToolMeta {
  return {
    name: 'delete_file',
    displayName: '删除文件',
    category: 'write',
    mutates: true,
    requiresApproval: true,
    inActivity: true,
    ...overrides,
  }
}

function call(overrides: Partial<ToolCallEntry> = {}): ToolCallEntry {
  return {
    id: 'c1',
    name: 'delete_file',
    arguments: { path: 'src/old.ts' },
    result: { path: 'src/old.ts', backup: 'backup-1' },
    status: 'done',
    ...overrides,
  }
}

describe('ToolCallCard 统一元数据展示', () => {
  it('内置工具优先显示 meta.displayName，并保留真实工具名与类别', () => {
    const html = renderToStaticMarkup(<ToolCallCard call={call({ meta: metaOf() })} />)
    expect(html).toContain('删除文件')
    expect(html).toContain('delete_file')
    expect(html).toContain('tool-card--cat-write')
    expect(html).toContain('tool-card__kind')
    expect(html).toContain('写入')
    expect(html).toContain('src/old.ts')
  })

  it('MCP 工具 meta=null 时按真实工具名降级，仍可正常展示', () => {
    const html = renderToStaticMarkup(<ToolCallCard call={call({
      id: 'mcp-1',
      name: 'mcp__github__search_code',
      meta: null,
      result: { content: 'found', server: 'github', tool: 'search_code' },
    })} />)
    expect(html).toContain('MCP · search_code')
    expect(html).toContain('mcp__github__search_code')
    expect(html).toContain('tool-card--cat-mcp')
    expect(html).toContain('tool-card__kind')
  })

  it('旧历史数据无 meta 时沿用已有标签，不新增类别猜测', () => {
    const html = renderToStaticMarkup(<ToolCallCard call={call()} />)
    expect(html).toContain('删除文件')
    expect(html).toContain('delete_file')
    expect(html).not.toContain('tool-card__kind')
  })

  it('未知工具不会被丢弃，保留原始工具名', () => {
    const html = renderToStaticMarkup(<ToolCallCard call={call({
      id: 'u1',
      name: 'future_tool',
      meta: null,
      result: { content: 'result text' },
    })} />)
    expect(html).toContain('future_tool')
    expect(html).toContain('tool-card--cat-other')
    expect(html).toContain('tool-card__label')
  })

  it('字段不完整的 meta 也不导致渲染失败', () => {
    const html = renderToStaticMarkup(<ToolCallCard call={call({
      meta: { name: '', displayName: '', category: 'novel', mutates: false, requiresApproval: false, inActivity: true },
    })} />)
    expect(html).toContain('delete_file')
    expect(html).toContain('tool-card--cat-other')
  })
})
