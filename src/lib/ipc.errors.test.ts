// P3.1-D：结构化错误码与凭据错误提示测试。
// 验证前端从 AppError.code 精确识别 permission_denied 等语义，
// 不再依赖解析 message 字符串，也不把用户拒绝授权误报为普通保存失败。

import { describe, expect, it, vi } from 'vitest'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }))

import { credentialErrorMessage, errorCode, errorMessage, friendlyErrorMessage } from './ipc'

describe('errorCode：可靠读取结构化 code', () => {
  it('从 AppError 对象读取 code', () => {
    expect(errorCode({ kind: 'secret', code: 'permission_denied', message: '凭据错误: permission_denied' }))
      .toBe('permission_denied')
  })

  it('字符串错误没有结构化 code', () => {
    expect(errorCode('凭据错误: permission_denied')).toBeUndefined()
  })

  it('无 code 字段或空串返回 undefined', () => {
    expect(errorCode({ message: 'x' })).toBeUndefined()
    expect(errorCode({ code: '' })).toBeUndefined()
    expect(errorCode(null)).toBeUndefined()
  })
})

describe('credentialErrorMessage：六类凭据错误精确提示', () => {
  it('permission_denied 明确提示“拒绝授权”，且不含“保存失败”', () => {
    const msg = credentialErrorMessage('permission_denied')
    expect(msg).toBeDefined()
    expect(msg).toContain('拒绝')
    expect(msg).toContain('钥匙串')
    expect(msg).not.toContain('保存设置失败')
  })

  it('consent_denied 与系统 permission_denied 区分', () => {
    expect(credentialErrorMessage('consent_denied')).not.toBe(
      credentialErrorMessage('permission_denied')
    )
    expect(credentialErrorMessage('consent_denied')).toContain('确认对话框')
  })

  it('其余语义码均有对应提示', () => {
    for (const code of [
      'missing_credential',
      'backend_unavailable',
      'corrupted',
      'invalid_reference',
      'storage_error',
      'not_found',
    ]) {
      expect(credentialErrorMessage(code), code).toBeDefined()
    }
  })

  it('未知码不误判为凭据错误', () => {
    expect(credentialErrorMessage('http_error')).toBeUndefined()
    expect(credentialErrorMessage(undefined)).toBeUndefined()
  })
})

describe('friendlyErrorMessage：凭据错误优先，其余回退通用 message', () => {
  it('permission_denied 展示专门提示而非通用保存失败', () => {
    const out = friendlyErrorMessage(
      { kind: 'secret', code: 'permission_denied', message: '凭据错误: permission_denied' },
      '保存设置失败：'
    )
    expect(out).toContain('拒绝')
    expect(out).not.toContain('保存设置失败')
    expect(out).not.toContain('凭据错误: permission_denied')
  })

  it('非凭据错误回退到通用 message 并保留前缀', () => {
    expect(friendlyErrorMessage({ code: 'config', message: '地址不合法' }, '保存设置失败：'))
      .toBe('保存设置失败：地址不合法')
    expect(friendlyErrorMessage({ message: '网络错误' }, '保存设置失败：'))
      .toBe('保存设置失败：网络错误')
  })

  it('errorMessage 仍能读取 message（既有用例不破坏）', () => {
    expect(errorMessage({ message: 'boom' })).toBe('boom')
    expect(errorMessage('plain')).toBe('plain')
  })
})
