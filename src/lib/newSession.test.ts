import { beforeEach, describe, expect, it, vi } from 'vitest'

const openDialog = vi.fn()
const chatState = {
  createSession: vi.fn(),
  loadSessionConfig: vi.fn(),
  setPendingFolderTag: vi.fn(),
  tagSessionFolder: vi.fn(),
  setWorkspacePath: vi.fn(),
  sessionConfig: null as { workspacePath?: string } | null,
  currentId: null as string | null,
}
const uiState = { toast: vi.fn(), focusComposer: vi.fn() }

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: (...args: unknown[]) => openDialog(...args) }))
vi.mock('../stores/chat', () => ({ useChatStore: { getState: () => chatState } }))
vi.mock('../stores/ui', () => ({ useUiStore: { getState: () => uiState } }))

import { createNewSession } from './newSession'

function reset() {
  openDialog.mockReset()
  chatState.createSession.mockReset().mockResolvedValue('s1')
  chatState.loadSessionConfig.mockReset().mockResolvedValue(undefined)
  chatState.setPendingFolderTag.mockReset()
  chatState.tagSessionFolder.mockReset()
  chatState.setWorkspacePath.mockReset().mockResolvedValue(undefined)
  chatState.sessionConfig = null
  chatState.currentId = 's1'
  uiState.toast.mockReset()
  uiState.focusComposer.mockReset()
}

describe('新建会话：零系统弹窗', () => {
  beforeEach(reset)

  it('主「新对话」直接建普通对话，显式清空待归组标签且不弹目录框', async () => {
    expect(await createNewSession()).toBe('s1')
    expect(chatState.createSession).toHaveBeenCalledWith({ pendingFolderTag: null })
    expect(openDialog).not.toHaveBeenCalled()
    expect(chatState.setWorkspacePath).not.toHaveBeenCalled()
    expect(uiState.focusComposer).toHaveBeenCalled()
    expect(uiState.toast).not.toHaveBeenCalled()
  })

  it('分组内「+」：通过 createSession 选项写入分组标签，不弹目录框', async () => {
    expect(await createNewSession({ groupName: '研发组' })).toBe('s1')
    expect(chatState.createSession).toHaveBeenCalledWith({ pendingFolderTag: '研发组' })
    expect(openDialog).not.toHaveBeenCalled()
  })

  it('建会话失败时不聚焦输入框', async () => {
    chatState.createSession.mockResolvedValue(null)
    expect(await createNewSession()).toBeNull()
    expect(uiState.focusComposer).not.toHaveBeenCalled()
  })

  it('连点「新对话」不会叠出多个系统弹窗', async () => {
    const [first, second] = await Promise.all([createNewSession(), createNewSession()])
    expect(first).toBe('s1')
    expect(second).toBe('s1')
    expect(openDialog).not.toHaveBeenCalled()
  })
})
