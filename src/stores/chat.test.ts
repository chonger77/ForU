import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { AppSettings, ChatEvent } from '../lib/types'

/**
 * chat store 的流式批处理验证。
 *
 * 覆盖「delta 批处理后最后一批内容不丢失」：
 * - 50 个 delta 只产生个位数的状态更新（批处理前是每 token 一次 set）
 * - 正常结束（done）与异常结束（cancelled）两条路径都不丢最后几个 token
 * - ttftMs 仍取「第一个 token 到达的时刻」，而不是批量提交时刻
 */
// vitest 默认 node 环境：store 里用到 window.setTimeout 与 localStorage，这里补最小 stub。
vi.stubGlobal('window', {
  setTimeout: (fn: () => void, ms: number) => setTimeout(fn, ms),
  clearTimeout: (id: ReturnType<typeof setTimeout>) => clearTimeout(id),
})
const localStorageBacking = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (key: string) => localStorageBacking.get(key) ?? null,
  setItem: (key: string, value: string) => { localStorageBacking.set(key, value) },
  removeItem: (key: string) => { localStorageBacking.delete(key) },
  clear: () => { localStorageBacking.clear() },
})

const { chatStreamMock, settingsState } = vi.hoisted(() => ({
  chatStreamMock: vi.fn(),
  settingsState: {
    settings: { thinkingEnabled: false, searchEnabled: false } as AppSettings,
  },
}))

vi.mock('../lib/ipc', () => ({
  chatStream: (...args: unknown[]) => chatStreamMock(...args),
  errorMessage: (error: unknown) => String(error),
  ipc: {
    chatCancel: vi.fn(async () => undefined),
    chatSetDraft: vi.fn(async () => undefined),
    sessionRename: vi.fn(async () => undefined),
    sessionDelete: vi.fn(async () => undefined),
    sessions: vi.fn(async () => []),
    attachments: vi.fn(async () => []),
    sessionDetail: vi.fn(async () => null),
  },
}))

// 测试环境无 window；ui store 的 toast 内部用 window.setTimeout，这里 mock 掉。
vi.mock('./ui', () => ({
  useUiStore: {
    getState: () => ({ toast: () => undefined }),
  },
}))

vi.mock('./settings', () => ({
  useSettingsStore: { getState: () => settingsState },
}))

const { useChatStore, extractWorkspaceRefs } = await import('./chat')

const SESSION_ID = 'sess-batch-1'

function resetStore() {
  useChatStore.setState({
    currentId: SESSION_ID,
    sessions: [
      {
        id: SESSION_ID,
        title: '测试会话',
        createdAt: 1,
        updatedAt: 1,
        modelId: null,
        messageCount: 0,
        lastMessage: null,
      },
    ],
    messages: [],
    queuedSends: [],
    pendingImages: [],
    pendingFolderTag: null,
    folderTags: {},
    streaming: false,
    streamId: null,
    error: null,
    ttftMs: null,
    thinking: '',
    toolCalls: [],
  })
}

