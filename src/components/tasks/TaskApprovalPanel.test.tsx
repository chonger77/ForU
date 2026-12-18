// P3.2 B3：任务审批面板的纯逻辑与静态渲染测试（无 jsdom，沿用 SSR 静态渲染）。
// 覆盖：状态/权限/决策标签、终态判定、合并去重、待处理/历史拆分、加载/空/错误态、
//       待审批操作按钮、终态只读展示、处理中禁用（防重复点击）。

import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import type { ApprovalRecord } from '../../lib/types'
import {
  approvalClock,
  approvalDecisionLabel,
  approvalIsTerminal,
  approvalPreview,
  approvalScopeLabel,
  approvalStatusClass,
  approvalStatusLabel,
  approvalTarget,
  approvalToolLabel,
  countPending,
  mergeApprovalItems,
  splitApprovals,
} from '../../lib/taskApproval'
import { TaskApprovalPanelView } from './TaskApprovalPanel'

function record(overrides: Partial<ApprovalRecord> = {}): ApprovalRecord {
  return {
    approvalId: 'a1',
    sessionId: 'task-1',
    turnId: 'turn-1',
    toolName: 'write_file',
    requestPayload: {
      id: 'a1',
      category: 'write',
      tool: 'write_file',
      path: 'src/main.rs',
      command: '',
      preview: 'hello\nworld',
      args: { path: 'src/main.rs' },
      meta: { displayName: '写入文件' } as never,
    },
    permissionScope: 'write',
    status: 'pending',
    decision: null,
    decisionReason: null,
    requestedAt: new Date('2026-01-02T03:04:05').getTime(),
    decidedAt: null,
    expiresAt: new Date('2026-01-02T03:04:35').getTime(),
    ...overrides,
  }
}

function render(props: Partial<React.ComponentProps<typeof TaskApprovalPanelView>> = {}) {
  return renderToStaticMarkup(
    <TaskApprovalPanelView
      items={[]}
      loading={false}
      error={null}
      hasMore={false}
      loadingOlder={false}
      decidingId={null}
      decisionError={null}
      onDecide={() => {}}
      onLoadOlder={() => {}}
      onRetry={() => {}}
      {...props}
    />,
  )
}

describe('审批状态与标签', () => {
  it('每种状态都有中文标签与独立配色类', () => {
    expect(approvalStatusLabel('pending')).toBe('待审批')
    expect(approvalStatusLabel('approved')).toBe('已批准')
    expect(approvalStatusLabel('rejected')).toBe('已拒绝')
    expect(approvalStatusLabel('cancelled')).toBe('已取消')
    expect(approvalStatusLabel('expired')).toBe('已过期')
    expect(approvalStatusLabel('weird')).toBe('未知状态')
    const classes = ['pending', 'approved', 'rejected', 'cancelled', 'expired'].map(
      approvalStatusClass,
    )
    expect(new Set(classes).size).toBe(5)
  })

  it('仅 pending 非终态', () => {
    expect(approvalIsTerminal('pending')).toBe(false)
    for (const s of ['approved', 'rejected', 'cancelled', 'expired']) {
      expect(approvalIsTerminal(s)).toBe(true)
    }
  })

  it('权限域/决策/工具名/目标/预览均来自真实载荷', () => {
    expect(approvalScopeLabel('run')).toBe('命令执行')
    expect(approvalScopeLabel('write')).toBe('写入 / 改动')
    expect(approvalDecisionLabel('allow_session')).toBe('本会话允许')
    expect(approvalDecisionLabel('restart')).toBe('进程重启失效')
    expect(approvalDecisionLabel(null)).toBe('—')
    const r = record()
    expect(approvalToolLabel(r)).toBe('写入文件')
    expect(approvalTarget(r)).toBe('src/main.rs')
    expect(approvalPreview(r)).toContain('hello')
    expect(approvalPreview(record({ requestPayload: { ...r.requestPayload, preview: 'x'.repeat(1300) } })).length).toBeLessThanOrEqual(1201)
    // 命令审批：目标是命令本身。
    expect(
      approvalTarget(
        record({
          requestPayload: { ...r.requestPayload, args: { command: 'npm run build' } },
        }),
      ),
    ).toBe('npm run build')
    // 无 meta 时回退真实工具名。
    expect(approvalToolLabel(record({ requestPayload: { ...r.requestPayload, meta: null } }))).toBe('write_file')
  })

  it('时间格式化为 HH:MM:SS', () => {
    expect(approvalClock(record().requestedAt)).toBe('03:04:05')
    expect(approvalClock(0)).toBe('--:--:--')
  })
})

describe('审批列表合并与拆分', () => {
  it('按 approvalId 去重并按时间正序', () => {
    const a = record({ approvalId: 'a2', requestedAt: 200 })
    const b = record({ approvalId: 'a1', requestedAt: 100 })
    const merged = mergeApprovalItems([a], [b, a])
    expect(merged.map((x) => x.approvalId)).toEqual(['a1', 'a2'])
  })

  it('拆分待审批与历史，历史按决策时间倒序', () => {
    const pending = record({ approvalId: 'p1', status: 'pending' })
    const older = record({ approvalId: 'h1', status: 'approved', decidedAt: 100 })
    const newer = record({ approvalId: 'h2', status: 'rejected', decidedAt: 200 })
    const { pending: p, history } = splitApprovals([older, pending, newer])
    expect(p.map((x) => x.approvalId)).toEqual(['p1'])
    expect(history.map((x) => x.approvalId)).toEqual(['h2', 'h1'])
    expect(countPending([pending, older, newer])).toBe(1)
  })
})

describe('审批面板静态渲染', () => {
  it('加载态显示加载提示', () => {
    expect(render({ loading: true })).toContain('加载中')
  })

  it('空态显示无审批记录', () => {
    expect(render()).toContain('还没有审批记录')
  })

  it('错误态显示错误与重试按钮', () => {
    const html = render({ error: 'DB 不可用' })
    expect(html).toContain('DB 不可用')
    expect(html).toContain('重试')
  })

  it('待审批展示工具名/权限/目标/预览与三个操作按钮', () => {
    const html = render({ items: [record()] })
    expect(html).toContain('写入文件')
    expect(html).toContain('待审批')
    expect(html).toContain('写入 / 改动')
    expect(html).toContain('src/main.rs')
    expect(html).toContain('批准本次')
    expect(html).toContain('本会话允许')
    expect(html).toContain('拒绝')
  })

  it('处理中隐藏按钮并显示加载态，防止重复点击', () => {
    const html = render({ items: [record()], decidingId: 'a1' })
    expect(html).toContain('处理中')
    expect(html).not.toContain('批准本次')
  })

  it('终态只读展示决策与状态，不显示操作按钮', () => {
    const html = render({
      items: [record({ status: 'rejected', decision: 'deny', decisionReason: '请先说明' })],
    })
    expect(html).toContain('历史记录')
    expect(html).toContain('已拒绝')
    expect(html).toContain('拒绝')
    expect(html).toContain('请先说明')
    expect(html).not.toContain('批准本次')
  })

  it('过期/取消/失败状态都能展示', () => {
    for (const [status, label] of [
      ['expired', '已过期'],
      ['cancelled', '已取消'],
      ['approved', '已批准'],
    ] as const) {
      const html = render({ items: [record({ status, decision: null })] })
      expect(html).toContain(label)
    }
  })

  it('决策错误单独提示', () => {
    expect(render({ decisionError: '审批已过期' })).toContain('审批已过期')
  })
})
