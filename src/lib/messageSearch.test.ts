import { describe, expect, it } from 'vitest'
import { highlight, makeSnippet, searchMessages, type SearchableMessage } from './messageSearch'

const messages: SearchableMessage[] = [
  { id: 'm1', role: 'user', content: '请帮我修复登录 Bug', thinking: '' },
  { id: 'm2', role: 'assistant', content: '好的，我先看一下 auth.ts', thinking: '用户提到 login bug，需要检查鉴权流程' },
  { id: 'm3', role: 'user', content: '顺便优化一下构建速度', thinking: '' },
  { id: 'm4', role: 'assistant', content: '这个是 Rust 编译缓存的问题', thinking: '' },
]

describe('searchMessages', () => {
  it('空关键词不产生结果', () => {
    expect(searchMessages(messages, '')).toEqual([])
    expect(searchMessages(messages, '   ')).toEqual([])
  })

  it('大小写不敏感地匹配正文，正文命中优先于思考', () => {
    // "bug" 命中 m1 正文（Bug）与 m2 思考（bug）；m2 正文无此词。
    const hits = searchMessages(messages, 'bug')
    expect(hits.map((h) => h.id)).toEqual(['m1', 'm2'])
    expect(hits[0].source).toBe('content')
    expect(hits[1].source).toBe('thinking')
  })

  it('思考内容命中也算一条，并标注来源为 thinking', () => {
    // "鉴权" 只出现在 m2 的思考里，正文没有。
    const hits = searchMessages(messages, '鉴权')
    expect(hits.map((h) => h.id)).toEqual(['m2'])
    expect(hits[0].source).toBe('thinking')
  })

  it('正文与思考都命中时按正文算，且每条消息只出现一次', () => {
    // "bug" 同时出现在 m2 的正文与思考中（thinking 里是 "bug"）。
    const hits = searchMessages(messages, 'auth')
    expect(hits.map((h) => h.id)).toEqual(['m2'])
    expect(hits[0].source).toBe('content')
    expect(hits).toHaveLength(1)
  })

  it('多条命中保持消息原始顺序，且每条消息只出现一次', () => {
    // "我" 出现在 m1 正文、m2 正文与其思考（同一条消息去重成一条）。
    const hits = searchMessages(messages, '我')
    expect(hits.map((h) => h.id)).toEqual(['m1', 'm2'])
    expect(hits).toHaveLength(2)
  })

  it('roles 原样保留，供 UI 区分用户/助手', () => {
    const hits = searchMessages(messages, 'Rust')
    expect(hits[0].role).toBe('assistant')
  })
})

describe('makeSnippet', () => {
  it('关键词在中间时返回带省略号的上下文片段', () => {
    const text = '前面很多字'.repeat(6) + 'TARGET' + '后面很多字'.repeat(12)
    const snippet = makeSnippet(text, 'TARGET')
    expect(snippet).toContain('TARGET')
    expect(snippet.startsWith('…')).toBe(true)
    expect(snippet.endsWith('…')).toBe(true)
  })

  it('未命中时返回压缩后的预览文本', () => {
    expect(makeSnippet('hello   world', 'zzz')).toBe('hello world')
  })
})

describe('highlight', () => {
  it('把片段切成命中前后三段', () => {
    expect(highlight('ab TARGET cd', 'target')).toEqual(['ab ', 'TARGET', ' cd'])
  })

  it('未命中返回 null', () => {
    expect(highlight('abc', 'z')).toBeNull()
  })
})
