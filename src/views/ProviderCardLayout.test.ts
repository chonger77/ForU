import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const read = (...parts: string[]) => readFileSync(resolve(__dirname, ...parts), 'utf8')

describe('外部服务展开态布局断言', () => {
  const view = read('ModelsView.tsx')

  it('服务地址并入工具栏且带一键复制，不再独占一行', () => {
    expect(view).toContain('<div className="provider-row__toolbar">')
    expect(view).toContain('<div className="provider-row__endpoint"')
    expect(view).toContain('className="provider-row__copy"')
    expect(view).toContain('aria-label="复制服务地址"')
    expect(view).toContain('navigator.clipboard.writeText(config.baseUrl)')
    expect(view).not.toContain('provider-row__details')
  })

  it('删除与状态徽标重复的描述、可用模型标题与空态重复按钮', () => {
    expect(view).not.toContain('外部服务已就绪，获取模型后即可加载。')
    expect(view).not.toContain('启动外部服务并保持连接，然后获取已部署的模型。')
    expect(view).not.toContain('<strong>可用模型</strong>')
    expect(view).toContain('暂无模型')
    expect(view).toContain('!/^服务(运行中|未运行)/')
  })

  it('样式使用语义令牌，地址胶囊与复制按钮就位', () => {
    const css = read('../styles/workspace.css')
    expect(css).toContain('.provider-row__endpoint {')
    expect(css).toContain('.provider-row__copy {')
    expect(css).not.toContain('.provider-row__details')
  })
})
