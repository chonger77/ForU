// P5.3-F：ContextMeter 必须明确区分「发送前估算」与「引擎精确统计」，
// 不能把估算值伪装成精确 usage；窗口优先用后端预算闸门解析出的真实值。
//
// 环境无 jsdom/testing-library，沿用 ApprovalPrompt.test.tsx 的静态渲染做法：
// Popover 用 portal 且仅 open 时渲染，SSR 断言落在始终存在的触发按钮上
// （按钮 title / aria-label 编码了「预估 vs 实际」和窗口来源）。

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'

type Seg = { label: string; tokens: number }

const mocks = vi.hoisted(() => ({
  state: {
    currentId: 'test-session',
    promptTokens: null as number | null,
    cachedTokens: null as number | null,
    contextTrend: [] as number[],
    contextUsage: null as { limit: number; used: number; segments: Seg[] } | null,
    messages: [] as unknown[],
    draft: '',
    attachments: [] as unknown[],
    stagedIds: [] as string[],
    pendingImages: [] as unknown[],
    sessionConfig: null as unknown,
    summary: null as unknown,
    compressing: false,
    streaming: false,
    workspaceSummary: null as unknown,
    compressContext: vi.fn(),
  },
  activeCtx: 0,
  ctxLimit: 0,
  numCtx: 8192,
}))

vi.mock('../../stores/chat', () => ({
  useChatStore: (selector: (s: typeof mocks.state) => unknown) => selector(mocks.state),
  COMPRESS_MIN_MESSAGES: 8,
  selectCanCompress: (s: typeof mocks.state) =>
    !!s.currentId && !s.streaming && !s.compressing && s.messages.length >= 8,
}))
vi.mock('../../stores/models', () => ({
  useModelsStore: (selector: (s: { engine: { activeCtx: number; ctxLimit: number } }) => unknown) =>
    selector({ engine: { activeCtx: mocks.activeCtx, ctxLimit: mocks.ctxLimit } }),
}))
vi.mock('../../stores/settings', () => ({
  useSettingsStore: (selector: (s: { settings: Record<string, unknown> }) => unknown) =>
    selector({ settings: { numCtx: mocks.numCtx, contextMessages: 12, behaviorMode: 'balanced' } }),
}))
vi.mock('../../stores/ui', () => ({
  useUiStore: (selector: (s: { setView: unknown }) => unknown) => selector({ setView: vi.fn() }),
}))

import { ContextMeter } from './ContextMeter'

function reset() {
  mocks.state.promptTokens = null
  mocks.state.cachedTokens = null
  mocks.state.contextTrend = []
  mocks.state.contextUsage = null
  mocks.state.messages = [{ id: '1', role: 'user', content: '你好' }]
  mocks.state.draft = ''
  mocks.state.attachments = []
  mocks.state.stagedIds = []
  mocks.state.pendingImages = []
  mocks.state.sessionConfig = null
  mocks.state.summary = null
  mocks.state.compressing = false
  mocks.state.streaming = false
  mocks.state.workspaceSummary = null
  mocks.activeCtx = 0
  mocks.ctxLimit = 0
  mocks.numCtx = 8192
}

beforeEach(reset)

describe('P5.3-F ContextMeter 用量口径', () => {
  it('无引擎 usage 时按钮标注「发送前预估」，不冒充精确值', () => {
    const html = renderToStaticMarkup(<ContextMeter />)
    expect(html).toContain('发送前预估约')
    expect(html).not.toContain('本轮实际约')
  })

  it('有引擎 promptTokens 时按钮标注「本轮实际」，与估算明确区分', () => {
    mocks.state.promptTokens = 1234
    mocks.state.contextUsage = {
      limit: 4096,
      used: 1234,
      segments: [{ label: '系统提示', tokens: 200 }, { label: '本轮输入', tokens: 300 }],
    }
    const html = renderToStaticMarkup(<ContextMeter />)
    expect(html).toContain('本轮实际约 1,234 tokens')
    expect(html).not.toContain('发送前预估约')
  })

  it('窗口优先用后端解析的 contextUsage.limit，而非设置里的 numCtx', () => {
    mocks.state.promptTokens = 1234
    mocks.state.contextUsage = {
      limit: 4096,
      used: 1234,
      segments: [{ label: '本轮输入', tokens: 1234 }],
    }
    mocks.numCtx = 32768
    const html = renderToStaticMarkup(<ContextMeter />)
    expect(html).toContain('窗口 4,096')
    expect(html).not.toContain('32,768')
  })

  it('窗口未知（全 0）时降级按默认值并标注「未配置，按默认估算」', () => {
    mocks.numCtx = 0
    mocks.state.messages = [{ id: '1', role: 'user', content: '你好，这是一段足够长的问题用于触发显示' }]
    const html = renderToStaticMarkup(<ContextMeter />)
    expect(html).toContain('未配置，按默认估算')
    expect(html).toContain('窗口 8,192')
  })
})
