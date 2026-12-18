// P3.2 B5：差异视图纯渲染测试（SSR 静态渲染，不触发 IPC）。
// 覆盖：增/删行的清晰区分、无内容提示、当前文件一致性警告、跨 Turn 元信息。

import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import type { FileDiffDetail, FileDiffHunk } from '../../lib/types'
import { TaskFileDiffPanelView } from './TaskFileDiffPanel'

function hunk(): FileDiffHunk {
  return {
    header: '@@ -1,2 +1,2 @@',
    oldStart: 1,
    oldCount: 2,
    newStart: 1,
    newCount: 2,
    added: 1,
    removed: 1,
    lines: [
      { kind: 'ctx', text: 'fn main() {', oldLine: 1, newLine: 1 },
      { kind: 'del', text: '  let x = 1;', oldLine: 2, newLine: null },
      { kind: 'add', text: '  let x = 2;', oldLine: null, newLine: 2 },
      { kind: 'ctx', text: '}', oldLine: 3, newLine: 3 },
    ],
  }
}

function detail(overrides: Partial<FileDiffDetail> = {}): FileDiffDetail {
  return {
    summary: {
      changeId: 'fc-1',
      turnId: 'turn-2',
      filePath: 'src/main.rs',
      oldPath: null,
      operation: 'modified',
      confidence: 'exact',
      sourceName: 'apply_patch',
      status: 'ready',
      hasContent: true,
      added: 1,
      removed: 1,
      truncated: false,
      beforeHash: 'a',
      afterHash: 'b',
      note: '',
      createdAt: 1,
    },
    hunks: [hunk()],
    current: { state: 'matching', currentHash: 'b', expectedHash: 'b', note: '' },
    ...overrides,
  }
}

function renderDiff(data: FileDiffDetail, mode: 'unified' | 'split' = 'unified', compact = false) {
  return renderToStaticMarkup(
    <TaskFileDiffPanelView detail={data} mode={mode} compact={compact} />,
  )
}

describe('TaskFileDiffPanelView', () => {
  it('renders unified added and deleted lines distinctly', () => {
    const html = renderDiff(detail())
    expect(html).toContain('cp-diff__line--del')
    expect(html).toContain('cp-diff__line--add')
    expect(html).toContain('let x = ')
    expect(html).toContain('let x = ')
  })

  it('renders split view with left and right cells', () => {
    const html = renderDiff(detail(), 'split')
    expect(html).toContain('cp-diff__split')
    expect(html).toContain('cp-diff__scell')
  })

  it('drops context lines in compact mode', () => {
    const full = renderDiff(detail(), 'unified', false)
    const compact = renderDiff(detail(), 'unified', true)
    expect(full).toContain('fn main() {')
    expect(compact).not.toContain('fn main() {')
    expect(compact).toContain('cp-diff__line--add')
  })

  it('shows explicit empty message when no hunks', () => {
    const html = renderDiff(detail({ hunks: [] }))
    expect(html).toContain('没有可展示的行级变化')
  })

  it('never fabricates content for inferred records', () => {
    const data = detail({
      summary: {
        ...detail().summary,
        confidence: 'inferred',
        status: 'no_snapshot',
        hasContent: false,
        note: '推断记录没有历史文本',
      },
      hunks: [],
    })
    const html = renderDiff(data)
    expect(html).toContain('没有可展示的行级变化')
    expect(html).not.toContain('cp-diff__line--add')
  })
})
