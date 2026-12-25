import { useCallback, useEffect, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import type { McpServerConfig, McpServerStatus, McpToolInfo } from '../../lib/types'
import { AlertIcon, CheckIcon, PlusIcon, RefreshIcon, TrashIcon, WrenchIcon } from '../ui/icons'
import { Badge, Button, Field } from '../ui/primitives'
import { Switch } from '../ui/Switch'
import { ConfirmDialog } from '../ui/Dialog'
import { useUiStore } from '../../stores/ui'

/** 解析启动参数：支持空格分隔与简单引号包裹，避免带空格的路径被拆开。 */
function parseArgs(raw: string): string[] {
  const out: string[] = []
  let current = ''
  let quote: '"' | "'" | null = null
  for (const ch of raw.trim()) {
    if (quote) {
      if (ch === quote) quote = null
      else current += ch
    } else if (ch === '"' || ch === "'") {
      quote = ch
    } else if (/\s/.test(ch)) {
      if (current) out.push(current)
      current = ''
    } else {
      current += ch
    }
  }
  if (current) out.push(current)
  return out
}

const EMPTY_DRAFT = { name: '', command: '', args: '', env: '' }

/** 每行一个 KEY=VALUE；忽略空行与 # 注释，格式错误时给出明确行号。 */
function parseEnv(raw: string): Record<string, string> | string {
  const env: Record<string, string> = {}
  const lines = raw.split(/\r?\n/)
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trim()
    if (!line || line.startsWith('#')) continue
    const eq = line.indexOf('=')
    if (eq <= 0) return `环境变量第 ${i + 1} 行缺少「=」，请按 KEY=VALUE 格式填写`
    const key = line.slice(0, eq).trim()
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) return `环境变量第 ${i + 1} 行的键名「${key}」不合法`
    env[key] = line.slice(eq + 1).trim()
  }
  return env
}

