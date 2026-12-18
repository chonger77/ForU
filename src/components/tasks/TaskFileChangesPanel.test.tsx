// P3.2 B4：任务文件变更的纯逻辑与渲染测试（无 jsdom，沿用 SSR 静态渲染）。
// 覆盖：操作/可信度标签、hash 状态区分（不存在/空文件/读取失败）、筛选、去重合并、展开详情与三态。

import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import type { FileChangeRecord } from '../../lib/types'
import {
  countByOperation,
  fileClock,
  fileConfidenceLabel,
  fileHashState,
  fileOperationLabel,
  fileSourceLabel,
  filterByOperation,
  filterByPath,
  hashShort,
  isInferred,
  mergeFileChangeItems,
} from '../../lib/taskFileChanges'
import { TaskFileChangesPanelView } from './TaskFileChangesPanel'

const EMPTY_HASH = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855'

function change(overrides: Partial<FileChangeRecord> = {}): FileChangeRecord {
  return {
    changeId: 'fc1',
    sessionId: 'task-1',
    turnId: 'turn-1',
    activityId: null,
    filePath: 'src/main.rs',
    oldPath: null,
    operation: 'modified',
    sourceType: 'tool',
    sourceName: 'write_file',
    beforeHash: 'aaaaaaaaaaaaaaaa',
    afterHash: 'bbbbbbbbbbbbbbbb',
    confidence: 'exact',
    hashError: null,
    createdAt: new Date('2026-01-02T03:04:05').getTime(),
    ...overrides,
  }
}

function render(props: Partial<React.ComponentProps<typeof TaskFileChangesPanelView>> = {}) {
  return renderToStaticMarkup(
    <TaskFileChangesPanelView
      items={[]}
      loading={false}
      error={null}
      hasMore={false}
      loadingOlder={false}
      operationFilter={null}
      pathQuery=""
      onOperationFilter={() => {}}
      onPathQuery={() => {}}
      onLoadOlder={() => {}}
      onRetry={() => {}}
      {...props}
    />,
  )
}

describe('文件变更标签与 hash 状态', () => {
  it('操作类型与可信度中文标签正确', () => {
    expect(fileOperationLabel('created')).toBe('新建')
    expect(fileOperationLabel('modified')).toBe('修改')
    expect(fileOperationLabel('deleted')).toBe('删除')
    expect(fileOperationLabel('moved')).toBe('移动')
    expect(fileOperationLabel('copied')).toBe('复制')
    expect(fileConfidenceLabel('exact')).toBe('精确采集')
    expect(fileConfidenceLabel('inferred')).toBe('快照推断')
    expect(fileSourceLabel('shell')).toBe('Shell 命令')
  })

  it('明确区分不存在、空文件、有内容与读取失败', () => {
    expect(fileHashState(null, null).label).toBe('不存在')
    expect(fileHashState(EMPTY_HASH, null).label).toBe('空文件')
    expect(fileHashState('abc123', null).label).toBe('有内容')
    expect(fileHashState(null, '权限不足').label).toBe('读取失败')
    // 读取失败时不展示 hash，即便误传 hash 也不伪造。
    expect(fileHashState('abc123', '读取失败').hash).toBeNull()
  })

  it('hash 摘要截断，时间格式稳定', () => {
    expect(hashShort('1234567890abcdefghij')).toBe('1234567890ab…')
    expect(hashShort(null)).toBe('—')
    // 时间格式 HH:mm:ss（时区无关，仅验证格式）。
    expect(fileClock(Number.NaN)).toBe('—')
    expect(fileClock(new Date('2026-01-02T03:04:05').getTime())).toMatch(/^\d{2}:\d{2}:\d{2}$/)
  })
})

describe('文件变更筛选与合并', () => {
  const items = [
    change({ changeId: 'fc1', operation: 'created', filePath: 'src/a.rs' }),
    change({ changeId: 'fc2', operation: 'modified', filePath: 'src/b.rs' }),
    change({ changeId: 'fc3', operation: 'deleted', filePath: 'docs/x.md', confidence: 'inferred', sourceType: 'shell' }),
  ]

  it('按操作类型与路径筛选', () => {
    expect(filterByOperation(items, 'created').map((i) => i.changeId)).toEqual(['fc1'])
    expect(filterByPath(items, 'a.rs').map((i) => i.changeId)).toEqual(['fc1'])
    expect(filterByPath(items, 'md').map((i) => i.changeId)).toEqual(['fc3'])
    expect(filterByPath(items, '')).toHaveLength(3)
  })

  it('去重合并保持顺序', () => {
    const merged = mergeFileChangeItems([items[1], items[2]], [items[0], items[1]])
    expect(merged.map((i) => i.changeId)).toEqual(['fc1', 'fc2', 'fc3'])
  })

  it('统计各操作数量并识别推断记录', () => {
    const counts = countByOperation(items)
    expect(counts).toEqual({ created: 1, modified: 1, deleted: 1, moved: 0, copied: 0 })
    expect(isInferred(items[2])).toBe(true)
    expect(isInferred(items[0])).toBe(false)
  })
})

describe('文件变更面板渲染', () => {
  it('空状态展示引导文案', () => {
    const html = render()
    expect(html).toContain('本任务暂无文件变更记录')
    expect(html).toContain('文件变更')
  })

  it('加载态与错误态', () => {
    expect(render({ loading: true })).toContain('正在加载文件变更')
    const errHtml = render({ error: '读取失败' })
    expect(errHtml).toContain('读取失败')
    expect(errHtml).toContain('重试')
  })

  it('精确与推断记录有明显视觉区别', () => {
    const html = render({
      items: [
        change({ changeId: 'e1', confidence: 'exact', filePath: 'a.rs' }),
        change({ changeId: 'i1', confidence: 'inferred', sourceType: 'shell', filePath: 'b.rs', operation: 'created' }),
      ],
    })
    expect(html).toContain('精确采集')
    expect(html).toContain('快照推断')
    expect(html).toContain('task-fc__card--inferred')
    expect(html).toContain('Shell 命令')
  })

  it('移动记录展示源路径', () => {
    const html = render({
      items: [change({ operation: 'moved', oldPath: 'old/a.rs', filePath: 'new/a.rs' })],
    })
    expect(html).toContain('源：')
    expect(html).toContain('移动')
  })

  it('读取失败记录展示明确状态', () => {
    const html = render({
      items: [change({ beforeHash: null, afterHash: null, hashError: '权限不足' })],
    })
    // 折叠态也应在卡片上明确显示 Hash 读取失败状态。
    expect(html).toContain('Hash 读取失败')
  })

  it('hashError 行在展开前不显示，展开由客户端交互控制（SSR 静态）', () => {
    const html = render({ items: [change()] })
    // 折叠态下详情区不渲染（展开由 useState 控制，SSR 初始为收起）。
    expect(html).not.toContain('操作前')
  })
})
