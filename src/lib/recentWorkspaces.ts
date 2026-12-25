/**
 * 最近挂载过的工作区目录：右栏工作区 Tab 与输入框托盘上的「选择分组」共用同一份本机记忆。
 * 不另建 localStorage key，避免两处最近目录互相脱节。
 */
const RECENT_WS_KEY = 'foru.recentWorkspaces.v1'
const RECENT_LIMIT = 4
/** 分组 → 绑定目录：分组重命名后仍能找回原目录，不让「归类于已存在分组」失效。 */
const GROUP_PATHS_KEY = 'foru.groupPaths.v1'
/** 曾挂载过工作区的会话：移除工作区后仍保留「重新选择工作区」入口，
    但从未选过工作区的普通对话不显示分组条。 */
const WORKSPACE_USED_KEY = 'foru.workspaceUsedSessions.v1'

export function loadRecentWorkspaces(): string[] {
  try {
    const raw = localStorage.getItem(RECENT_WS_KEY)
    if (!raw) return []
    const parsed: unknown = JSON.parse(raw)
    return Array.isArray(parsed)
      ? parsed.filter((item): item is string => typeof item === 'string').slice(0, RECENT_LIMIT)
      : []
  } catch {
    return []
  }
}

export function pushRecentWorkspace(path: string): string[] {
  try {
    const next = [path, ...loadRecentWorkspaces().filter((item) => item !== path)].slice(0, RECENT_LIMIT)
    localStorage.setItem(RECENT_WS_KEY, JSON.stringify(next))
    return next
  } catch {
    return loadRecentWorkspaces()
  }
}

/** 路径最后一段，作为工作区短名。 */
export function folderLabel(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean)
  return parts[parts.length - 1] || path
}

export function loadGroupPaths(): Record<string, string> {
  try {
    const raw = localStorage.getItem(GROUP_PATHS_KEY)
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    return Object.fromEntries(
      Object.entries(parsed as Record<string, unknown>).filter(
        (entry): entry is [string, string] => typeof entry[1] === 'string' && entry[1].length > 0,
      ),
    )
  } catch {
    return {}
  }
}

function writeGroupPaths(map: Record<string, string>) {
  try { localStorage.setItem(GROUP_PATHS_KEY, JSON.stringify(map)) } catch { /* 非浏览器环境忽略 */ }
}

export function rememberGroupPath(name: string, path: string): void {
  writeGroupPaths({ ...loadGroupPaths(), [name]: path })
}

/** 分组重命名时同步迁移目录绑定，避免新分组名反查不到目录。 */
export function renameGroupPath(from: string, to: string): void {
  const map = loadGroupPaths()
  if (!map[from]) return
  const next = { ...map, [to]: map[from] }
  delete next[from]
  writeGroupPaths(next)
}

export function forgetGroupPath(name: string): void {
  const map = loadGroupPaths()
  if (!map[name]) return
  delete map[name]
  writeGroupPaths(map)
}

/** 按目录反查已绑定分组，避免同一个文件夹被重复建成多个分组。 */
export function groupNameForPath(path: string): string | null {
  const entry = Object.entries(loadGroupPaths()).find(([, p]) => p === path)
  return entry?.[0] ?? null
}

export function loadWorkspaceUsedSessions(): Record<string, boolean> {
  try {
    const raw = localStorage.getItem(WORKSPACE_USED_KEY)
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    return Object.fromEntries(
      Object.entries(parsed as Record<string, unknown>).filter(([, v]) => v === true),
    ) as Record<string, boolean>
  } catch {
    return {}
  }
}

export function markWorkspaceUsedSession(sessionId: string): void {
  try {
    localStorage.setItem(
      WORKSPACE_USED_KEY,
      JSON.stringify({ ...loadWorkspaceUsedSessions(), [sessionId]: true }),
    )
  } catch {
    /* 非浏览器环境忽略 */
  }
}

export function forgetWorkspaceUsedSessions(sessionIds: string[]): void {
  if (sessionIds.length === 0) return
  const map = loadWorkspaceUsedSessions()
  let changed = false
  for (const id of sessionIds) {
    if (map[id]) { delete map[id]; changed = true }
  }
  if (changed) {
    try { localStorage.setItem(WORKSPACE_USED_KEY, JSON.stringify(map)) } catch { /* 忽略 */ }
  }
}
