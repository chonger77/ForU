import { describe, expect, it } from 'vitest'
import type { MessageRecord } from './types'
import { answeredUserMessages, isAnswered } from './timelineTurns'

function msg(
  id: string,
  role: MessageRecord['role'],
  patch: Partial<MessageRecord> = {},
): MessageRecord {
  return {
    id,
    sessionId: 's1',
    role,
    content: '',
    tokenCount: null,
    createdAt: 0,
    toolCallsJson: null,
    thinking: null,
    ...patch,
  }
}

describe('对话时间线只收录有回复的提问', () => {
  it('有正文回复的提问保留，空的 assistant 占位对应的提问被过滤', () => {
    const messages = [
      msg('u-ok', 'user', { content: '你好' }),
      msg('a-ok', 'assistant', { content: '你好！' }),
      msg('u-empty', 'user', { content: '你是什么模型' }),
      msg('a-empty', 'assistant', { content: '' }),
    ]
    const turns = answeredUserMessages(messages)
    expect(turns.map((m) => m.id)).toEqual(['u-ok'])
  })

  it('连续多条无回复提问全部过滤，且不影响后面已回复的提问', () => {
    const messages = [
      msg('u1', 'user', { content: '你好' }),
      msg('a1', 'assistant', { content: '' }),
      msg('u2', 'user', { content: '你好' }),
      msg('a2', 'assistant', { content: '' }),
      msg('u3', 'user', { content: '你好' }),
      msg('a3', 'assistant', { content: '回复' }),
    ]
    expect(answeredUserMessages(messages).map((m) => m.id)).toEqual(['u3'])
  })

  it('思考内容或工具调用也算回复', () => {
    const thinking = [
      msg('u', 'user', { content: '问题' }),
      msg('a', 'assistant', { content: '', thinking: '让我算一下' }),
    ]
    expect(isAnswered(thinking, 0)).toBe(true)

    const tools = [
      msg('u', 'user', { content: '查一下' }),
      msg('a', 'assistant', { content: '', toolCallsJson: '[{"name":"search"}]' }),
    ]
    expect(isAnswered(tools, 0)).toBe(true)

    const emptyTools = [
      msg('u', 'user', { content: '查一下' }),
      msg('a', 'assistant', { content: '', toolCallsJson: '[]' }),
    ]
    expect(isAnswered(emptyTools, 0)).toBe(false)
  })

  it('末尾提问尚无 assistant 占位时视为无回复', () => {
    const messages = [
      msg('u1', 'user', { content: '已回复' }),
      msg('a1', 'assistant', { content: '收到' }),
      msg('u2', 'user', { content: '正在等待' }),
    ]
    expect(answeredUserMessages(messages).map((m) => m.id)).toEqual(['u1'])
  })

  it('返回原消息对象引用，便于 useShallow 跳过流式 token 的重渲染', () => {
    const u = msg('u', 'user', { content: '问题' })
    const a = msg('a', 'assistant', { content: '回复' })
    const turns = answeredUserMessages([u, a])
    expect(turns[0]).toBe(u)
  })
})
