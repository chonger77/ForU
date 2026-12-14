import type { CheckpointDiffLine } from './types'

export interface SplitRow {
  key: string
  kind: 'ctx' | 'add' | 'del' | 'pair'
  left: CheckpointDiffLine | null
  right: CheckpointDiffLine | null
  leftMark: [number, number] | null
  rightMark: [number, number] | null
}

/**
 * 给紧邻的删除/新增行标出字符级变化区间（闭开区间 [start, end)）。
 * 返回数组与 lines 一一对应；上下文行没有标记。
 */
export function inlineHighlights(
  lines: CheckpointDiffLine[],
): Array<[number, number] | null> {
  const marks: Array<[number, number] | null> = lines.map(() => null)
  let i = 0
  while (i < lines.length) {
    if (lines[i].kind === 'ctx') {
      i += 1
      continue
    }
    const chunkStart = i
    const deleted: number[] = []
    const added: number[] = []
    // 一组连续的增删行（顺序可能是先增后删），整段配对。
    while (i < lines.length && lines[i].kind !== 'ctx') {
      if (lines[i].kind === 'del') deleted.push(i)
      else if (lines[i].kind === 'add') added.push(i)
      else break
      i += 1
    }
    const pairs = Math.min(deleted.length, added.length)
    for (let k = 0; k < pairs; k += 1) {
      const a = lines[deleted[k]].text
      const b = lines[added[k]].text
      let head = 0
      while (head < a.length && head < b.length && a[head] === b[head]) head += 1
      let tail = 0
      while (
        tail < a.length - head &&
        tail < b.length - head &&
        a[a.length - 1 - tail] === b[b.length - 1 - tail]
      ) {
        tail += 1
      }
      marks[deleted[k]] = [head, a.length - tail]
      marks[added[k]] = [head, b.length - tail]
    }
    for (let k = pairs; k < deleted.length; k += 1) {
      marks[deleted[k]] = [0, lines[deleted[k]].text.length]
    }
    for (let k = pairs; k < added.length; k += 1) {
      marks[added[k]] = [0, lines[added[k]].text.length]
    }
    if (i === chunkStart) i += 1
  }
  return marks
}

/** 把 unified 行序列整理成左右对齐的并排行：删除在左、新增在右。 */
export function toSplitRows(lines: CheckpointDiffLine[]): SplitRow[] {
  const marks = inlineHighlights(lines)
  const rows: SplitRow[] = []
  let i = 0
  while (i < lines.length) {
    if (lines[i].kind === 'ctx') {
      rows.push({
        key: `c${i}`,
        kind: 'ctx',
        left: lines[i],
        right: lines[i],
        leftMark: null,
        rightMark: null,
      })
      i += 1
      continue
    }
    const start = i
    const deleted: Array<{ line: CheckpointDiffLine; mark: [number, number] | null }> = []
    const added: Array<{ line: CheckpointDiffLine; mark: [number, number] | null }> = []
    while (i < lines.length && lines[i].kind !== 'ctx') {
      if (lines[i].kind === 'del') deleted.push({ line: lines[i], mark: marks[i] })
      else if (lines[i].kind === 'add') added.push({ line: lines[i], mark: marks[i] })
      else break
      i += 1
    }
    const total = Math.max(deleted.length, added.length)
    for (let k = 0; k < total; k += 1) {
      const left = deleted[k] ?? null
      const right = added[k] ?? null
      rows.push({
        key: `${start}-${k}`,
        kind: left && right ? 'pair' : left ? 'del' : 'add',
        left: left?.line ?? null,
        right: right?.line ?? null,
        leftMark: left?.mark ?? null,
        rightMark: right?.mark ?? null,
      })
    }
    if (i === start) i += 1
  }
  return rows
}
