// P3.1-B：审批卡结构准备的可验证行为测试。
//
// 环境没有 jsdom / testing-library，沿用 CredentialRecoveryPanel.test.tsx 的做法：
// 用服务端静态渲染断言「展示字段来自后端真实载荷」，并把影响范围提取抽成纯函数直接断言。
// 本测试不引入任何工具名映射、不新增字段，全部输入都是后端已有的真实字段形状。

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import type { AgentApprovalRequest } from '../../lib/types'

const mocks = vi.hoisted(() => ({
  request: null as AgentApprovalRequest | null,
  respond: vi.fn(),
}))

vi.mock('../../stores/chat', () => ({
  useChatStore: (selector: (state: { pendingApproval: typeof mocks.request; respondApproval: typeof mocks.respond }) => unknown) =>
    selector({ pendingApproval: mocks.request, respondApproval: mocks.respond }),
}))

import { affectedTargets, categoryLabel } from '../../lib/approvalPrompt'
import { ApprovalPrompt } from './ApprovalPrompt'

function baseRequest(overrides: Partial<AgentApprovalRequest> = {}): AgentApprovalRequest {
  return {
    id: 'req-1',
    category: 'write',
    tool: 'write_file',
    path: 'src/main.ts',
    command: '',
    preview: '',
    args: { path: 'src/main.ts', content: 'hello\nworld' },
    ...overrides,
  }
}

beforeEach(() => {
  mocks.request = null
  mocks.respond.mockReset()
})

describe('categoryLabel', () => {
  it('只映射后端已有的两个 category 值', () => {
    expect(categoryLabel('write')).toBe('写入 / 改动')
    expect(categoryLabel('run')).toBe('命令执行')
  })
})

describe('affectedTargets', () => {
  it('从真实 path 参数提取单一目标', () => {
    expect(affectedTargets(baseRequest())).toEqual(['src/main.ts'])
  })

  it('从真实 from/to 参数提取移动目标', () => {
    expect(affectedTargets(baseRequest({
      tool: 'move_file',
      path: '',
      args: { from: 'a.ts', to: 'b.ts' },
    }))).toEqual(['a.ts → b.ts'])
  })

  it('从真实 name 参数提取工作树目标', () => {
    expect(affectedTargets(baseRequest({
      tool: 'worktree_create',
      path: '',
      args: { name: 'feature-x', base: 'HEAD' },
    }))).toEqual(['feature-x'])
  })

  it('从真实 patches 参数提取多文件目标且不重复', () => {
    expect(affectedTargets(baseRequest({
      tool: 'apply_patch',
      path: '',
      args: {
        patches: [
          { path: 'a.ts', content: 'x' },
          { path: 'b.ts' },
          { path: 'a.ts' },
        ],
      },
    }))).toEqual(['a.ts', 'b.ts'])
  })

  it('无目标参数时返回空数组，不补造目标', () => {
    expect(affectedTargets(baseRequest({ tool: 'memory_write', path: '', args: {} }))).toEqual([])
  })
})

describe('ApprovalPrompt 静态渲染', () => {
  it('未命中展示名的工具回退为后端真实工具名，不再误标为「修改文件」', () => {
    mocks.request = baseRequest({
      tool: 'delete_file',
      preview: '将删除工作区文件：src/old.ts（删除前自动备份，可一键撤销）',
      args: { path: 'src/old.ts' },
    })
    const html = renderToStaticMarkup(<ApprovalPrompt />)
    expect(html).toContain('delete_file')
    expect(html).toContain('操作类别')
    expect(html).toContain('实际调用')
    expect(html).not.toContain('>修改文件<')
    // 后端写好的中文说明按原文展示，不塞进绿色 diff 行冒充新增内容
    expect(html).toContain('将删除工作区文件')
    expect(html).not.toContain('approval-card__diff')
  })

  it('命令类请求把真实命令原文展示在命令内容区', () => {
    mocks.request = baseRequest({
      category: 'run',
      tool: 'run_command',
      path: '',
      command: 'npm test',
      preview: 'npm test',
      args: { command: 'npm test' },
    })
    const html = renderToStaticMarkup(<ApprovalPrompt />)
    expect(html).toContain('命令内容')
    expect(html).toContain('npm test')
    expect(html).toContain('命令执行')
    expect(html).not.toContain('approval-card__diff')
  })

  it('无请求时不渲染审批卡', () => {
    expect(renderToStaticMarkup(<ApprovalPrompt />)).toBe('')
  })

  it('后端附带 meta 时显示 displayName 与操作性质，同时保留真实工具名', () => {
    mocks.request = baseRequest({
      tool: 'delete_file',
      path: 'src/old.ts',
      preview: '将删除文件 src/old.ts',
      args: { path: 'src/old.ts' },
      meta: {
        name: 'delete_file',
        displayName: '删除文件',
        category: 'write',
        mutates: true,
        requiresApproval: true,
        inActivity: true,
      },
    })
    const html = renderToStaticMarkup(<ApprovalPrompt />)
    expect(html).toContain('删除文件')
    expect(html).toContain('操作类别')
    expect(html).toContain('写入')
    expect(html).toContain('操作性质')
    expect(html).toContain('会修改数据')
    expect(html).toContain('工具默认需要确认')
    // requiresApproval 只是工具默认配置，不能表述成本次授权状态
    expect(html).not.toContain('已授权')
    expect(html).toContain('delete_file')
    expect(html).toContain('src/old.ts')
  })

  it('meta 标注只读工具时明确显示不修改数据', () => {
    mocks.request = baseRequest({
      tool: 'custom_write_like',
      category: 'write',
      meta: {
        name: 'custom_write_like',
        displayName: '自定义工具',
        category: 'read',
        mutates: false,
        requiresApproval: false,
        inActivity: true,
      },
    })
    const html = renderToStaticMarkup(<ApprovalPrompt />)
    expect(html).toContain('不修改数据')
    expect(html).toContain('工具默认无需确认')
    expect(html).toContain('读取')
  })

  it('三个审批按钮与原有响应入口保持一致，渲染不触发审批', () => {
    mocks.request = baseRequest()
    const html = renderToStaticMarkup(<ApprovalPrompt />)
    expect(html).toContain('拒绝')
    expect(html).toContain('本会话允许 20 次')
    expect(html).toContain('仅本次允许')
    expect(mocks.respond).not.toHaveBeenCalled()
  })
})
