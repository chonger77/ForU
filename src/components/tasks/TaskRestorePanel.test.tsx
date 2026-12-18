import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { RestoreDecisionRow, RestoreResultRow } from './TaskRestorePanel'
import type { RestoreDecision, RestoreFileResult } from '../../lib/types'

const baseDecision: RestoreDecision = {
  filePath: 'src/app.ts',
  operation: 'modified',
  restoreTargetHash: 'a111111111111111',
  afterHash: 'b222222222222222',
  currentHash: 'b222222222222222',
  safety: 'restorable',
  reason: 'C == B，可恢复',
  confidence: 'exact',
  canRestore: true,
}

describe('TaskRestorePanel rows', () => {
  it('renders restorable decision with A/B/C hashes and enabled checkbox', () => {
    const html = renderToStaticMarkup(
      <RestoreDecisionRow decision={baseDecision} selected={false} onToggle={() => {}} />,
    )
    expect(html).toContain('src/app.ts')
    expect(html).toContain('可恢复')
    expect(html).toContain('a11111111111…')
    expect(html).toContain('type="checkbox"')
    expect(html).not.toContain('disabled')
  })

  it('disables checkbox for conflict and inferred records', () => {
    const conflict = renderToStaticMarkup(
      <RestoreDecisionRow
        decision={{ ...baseDecision, safety: 'conflict', canRestore: false }}
        selected={false}
        onToggle={() => {}}
      />,
    )
    expect(conflict).toContain('外部修改冲突')
    expect(conflict).toContain('disabled')

    const inferred = renderToStaticMarkup(
      <RestoreDecisionRow
        decision={{ ...baseDecision, confidence: 'inferred' }}
        selected={false}
        onToggle={() => {}}
      />,
    )
    expect(inferred).toContain('推断')
    expect(inferred).toContain('disabled')
  })

  it('renders result differences: restored vs failed', () => {
    const restored: RestoreFileResult = {
      filePath: 'a.txt',
      restoreStatus: 'restored',
      originalCurrentHash: 'c',
      targetHash: 'a',
      restoredHash: 'a',
      conflictReason: '',
      confidence: 'exact',
      blocked: false,
    }
    const failed: RestoreFileResult = { ...restored, restoreStatus: 'failed', conflictReason: '写回失败' }
    const okHtml = renderToStaticMarkup(<RestoreResultRow result={restored} />)
    const failHtml = renderToStaticMarkup(<RestoreResultRow result={failed} />)
    expect(okHtml).toContain('已恢复')
    expect(okHtml).toContain('写回')
    expect(failHtml).toContain('失败')
    expect(failHtml).toContain('写回失败')
  })
})
