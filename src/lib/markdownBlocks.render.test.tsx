/**
 * 按块切分的渲染等价性：切块后逐块渲染的 HTML 必须与整篇渲染一致。
 *
 * 这是整套「按块 memo」优化的核心前提——切分只影响性能，不能影响用户看到的
 * 排版。纯文本断言（markdownBlocks.test.ts）看不出「围栏被切开」「列表被拆成
 * 两个 ul」这类问题，必须比对真实渲染结果。
 */
import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { splitMarkdownBlocks } from './markdownBlocks'

function render(text: string): string {
  return renderToStaticMarkup(
    <ReactMarkdown remarkPlugins={[remarkGfm]}>{text}</ReactMarkdown>,
  )
}

const CASES: Record<string, string> = {
  段落: '第一段\n\n第二段',
  围栏: '前言\n\n```ts\nconst a = 1\n\nconst b = 2\n```\n\n后语',
  列表: '- 第一项\n  - 嵌套项\n\n- 第二项\n\n结束',
  有序列表: '1. 一\n\n2. 二\n\n结束',
  表格: '| 名称 | 值 |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n\n说明',
  引用围栏: '> 引用\n\n> ```js\n> code()\n> ```\n\n结束',
  引用列表: '> - 一\n> - 二\n\n结束',
  嵌套引用: '> > 深层\n\n结束',
  标题: '# 一级\n\n正文\n\n## 二级\n\n正文二',
  水平线: '上\n\n---\n\n下',
  图片: '![alt](a.png)\n\n结束',
  链接: '[链接](https://x.com)\n\n结束',
  强调: '*斜体* 与 **粗体**\n\n结束',
  混合: '# 标题\n\n说明文字\n\n- 列表项\n\n```bash\necho hi\n```\n\n> 引用里的 `代码`\n\n结束。',
  段落后紧跟列表: 'Some text\n- item\n- item2\n\n结束',
  引用块多段: '> 第一段\n>\n> 第二段\n\n结束',
  围栏内含引用行: '```\n> ```\n\nstill code\n```\n',
  围栏内含嵌套引用行: '```\n> > ```\n\nstill code\n```\n',
  围栏内含缩进围栏行: '```\n  ```\n\nstill code\n```\n',
  围栏内含波浪号: '```\n~~~\n\nstill code\n```\n',
  围栏内含长围栏行: '```\n````\n\nstill code\n```\n',
  引用里围栏含顶层围栏行: '> ```\n```\n> still code\n> ```\n',
  引用里围栏含同层围栏行: '> ```\n> ```\n> still code\n> ```\n',
  双层引用围栏: '> > ```\n> > > ```\n> > still code\n> > ```\n',
  列表项里的围栏: '- 项目\n\n  ```js\n  code()\n  ```\n\n结束',
  引用加粗体: '> **粗体** 与 `代码`\n\n结束',
  围栏后紧跟列表: '```\ncode\n```\n- 项\n\n结束',
  长文: Array.from({ length: 40 }, (_, i) => `第 ${i} 段`).join('\n\n'),
}

/** 忽略顶层元素之间的换行差异（整篇渲染会插入 \n，逐块渲染不会）。 */
function normalize(html: string): string {
  return html.replace(/>\s+/g, '>').trim()
}

/** 更宽松：连文本节点之间的分隔空白也忽略（用于含原始 HTML 的用例）。 */
function normalizeLoose(html: string): string {
  return html.replace(/\s+/g, '').trim()
}

/** 随机组合用的行模板。 */
const FUZZ_LINES = [
  '',
  '普通段落',
  '```',
  '```js',
  '> ```',
  '> ```js',
  '> > ```',
  '> > > ```',
  '~~~',
  '~~~~',
  '- 列表项',
  '  - 缩进列表项',
  '> - 引用列表项',
  '1. 有序项',
  '> 引用文字',
  '> > 嵌套引用',
  '| a | b |',
  '| --- | --- |',
  '缩进续行',
  '`````',
  '>text',
  '结尾',
  '>\t缩进代码',
  '>     ```',
  '    缩进代码块',
  '文字 ``` 行内 ```',
  '# 标题',
  '---',
  '> ',
]

/** 固定种子的线性同余发生器 → 可复现（不是随机测试）。 */
function makeRandom(seedValue: number) {
  let seed = seedValue
  return () => {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff
    return seed
  }
}

describe('markdown 按块渲染等价性', () => {
  for (const [name, content] of Object.entries(CASES)) {
    it(name, () => {
      const whole = normalize(render(content))
      const blocks = splitMarkdownBlocks(content)
      const split = normalize(blocks.map((block) => render(block)).join(''))
      expect(split).toBe(whole)
    })
  }

  it('确定性模糊测试：随机组合的 Markdown 切块后渲染结果不变', () => {
    // 逐个比对「整篇渲染」与「切块后逐块渲染」的 HTML——这是唯一能发现
    // 「围栏被切开」「列表被拆成两个」「引用块被拆散」这类渲染回归的检查。
    const next = makeRandom(0x2f6e2b1)
    for (let round = 0; round < 800; round++) {
      const count = 1 + (next() % 12)
      const parts: string[] = []
      for (let i = 0; i < count; i++) parts.push(FUZZ_LINES[next() % FUZZ_LINES.length])
      const content = parts.join('\n')
      const whole = normalize(render(content))
      const split = normalize(
        splitMarkdownBlocks(content)
          .map((block) => render(block))
          .join(''),
      )
      expect(split, `第 ${round} 轮渲染不一致：\n${content}`).toBe(whole)
    }
  })

  it('确定性模糊测试：含原始 HTML 时结构一致（忽略节点间分隔空白）', () => {
    // 原始 HTML 块在 react-markdown 里会被转义成文本节点。此时整篇渲染会在
    // 两个文本节点之间留一个换行，逐块渲染则没有——只是分隔空白不同，
    // 结构完全一致。这里用宽松比较覆盖这类输入。
    const next = makeRandom(0x51ed270b)
    const lines = [...FUZZ_LINES, '<div>html</div>']
    for (let round = 0; round < 800; round++) {
      const count = 1 + (next() % 12)
      const parts: string[] = []
      for (let i = 0; i < count; i++) parts.push(lines[next() % lines.length])
      const content = parts.join('\n')
      const whole = normalizeLoose(render(content))
      const split = normalizeLoose(
        splitMarkdownBlocks(content)
          .map((block) => render(block))
          .join(''),
      )
      expect(split, `第 ${round} 轮渲染不一致：\n${content}`).toBe(whole)
    }
  })
})