describe('chat store 流式批处理', () => {
  beforeEach(() => {
    chatStreamMock.mockReset()
    resetStore()
  })

  it('50 个 delta 只产生少量状态更新，且最终内容一个 token 都不丢', async () => {
    const tokens = Array.from({ length: 50 }, (_, i) => `tok${i}`)
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        _content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        let text = ''
        for (const token of tokens) {
          text += token
          onEvent({ event: 'delta', data: { meta: { turnId }, text: token } } as ChatEvent)
        }
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              id: turnId,
              sessionId: SESSION_ID,
              role: 'assistant',
              content: text,
              tokenCount: tokens.length,
              createdAt: 1,
              toolCallsJson: null,
              thinking: null,
            },
            promptTokens: 10,
            completionTokens: tokens.length,
          },
        } as ChatEvent)
      },
    )

    let updates = 0
    const unsubscribe = useChatStore.subscribe(() => { updates += 1 })
    await useChatStore.getState().send('你好', {} as AppSettings)
    unsubscribe()

    const messages = useChatStore.getState().messages
    const assistant = messages[messages.length - 1]
    // 内容与逐 token 累加完全一致：不丢、不重、不乱序
    expect(assistant.content).toBe(tokens.join(''))
    expect(assistant.content.endsWith('tok49')).toBe(true)
    // 批处理前是每 token 一次 set（≈53 次），批处理后应是个位数
    expect(updates).toBeLessThan(tokens.length)
    expect(updates).toBeLessThanOrEqual(10)
    // 首 token 延迟仍在第一个 token 到达时就写入
    expect(useChatStore.getState().ttftMs).not.toBeNull()
  })

  it('取消时缓冲区里的最后几个 token 同样不丢', async () => {
    const tokens = ['甲', '乙', '丙']
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        _content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        for (const token of tokens) {
          onEvent({ event: 'delta', data: { meta: { turnId }, text: token } } as ChatEvent)
        }
        // 没有 message 的取消事件：内容必须来自缓冲区里的已提交增量
        onEvent({ event: 'cancelled', data: { meta: { turnId } } } as ChatEvent)
      },
    )

    await useChatStore.getState().send('你好', {} as AppSettings)

    const messages = useChatStore.getState().messages
    const assistant = messages[messages.length - 1]
    expect(assistant.content).toBe(tokens.join(''))
    expect(useChatStore.getState().streaming).toBe(false)
  })

  it('旧流收尾不会关闭新一轮生成', async () => {
    let resolveFirst!: () => void
    let resolveSecond!: () => void
    chatStreamMock
      .mockImplementationOnce(() => new Promise<void>((resolve) => { resolveFirst = resolve }))
      .mockImplementationOnce(() => new Promise<void>((resolve) => { resolveSecond = resolve }))

    const first = useChatStore.getState().send('第一轮', {} as AppSettings)
    await vi.waitFor(() => expect(useChatStore.getState().streamId).not.toBeNull())
    await useChatStore.getState().stop()
    useChatStore.setState({ streaming: false, streamId: null })

    const second = useChatStore.getState().send('第二轮', {} as AppSettings)
    await vi.waitFor(() => expect(useChatStore.getState().streamId).not.toBeNull())
    const secondTurnId = useChatStore.getState().streamId

    resolveFirst()
    await first

    expect(useChatStore.getState().streaming).toBe(true)
    expect(useChatStore.getState().streamId).toBe(secondTurnId)

    resolveSecond()
    await second
    expect(useChatStore.getState().streaming).toBe(false)
  })

  it('没有 delta 时不会产生空提交，助手消息仍被移除', async () => {
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        _content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        onEvent({ event: 'error', data: { meta: { turnId }, message: '生成失败' } } as ChatEvent)
      },
    )

    await useChatStore.getState().send('你好', {} as AppSettings)

    const state = useChatStore.getState()
    // 空助手消息被移除，只剩用户消息
    expect(state.messages.filter((m) => m.role === 'assistant')).toHaveLength(0)
    expect(state.error).toBe('生成失败')
    expect(state.streaming).toBe(false)
  })
})

