import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const read = (...parts: string[]) => readFileSync(resolve(__dirname, ...parts), 'utf8')

describe('内置引擎工具区重构断言', () => {
  const view = read('RuntimesView.tsx')
  const rebuild = read('../styles/rebuild.css')
  const app = read('../styles/app.css')

  it('自动检查与上次检查分离，不再出现「尚未检查」', () => {
    expect(view).toContain('<span>自动检查更新</span>')
    expect(view).toContain('上次检查 {config.lastCheckAt}')
    expect(view).not.toContain('尚未检查')
    // 上次检查时间放在工具行下方的独立状态行，不与开关同行
    expect(view).toMatch(/<div className="rt-section__tools-row">[\s\S]*?<\/div>\s*\{checking && checkSlow \?/)
  })

  it('本机状态刷新收敛为图标按钮，与检查更新分层', () => {
    expect(view).toContain('aria-label="刷新本机状态"')
    expect(view).toContain('title="刷新本机状态"')
    expect(view).toContain('className="rt-btn--icon-only"')
    expect(view).toContain('className="rt-tools__sep"')
    expect(view).toContain('loadingLabel="检查中…"')
    expect(view).not.toContain('<RefreshIcon size={14} />刷新状态')
    expect(view).not.toContain('<RefreshIcon size={14} />检查更新')
  })

  it('加载态按钮只保留一个动态 spinner', () => {
    expect(app).toContain('.btn[aria-busy="true"] > svg { display: none; }')
    expect(rebuild).toContain('.rt-section__tools-row {')
    expect(rebuild).toContain('.rt-btn--icon-only { width: 28px; padding: 0; }')
  })
})
