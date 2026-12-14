import { describe, expect, it } from 'vitest'
import { inlineHighlights, toSplitRows } from './diffView'
import type { CheckpointDiffLine } from './types'

function line(
  kind: CheckpointDiffLine['kind'],
  text: string,
  oldLine: number | null = null,
  newLine: number | null = null,
): CheckpointDiffLine {
  return { kind, text, oldLine, newLine }
}

describe('inlineHighlights', () => {
  it('marks only the changed characters in adjacent delete/add lines', () => {
    const lines = [
      line('ctx', 'fn main() {', 1, 1),
      line('del', '  let x = 1;', 2),
      line('add', '  let x = 2;', null, 2),
      line('ctx', '}', 3, 3),
    ]
    const marks = inlineHighlights(lines)
    expect(marks[0]).toBeNull()
    expect(marks[1]).toEqual([10, 11])
    expect(marks[2]).toEqual([10, 11])
    expect(marks[3]).toBeNull()
  })

  it('marks unmatched delete/add lines as fully changed', () => {
    const lines = [
      line('del', 'old line', 1),
      line('del', 'gone', 2),
      line('add', 'new line', null, 1),
    ]
    const marks = inlineHighlights(lines)
    expect(marks[0]).toEqual([0, 3])
    expect(marks[1]).toEqual([0, 4])
    expect(marks[2]).toEqual([0, 3])
  })
})

describe('toSplitRows', () => {
  it('pairs delete and add lines onto the same row', () => {
    const rows = toSplitRows([
      line('ctx', 'head', 1, 1),
      line('del', 'old value', 2),
      line('add', 'new value', null, 2),
    ])
    expect(rows).toHaveLength(2)
    expect(rows[0].kind).toBe('ctx')
    expect(rows[0].left?.text).toBe('head')
    expect(rows[0].right?.text).toBe('head')
    expect(rows[1].kind).toBe('pair')
    expect(rows[1].left?.text).toBe('old value')
    expect(rows[1].right?.text).toBe('new value')
    expect(rows[1].leftMark).not.toBeNull()
  })

  it('keeps one-sided changes with an empty cell', () => {
    const rows = toSplitRows([
      line('del', 'removed', 1),
      line('add', 'added 1', null, 1),
      line('add', 'added 2', null, 2),
    ])
    expect(rows).toHaveLength(2)
    expect(rows[0].kind).toBe('pair')
    expect(rows[1].kind).toBe('add')
    expect(rows[1].left).toBeNull()
    expect(rows[1].right?.text).toBe('added 2')
  })
})
