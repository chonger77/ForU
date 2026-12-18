import { describe, expect, it } from 'vitest'
import {
  currentStateClass,
  currentStateLabel,
  diffCountLabel,
  diffStatusLabel,
  hasDiffContent,
  needsDiffNotice,
} from './taskFileDiff'
import type { FileDiffSummary } from './types'

function summary(overrides: Partial<FileDiffSummary> = {}): FileDiffSummary {
  return {
    changeId: 'fc-1',
    turnId: 'turn-1',
    filePath: 'src/a.ts',
    oldPath: null,
    operation: 'modified',
    confidence: 'exact',
    sourceName: 'apply_patch',
    status: 'ready',
    hasContent: true,
    added: 2,
    removed: 1,
    truncated: false,
    beforeHash: 'a',
    afterHash: 'b',
    note: '',
    createdAt: 1,
    ...overrides,
  }
}

describe('taskFileDiff helpers', () => {
  it('labels every diff status', () => {
    expect(diffStatusLabel('ready')).toBe('可查看')
    expect(diffStatusLabel('binary')).toBe('二进制不支持')
    expect(diffStatusLabel('hash_mismatch')).toBe('Hash 不一致')
    expect(diffStatusLabel('no_snapshot')).toBe('无历史内容')
    expect(diffStatusLabel('')).toBe('未知')
  })

  it('distinguishes exact content from inferred / unavailable records', () => {
    expect(hasDiffContent(summary())).toBe(true)
    expect(needsDiffNotice(summary())).toBe(false)
    const inferred = summary({ confidence: 'inferred', status: 'no_snapshot', hasContent: false })
    expect(hasDiffContent(inferred)).toBe(false)
    expect(needsDiffNotice(inferred)).toBe(true)
  })

  it('formats counts only for real content', () => {
    expect(diffCountLabel(summary())).toBe('+2 −1')
    expect(diffCountLabel(summary({ status: 'no_snapshot', added: 9 }))).toBe('')
  })

  it('labels current workspace consistency', () => {
    expect(currentStateLabel('matching')).toBe('与 Agent 最后状态一致')
    expect(currentStateLabel('changed')).toBe('已被再次修改')
    expect(currentStateClass({ state: 'changed', currentHash: null, expectedHash: null, note: '' })).toBe('changed')
    expect(currentStateClass(null)).toBe('unknown')
  })
})
