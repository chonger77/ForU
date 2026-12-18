import { describe, expect, it } from 'vitest'
import type { RestorePreview } from './types'
import {
  defaultSelectedPaths,
  executionSummary,
  isResultRestored,
  isSelectable,
  resultStatusLabel,
  safetyClass,
  safetyLabel,
  shortHash,
  toExecuteItems,
} from './taskRestore'

function decision(
  path: string,
  safety: string,
  canRestore: boolean,
  confidence: 'exact' | 'inferred',
  currentHash: string | null = 'c-hash',
) {
  return {
    filePath: path,
    operation: 'modified' as const,
    restoreTargetHash: 'a-hash',
    afterHash: 'b-hash',
    currentHash,
    safety: safety as any,
    reason: 'test',
    confidence,
    canRestore,
  }
}

function preview(decisions: ReturnType<typeof decision>[]): RestorePreview {
  return {
    taskId: 't1',
    checkpointId: 'cp1',
    checkpointTruncated: false,
    createdAtMs: 1,
    decisions: decisions as any,
    restorableCount: 0,
    alreadyRestoredCount: 0,
    conflictCount: 0,
    skippedCount: 0,
    note: '',
  }
}

describe('taskRestore helpers', () => {
  it('labels safety levels in Chinese', () => {
    expect(safetyLabel('restorable')).toBe('可恢复')
    expect(safetyLabel('conflict')).toBe('外部修改冲突')
    expect(safetyLabel('skip')).toBe('已跳过')
    expect(safetyClass('conflict')).toBe('conflict')
  })

  it('never defaults-selects conflict or inferred files', () => {
    const p = preview([
      decision('ok.txt', 'restorable', true, 'exact'),
      decision('conflict.txt', 'conflict', false, 'exact'),
      decision('inferred.txt', 'restorable', true, 'inferred'),
      decision('already.txt', 'already_restored', false, 'exact'),
    ])
    expect(defaultSelectedPaths(p)).toEqual(['ok.txt'])
    expect(isSelectable(p.decisions[1] as any)).toBe(false)
    expect(isSelectable(p.decisions[2] as any)).toBe(false)
  })

  it('only selects files present in the selected set', () => {
    const p = preview([
      decision('a.txt', 'restorable', true, 'exact', 'c1'),
      decision('b.txt', 'conflict', false, 'exact', 'c2'),
    ])
    const items = toExecuteItems(p, new Set(['a.txt']))
    expect(items).toEqual([{ filePath: 'a.txt', previewCurrentHash: 'c1' }])
  })

  it('formats execution summary and result labels', () => {
    expect(
      executionSummary({
        restoreId: 'r1',
        taskId: 't1',
        checkpointId: 'cp1',
        createdAtMs: 1,
        results: [],
        restoredCount: 2,
        skippedCount: 1,
        conflictCount: 1,
        failedCount: 0,
        partialFailure: true,
      }),
    ).toBe('成功 2 · 跳过 1 · 冲突 1 · 失败 0')
    expect(resultStatusLabel('restored')).toBe('已恢复')
    expect(resultStatusLabel('failed')).toBe('失败')
  })

  it('shortens hashes and detects restored results', () => {
    expect(shortHash(null)).toBe('—')
    expect(shortHash('abcdef1234567890')).toBe('abcdef123456…')
    expect(
      isResultRestored({
        filePath: 'a',
        restoreStatus: 'restored',
        originalCurrentHash: null,
        targetHash: null,
        restoredHash: null,
        conflictReason: '',
        confidence: 'exact',
        blocked: false,
      }),
    ).toBe(true)
    expect(
      isResultRestored({
        filePath: 'a',
        restoreStatus: 'restored',
        originalCurrentHash: null,
        targetHash: null,
        restoredHash: null,
        conflictReason: '',
        confidence: 'exact',
        blocked: true,
      }),
    ).toBe(false)
  })
})
