import { afterEach, describe, expect, it, vi } from 'vitest'
import { CommitBuffer } from './streamBatch'

describe('CommitBuffer', () => {
  afterEach(() => {
    vi.useRealTimers()
  })

  it('把同一窗口内的多次 commit 合并成一次提交', () => {
    vi.useFakeTimers()
    const emitted: string[] = []
    const buffer = new CommitBuffer<string>({
      delayMs: 32,
      emit: (value) => emitted.push(value),
    })

    buffer.commit('a')
    buffer.commit('ab')
    buffer.commit('abc')
    expect(emitted).toEqual([])

    vi.advanceTimersByTime(32)
    expect(emitted).toEqual(['abc'])
    buffer.dispose()
  })

  it('flush 会立刻提交尚未提交的最后一个值（不丢最后一批 token）', () => {
    vi.useFakeTimers()
    const emitted: string[] = []
    const buffer = new CommitBuffer<string>({
      delayMs: 32,
      emit: (value) => emitted.push(value),
    })

    buffer.commit('hello')
    expect(buffer.hasPending).toBe(true)

    // 流结束（done/cancelled/error）到达前必须 flush。
    buffer.flush()
    expect(emitted).toEqual(['hello'])
    expect(buffer.hasPending).toBe(false)

    // flush 之后定时器不应再触发第二次提交。
    vi.advanceTimersByTime(1000)
    expect(emitted).toEqual(['hello'])
    buffer.dispose()
  })

  it('没有待提交内容时 flush 不会产生空提交', () => {
    const emitted: string[] = []
    const buffer = new CommitBuffer<string>({
      delayMs: 32,
      emit: (value) => emitted.push(value),
    })
    buffer.flush()
    expect(emitted).toEqual([])
    buffer.dispose()
  })

  it('dispose 会丢弃未提交的值', () => {
    vi.useFakeTimers()
    const emitted: string[] = []
    const buffer = new CommitBuffer<string>({
      delayMs: 32,
      emit: (value) => emitted.push(value),
    })
    buffer.commit('x')
    buffer.dispose()
    vi.advanceTimersByTime(1000)
    expect(emitted).toEqual([])
  })

  it('模拟一次完整流式生成：结束后内容与逐 token 累加完全一致', () => {
    vi.useFakeTimers()
    // 复刻 stores/chat.ts 的流式处理：delta 累加文本并 commit，
    // 结束前 flush 一次。
    const tokens = ['你', '好', '，', '世界', '！', '最后', '一个', 'token']
    let produced = ''
    let committed = ''
    const buffer = new CommitBuffer<string>({
      delayMs: 32,
      emit: (value) => { committed = value },
    })

    for (const token of tokens) {
      produced += token
      buffer.commit(produced)
    }

    // 结束时 flush：最后一批未提交的 token 必须出现在结果里。
    buffer.flush()
    expect(committed).toBe(produced)
    expect(committed).toBe('你好，世界！最后一个token')

    // 逐 token 累加的结果与批量提交的结果必须一致（不丢、不重、不乱序）。
    expect(committed).toBe(tokens.join(''))
    buffer.dispose()
  })

  it('合并交错的内容与思考增量，不覆盖另一字段', () => {
    vi.useFakeTimers()
    type Patch = { content?: string; thinking?: string }
    const emitted: Patch[] = []
    const buffer = new CommitBuffer<Patch>({
      delayMs: 32,
      merge: (current, next) => ({
        content: next.content ?? current.content,
        thinking: next.thinking ?? current.thinking,
      }),
      emit: (value) => emitted.push(value),
    })

    buffer.commit({ content: '你' })
    buffer.commit({ thinking: '思考' })
    buffer.commit({ content: '你好' })
    buffer.commit({ thinking: '思考中' })
    vi.advanceTimersByTime(32)

    expect(emitted).toEqual([{ content: '你好', thinking: '思考中' }])
    buffer.dispose()
  })

  it('flush 之后仍可继续提交新的增量', () => {
    vi.useFakeTimers()
    const emitted: string[] = []
    const buffer = new CommitBuffer<string>({
      delayMs: 32,
      emit: (value) => emitted.push(value),
    })

    buffer.commit('first')
    buffer.flush()
    buffer.commit('second')
    vi.advanceTimersByTime(32)
    expect(emitted).toEqual(['first', 'second'])
    buffer.dispose()
  })

  it('immediate 的首个增量立刻提交，不等合并窗口', () => {
    vi.useFakeTimers()
    const emitted: string[] = []
    const buffer = new CommitBuffer<string>({
      delayMs: 32,
      emit: (value) => emitted.push(value),
    })

    // 首字是用户最敏感的一帧：不能让它再等一个 32ms 的合并窗口。
    buffer.commit('首', { immediate: true })
    expect(emitted).toEqual(['首'])
    expect(buffer.hasPending).toBe(false)

    // 之后的增量仍走合并窗口，不破坏批处理。
    buffer.commit('首字')
    buffer.commit('首字加')
    expect(emitted).toEqual(['首'])
    vi.advanceTimersByTime(32)
    expect(emitted).toEqual(['首', '首字加'])
    buffer.dispose()
  })

  it('immediate 提交会顺带清掉已排定的定时器，不会重复提交', () => {
    vi.useFakeTimers()
    const emitted: string[] = []
    const buffer = new CommitBuffer<string>({
      delayMs: 32,
      emit: (value) => emitted.push(value),
    })

    buffer.commit('a')
    buffer.commit('ab', { immediate: true })
    expect(emitted).toEqual(['ab'])
    vi.advanceTimersByTime(1000)
    expect(emitted).toEqual(['ab'])
    buffer.dispose()
  })
})
