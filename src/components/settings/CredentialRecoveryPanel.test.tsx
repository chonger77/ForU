// P1.1-D：凭据恢复面板的可验证行为测试。
//
// 测试环境没有 jsdom / testing-library，因此用服务端静态渲染验证「首次渲染不读取
// 明文、不触发写操作」，并把状态文案/恢复判定抽成纯函数直接断言。这样既能覆盖
// 面板的关键安全约束，又不引入真实凭据、真实对话框或新的测试依赖。

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'

const mocks = vi.hoisted(() => ({
  secretStatus: vi.fn(),
  secretMigrationStatus: vi.fn(),
  secretMigrationList: vi.fn(),
  secretMigrationMarkRecovered: vi.fn(),
  secretMigrationReconcile: vi.fn(),
  secretIntegrityCheck: vi.fn(),
  secretIntegrityRepair: vi.fn(),
  secretRecoveryList: vi.fn(),
  secretRecoveryExport: vi.fn(),
  secretRecoveryImport: vi.fn(),
  secretGet: vi.fn(),
  toast: vi.fn(),
  saveDialog: vi.fn(),
  openDialog: vi.fn(),
}))

vi.mock('../../lib/configClient', () => ({
  configClient: {
    secretStatus: mocks.secretStatus,
    secretMigrationStatus: mocks.secretMigrationStatus,
    secretMigrationList: mocks.secretMigrationList,
    secretMigrationMarkRecovered: mocks.secretMigrationMarkRecovered,
    secretMigrationReconcile: mocks.secretMigrationReconcile,
    secretIntegrityCheck: mocks.secretIntegrityCheck,
    secretIntegrityRepair: mocks.secretIntegrityRepair,
    secretRecoveryList: mocks.secretRecoveryList,
    secretRecoveryExport: mocks.secretRecoveryExport,
    secretRecoveryImport: mocks.secretRecoveryImport,
    secretGet: mocks.secretGet,
  },
}))

vi.mock('../../stores/ui', () => ({
  useUiStore: (selector: (state: { toast: typeof mocks.toast }) => unknown) =>
    selector({ toast: mocks.toast }),
}))

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: mocks.openDialog,
  save: mocks.saveDialog,
}))

import {
  CredentialRecoveryPanel,
  credentialMigrationLabel,
  credentialStatusLabel,
  needsCredentialRecovery,
  shouldAbortCredentialOperation,
} from './CredentialRecoveryPanel'
import type { SecretStatus } from '../../lib/configClient'

beforeEach(() => {
  for (const fn of Object.values(mocks)) fn.mockReset()
})

describe('CredentialRecoveryPanel 纯逻辑', () => {
  it('每种凭据状态都有明确文案与色调', () => {
    const statuses: SecretStatus[] = [
      'configured',
      'not_configured',
      'missing_credential',
      'corrupted',
      'backend_unavailable',
    ]
    for (const status of statuses) {
      const info = credentialStatusLabel(status)
      expect(info.text.length, `${status} 缺少文案`).toBeGreaterThan(0)
      expect(['success', 'neutral', 'warning', 'danger']).toContain(info.tone)
    }
    expect(credentialStatusLabel('configured').text).toBe('已配置')
    expect(credentialStatusLabel('missing_credential').tone).toBe('danger')
  })

  it('只有丢失或损坏才要求用户重新配置，绝不自动恢复', () => {
    expect(needsCredentialRecovery(null)).toBe(false)
    expect(needsCredentialRecovery('configured')).toBe(false)
    expect(needsCredentialRecovery('not_configured')).toBe(false)
    expect(needsCredentialRecovery('backend_unavailable')).toBe(false)
    expect(needsCredentialRecovery('missing_credential')).toBe(true)
    expect(needsCredentialRecovery('corrupted')).toBe(true)
  })

  it('迁移状态未知时原样展示，不吞掉状态值', () => {
    expect(credentialMigrationLabel('recovery_required')).toBe('需恢复')
    expect(credentialMigrationLabel('completed')).toBe('已完成')
    expect(credentialMigrationLabel('future_state')).toBe('future_state')
  })

  it('拒绝授权/凭据服务不可用时立即中止后续条目检测', () => {
    expect(shouldAbortCredentialOperation('backend_unavailable')).toBe(true)
    expect(shouldAbortCredentialOperation('configured')).toBe(false)
    expect(shouldAbortCredentialOperation(null)).toBe(false)
  })
})

describe('CredentialRecoveryPanel 首次渲染', () => {
  it('只呈现状态与操作入口，不读取明文、不触发任何写操作', () => {
    const html = renderToStaticMarkup(<CredentialRecoveryPanel />)

    expect(html).toContain('凭据状态')
    expect(html).toContain('一致性诊断')
    expect(html).toContain('加密恢复包')
    expect(html).toContain('aria-label="恢复包密码"')
    expect(html).toContain('type="password"')
    expect(html).toContain('创建恢复包')
    expect(html).toContain('从恢复包恢复')

    // 首次渲染不得读取明文，也不得调用任何会修改凭据/状态的 IPC。
    expect(html).toContain('检测凭据状态')
    expect(mocks.secretGet).not.toHaveBeenCalled()
    expect(mocks.secretStatus).not.toHaveBeenCalled()
    expect(mocks.secretMigrationStatus).not.toHaveBeenCalled()
    expect(mocks.secretMigrationList).not.toHaveBeenCalled()
    expect(mocks.secretMigrationMarkRecovered).not.toHaveBeenCalled()
    expect(mocks.secretMigrationReconcile).not.toHaveBeenCalled()
    expect(mocks.secretIntegrityCheck).not.toHaveBeenCalled()
    expect(mocks.secretIntegrityRepair).not.toHaveBeenCalled()
    expect(mocks.secretRecoveryList).not.toHaveBeenCalled()
    expect(mocks.secretRecoveryExport).not.toHaveBeenCalled()
    expect(mocks.secretRecoveryImport).not.toHaveBeenCalled()
    expect(mocks.saveDialog).not.toHaveBeenCalled()
    expect(mocks.openDialog).not.toHaveBeenCalled()

    // 重复渲染（模拟设置页切换标签/重新挂载）同样不得自动发起请求。
    renderToStaticMarkup(<CredentialRecoveryPanel />)
    expect(mocks.secretStatus).not.toHaveBeenCalled()
    expect(mocks.secretIntegrityCheck).not.toHaveBeenCalled()
    expect(mocks.secretRecoveryList).not.toHaveBeenCalled()

    // 静态标记里不应出现任何凭据样例值。
    expect(html).not.toMatch(/sk-[A-Za-z0-9]{8,}/)
  })
})
