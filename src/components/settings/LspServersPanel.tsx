import { useCallback, useEffect, useState } from 'react'
import { errorMessage, ipc } from '../../lib/ipc'
import type { LspServerConfig, LspServerStatus } from '../../lib/types'
import { AlertIcon, CheckIcon, PlusIcon, RefreshIcon, TrashIcon, WrenchIcon } from '../ui/icons'
import { Badge, Button, Field } from '../ui/primitives'
import { Switch } from '../ui/Switch'
import { ConfirmDialog } from '../ui/Dialog'
import { useUiStore } from '../../stores/ui'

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

const EMPTY_DRAFT = { name: '', languageIds: '', command: '', args: '' }

export function LspServersPanel() {
  const [servers, setServers] = useState<LspServerConfig[]>([])
  const [statuses, setStatuses] = useState<LspServerStatus[]>([])
  const [draft, setDraft] = useState(EMPTY_DRAFT)
  const [busy, setBusy] = useState(false)
  const [pendingDelete, setPendingDelete] = useState<string | null>(null)
  const [error, setError] = useState('')

  const load = useCallback(async () => {
    try {
      const [list, status] = await Promise.all([ipc.lspListServers(), ipc.lspStatuses()])
      setServers(list)
      setStatuses(status)
    } catch (cause) {
      setError(errorMessage(cause))
    }
  }, [])

  useEffect(() => {
    queueMicrotask(() => { void load() })
  }, [load])

  const persist = async (next: LspServerConfig[]): Promise<boolean> => {
    setBusy(true)
    setError('')
    try {
      setStatuses(await ipc.lspSaveServers(next))
      setServers(next)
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
    const languages = draft.languageIds.split(/[,\s，]+/).map((item) => item.trim()).filter(Boolean)
    if (!name || !command || languages.length === 0) {
      setError('请填写名称、语言 id 与启动命令。')
      return
    }
    if (servers.some((server) => server.name === name)) {
      setError(`服务器「${name}」已存在，请先删除再重新添加。`)
      return
    }
    const ok = await persist([
      ...servers,
      { name, languageIds: languages, command, args: parseArgs(draft.args), enabled: true },
    ])
    // 保存失败时保留用户填写的草稿，避免输入内容凭空丢失。
    if (ok) {
      setDraft(EMPTY_DRAFT)
      toast('success', `已添加 LSP 服务器「${name}」`)
    }
  }

  const refresh = async () => {
    setBusy(true)
    setError('')
    try {
      setStatuses(await ipc.lspRefresh())
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  const statusOf = (name: string) => statuses.find((status) => status.name === name)

  return (
    <div className="mcp-panel">
      <div className="settings-inline-note">
        <WrenchIcon size={14} />
        <span>
          LSP 让「跳转定义 / 查引用 / 看类型 / 实时错误」从文本猜测变成语义级结果。
          语言服务器需本机自行安装（如 rust-analyzer、pyright、gopls、typescript-language-server）；
          仅检测命令是否存在，不会在打开设置时启动进程。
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
                    <code>
                      {server.command}
                      {server.args.length ? ` ${server.args.join(' ')}` : ''}
                    </code>
                    <span className="panel-title__hint">{server.languageIds.join(' / ')}</span>
                  </div>
                  <div className="mcp-server__actions">
                    {!server.enabled ? (
                      <Badge>已停用</Badge>
                    ) : status?.ok ? (
                      <Badge tone="success"><CheckIcon size={12} />可用</Badge>
                    ) : (
                      <Badge tone="warning"><AlertIcon size={12} />未找到命令</Badge>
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
                {status?.error && server.enabled ? (
                  <div className="mcp-server__error">{status.error}</div>
                ) : null}
              </div>
            )
          })}
        </div>
      ) : (
        <div className="mcp-panel__empty">还没有配置 LSP 服务器。</div>
      )}

      <div className="mcp-panel__add">
        <Field label="名称" hint="字母、数字、_ 或 -">
          <input
            className="input"
            aria-label="LSP 服务器名称"
            placeholder="例如：rust"
            spellCheck={false}
            value={draft.name}
            onChange={(event) => setDraft({ ...draft, name: event.target.value })}
          />
        </Field>
        <Field label="语言 id" hint="逗号或空格分隔，例如 typescript, typescriptreact">
          <input
            className="input"
            aria-label="LSP 语言 id"
            placeholder="例如：python"
            spellCheck={false}
            value={draft.languageIds}
            onChange={(event) => setDraft({ ...draft, languageIds: event.target.value })}
          />
        </Field>
        <Field label="启动命令" hint="本机可执行文件或绝对路径">
          <input
            className="input"
            aria-label="LSP 启动命令"
            placeholder="例如：rust-analyzer"
            spellCheck={false}
            value={draft.command}
            onChange={(event) => setDraft({ ...draft, command: event.target.value })}
          />
        </Field>
        <Field label="参数" hint="空格分隔；含空格的参数用引号包裹">
          <input
            className="input"
            aria-label="LSP 启动参数"
            placeholder="例如：--stdio"
            spellCheck={false}
            value={draft.args}
            onChange={(event) => setDraft({ ...draft, args: event.target.value })}
          />
        </Field>
        <div className="mcp-panel__buttons">
          <Button variant="outline" size="sm" disabled={busy} onClick={() => void addServer()}>
            <PlusIcon size={14} />添加服务器
          </Button>
          <Button variant="ghost" size="sm" disabled={busy} onClick={() => void refresh()}>
            <RefreshIcon size={14} />重新检测
          </Button>
        </div>
      </div>

      {error ? <div className="mcp-panel__error"><AlertIcon size={14} />{error}</div> : null}

      <ConfirmDialog
        open={pendingDelete !== null}
        onOpenChange={(next) => { if (!next) setPendingDelete(null) }}
        title="删除语言服务器"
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