describe('chat store 加载窗口期排队', () => {
  beforeEach(() => {
    chatStreamMock.mockReset()
    settingsState.settings = { thinkingEnabled: false, searchEnabled: false } as AppSettings
    resetStore()
  })

  it('排队时不插入消息、不进入 streaming，ready 后按序补发', async () => {
    const sent: string[] = []
    const sentOptions: Array<{ thinkingEnabled?: boolean; searchEnabled?: boolean }> = []
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
        options: { thinkingEnabled?: boolean; searchEnabled?: boolean },
      ) => {
        sent.push(content)
        sentOptions.push(options)
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              id: turnId, sessionId: SESSION_ID, role: 'assistant', content: `回复:${content}`,
              tokenCount: 1, createdAt: 1, toolCallsJson: null, thinking: null,
            },
            promptTokens: 1, completionTokens: 1,
          },
        } as ChatEvent)
      },
    )

    await useChatStore.getState().enqueueSend('第一条')
    await useChatStore.getState().enqueueSend('第二条')

    // 排队期间界面保持安静：没有乐观插入助手占位，也没有进入生成态
    expect(useChatStore.getState().queuedSends).toHaveLength(2)
    expect(useChatStore.getState().messages).toHaveLength(0)
    expect(useChatStore.getState().streaming).toBe(false)

    // 入队后用户打开思考/搜索：补发应使用最新设置，而不是入队快照。
    settingsState.settings = { ...settingsState.settings, thinkingEnabled: true, searchEnabled: true }
    await useChatStore.getState().drainQueue()

    expect(sent).toEqual(['第一条', '第二条'])
    expect(sentOptions.every((o) => o.thinkingEnabled === true && o.searchEnabled === true)).toBe(true)
    expect(useChatStore.getState().queuedSends).toHaveLength(0)
    expect(useChatStore.getState().streaming).toBe(false)
    expect(useChatStore.getState().messages.filter((m) => m.role === 'user')).toHaveLength(2)
  })

  it('取消排队会清空全部待发消息，且不触发发送', async () => {
    await useChatStore.getState().enqueueSend('要取消')
    expect(useChatStore.getState().queuedSends).toHaveLength(1)
    useChatStore.getState().cancelQueued()
    expect(useChatStore.getState().queuedSends).toHaveLength(0)

    await useChatStore.getState().drainQueue()
    expect(chatStreamMock).not.toHaveBeenCalled()
  })

  it('生成中也能入队：本轮结束后按序补发', async () => {
    const sent: string[] = []
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        sent.push(content)
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              id: turnId, sessionId: SESSION_ID, role: 'assistant', content: `回复:${content}`,
              tokenCount: 1, createdAt: 1, toolCallsJson: null, thinking: null,
            },
            promptTokens: 1, completionTokens: 1,
          },
        } as ChatEvent)
      },
    )

    // 模拟「本轮正在生成」
    useChatStore.setState({ streaming: true })
    await useChatStore.getState().enqueueSend('排队第一条')
    await useChatStore.getState().enqueueSend('排队第二条')
    expect(useChatStore.getState().queuedSends).toHaveLength(2)
    // 生成中入队不应打断本轮：也不应插入消息
    expect(useChatStore.getState().messages).toHaveLength(0)

    useChatStore.setState({ streaming: false })
    await useChatStore.getState().drainQueue()
    expect(sent).toEqual(['排队第一条', '排队第二条'])
    expect(useChatStore.getState().queuedSends).toHaveLength(0)
  })

  it('插队把该条提到队首，补发顺序随之改变', async () => {
    const sent: string[] = []
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        sent.push(content)
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              id: turnId, sessionId: SESSION_ID, role: 'assistant', content: `回复:${content}`,
              tokenCount: 1, createdAt: 1, toolCallsJson: null, thinking: null,
            },
            promptTokens: 1, completionTokens: 1,
          },
        } as ChatEvent)
      },
    )

    await useChatStore.getState().enqueueSend('A')
    await useChatStore.getState().enqueueSend('B')
    await useChatStore.getState().enqueueSend('C')
    const [a, b, c] = useChatStore.getState().queuedSends
    expect([a.content, b.content, c.content]).toEqual(['A', 'B', 'C'])

    // 把 B 插队到队首
    useChatStore.getState().promoteQueued(b.id)
    const after = useChatStore.getState().queuedSends.map((item) => item.content)
    expect(after).toEqual(['B', 'A', 'C'])

    await useChatStore.getState().drainQueue()
    expect(sent).toEqual(['B', 'A', 'C'])
  })

  it('可以编辑与删除单条排队消息', async () => {
    await useChatStore.getState().enqueueSend('原文')
    await useChatStore.getState().enqueueSend('要删的')
    const [first, second] = useChatStore.getState().queuedSends

    useChatStore.getState().updateQueued(first.id, '  改过的正文  ')
    expect(useChatStore.getState().queuedSends[0].content).toBe('改过的正文')

    useChatStore.getState().removeQueued(second.id)
    expect(useChatStore.getState().queuedSends.map((item) => item.content)).toEqual(['改过的正文'])

    // 删除不存在的 id 不应改变队列
    useChatStore.getState().removeQueued('不存在的 id')
    expect(useChatStore.getState().queuedSends).toHaveLength(1)
  })
})

