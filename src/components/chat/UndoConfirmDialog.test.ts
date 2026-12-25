// 分层撤销确认策略：仅删除新建文件 / 批量撤销时确认，单文件备份恢复直接执行。

import { describe, expect, it } from 'vitest'
import { needsUndoConfirm } from './UndoConfirmDialog'

describe('needsUndoConfirm', () => {
  it('单文件修改走备份恢复，不弹确认', () => {
    expect(needsUndoConfirm([{ path: 'src/app.ts', action: 'edited' }])).toBe(false)
  })

  it('删除单个新建文件必须确认', () => {
    expect(needsUndoConfirm([{ path: 'src/new.ts', action: 'created' }])).toBe(true)
  })

  it('批量撤销即使全部是修改也要确认', () => {
    expect(needsUndoConfirm([
      { path: 'src/a.ts', action: 'edited' },
      { path: 'src/b.ts', action: 'edited' },
    ])).toBe(true)
  })

  it('空列表无需确认', () => {
    expect(needsUndoConfirm([])).toBe(false)
  })
})
