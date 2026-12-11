import { describe, expect, it } from 'vitest'
import { accelerateGithubUrl, resolveGithubPrefix } from './githubUrl'
import type { MirrorCatalog, MirrorConfig } from './types'

const PREFIX = 'https://gh-proxy.com'

describe('accelerateGithubUrl', () => {
  it('转换完整 GitHub 仓库链接', () => {
    expect(accelerateGithubUrl('https://github.com/octocat/Hello-World', PREFIX))
      .toBe('https://gh-proxy.com/https://github.com/octocat/Hello-World')
  })

  it('支持 user/repo 简写', () => {
    expect(accelerateGithubUrl('octocat/Hello-World', PREFIX))
      .toBe('https://gh-proxy.com/https://github.com/octocat/Hello-World')
  })

  it('支持裸域名、raw 与 gist 链接', () => {
    expect(accelerateGithubUrl('github.com/octocat/Hello-World', PREFIX))
      .toBe('https://gh-proxy.com/https://github.com/octocat/Hello-World')
    expect(accelerateGithubUrl('https://raw.githubusercontent.com/octocat/Hello-World/master/README', PREFIX))
      .toBe('https://gh-proxy.com/https://raw.githubusercontent.com/octocat/Hello-World/master/README')
    expect(accelerateGithubUrl('https://gist.github.com/octocat/abc123', PREFIX))
      .toBe('https://gh-proxy.com/https://gist.github.com/octocat/abc123')
  })

  it('带斜杠的前缀不会产生双斜杠', () => {
    expect(accelerateGithubUrl('https://github.com/octocat', 'https://gh-proxy.com/'))
      .toBe('https://gh-proxy.com/https://github.com/octocat')
  })

  it('已是加速链接时不重复加前缀', () => {
    const once = accelerateGithubUrl('https://github.com/octocat', PREFIX)!
    expect(accelerateGithubUrl(once, PREFIX)).toBe(once)
  })

  it('拒绝非 GitHub 域名与空输入', () => {
    expect(accelerateGithubUrl('https://evil.example.com/payload', PREFIX)).toBeNull()
    expect(accelerateGithubUrl('', PREFIX)).toBeNull()
    expect(accelerateGithubUrl('not a url', PREFIX)).toBeNull()
  })

  it('不加速 GitHub 首页（网关会返回 404）', () => {
    expect(accelerateGithubUrl('https://github.com', PREFIX)).toBeNull()
    expect(accelerateGithubUrl('https://github.com/', PREFIX)).toBeNull()
    expect(accelerateGithubUrl('https://gist.github.com', PREFIX)).toBeNull()
  })
})

describe('resolveGithubPrefix', () => {
  const catalog = {
    presets: [
      { category: 'github', id: 'fast', values: { GIT_GITHUB_PROXY: 'https://fast.example' } },
    ],
  } as unknown as MirrorCatalog

  it('按预设与自定义地址解析网关', () => {
    const config = { github: 'fast', custom: {} } as MirrorConfig
    expect(resolveGithubPrefix(config, catalog)).toBe('https://fast.example')
    config.github = 'custom'
    config.custom.github = 'https://mine.example/'
    expect(resolveGithubPrefix(config, catalog)).toBe('https://mine.example/')
  })

  it('未知预设回退到推荐网关', () => {
    expect(resolveGithubPrefix({ github: 'missing', custom: {} } as MirrorConfig, catalog))
      .toBe('https://gh-proxy.com')
    expect(resolveGithubPrefix(null, null)).toBe('https://gh-proxy.com')
  })

  it('catalog 缺 presets 字段时不抛错（回归：曾冒泡成全局错误 toast）', () => {
    const config = { github: 'fast', custom: {} } as MirrorConfig
    // 后端降级返回的 catalog 可能整体缺 presets；旧实现 catalog?.presets.find 会抛 TypeError
    expect(() => resolveGithubPrefix(config, {} as unknown as MirrorCatalog)).not.toThrow()
    expect(resolveGithubPrefix(config, {} as unknown as MirrorCatalog)).toBe('https://gh-proxy.com')
    expect(resolveGithubPrefix(config, { presets: undefined } as unknown as MirrorCatalog))
      .toBe('https://gh-proxy.com')
    expect(resolveGithubPrefix(config, null)).toBe('https://gh-proxy.com')
  })
})
