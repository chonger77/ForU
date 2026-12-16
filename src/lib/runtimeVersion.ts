import type { RuntimeInfo } from './types'

/** 版本号里的数字段，用于顺序比较（"0.9" < "0.32"、b12728 < b13358）。 */
function versionParts(value: string): number[] {
  // llama.cpp 的 nightly 版本形如 b13358 / "b13358 (1.0.0-dev)"，
  // 没有点号；只按点号切会返回空数组，导致所有 b 号都被误判为「已是最新」。
  const nightly = value.match(/\bb(\d+)\b/i)
  if (nightly) return [Number(nightly[1])]
  const matched = value.match(/\d+(?:\.\d+)+/)
  return matched ? matched[0].split('.').map(Number) : []
}

/** Git / 开发版（如 0.1.dev1007+g<hash>）：与 PyPI 稳定版不是同一条发布线。 */
export function isCustomRuntimeVersion(value: string): boolean {
  // llama.cpp 的 `--version` 会带 `1.0.0-dev`，但 bNNNN nightly 是正式可安装
  // 的发布版本，不能被这里的 dev 判定成 Git 自定义分支，否则永远不提示升级。
  if (/\bb\d+\b/i.test(value)) return false
  return /\bdev\d*|[+]/.test(value)
}

/**
 * 当前版本是否「未知」（探测失败时的中文占位）。这类状态既不能显示
 * 「已是最新」，也不能显示「可更新」，否则会出现「版本未知 已是最新」
 * 这种自相矛盾的界面。
 */
export function isVersionUnknown(version: string): boolean {
  return !version || version.includes('版本未知') || version.includes('未能读取')
}

/**
 * 是否需要提示「可更新」。开发版跳过：它是带新架构支持的功能分支，
 * 与 PyPI 最新稳定版不是线性新旧关系，装稳定版反而会替换掉分支功能。
 */
export function isRuntimeOutdated(info: RuntimeInfo): boolean {
  if (!info.installed || !info.latest) return false
  if (isVersionUnknown(info.version)) return false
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
