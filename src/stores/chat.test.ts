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
    chatSetStaged: vi.fn(async () => undefined),
    chatGetDraft: vi.fn(async () => null),
    chatSummaryGet: vi.fn(async () => null),
    sessionRename: vi.fn(async () => undefined),
    sessionDelete: vi.fn(async () => undefined),
    sessionCreate: vi.fn(async () => ({
      id: 'new-session-auto', title: '新对话', createdAt: 1, updatedAt: 1,
      modelId: null,
    })),
    setOpenSession: vi.fn(async () => undefined),
    sessionConfig: vi.fn(async () => null),
    sessionConfigSet: vi.fn(async () => undefined),
    deleteSessions: vi.fn(async () => 1),
    sessions: vi.fn(async () => []),
    attachments: vi.fn(async () => []),
    sessionDetail: vi.fn(async () => null),
    agentApprovalRespond: vi.fn(async () => true),
  },
}))

// 测试环境无 window；ui store 的 toast 内部用 window.setTimeout，这里 mock 掉。
vi.mock('./ui', () => ({
  useUiStore: {
    getState: () => ({ toast: () => undefined, focusComposer: () => undefined }),
  },
}))

vi.mock('./settings', () => ({
  useSettingsStore: { getState: () => settingsState },
}))

const { useChatStore, extractWorkspaceRefs, createLeakScanner, splitOrphanThink } = await import('./chat')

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

  it('done 之后业务 id 换成后端主键，但渲染键保持不变', async () => {
    // 业务 id 必须换成后端落库主键（后续编辑/删除/重发都靠它），
    // 但渲染键（React key）必须保持不变——否则整颗气泡会在生成结束的
    // 瞬间被卸载重建：Markdown 子树、工具卡片、思考块全部重来一遍。
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        _content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        onEvent({ event: 'delta', data: { meta: { turnId }, text: '回答' } } as ChatEvent)
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              // 真实后端给的是新生成的 uuid，与本地占位 id 不同。
              id: 'backend-uuid-1',
              sessionId: SESSION_ID,
              role: 'assistant',
              content: '回答',
              tokenCount: 1,
              createdAt: 1,
              toolCallsJson: null,
              thinking: null,
            },
            promptTokens: 10,
            completionTokens: 1,
          },
        } as ChatEvent)
      },
    )

    await useChatStore.getState().send('你好', {} as AppSettings)

    const messages = useChatStore.getState().messages
    const assistant = messages[messages.length - 1]
    // 业务 id 已换成后端主键。
    expect(assistant.id).toBe('backend-uuid-1')
    // 渲染键仍是本地占位 id（生成前后一致）。
    expect(assistant.localKey).toBeTruthy()
    expect(assistant.localKey).not.toBe(assistant.id)
  })

  it('思考耗时、推理、正文三个字段同批到达时都落到消息对象上', async () => {
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        _content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        // 先来思考 token，再来正文 token；思考耗时在首个正文 token 时结算。
        onEvent({ event: 'thinking', data: { meta: { turnId }, text: '推理过程' } } as ChatEvent)
        onEvent({ event: 'delta', data: { meta: { turnId }, text: '最终答案' } } as ChatEvent)
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              id: turnId,
              sessionId: SESSION_ID,
              role: 'assistant',
              content: '最终答案',
              tokenCount: 4,
              createdAt: 1,
              toolCallsJson: null,
              thinking: '推理过程',
            },
            promptTokens: 10,
            completionTokens: 4,
          },
        } as ChatEvent)
      },
    )
    await useChatStore.getState().send('思考一下', {
      ...({} as AppSettings),
      thinkingEnabled: true,
    } as AppSettings)

    const assistant = useChatStore.getState().messages.slice(-1)[0]
    expect(assistant.content).toBe('最终答案')
    expect(assistant.thinking).toBeTruthy()
    expect(assistant.thinking).toContain('推理过程')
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

  it('等待阶段事件写入 waitStage/waitMessage，首个增量到达与终态时清空', async () => {
    const seenDuringWait: Array<{ stage: string | null; message: string | null }> = []
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        _content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        onEvent({
          event: 'waiting',
          data: { meta: { turnId }, stage: 'loading', message: '正在加载模型权重…' },
        } as ChatEvent)
        seenDuringWait.push({
          stage: useChatStore.getState().waitStage,
          message: useChatStore.getState().waitMessage,
        })
        onEvent({
          event: 'waiting',
          data: { meta: { turnId }, stage: 'waiting', message: '模型已就绪，正在生成回复…' },
        } as ChatEvent)
        seenDuringWait.push({
          stage: useChatStore.getState().waitStage,
          message: useChatStore.getState().waitMessage,
        })
        onEvent({ event: 'delta', data: { meta: { turnId }, text: '你好' } } as ChatEvent)
        // 首个增量到达即清空等待阶段，占位气泡切到正文分支。
        seenDuringWait.push({
          stage: useChatStore.getState().waitStage,
          message: useChatStore.getState().waitMessage,
        })
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              id: turnId, sessionId: SESSION_ID, role: 'assistant', content: '你好',
              tokenCount: 1, createdAt: 1, toolCallsJson: null, thinking: null,
            },
            promptTokens: 1, completionTokens: 1,
          },
        } as ChatEvent)
      },
    )

    await useChatStore.getState().send('你好', {} as AppSettings)
    expect(seenDuringWait[0]).toEqual({ stage: 'loading', message: '正在加载模型权重…' })
    expect(seenDuringWait[1]).toEqual({ stage: 'waiting', message: '模型已就绪，正在生成回复…' })
    expect(seenDuringWait[2]).toEqual({ stage: null, message: null })
    expect(useChatStore.getState().waitStage).toBeNull()
    expect(useChatStore.getState().waitMessage).toBeNull()
  })

  it('首 token 前错误终止时等待阶段也要清空，不能残留到下一轮', async () => {
    chatStreamMock.mockImplementation(
      async (
        _sessionId: string,
        _content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        onEvent({
          event: 'waiting',
          data: { meta: { turnId }, stage: 'loading', message: '模型加载中…' },
        } as ChatEvent)
        onEvent({
          event: 'error',
          data: { meta: { turnId }, message: '模型加载失败', partial: '' },
        } as ChatEvent)
      },
    )
    await useChatStore.getState().send('你好', {} as AppSettings)
    expect(useChatStore.getState().waitStage).toBeNull()
    expect(useChatStore.getState().waitMessage).toBeNull()
    expect(useChatStore.getState().error).toBe('模型加载失败')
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

/**
 * 增量思考泄漏检测 vs 每 delta 全量扫描：逐步模拟同一串 delta 累积，
 * 断言两条路径「每次拆出的 thinking」与「最终 produced」完全一致。
 * 全量路径即优化前的原始行为，作为黄金标准。
 */
function leakTrace(chunks: string[], incremental: boolean) {
  let produced = ''
  const scanner = incremental ? createLeakScanner() : null
  const leaks: (string | null)[] = []
  for (const chunk of chunks) {
    produced += chunk
    const leaked = scanner && !scanner.needsFullSplit(produced)
      ? null
      : splitOrphanThink(produced)
    leaks.push(leaked ? leaked.thinking : null)
    if (leaked) {
      produced = leaked.content
      scanner?.reset()
    }
  }
  return { leaks, produced }
}

function expectLeakEquivalent(chunks: string[]) {
  expect(leakTrace(chunks, true)).toEqual(leakTrace(chunks, false))
}

describe('思考标签泄漏增量检测（与全量扫描等价）', () => {
  it('普通回答无标签：全程不拆分', () => {
    const chunks = ['你', '好', '，', '这', '是', '一', '段', '很', '长', '的', '正', '文']
    expectLeakEquivalent(chunks)
    expect(leakTrace(chunks, true).leaks.every((x) => x === null)).toBe(true)
  })

  it('闭合标签跨 delta 边界被拆开仍能被识别', () => {
    // `<think>` 开标签跨两块：含 opener → 恒不拆分；orphan 闭标签跨两块：应拆分。
    expectLeakEquivalent(['<thi', 'nk>正常正文', '</thi', 'nk>尾部'])
    expectLeakEquivalent(['推理内容', '</thi', 'nk>', '正文'])
  })

  it('出现 opener 后即使再有 closer 也不拆分', () => {
    expectLeakEquivalent(['<think>推理', '</think>', '正文', '</think>再来'])
  })

  it('全角标签与半角标签等价处理', () => {
    expectLeakEquivalent(['推理', '＜/think＞', '正文'])
    expectLeakEquivalent(['推理', '＜/thinking＞', '正文'])
  })

  it('长文本后段才出现 orphan closer：语义仍一致', () => {
    const chunks = Array.from({ length: 200 }, (_, i) => `第${i}段正文。`)
    chunks.push('这段其实是推理', '</think>', '最终答案')
    expectLeakEquivalent(chunks)
  })

  it('reset 后重新检测：opener 不会永久抑制后续 orphan', () => {
    // 模拟 produced 被整体替换（replace/全文兜底）后重建基线。
    const scanner = createLeakScanner()
    scanner.needsFullSplit('<think>推理</think>正文')
    // 新一轮：先 opener 再截断重置，随后出现 orphan 应能触发全量拆分。
    scanner.reset()
    let produced = ''
    let triggered = false
    for (const chunk of ['新一轮推理', '</think>', '答案']) {
      produced += chunk
      if (scanner.needsFullSplit(produced)) triggered = true
    }
    expect(triggered).toBe(true)
  })

  it('伪随机差分：逐字符切分的标签与正文组合全部等价', () => {
    // 固定种子，保证可复现。覆盖标签片段、全角、中文与 ASCII 交错。
    let seed = 0x2f6e2b1
    const rand = () => {
      seed = (seed * 1103515245 + 12345) & 0x7fffffff
      return seed / 0x7fffffff
    }
    const atoms = [
      '<think>', '</think>', '<thinking>', '</thinking>',
      '＜think＞', '＜/think＞', '推', '理', '正', '文', 'a', ' ', '。',
    ]
    for (let run = 0; run < 300; run++) {
      const chunks: string[] = []
      const count = 3 + Math.floor(rand() * 12)
      for (let i = 0; i < count; i++) {
        const atom = atoms[Math.floor(rand() * atoms.length)]
        // 随机把标签再切成两半，制造跨 delta 边界。
        if (atom.length > 3 && rand() < 0.4) {
          const cut = 1 + Math.floor(rand() * (atom.length - 2))
          chunks.push(atom.slice(0, cut), atom.slice(cut))
        } else {
          chunks.push(atom)
        }
      }
      expectLeakEquivalent(chunks)
    }
  })
})

describe('会话全部删除后的发送兜底', () => {
  beforeEach(() => {
    chatStreamMock.mockReset()
    resetStore()
  })

  it('删光会话后 currentId 仍指向失效 id 时，send 自动新建会话并发到新 id，不再报会话不存在', async () => {
    const DELETED = 'already-deleted-session'
    // 复现截图状态：会话列表已空，但 currentId 还指向刚被删除的会话。
    useChatStore.setState({ currentId: DELETED, sessions: [], messages: [] })

    let sentSessionId = ''
    chatStreamMock.mockImplementation(
      async (
        sessionId: string,
        _content: string,
        _images: string[],
        _ids: string[],
        onEvent: (event: ChatEvent) => void,
        turnId: string,
      ) => {
        sentSessionId = sessionId
        onEvent({
          event: 'done',
          data: {
            meta: { turnId },
            message: {
              id: turnId, sessionId, role: 'assistant', content: 'ok',
              tokenCount: 1, createdAt: 1, toolCallsJson: null, thinking: null,
            },
            promptTokens: 1, completionTokens: 1,
          },
        } as ChatEvent)
      },
    )

    await useChatStore.getState().send('你好', {} as AppSettings)

    expect(chatStreamMock).toHaveBeenCalledTimes(1)
    expect(sentSessionId).toBe('new-session-auto')
    expect(sentSessionId).not.toBe(DELETED)
    const ipcModule = await import('../lib/ipc')
    expect(ipcModule.ipc.sessionCreate).toHaveBeenCalled()
  })

  it('createSession 不复用已删除的失效 id，而是真正建新会话', async () => {
    const DELETED = 'already-deleted-session'
    useChatStore.setState({ currentId: DELETED, sessions: [], messages: [] })
    const ipcModule = await import('../lib/ipc')
    vi.mocked(ipcModule.ipc.sessionCreate).mockClear()

    const newId = await useChatStore.getState().createSession()

    expect(newId).toBe('new-session-auto')
    expect(ipcModule.ipc.sessionCreate).toHaveBeenCalledTimes(1)
    expect(useChatStore.getState().currentId).toBe('new-session-auto')
  })

  it('会话仍在列表中且为空时仍复用原会话，不新建', async () => {
    // 守卫「空会话复用」这个原有正确行为不被修复破坏。
    const ipcModule = await import('../lib/ipc')
    vi.mocked(ipcModule.ipc.sessionCreate).mockClear()
    const reused = await useChatStore.getState().createSession()
    expect(reused).toBe(SESSION_ID)
    expect(ipcModule.ipc.sessionCreate).not.toHaveBeenCalled()
  })
})

describe('审批响应失败不再让弹窗静默消失（P4）', () => {
  const REQ = {
    id: 'approval-1',
    category: 'write' as const,
    tool: 'write_file',
    path: 'src/main.rs',
    command: '',
    preview: '',
    args: {},
  }

  beforeEach(async () => {
    resetStore()
    const ipcModule = await import('../lib/ipc')
    vi.mocked(ipcModule.ipc.agentApprovalRespond).mockReset().mockResolvedValue(true)
  })

  it('后端确认后关闭弹窗并复位在途标记', async () => {
    const ipcModule = await import('../lib/ipc')
    vi.mocked(ipcModule.ipc.agentApprovalRespond).mockResolvedValueOnce(true)
    useChatStore.setState({ pendingApproval: REQ as never, approvalResponding: false })
    await useChatStore.getState().respondApproval('allow')
    expect(ipcModule.ipc.agentApprovalRespond).toHaveBeenCalledWith('approval-1', 'allow')
    expect(useChatStore.getState().pendingApproval).toBeNull()
    expect(useChatStore.getState().approvalResponding).toBe(false)
  })

  it('IPC 失败时保留弹窗，用户能看到并重试，不静默卡在等待审批', async () => {
    const ipcModule = await import('../lib/ipc')
    vi.mocked(ipcModule.ipc.agentApprovalRespond).mockRejectedValueOnce(new Error('ipc down'))
    useChatStore.setState({ pendingApproval: REQ as never, approvalResponding: false })
    await useChatStore.getState().respondApproval('deny')
    expect(useChatStore.getState().pendingApproval?.id).toBe('approval-1')
    expect(useChatStore.getState().approvalResponding).toBe(false)
    // 失败保留弹窗后再次提交应真正重试，而不是被守卫吞掉
    vi.mocked(ipcModule.ipc.agentApprovalRespond).mockResolvedValueOnce(true)
    await useChatStore.getState().respondApproval('deny')
    expect(ipcModule.ipc.agentApprovalRespond).toHaveBeenCalledTimes(2)
    expect(useChatStore.getState().pendingApproval).toBeNull()
  })

  it('applied=false（已过期/已决策）也关闭弹窗，不残留', async () => {
    const ipcModule = await import('../lib/ipc')
    vi.mocked(ipcModule.ipc.agentApprovalRespond).mockResolvedValueOnce(false)
    useChatStore.setState({ pendingApproval: REQ as never, approvalResponding: false })
    await useChatStore.getState().respondApproval('allow')
    expect(useChatStore.getState().pendingApproval).toBeNull()
  })

  it('在途期间重复点击只发一次 IPC', async () => {
    const ipcModule = await import('../lib/ipc')
    let resolveFirst: ((v: boolean) => void) | null = null
    vi.mocked(ipcModule.ipc.agentApprovalRespond).mockImplementationOnce(
      () => new Promise<boolean>((resolve) => { resolveFirst = resolve }),
    )
    useChatStore.setState({ pendingApproval: REQ as never, approvalResponding: false })
    const first = useChatStore.getState().respondApproval('allow')
    // 第一次仍在 in-flight：在途标记阻止第二次提交
    expect(useChatStore.getState().approvalResponding).toBe(true)
    await useChatStore.getState().respondApproval('allow')
    expect(ipcModule.ipc.agentApprovalRespond).toHaveBeenCalledTimes(1)
    resolveFirst?.(true)
    await first
    expect(useChatStore.getState().approvalResponding).toBe(false)
    expect(useChatStore.getState().pendingApproval).toBeNull()
  })
})

describe('移除工作区自动回到普通对话', () => {
  it('setWorkspacePath(null) 同步解除分组归属并清空待归组标签', async () => {
    useChatStore.setState({
      currentId: SESSION_ID,
      folderTags: { [SESSION_ID]: 'flower-shop' },
      workspaceUsedSessions: { [SESSION_ID]: true },
      pendingFolderTag: 'flower-shop',
      sessionConfig: {
        useGlobal: true,
        temperature: 0.7,
        topP: 0.95,
        maxTokens: 4096,
        numCtx: 0,
        behaviorMode: '',
        systemPrompt: '',
        reasoningEffort: '',
        modelId: null,
        workspacePath: '/Users/demo/flower-shop',
        agentMode: true,
        agentPermission: 'edit',
        agentAutoApprove: false,
      },
    })
    await useChatStore.getState().setWorkspacePath(null)
    expect(useChatStore.getState().folderTags[SESSION_ID]).toBeUndefined()
    expect(useChatStore.getState().pendingFolderTag).toBeNull()
    expect(useChatStore.getState().sessionConfig?.workspacePath).toBe('')
    expect(useChatStore.getState().sessionConfig?.agentMode).toBe(false)
    // 回归 入口标记保留：移除工作区后仍可在本会话重新选择工作区
    expect(useChatStore.getState().workspaceUsedSessions[SESSION_ID]).toBe(true)
  })
})
