// P1.1-D：configClient 的实际 IPC 命令名、参数与返回处理测试。
//
// 之前的测试只检查方法是否存在，无法发现「参数名写错」「命令名拼错」
// 「返回值被吞掉」这类缺陷。这里直接拦截 Tauri invoke，逐条断言真实调用。

import { beforeEach, describe, expect, it, vi } from 'vitest'

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))

import { configClient } from './configClient'

beforeEach(() => {
  invokeMock.mockReset()
})

describe('configClient IPC 参数与返回处理', () => {
  it('secretSet 传精确参数，且不携带任何前端授权布尔值', async () => {
    invokeMock.mockResolvedValueOnce(undefined)
    await configClient.secretSet('user', 'apiKey', 'sk-ipc-test')
    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith('secret_set', {
      scope: 'user',
      key: 'apiKey',
      value: 'sk-ipc-test',
    })
    const args = invokeMock.mock.calls[0][1] as Record<string, unknown>
    expect(Object.keys(args).sort()).toEqual(['key', 'scope', 'value'])
  })

  it('secretDelete 传精确参数', async () => {
    invokeMock.mockResolvedValueOnce(undefined)
    await configClient.secretDelete('provider', 'p1')
    expect(invokeMock).toHaveBeenCalledWith('secret_delete', {
      scope: 'provider',
      key: 'p1',
    })
  })

  it('secretMigrationMarkRecovered 传精确参数并透传布尔返回', async () => {
    invokeMock.mockResolvedValueOnce(true)
    const result = await configClient.secretMigrationMarkRecovered('user', 'cliApiKey')
    expect(result).toBe(true)
    expect(invokeMock).toHaveBeenCalledWith('secret_migration_mark_recovered', {
      scope: 'user',
      key: 'cliApiKey',
    })
  })

  it('secretIntegrityRepair 使用 issueIds 参数名并原样返回结果', async () => {
    const results = [
      { issueId: 'credential_without_reference:user/apiKey', repaired: true, message: '已补登记' },
    ]
    invokeMock.mockResolvedValueOnce(results)
    const got = await configClient.secretIntegrityRepair(['credential_without_reference:user/apiKey'])
    expect(got).toBe(results)
    expect(invokeMock).toHaveBeenCalledWith('secret_integrity_repair', {
      issueIds: ['credential_without_reference:user/apiKey'],
    })
  })

  it('恢复包导出/导入使用 password 与 path，并透传数量与逐条结果', async () => {
    invokeMock.mockResolvedValueOnce(2)
    const count = await configClient.secretRecoveryExport('password-123', '/tmp/foru-recovery.json')
    expect(count).toBe(2)
    expect(invokeMock).toHaveBeenCalledWith('secret_recovery_export', {
      password: 'password-123',
      path: '/tmp/foru-recovery.json',
    })

    const items = [{ secretRef: 'user/apiKey', restored: true, detail: '已恢复并校验' }]
    invokeMock.mockResolvedValueOnce(items)
    const got = await configClient.secretRecoveryImport('password-123', '/tmp/foru-recovery.json')
    expect(got).toBe(items)
    expect(invokeMock).toHaveBeenCalledWith('secret_recovery_import', {
      password: 'password-123',
      path: '/tmp/foru-recovery.json',
    })
  })

  it('apiKeyGenerate 无前端参数，并原样返回生成的新 Key', async () => {
    invokeMock.mockResolvedValueOnce('generated-key')
    const key = await configClient.apiKeyGenerate()
    expect(key).toBe('generated-key')
    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith('api_key_generate')
  })

  it('普通读取类接口不带写操作参数', async () => {
    invokeMock.mockResolvedValueOnce('configured')
    await configClient.secretStatus('user', 'apiKey')
    expect(invokeMock).toHaveBeenCalledWith('secret_status', { scope: 'user', key: 'apiKey' })

    invokeMock.mockResolvedValueOnce(null)
    await configClient.secretMigrationStatus('user', 'apiKey')
    expect(invokeMock).toHaveBeenCalledWith('secret_migration_status', {
      scope: 'user',
      key: 'apiKey',
    })
  })
})
