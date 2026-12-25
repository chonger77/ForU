// 分组条 = 自动归类 + 工作区目录入口。
// 环境没有 jsdom / testing-library，沿用仓库既有做法：服务端静态渲染断言结构。

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import type { SessionConfig } from '../../lib/types'

const mocks = vi.hoisted(() => ({
  sessionConfig: null as SessionConfig | null,
  folderTags: {} as Record<string, string>,
  workspaceUsedSessions: {} as Record<string, boolean>,
  currentId: 's1' as string | null,
  pendingFolderTag: null as string | null,
  messages: [] as unknown[],
  setWorkspacePath: vi.fn(),
  updateSessionConfig: vi.fn(),
  toast: vi.fn(),
  openDialog: vi.fn(),
}))

vi.mock('../../stores/chat', () => ({
  useChatStore: Object.assign(
    (selector: (state: typeof mocks) => unknown) =>
      selector({
        sessionConfig: mocks.sessionConfig,
        folderTags: mocks.folderTags,
        workspaceUsedSessions: mocks.workspaceUsedSessions,
        currentId: mocks.currentId,
        pendingFolderTag: mocks.pendingFolderTag,
        messages: mocks.messages,
        setWorkspacePath: mocks.setWorkspacePath,
        updateSessionConfig: mocks.updateSessionConfig,
      } as unknown as typeof mocks),
    { getState: () => mocks },
  ),
}))

vi.mock('../../stores/ui', () => ({
  useUiStore: (selector: (state: typeof mocks) => unknown) =>
    selector({ toast: mocks.toast } as unknown as typeof mocks),
  pushEscHandler: () => () => undefined,
}))

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: (...args: unknown[]) => mocks.openDialog(...args),
}))

import {
  ComposerGroupMenu,
  ComposerGroupPicker,
  ComposerPermissionMenu,
  useComposerGroupPickerVisible,
} from './ComposerGroupPicker'

const local = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (key: string) => local.get(key) ?? null,
  setItem: (key: string, value: string) => { local.set(key, value) },
  removeItem: (key: string) => { local.delete(key) },
})

const RECENT_KEY = 'foru.recentWorkspaces.v1'
const GROUP_PATHS_KEY = 'foru.groupPaths.v1'

const baseConfig = {
  useGlobal: true,
  temperature: 0.7,
  topP: 0.95,
  maxTokens: 4096,
  numCtx: 0,
  behaviorMode: '',
  systemPrompt: '',
  reasoningEffort: '',
  modelId: null,
  workspacePath: '',
  agentMode: false,
  agentPermission: 'edit',
  agentAutoApprove: false,
} as SessionConfig

const noop = () => undefined

function renderPicker() {
  return renderToStaticMarkup(<ComposerGroupPicker />)
}

function VisibilityProbe() {
  return <span>{useComposerGroupPickerVisible() ? 'visible' : 'hidden'}</span>
}

function renderVisibility() {
  return renderToStaticMarkup(<VisibilityProbe />)
}

function renderMenu(active = false) {
  return renderToStaticMarkup(
    <ComposerGroupMenu
      active={active}
      busy={false}
      onPickRecent={noop}
      onPickLocalFolder={noop}
      onRemoveWorkspace={noop}
    />,
  )
}

beforeEach(() => {
  local.clear()
  mocks.sessionConfig = null
  mocks.folderTags = {}
  mocks.workspaceUsedSessions = {}
  mocks.currentId = 's1'
  mocks.pendingFolderTag = null
  mocks.messages = []
  mocks.setWorkspacePath.mockReset()
  mocks.toast.mockReset()
  mocks.openDialog.mockReset()
})