describe('chat store 状态机与文件夹标签', () => {
  beforeEach(() => {
    chatStreamMock.mockReset()
    resetStore()
    localStorage.clear()
  })

  it('空输入且无图片时不发送，不产生乐观消息', async () => {
    await useChatStore.getState().send('   ', {} as AppSettings)
    expect(chatStreamMock).not.toHaveBeenCalled()
    expect(useChatStore.getState().messages).toHaveLength(0)
    expect(useChatStore.getState().streaming).toBe(false)
  })

  it('streaming 中重复 send 被拒绝，不叠加第二条请求', async () => {
    let release!: () => void
    chatStreamMock.mockImplementationOnce(
      () => new Promise<void>((resolve) => { release = resolve }),
    )
    const first = useChatStore.getState().send('第一条', {} as AppSettings)
    await vi.waitFor(() => expect(useChatStore.getState().streaming).toBe(true))
    await useChatStore.getState().send('第二条', {} as AppSettings)
    expect(chatStreamMock).toHaveBeenCalledTimes(1)

    release()
    await first
  })

  it('tagSessionFolder 写入标签并持久化，删除会话时同步清理', async () => {
    const ipcModule = await import('../lib/ipc')
    useChatStore.getState().tagSessionFolder(SESSION_ID, '合同审查')
    expect(useChatStore.getState().folderTags[SESSION_ID]).toBe('合同审查')
    expect(localStorage.getItem('foru-session-folders')).toContain('合同审查')

    // 删除成功路径：ipc.sessionDelete 已在 mock 中，folderTags 应一并移除。
    await useChatStore.getState().deleteSession(SESSION_ID)
    // 删除后会自动选中下个会话或新建；无论如何旧会话的标签不应残留。
    expect(useChatStore.getState().folderTags[SESSION_ID]).toBeUndefined()
    expect(ipcModule.ipc.sessionDelete).toHaveBeenCalledWith(SESSION_ID)
  })

  it('待发送图片随消息一并下发，发送后清空队列', async () => {
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        _content: string,
        images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        expect(images).toHaveLength(1)
        expect(images[0]).toContain('data:image/')
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              id: turnId, sessionId: SESSION_ID, role: 'assistant', content: 'ok',
              tokenCount: 1, createdAt: 1, toolCallsJson: null, thinking: null,
            },
            promptTokens: 1, completionTokens: 1,
          },
        } as ChatEvent)
      },
    )
    useChatStore.getState().addPendingImage('x.png', 'data:image/png;base64,QUJD')
    expect(useChatStore.getState().pendingImages).toHaveLength(1)

    await useChatStore.getState().send('看图', {} as AppSettings)
    expect(useChatStore.getState().pendingImages).toHaveLength(0)
  })
})

describe('工作区 @ 引用提取', () => {
  it('中文标点粘连时只取路径本身，保留行号与 git 特殊引用', () => {
    expect(extractWorkspaceRefs('请看 @src/a.rs，还有 @src/b.rs:1-20 和 @git:diff，以及 @notes.md。'))
      .toEqual(['src/a.rs', 'src/b.rs:1-20', 'git:diff', 'notes.md'])
  })

  it('重复引用去重且最多 8 个', () => {
    const text = Array.from({ length: 10 }, (_, i) => `@f${i}.ts`).join(' ')
    expect(extractWorkspaceRefs(`${text} @f0.ts`)).toHaveLength(8)
  })
})
