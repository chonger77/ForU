// P3.1-B：统一工具元数据的消费与降级测试。
// 直接断言纯函数，不引入 jsdom / 完整构建；输入严格按后端 tool_metadata.rs 的序列化形状构造。

import { describe, expect, it } from 'vitest'
import {
  isActivityTool,
  parseToolMeta,
  toolCategoryLabel,
  toolCategoryOf,
  toolDisplayName,
} from './agentTools'
import type { ToolMeta } from './types'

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

describe('parseToolMeta', () => {
  it('按后端 camelCase 字段解析内置工具元数据', () => {
    expect(parseToolMeta({
      name: 'delete_file',
      displayName: '删除文件',
      category: 'write',
      mutates: true,
      requiresApproval: true,
      inActivity: true,
    })).toEqual(metaOf({
      name: 'delete_file',
      displayName: '删除文件',
      category: 'write',
      mutates: true,
      requiresApproval: true,
    }))
  })

  it('null = MCP 动态工具；undefined = 旧数据无 meta', () => {
    expect(parseToolMeta(null)).toBeNull()
    expect(parseToolMeta(undefined)).toBeUndefined()
  })

  it('字段缺失/非法时逐项安全降级，不补造工具名', () => {
    expect(parseToolMeta({ name: 'future_tool', category: 'brand_new' })).toEqual(metaOf({
      name: 'future_tool',
      displayName: 'future_tool',
      category: 'other',
    }))
    expect(parseToolMeta('not-an-object')).toBeNull()
  })

  it('inActivity=false 被保留，true 缺省时按展示处理', () => {
    expect(parseToolMeta({ name: 'x', inActivity: false })?.inActivity).toBe(false)
    expect(parseToolMeta({ name: 'x' })?.inActivity).toBe(true)
  })
})

describe('isActivityTool', () => {
  it('新数据严格按 meta.inActivity 筛选', () => {
    expect(isActivityTool({ name: 'read_file', meta: metaOf() })).toBe(true)
    expect(isActivityTool({ name: 'hidden', meta: metaOf({ name: 'hidden', inActivity: false }) })).toBe(false)
  })

  it('MCP meta=null、未知工具、旧数据都不丢弃', () => {
    expect(isActivityTool({ name: 'mcp__srv__tool', meta: null })).toBe(true)
    expect(isActivityTool({ name: 'brand_new_tool', meta: null })).toBe(true)
    expect(isActivityTool({ name: 'read_file' })).toBe(true)
  })
})

describe('toolDisplayName', () => {
  it('优先使用后端 displayName', () => {
    expect(toolDisplayName({ name: 'delete_file', meta: metaOf({ name: 'delete_file', displayName: '删除文件' }) })).toBe('删除文件')
  })

  it('旧数据用已有标签，MCP/未知工具按真实工具名降级', () => {
    expect(toolDisplayName({ name: 'read_file' }, '读取文件')).toBe('读取文件')
    expect(toolDisplayName({ name: 'mcp__srv__lookup', meta: null })).toBe('MCP · lookup')
    expect(toolDisplayName({ name: 'future_tool', meta: null })).toBe('future_tool')
  })
})

describe('toolCategoryOf', () => {
  it('新数据直接取 meta.category', () => {
    expect(toolCategoryOf({ name: 'lsp_hover', meta: metaOf({ name: 'lsp_hover', category: 'lsp' }) })).toBe('lsp')
  })

  it('MCP 按前缀，旧数据按真实结果字段推断，未知归 other', () => {
    expect(toolCategoryOf({ name: 'mcp__srv__tool', meta: null })).toBe('mcp')
    expect(toolCategoryOf({ name: 'legacy', result: { exitCode: 0 } })).toBe('run')
    expect(toolCategoryOf({ name: 'legacy', result: { files: [{ path: 'a.ts', action: 'created' }] } })).toBe('write')
    expect(toolCategoryOf({ name: 'legacy' })).toBe('other')
  })

  it('未知类别字符串降级为统一文案', () => {
    expect(toolCategoryLabel('never_seen')).toBe('工具调用')
    expect(toolCategoryLabel('memory')).toBe('记忆')
  })
})