describe('托盘上行显隐', () => {
  it('新对话显示分组条', () => {
    expect(renderVisibility()).toContain('visible')
    expect(renderPicker()).toContain('选择分组')
  })

  it('未分组发送第一条消息后隐藏，不再残留分组条', () => {
    mocks.messages = [{ id: 'm1' }, { id: 'm2' }]
    expect(renderVisibility()).toContain('hidden')
  })

  it('已归组或 Agent 会话即使有消息也保留分组条', () => {
    mocks.messages = [{ id: 'm1' }, { id: 'm2' }]
    mocks.folderTags = { s1: 'flower-shop' }
    expect(renderVisibility()).toContain('visible')
    expect(renderPicker()).toContain('flower-shop')
  })

  it('分组「+」尚未发送时通过 pendingFolderTag 保持分组条可见', () => {
    mocks.pendingFolderTag = 'flower-shop'
    expect(renderVisibility()).toContain('visible')
    expect(renderPicker()).toContain('flower-shop')
  })

  it('移除工作区回到普通对话后仍保留选择入口，可重新挂载工作区', () => {
    mocks.messages = [{ id: 'm1' }, { id: 'm2' }]
    mocks.workspaceUsedSessions = { s1: true }
    mocks.sessionConfig = { ...baseConfig, workspacePath: '', agentMode: false }
    expect(mocks.folderTags).toEqual({})
    expect(renderVisibility()).toContain('visible')
    expect(renderPicker()).toContain('选择分组')
    expect(renderPicker()).not.toContain('composer-picker--perm')
  })
})

describe('ComposerGroupPicker 单枚芯片', () => {
  it('只有一枚分组芯片，移除「此计算机」「本地」与齿轮入口', () => {
    const html = renderPicker()
    expect(html).toContain('composer-picker')
    expect(html).toContain('选择分组')
    // 文件夹图标 16px、下拉箭头 14px（与 13px 文字匹配，不挤也不过头）
    expect(html).toMatch(/<svg[^>]*width="16"/)
    expect(html).toMatch(/<svg[^>]*width="14"/)
    expect(html).not.toContain('composer-deck-chip')
    expect(html).not.toContain('composer-deck-row__gear')
    expect(html).not.toContain('此计算机')
    expect(html).not.toContain('本地')
    expect(html).not.toContain('打开工作区设置')
  })

  it('Agent 态原地显示分组名，并补上本地权限入口', () => {
    mocks.folderTags = { s1: '花店分组' }
    mocks.sessionConfig = {
      ...baseConfig,
      workspacePath: '/Users/demo/MyProject',
      agentMode: true,
    }
    const html = renderPicker()
    expect(html).toContain('composer-picker--agent')
    expect(html).toContain('花店分组')
    expect(html).toContain('composer-picker--perm')
    expect(html).toContain('需确认')
    expect(html).not.toContain('打开工作区设置')
  })

  it('本地权限浮层提供请求审查 / 手动审批 / 完全访问三档并标出当前项', () => {
    const html = renderToStaticMarkup(
      <ComposerPermissionMenu mode="auto" onPick={noop} />,
    )
    expect(html).toContain('本地权限')
    expect(html).toContain('请求审查')
    expect(html).toContain('手动审批')
    expect(html).toContain('完全访问')
    expect(html).toContain('popover__item--active')
  })
})

describe('ComposerGroupMenu 自动归类', () => {
  it('不再提供手动归类、新建分组与移出分组', () => {
    mocks.folderTags = { s1: '研发组' }
    const html = renderMenu()
    expect(html).not.toContain('归类于已存在分组')
    expect(html).not.toContain('新建分组')
    expect(html).not.toContain('移出分组')
    expect(html).toContain('选择工作区目录')
    expect(html).toContain('选择本地文件夹…')
    expect(html).toContain('自动按目录归类并开启 Agent')
  })

  it('最近目录按绑定分组自动归类，不重复建组', () => {
    local.set(RECENT_KEY, JSON.stringify(['/Users/demo/flower-shop']))
    local.set(GROUP_PATHS_KEY, JSON.stringify({ 花店分组: '/Users/demo/flower-shop' }))
    const html = renderMenu()
    expect(html).toContain('花店分组')
    expect(html).toContain('自动归类')
    expect(html).not.toContain('仅归组')
  })

  it('Agent 态的「移除工作区」明确自动回到普通对话，且无手动分组入口', () => {
    const html = renderMenu(true)
    expect(html).toContain('移除工作区')
    expect(html).toContain('回到普通对话，可重新选择')
    expect(html).toContain('更换目录…')
    expect(html).not.toContain('移出分组（普通对话）')
    expect(html).not.toContain('归类于已存在分组')
  })

  it('普通对话不显示移除工作区', () => {
    expect(renderMenu(false)).not.toContain('移除工作区')
  })
})
