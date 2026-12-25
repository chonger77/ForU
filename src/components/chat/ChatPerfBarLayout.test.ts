import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const read = (...parts: string[]) => readFileSync(resolve(__dirname, ...parts), 'utf8')

describe('对话性能条位置断言', () => {
  const view = read('ChatView.tsx')
  const workspace = read('../../styles/workspace.css')
  const rebuild = read('../../styles/rebuild.css')

  it('性能条位于输入框下方，不再被顶缘积雪覆盖', () => {
    const composerAt = view.indexOf('<Composer onSend={send} />')
    const perfAt = view.indexOf('<ChatPerfBar />')
    expect(composerAt).toBeGreaterThan(-1)
    expect(perfAt).toBeGreaterThan(composerAt)
    expect(view).toContain('<div className="chat-perf-slot">')
    expect(view.indexOf('<ChatPerfBar />')).toBeGreaterThan(view.indexOf('<div className="chat-perf-slot">'))
  })

  it('固定行高预留性能条空间，首轮生成时输入框不跳动', () => {
    expect(workspace).toContain('.chat-perf-slot {')
    expect(workspace).toContain('height: 28px;')
    expect(workspace).toMatch(/\.chat-perf-slot \{[^}]*background: var\(--color-bg-surface\);/s)
    expect(workspace).toMatch(/\.chat-perf \{[^}]*width: 100%;[^}]*max-width: var\(--chat-max-width\);/s)
    expect(rebuild).toMatch(/\.composer \{[^}]*padding-bottom: var\(--space-2\);[^}]*\}/s)
    // 输入区与性能条托底都不再铺整条底色，避免把对话框和页面切成两段
    expect(rebuild).toContain('.chat-perf-slot { background: transparent; }')
  })
})
