import { describe, expect, it } from 'vitest'

import { estimatePromptBreakdown, estimateTextTokens } from './contextEstimate'

describe('estimateTextTokens', () => {
  it('与后端 context_budget::estimate_text_tokens 同口径：宽字符 1.25/字、其余 4 字符/token', () => {
    // 宽字符：ceil(5 * 1.25) = 7（后端 wide*5/4 向上取整）
    expect(estimateTextTokens('你好世界你')).toBe(7)
    // 其余：ceil(8 / 4) = 2
    expect(estimateTextTokens('hello wo')).toBe(2)
    // 混合：宽字符 ceil(2 * 5 / 4) = 3，其余 ceil(4 / 4) = 1
    expect(estimateTextTokens('你好abcd')).toBe(4)
    // 空文本
    expect(estimateTextTokens('')).toBe(0)
  })

  it('覆盖后端宽字符区间：韩文音节、全角字符、CJK 兼容表意文字', () => {
    expect(estimateTextTokens('한글')).toBe(3) // ceil(2 * 5 / 4)
    expect(estimateTextTokens('ＡＢ')).toBe(3) // 全角形式字符 U+FF21/22
    expect(estimateTextTokens('豈')).toBe(2) // 兼容表意文字 ceil(5 / 4)
    expect(estimateTextTokens('，')).toBe(2) // CJK 标点 U+FF0C
  })

  it('中文估算不低于旧口径（更保守，避免发送前低估）', () => {
    // 100 个汉字：新口径 125，旧口径 95
    expect(estimateTextTokens('汉'.repeat(100))).toBe(125)
  })
})

describe('estimatePromptBreakdown', () => {
  it('分项之和等于 total，图片按 800 token/张计', () => {
    const breakdown = estimatePromptBreakdown({
      messages: [
        {
          id: 'm1',
          sessionId: 's1',
          role: 'user',
          content: '你好',
          tokenCount: null,
          createdAt: 0,
          toolCallsJson: null,
          thinking: null,
          imagesJson: JSON.stringify(['data:image/png;base64,AAAA']),
        } as never,
      ],
      draft: 'hello',
      attachments: [],
      stagedAttachmentIds: [],
      pendingImages: [{ id: 'p1', dataUrl: 'data:image/png;base64,BBBB' } as never],
      systemPrompt: '你好',
      contextMessages: 20,
    })
    expect(breakdown.historyImages).toBe(800)
    expect(breakdown.pendingImages).toBe(800)
    expect(breakdown.total).toBe(
      breakdown.recent + breakdown.historyImages + breakdown.draft
        + breakdown.pendingImages + breakdown.system + breakdown.attachments,
    )
  })
})
