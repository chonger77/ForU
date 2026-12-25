import { describe, expect, it } from 'vitest'

import { parsePersistedStaged, stagedHasContent } from './staged'

describe('stagedHasContent', () => {
  it('三项皆空时为 false', () => {
    expect(stagedHasContent({ pendingImages: [], stagedAttachmentIds: [], pendingFolderTag: null })).toBe(false)
  })
  it('任一非空即为 true', () => {
    const img = { id: '1', name: 'a.png', dataUrl: 'data:image/png;base64,AA' }
    expect(stagedHasContent({ pendingImages: [img], stagedAttachmentIds: [], pendingFolderTag: null })).toBe(true)
    expect(stagedHasContent({ pendingImages: [], stagedAttachmentIds: ['a1'], pendingFolderTag: null })).toBe(true)
    expect(stagedHasContent({ pendingImages: [], stagedAttachmentIds: [], pendingFolderTag: '工作' })).toBe(true)
  })
})

describe('parsePersistedStaged', () => {
  it('合法 JSON 原样恢复', () => {
    const raw = JSON.stringify({
      pendingImages: [{ id: '1', name: 'a.png', dataUrl: 'data:image/png;base64,AA' }],
      stagedAttachmentIds: ['a1'],
      pendingFolderTag: '工作',
    })
    expect(parsePersistedStaged(raw)).toEqual({
      pendingImages: [{ id: '1', name: 'a.png', dataUrl: 'data:image/png;base64,AA' }],
      stagedAttachmentIds: ['a1'],
      pendingFolderTag: '工作',
    })
  })

  it('损坏 JSON / 空值 / 结构不符返回 null', () => {
    expect(parsePersistedStaged(null)).toBeNull()
    expect(parsePersistedStaged('')).toBeNull()
    expect(parsePersistedStaged('{bad json')).toBeNull()
    expect(parsePersistedStaged(JSON.stringify({ pendingImages: 'x' }))).toBeNull()
  })

  it('过滤掉字段不完整的图片与非字符串 id，不整体丢弃', () => {
    const raw = JSON.stringify({
      pendingImages: [
        { id: 'ok', name: 'a.png', dataUrl: 'data:...' },
        { id: 42, name: 'bad.png', dataUrl: 'data:...' },
        { name: 'missing-id.png', dataUrl: 'data:...' },
      ],
      stagedAttachmentIds: ['a1', 7, 'a2'],
      pendingFolderTag: 123,
    })
    expect(parsePersistedStaged(raw)).toEqual({
      pendingImages: [{ id: 'ok', name: 'a.png', dataUrl: 'data:...' }],
      stagedAttachmentIds: ['a1', 'a2'],
      pendingFolderTag: null,
    })
  })
})
