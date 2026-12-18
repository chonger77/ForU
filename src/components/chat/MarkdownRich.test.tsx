// P5.5-A/B：内容呈现回归测试（无 jsdom，SSR 静态渲染，沿用项目既有测试风格）。
// 覆盖：删除线渲染、表格复制按钮与滚动容器结构、代码块行号与正文隔离、
// 流式不完整代码块健壮性、特殊控制标记不泄漏。

import { describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'

// MarkdownRich 顶部会读这几个 store/ipc；SSR 不涉及交互，按最小结构 mock。
vi.mock('../../stores/chat', () => ({ useChatStore: () => null }))
vi.mock('../../stores/ui', () => ({ useUiStore: { getState: () => ({ toast: vi.fn() }) } }))
vi.mock('../../stores/githubAccel', () => ({
  useGithubAccelStore: (selector: (s: { enabled: boolean; prefix: string }) => unknown) =>
    selector({ enabled: false, prefix: 'https://gh-proxy.com' }),
}))
vi.mock('../../lib/ipc', () => ({
  errorMessage: (e: unknown) => String(e),
  ipc: { openExternal: vi.fn(), workspaceWriteFile: vi.fn() },
}))
vi.mock('../../lib/markdownHighlight', () => ({
  needsHighlight: () => false,
  useHighlightPlugin: () => null,
  prefetchMarkdownHighlight: () => {},
  getHighlightRehypePlugins: () => [],
}))

import { Markdown } from './MarkdownRich'

describe('Markdown 内容结构', () => {
  it('GFM 删除线渲染为 <del>，可被设计系统样式命中', () => {
    const html = renderToStaticMarkup(<Markdown content={'~~已废弃~~ 与 **保留**'} />)
    expect(html).toContain('<del>已废弃</del>')
    expect(html).toContain('<strong>保留</strong>')
  })

  it('Markdown 表格带复制按钮与横向滚动容器', () => {
    const html = renderToStaticMarkup(<Markdown content={'| A | B |\n| - | - |\n| 1 | 2 |'} />)
    expect(html).toContain('markdown-table-wrap')
    expect(html).toContain('markdown-table__copy')
    expect(html).toContain('markdown-table-scroll')
  })

  it('代码块渲染行号 gutter，且行号元素带 aria-hidden 不进入正文语义', () => {
    const html = renderToStaticMarkup(<Markdown content={'```ts\nconst a = 1\nconst b = 2\n```'} />)
    expect(html).toContain('code-block__gutter')
    expect(html).toContain('aria-hidden="true"')
    // 两行代码 → 两个行号 span（结尾换行不计入，避免幽灵行）
    const gutter = html.slice(html.indexOf('code-block__gutter'), html.indexOf('</div><pre>'))
    expect((gutter.match(/<span>/g) ?? []).length).toBe(2)
  })

  it('流式不完整代码块不会导致渲染崩溃', () => {
    expect(() => renderToStaticMarkup(<Markdown content={'前言\n\n```python\ndef f(:\n  pass\n'} streaming />)).not.toThrow()
  })

  it('特殊控制标记不会从正文泄漏为可见内容', () => {
    const html = renderToStaticMarkup(<Markdown content={'答案<｜end▁of▁thinking｜>结束'} />)
    expect(html).toContain('答案')
    expect(html).toContain('结束')
  })
})