export function McpServersPanel() {
  const [servers, setServers] = useState<McpServerConfig[]>([])
  const [statuses, setStatuses] = useState<McpServerStatus[]>([])
  const [tools, setTools] = useState<McpToolInfo[]>([])
  const [draft, setDraft] = useState(EMPTY_DRAFT)
  const [busy, setBusy] = useState(false)
  const [pendingDelete, setPendingDelete] = useState<string | null>(null)
  const [error, setError] = useState('')

  const load = useCallback(async () => {
    try {
      const [list, status, discovered] = await Promise.all([
        ipc.mcpListServers(),
        ipc.mcpStatuses(),
        ipc.mcpTools(),
      ])
      setServers(list)
      setStatuses(status)
      setTools(discovered)
    } catch (cause) {
      setError(errorMessage(cause))
    }
  }, [])

  useEffect(() => {
    // 异步加载放到微任务里：避免 effect 同步 setState 触发级联渲染。
    queueMicrotask(() => { void load() })
  }, [load])

  const persist = async (next: McpServerConfig[]): Promise<boolean> => {
    setBusy(true)
    setError('')
    try {
      const status = await ipc.mcpSaveServers(next)
      setServers(next)
      setStatuses(status)
      setTools(await ipc.mcpTools())
      return true
    } catch (cause) {
      setError(errorMessage(cause))
      return false
    } finally {
      setBusy(false)
    }
  }

  const toast = useUiStore((s) => s.toast)

  const addServer = async () => {
    const name = draft.name.trim()
    const command = draft.command.trim()
    if (!name || !command) {
      setError('请填写服务器名称和启动命令。')
      return
    }
    if (servers.some((server) => server.name === name)) {
      setError(`服务器「${name}」已存在，请先删除再重新添加。`)
      return
    }
    const env = parseEnv(draft.env)
    if (typeof env === 'string') {
      setError(env)
      return
    }
    const ok = await persist([
      ...servers,
      { name, command, args: parseArgs(draft.args), env, enabled: true },
    ])
    // 保存失败时保留用户填写的草稿，避免输入内容凭空丢失。
    if (ok) {
      setDraft(EMPTY_DRAFT)
      toast('success', `已添加 MCP 服务器「${name}」`)
    }
  }

  const refresh = async () => {
    setBusy(true)
    setError('')
    try {
      setStatuses(await ipc.mcpRefresh())
      setTools(await ipc.mcpTools())
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  const statusOf = (name: string) => statuses.find((status) => status.name === name)
  const enabledCount = servers.filter((server) => server.enabled).length

  return (
    <div className="mcp-panel">
      <div className="settings-inline-note">
        <WrenchIcon size={14} />
        <span>
          这里添加的是本机 stdio 工具服务（MCP）。只有你显式启用后，工具才会出现在智能体的调用清单里；
          写能力的工具会先弹窗确认。模型无法自行新增服务器。
        </span>
      </div>

      {servers.length > 0 ? (
        <div className="mcp-panel__list">
          {servers.map((server) => {
            const status = statusOf(server.name)
            return (
              <div className="mcp-server" key={server.name}>
                <div className="mcp-server__head">
                  <div className="mcp-server__title">
                    <strong>{server.name}</strong>
                    <code>{server.command}{server.args.length ? ` ${server.args.join(' ')}` : ''}</code>
                  </div>
                  <div className="mcp-server__actions">
                    {status?.ok ? (
                      <Badge tone="success"><CheckIcon size={12} />{status.toolCount} 个工具</Badge>
                    ) : status && !status.enabled ? (
                      <Badge>已停用</Badge>
                    ) : (
                      <Badge tone="warning"><AlertIcon size={12} />未连接</Badge>
                    )}
                    <Switch
                      label={`启用 ${server.name}`}
                      checked={server.enabled}
                      disabled={busy}
                      onCheckedChange={(checked) =>
                        void persist(
                          servers.map((item) =>
                            item.name === server.name ? { ...item, enabled: checked } : item,
                          ),
                        )
                      }
                    />
                    <Button
                      variant="ghost"
                      size="sm"
                      aria-label={`删除 ${server.name}`}
                      disabled={busy}
                      onClick={() => setPendingDelete(server.name)}
                    >
                      <TrashIcon size={14} />
                    </Button>
                  </div>
                </div>
                {Object.keys(server.env).length > 0 ? (
                  <div className="mcp-server__env muted" title="仅显示变量名，不回显变量值">
                    环境变量：{Object.keys(server.env).join('、')}
                  </div>
                ) : null}
                {status?.error ? <div className="mcp-server__error">{status.error}</div> : null}
              </div>
            )
          })}
        </div>
      ) : (
        <div className="mcp-panel__empty">还没有添加 MCP 服务器。</div>
      )}

      <div className="mcp-panel__add">
        <Field label="名称" hint="字母、数字、_ 或 -；工具名会变成 mcp__名称__工具名">
          <input
            className="input"
            aria-label="MCP 服务器名称"
            placeholder="例如：filesystem"
            spellCheck={false}
            value={draft.name}
            onChange={(event) => setDraft({ ...draft, name: event.target.value })}
          />
        </Field>
        <Field label="启动命令" hint="本机可执行文件或绝对路径">
          <input
            className="input"
            aria-label="MCP 启动命令"
            placeholder="例如：npx 或 /usr/bin/python3"
            spellCheck={false}
            value={draft.command}
            onChange={(event) => setDraft({ ...draft, command: event.target.value })}
          />
        </Field>
        <Field label="参数" hint="空格分隔；含空格的参数用引号包裹">
          <input
            className="input"
            aria-label="MCP 启动参数"
            placeholder="例如：-y @modelcontextprotocol/server-filesystem /tmp"
            spellCheck={false}
            value={draft.args}
            onChange={(event) => setDraft({ ...draft, args: event.target.value })}
          />
        </Field>
        <Field label="环境变量（可选）" hint="每行一个 KEY=VALUE；只显示键名不回显值，适合放 API Token 等凭据">
          <textarea
            className="input"
            aria-label="MCP 环境变量"
            placeholder={'API_TOKEN=xxx\nNODE_ENV=production'}
            spellCheck={false}
            rows={3}
            value={draft.env}
            onChange={(event) => setDraft({ ...draft, env: event.target.value })}
          />
        </Field>
        <div className="mcp-panel__buttons">
          <Button variant="outline" size="sm" disabled={busy} onClick={() => void addServer()}>
            <PlusIcon size={14} />添加服务器
          </Button>
          <Button variant="ghost" size="sm" disabled={busy} onClick={() => void refresh()}>
            <RefreshIcon size={14} />重新连接
          </Button>
        </div>
      </div>

      {tools.length > 0 ? (
        <div className="mcp-tools">
          <div className="mcp-tools__head">已发现 {tools.length} 个工具{enabledCount ? `（来自 ${enabledCount} 个服务器）` : ''}</div>
          {tools.map((tool) => (
            <div className="mcp-tool" key={tool.fullName}>
              <code>{tool.fullName}</code>
              <span>{tool.description || tool.name}</span>
              {tool.readOnly ? <Badge>只读</Badge> : <Badge tone="warning">需确认</Badge>}
            </div>
          ))}
        </div>
      ) : null}

      {error ? <div className="mcp-panel__error"><AlertIcon size={14} />{error}</div> : null}

      <ConfirmDialog
        open={pendingDelete !== null}
        onOpenChange={(next) => { if (!next) setPendingDelete(null) }}
        title="删除 MCP 服务器"
        description={`删除「${pendingDelete ?? ''}」的配置？此操作不可撤销，重新添加需要重新填写命令与参数。`}
        confirmText="删除"
        onConfirm={async () => {
          if (!pendingDelete) return
          await persist(servers.filter((item) => item.name !== pendingDelete))
          setPendingDelete(null)
        }}
      />
    </div>
  )
}
