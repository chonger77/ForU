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
  }
}

describe('isCustomRuntimeVersion', () => {
  it('recognizes PEP440 dev / local builds from a Git branch', () => {
    expect(isCustomRuntimeVersion('0.1.dev1007+tga39ade673')).toBe(true)
    expect(isCustomRuntimeVersion('0.32.2+git')).toBe(true)
  })

  it('leaves PyPI stable versions alone', () => {
    expect(isCustomRuntimeVersion('0.32.2')).toBe(false)
    expect(isCustomRuntimeVersion('v0.9.5')).toBe(false)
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

  it('stays quiet when no online version is known or runtime is missing', () => {
    expect(isRuntimeOutdated(info('0.32.2', ''))).toBe(false)
    expect(isRuntimeOutdated({ ...info('0.32.2', '0.33.0'), installed: false })).toBe(false)
  })
})
