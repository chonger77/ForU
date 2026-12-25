import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// ui store 顶层会读 window.matchMedia / localStorage（主题偏好），测试环境需先备好桩。
// 在 import 之前用 vi.stubGlobal 注入最小实现。
const matchMediaMock = vi.fn().mockReturnValue({
  matches: false,
  addEventListener: vi.fn(),
  removeEventListener: vi.fn(),
})

vi.stubGlobal('window', {
  matchMedia: matchMediaMock,
  localStorage: {
    getItem: vi.fn(() => null),
    setItem: vi.fn(),
    removeItem: vi.fn(),
  },
})

const { useUiStore } = await import('./ui')

// 与 store 内的 MAX_TOASTS 同值；若将来调整上限，这些断言会提示同步更新测试。
const MAX_TOASTS_FOR_TEST = 5

function reset() {
  useUiStore.setState({ toasts: [] })
}

describe('对话时间线跳转序号单调递增（一次点击即定位）', () => {
  beforeEach(() => {
    reset()
    useUiStore.setState({ jumpTarget: null })
  })

  it('每次请求跳转都拿到更大的 seq，clear 之后也不复位', () => {
    const s = useUiStore.getState()
    s.requestJump('m1')
    const first = useUiStore.getState().jumpTarget!.seq
    s.clearJumpTarget()
    expect(useUiStore.getState().jumpTarget).toBeNull()

    s.requestJump('m2')
    const second = useUiStore.getState().jumpTarget!
    expect(second.id).toBe('m2')
    expect(second.seq).toBeGreaterThan(first)

    // 再次清除后请求，序号继续递增而非退回 1（旧实现的「要点两次」根因）。
    s.clearJumpTarget()
    s.requestJump('m3')
    expect(useUiStore.getState().jumpTarget!.seq).toBeGreaterThan(second.seq)
  })

  it('即使跳转目标相同，重复点击也产生新的 seq', () => {
    const s = useUiStore.getState()
    s.requestJump('same')
    const first = useUiStore.getState().jumpTarget!.seq
    s.clearJumpTarget()
    s.requestJump('same')
    expect(useUiStore.getState().jumpTarget!.seq).toBeGreaterThan(first)
  })
})

describe('toast 去重与容量上限（P5.1 对话区不被错误淹没）', () => {

  beforeEach(() => {
    vi.useFakeTimers()
    reset()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('相同级别 + 文案在存活期合并为一条，计数递增', () => {
    const s = useUiStore.getState()
    s.toast('error', '读取会话失败')
    s.toast('error', '读取会话失败')
    s.toast('error', '读取会话失败')
    const toasts = useUiStore.getState().toasts
    expect(toasts).toHaveLength(1)
    expect(toasts[0].count).toBe(3)
  })

  it('不同文案或不同级别不合并', () => {
    const s = useUiStore.getState()
    s.toast('error', '失败 A')
    s.toast('error', '失败 B')
    s.toast('info', '失败 A')
    expect(useUiStore.getState().toasts).toHaveLength(3)
  })

  it('超过上限时淘汰最早的一条，总数不超过 MAX_TOASTS', () => {
    const s = useUiStore.getState()
    for (let i = 0; i < MAX_TOASTS_FOR_TEST + 4; i++) s.toast('error', `错误 ${i}`)
    const toasts = useUiStore.getState().toasts
    expect(toasts).toHaveLength(MAX_TOASTS_FOR_TEST)
    // 保留的是最近的 N 条，最早的已被淘汰。
    expect(toasts[0].message).toBe('错误 4')
    expect(toasts[toasts.length - 1].message).toBe(`错误 ${MAX_TOASTS_FOR_TEST + 3}`)
  })

  it('到期后自动移除；重复提示会顺延消失时间', () => {
    const s = useUiStore.getState()
    s.toast('info', '提示')
    vi.advanceTimersByTime(3000)
    // 重复一次：计时从这一刻顺延
    s.toast('info', '提示')
    vi.advanceTimersByTime(3000)
    // 若未顺延，此时距首次已 6s > 3.8s 会消失；顺延后仍在。
    expect(useUiStore.getState().toasts).toHaveLength(1)
    vi.advanceTimersByTime(900)
    expect(useUiStore.getState().toasts).toHaveLength(0)
  })

  it('手动关闭按 id 移除，且不误伤其它 toast', () => {
    const s = useUiStore.getState()
    s.toast('error', '失败 A')
    s.toast('error', '失败 B')
    const [a, b] = useUiStore.getState().toasts
    s.dismissToast(a.id)
    const left = useUiStore.getState().toasts
    expect(left).toHaveLength(1)
    expect(left[0].id).toBe(b.id)
  })
})

describe('窄屏抽屉互斥（<1180px）', () => {
  beforeEach(() => {
    ;(window as unknown as { innerWidth: number }).innerWidth = 1024
    useUiStore.setState({ sidebarOpen: true, rightOpen: false, sidebarHover: false, sidebarClosing: false })
  })

  afterEach(() => {
    ;(window as unknown as { innerWidth: number }).innerWidth = 1400
  })

  it('打开检查器自动收起左栏', () => {
    useUiStore.getState().openRight()
    expect(useUiStore.getState().rightOpen).toBe(true)
    expect(useUiStore.getState().sidebarOpen).toBe(false)
  })

  it('打开左栏自动收起检查器', () => {
    useUiStore.setState({ sidebarOpen: false, rightOpen: true })
    useUiStore.getState().toggleSidebar()
    expect(useUiStore.getState().sidebarOpen).toBe(true)
    expect(useUiStore.getState().rightOpen).toBe(false)
  })

  it('宽屏下两个面板可同时打开', () => {
    ;(window as unknown as { innerWidth: number }).innerWidth = 1400
    useUiStore.getState().openRight()
    expect(useUiStore.getState().sidebarOpen).toBe(true)
    expect(useUiStore.getState().rightOpen).toBe(true)
  })
})
