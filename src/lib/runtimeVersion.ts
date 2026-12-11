import type { RuntimeInfo } from './types'

/** 版本号里的数字段，用于顺序比较（"0.9" < "0.32" 这类不能按字符串比）。 */
function versionParts(value: string): number[] {
  const matched = value.match(/\d+(?:\.\d+)+/)
  return matched ? matched[0].split('.').map(Number) : []
}

/** Git / 开发版（如 0.1.dev1007+g<hash>）：与 PyPI 稳定版不是同一条发布线。 */
export function isCustomRuntimeVersion(value: string): boolean {
  return /\bdev\d*|[+]/.test(value)
}

/**
 * 是否需要提示「可更新」。开发版跳过：它是带新架构支持的功能分支，
 * 与 PyPI 最新稳定版不是线性新旧关系，装稳定版反而会替换掉分支功能。
 */
export function isRuntimeOutdated(info: RuntimeInfo): boolean {
  if (!info.installed || !info.latest) return false
  if (isCustomRuntimeVersion(info.version)) return false
  const current = versionParts(info.version)
  const latest = versionParts(info.latest)
  if (!current.length || !latest.length) return false
  for (let i = 0; i < Math.max(current.length, latest.length); i += 1) {
    const a = current[i] ?? 0
    const b = latest[i] ?? 0
    if (a !== b) return a < b
  }
  return false
}
