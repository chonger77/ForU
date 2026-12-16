import { describe, expect, it } from 'vitest'
import { splitMarkdownBlocks } from './markdownBlocks'

describe('splitMarkdownBlocks', () => {
  it('空内容没有块', () => {
    expect(splitMarkdownBlocks('')).toEqual([])
  })

  it('按空行切分顶层块', () => {
    const blocks = splitMarkdownBlocks('第一段\n\n第二段\n\n第三段')
    expect(blocks).toHaveLength(3)
    expect(blocks[0]).toContain('第一段')
    expect(blocks[1]).toContain('第二段')
    expect(blocks[2]).toContain('第三段')
  })

  it('围栏代码块内部的空行不切分', () => {
    const content = ['前言', '', '```ts', 'const a = 1', '', 'const b = 2', '```', '', '结尾'].join('\n')
    const blocks = splitMarkdownBlocks(content)
    // 代码块必须完整落在同一块里，否则会被拆成两段残缺的代码块。
    const codeBlock = blocks.find((block) => block.includes('```ts'))
    expect(codeBlock).toBeDefined()
    expect(codeBlock).toContain('const a = 1')
    expect(codeBlock).toContain('const b = 2')
    expect(codeBlock?.match(/```/g)).toHaveLength(2)
  })

  it('波浪号围栏同样不被切开', () => {
    const content = ['~~~', 'a', '', 'b', '~~~'].join('\n')
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toContain('a')
    expect(blocks[0]).toContain('b')
  })

  it('列表项之间的空行不拆散同一个列表', () => {
    const content = ['- 第一项', '', '- 第二项', '', '结束语'].join('\n')
    const blocks = splitMarkdownBlocks(content)
    // 两个列表项必须还在同一块里，否则会渲染成两个独立的 <ul>。
    const listBlock = blocks.find((block) => block.includes('第一项'))
    expect(listBlock).toContain('第二项')
    expect(blocks.some((block) => block.includes('结束语'))).toBe(true)
  })

  it('有序列表同样不被拆散', () => {
    const content = ['1. 一', '', '2. 二'].join('\n')
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
  })

  it('普通段落仍会被切开', () => {
    const blocks = splitMarkdownBlocks('段落一\n\n段落二')
    expect(blocks).toHaveLength(2)
  })

  it('切分后拼回原文不丢字符', () => {
    const content = '甲\n\n乙\n\n```js\ncode()\n```\n\n丙'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks.join('')).toBe(content)
  })

  it('CRLF 换行同样不丢字符', () => {
    const content = '甲\r\n\r\n乙\r\n\r\n```js\r\ncode()\r\n```\r\n\r\n丙'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks.join('')).toBe(content)
    // 空行仍要能被识别成块边界（'\r' 结尾的行 trim 后为空）。
    expect(blocks.length).toBeGreaterThan(1)
  })

  it('纯空白内容不产生空块', () => {
    for (const content of ['   ', '\n', '\n\n', ' \n ']) {
      const blocks = splitMarkdownBlocks(content)
      expect(blocks.join('')).toBe(content)
      expect(blocks.every((block) => block.length > 0)).toBe(true)
    }
  })

  it('以换行结尾的内容切分后不丢末尾换行', () => {
    const content = '甲\n\n乙\n'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks.join('')).toBe(content)
  })

  it('超长无空行文本会被切开，保证单块解析成本有上界', () => {
    const content = 'x'.repeat(9000)
    const blocks = splitMarkdownBlocks(content)
    expect(blocks.length).toBeGreaterThan(1)
    expect(blocks.join('')).toBe(content)
  })

  it('超长围栏代码块不会被切开（切开会导致围栏不闭合、渲染错乱）', () => {
    const content = `\`\`\`python\n${'x = 1 // padding\n'.repeat(400)}\`\`\`\n`
    expect(content.length).toBeGreaterThan(4000)
    const blocks = splitMarkdownBlocks(content)
    // 必须仍是**一块**：半截围栏会被 CommonMark 当成普通段落。
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
    // 围栏成对，代码块不会退化成普通段落 + 空代码块。
    expect(blocks[0].match(/```/g)).toHaveLength(2)
  })

  it('超长列表不会被切开（切开会变成两个独立的列表）', () => {
    const content = Array.from({ length: 600 }, (_, i) => `- 第 ${i} 项`).join('\n')
    expect(content.length).toBeGreaterThan(4000)
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('更长的围栏包裹更短的围栏时仍然完整', () => {
    const content = '````\n```\ninner\n```\n````\n'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('未闭合的围栏不会被切开', () => {
    const content = `\`\`\`js\n${'const a = 1\n'.repeat(400)}`
    expect(content.length).toBeGreaterThan(4000)
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('围栏与前后散文各自成块', () => {
    const content = '前言\n\n```js\ncode()\n```\n\n后语'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(3)
    expect(blocks[0]).toContain('前言')
    expect(blocks[1]).toContain('code()')
    expect(blocks[2]).toContain('后语')
    expect(blocks.join('')).toBe(content)
  })

  it('引用块里的超长围栏不会被切开', () => {
    // `> ``` 这种写法只看行首会漏判：保护失效后超长块被切开，
    // 半截围栏会被 CommonMark 当成普通段落，代码框和高亮全丢。
    const content = `> \`\`\`js\n${'> const a = 1\n'.repeat(300)}> \`\`\`\n`
    expect(content.length).toBeGreaterThan(4000)
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('引用块里的超长列表不会被切开', () => {
    const content = Array.from({ length: 600 }, (_, i) => `> - 第 ${i} 项`).join('\n')
    expect(content.length).toBeGreaterThan(4000)
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('嵌套引用块里的围栏不会被切开', () => {
    const content = '> > ```js\n> > code()\n> > ```\n'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('围栏内容里的引用行不会提前关闭围栏', () => {
    // 围栏里的内容是字面量：`> ``` ` 只是代码内容，不能把外层围栏关掉。
    // 一旦提前关闭，代码块被拦腰截断，后半段退化成普通段落 + 空代码块。
    const content = '```\n> ```\n\nstill code\n```\n'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('引用层级不同的围栏不会互相闭合', () => {
    // 外层围栏在引用块里（层级 1），内容里的 ` ``` ` 在层级 0 → 不闭合。
    const content = '> ```\n```\n> ```\n'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('tab 缩进的围栏不算围栏（tab 属于缩进而非引用标记）', () => {
    // `>\t``` ` 在 CommonMark 里是缩进代码块，不是围栏。
    const content = '```\n>\t```\n\nstill code\n```\n'
    const blocks = splitMarkdownBlocks(content)
    expect(blocks).toHaveLength(1)
    expect(blocks[0]).toBe(content)
  })

  it('确定性模糊测试：随机组合的 Markdown 永远拼回原文', () => {
    // 用固定种子的线性同余发生器，保证可复现（不是随机测试）。
    const LINES = [
      '',
      '普通段落',
      '```',
      '```js',
      '> ```',
      '> ```js',
      '> > ```',
      '~~~\n',
      '- 列表项',
      '> - 引用列表项',
      '1. 有序项',
      '> 引用文字',
      '| a | b |',
      '| --- | --- |',
      '缩进续行',
      '`````',
      '>text',
      '结尾',
    ]
    let seed = 0x2f6e2b1
    const next = () => {
      seed = (seed * 1103515245 + 12345) & 0x7fffffff
      return seed
    }
    for (let round = 0; round < 2000; round++) {
      const count = 1 + (next() % 12)
      const parts: string[] = []
      for (let i = 0; i < count; i++) {
        parts.push(LINES[next() % LINES.length])
      }
      const content = parts.join('\n')
      const blocks = splitMarkdownBlocks(content)
      expect(blocks.join('')).toBe(content)
    }
  })
})
