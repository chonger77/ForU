import { describe, expect, it } from 'vitest'
import { isCustomRuntimeVersion, isRuntimeOutdated } from './runtimeVersion'
import type { RuntimeInfo } from './types'

function info(version: string, latest: string): RuntimeInfo {
  return {
    id: 'mlx',
    name: 'MLX',
    kind: 'python',
    installed: true,
    version,
    latest,
    path: '',
    sizeBytes: 0,
    note: '',
    canInstall: true,
    installMethod: '',
  }
}

describe('isCustomRuntimeVersion', () => {
  it('recognizes PEP440 dev / local builds from a Git branch', () => {
    expect(isCustomRuntimeVersion('0.1.dev1007+tga39ade673')).toBe(true)
    expect(isCustomRuntimeVersion('0.32.2+git')).toBe(true)
  })

  it('leaves PyPI stable versions and llama.cpp nightlies alone', () => {
    expect(isCustomRuntimeVersion('0.32.2')).toBe(false)
    expect(isCustomRuntimeVersion('v0.9.5')).toBe(false)
    expect(isCustomRuntimeVersion('b12728 (1.0.0-dev)')).toBe(false)
  })
})

describe('isRuntimeOutdated', () => {
  it('does not nag about a Git dev build when PyPI has a stable release', () => {
    // 回归：0.1.dev1007+... 是含新架构支持的分支，不是比 0.32.2 旧的发布版。
    expect(isRuntimeOutdated(info('0.1.dev1007+tga39ade673', '0.32.2'))).toBe(false)
  })

  it('compares numeric segments, not strings', () => {
    expect(isRuntimeOutdated(info('0.9.5', '0.32.2'))).toBe(true)
    expect(isRuntimeOutdated(info('0.32.2', '0.32.2'))).toBe(false)
    expect(isRuntimeOutdated(info('0.32.3', '0.32.2'))).toBe(false)
    expect(isRuntimeOutdated(info('v0.9.5', '0.10.0'))).toBe(true)
  })

  it('compares llama.cpp nightly build numbers, not dotted semver', () => {
    // 回归：b12728 被误判为「最新」，用户以为已升级，实际还在跑内置旧引擎。
    expect(isRuntimeOutdated(info('b12728 (1.0.0-dev)', 'b13358'))).toBe(true)
    expect(isRuntimeOutdated(info('b13358', 'b13358'))).toBe(false)
    expect(isRuntimeOutdated(info('b12969', 'b12973'))).toBe(true)
    expect(isRuntimeOutdated(info('b13358', 'v1.1.1'))).toBe(false)
  })

  it('stays quiet when no online version is known or runtime is missing', () => {
    expect(isRuntimeOutdated(info('0.32.2', ''))).toBe(false)
    expect(isRuntimeOutdated({ ...info('0.32.2', '0.33.0'), installed: false })).toBe(false)
    expect(isRuntimeOutdated(info('版本未知（未能读取二进制版本）', 'b13358'))).toBe(false)
  })
})
