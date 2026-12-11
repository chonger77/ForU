import type { MirrorCatalog, MirrorConfig } from './types'

const DEFAULT_GITHUB_PREFIX = 'https://gh-proxy.com'

/** 从当前镜像配置解析 GitHub 网关前缀；未知预设回退到推荐网关。 */
export function resolveGithubPrefix(
  config: MirrorConfig | null | undefined,
  catalog: MirrorCatalog | null | undefined,
): string {
  if (!config) return DEFAULT_GITHUB_PREFIX
  if (config.github === 'custom') return config.custom.github?.trim() || DEFAULT_GITHUB_PREFIX
  // presets 可能整体缺失（老数据 / 读取失败降级）：只保护 catalog 不够，
  // 必须连 presets 一起保护，否则这里抛错会冒泡成全局错误 toast 打扰用户。
  const preset = catalog?.presets?.find((item) => item.category === 'github' && item.id === config.github)
  return preset?.values.GIT_GITHUB_PROXY || DEFAULT_GITHUB_PREFIX
}

/**
 * 把任意 GitHub 链接（或 user/repo 简写）转换成加速网关链接。
 * 只接受 GitHub 系域名，避免用户误把其它站点拼到代理前缀上。
 * 返回 null 表示不是合法的 GitHub 地址。
 */
export function accelerateGithubUrl(raw: string, prefix: string): string | null {
  const input = raw.trim()
  if (!input) return null
  let url = input
  // user/repo 简写
  if (/^[\w.-]+\/[\w.-]+$/.test(url)) url = `https://github.com/${url}`
  if (!/^https?:\/\//i.test(url)) url = `https://${url}`
  let parsed: URL
  try { parsed = new URL(url) } catch { return null }
  const base = prefix.replace(/\/+$/, '')
  // 已经是加速链接，不重复加前缀（必须先于域名校验，否则外层网关域名会被拒绝）。
  if (url.startsWith(`${base}/`)) return url
  const host = parsed.hostname.toLowerCase()
  const github = host === 'github.com' || host === 'gist.github.com' || host.endsWith('.github.com')
    || host === 'raw.githubusercontent.com' || host === 'gist.githubusercontent.com'
    || host === 'githubusercontent.com'
  if (!github) return null
  // 公共网关普遍不代理 GitHub / Gist 首页（返回 404），保留原链接直连更可靠。
  const isHome = (host === 'github.com' || host === 'gist.github.com')
    && parsed.pathname.replace(/\/+$/, '') === ''
  if (isHome) return null
  return `${base}/${url}`
}
