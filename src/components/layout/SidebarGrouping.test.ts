import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const read = (...parts: string[]) => readFileSync(resolve(__dirname, ...parts), 'utf8')

describe('侧栏分组 / 普通对话口径断言', () => {
  const sidebar = read('Sidebar.tsx')
  const menu = read('SessionContextMenu.tsx')

  it('取消「最近」分区标题，统一显示为「普通对话」', () => {
    expect(sidebar).toContain('<span className="rail-section__title">普通对话</span>')
    expect(sidebar).not.toContain('<span className="rail-section__title">最近</span>')
    expect(sidebar).not.toContain('组内对话会保留在「最近」列表中')
    expect(menu).toContain('label="普通对话"')
    expect(menu).not.toContain('label="未分组"')
  })

  it('分组右侧「+」归入该分组，主「新对话」归普通对话', () => {
    expect(sidebar).toContain('aria-label={`在 ${group.name} 中新建对话`}')
    expect(sidebar).toContain('await createNewSession({ groupName: name })')
    expect(sidebar).toContain('void createNewSession()')
  })
})
