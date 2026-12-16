/**
 * 「智能体活动」摘要统计：只消费后端真实下发的 meta 与结果字段。
 * 抽成纯函数便于定向测试，不依赖 React / store / IPC。
 */

import { toolCategoryOf } from './agentTools'
import type { ToolCallEntry } from './types'

/** 补丁类结果里的文件条目。 */
export interface PatchFileResult {
  path?: string
  action?: string
  backup?: string
}

export function patchFilesOf(result: Record<string, unknown>): PatchFileResult[] {
  return Array.isArray(result.files)
    ? (result.files as PatchFileResult[]).filter((file) => !!file && typeof file.path === 'string')
    : []
}

export interface Stats {
  created: number
  edited: number
  read: number
  commands: number
  searches: number
  plans: number
  failed: number
  paths: Set<string>
}

export function collectStats(calls: ToolCallEntry[]): Stats {
  const stats: Stats = {
    created: 0,
    edited: 0,
    read: 0,
    commands: 0,
    searches: 0,
    plans: 0,
    failed: 0,
    paths: new Set(),
  }
  for (const call of calls) {
    const result = (call.result && typeof call.result === 'object'
      ? call.result
      : {}) as Record<string, unknown>
    const args = call.arguments && typeof call.arguments === 'object'
      ? (call.arguments as Record<string, unknown>)
      : {}
    // 优先用执行结果里的真实路径，避免把「a → b」这类目标描述塞进文件列表。
    const path = (typeof result.path === 'string' ? result.path : '') ||
      (typeof args.path === 'string' ? args.path : '')
    if (call.status === 'failed' || typeof result.error === 'string') stats.failed += 1
    if (call.name.startsWith('mcp__')) {
      stats.searches += 1
      continue
    }
    // 类别来自后端 meta；旧数据由结果字段推断，不再按工具名硬编码分类。
    switch (toolCategoryOf(call)) {
      case 'write': {
        // 一次补丁可能新建 + 修改多个文件：按每个文件的实际动作分别计数。
        const files = patchFilesOf(result)
        if (files.length > 0) {
          for (const file of files) {
            if (file.action === 'created') stats.created += 1
            else stats.edited += 1
            if (file.path) stats.paths.add(file.path)
          }
          break
        }
        if (result.action === 'created') stats.created += 1
        else stats.edited += 1
        if (path) stats.paths.add(path)
        break
      }
      case 'read':
        stats.read += 1
        break
      case 'run':
        stats.commands += 1
        break
      case 'plan':
        stats.plans += 1
        break
      case 'memory':
      case 'worktree':
        // 只有后端明确标注 mutates 才计为修改，否则按只读查询统计。
        if (call.meta?.mutates) {
          stats.edited += 1
          if (path) stats.paths.add(path)
        } else {
          stats.read += 1
        }
        break
      default:
        // web / lsp / delegate / other 统一为「检索 / 查询」口径。
        stats.searches += 1
        break
    }
  }
  return stats
}
