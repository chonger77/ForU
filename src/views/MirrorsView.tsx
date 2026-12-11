import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { save } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc } from '../lib/ipc'
import type {
  MirrorAction,
  MirrorCacheInfo,
  MirrorCatalog,
  MirrorConfig,
  MirrorPlan,
  MirrorProbeResult,
  MirrorStatus,
} from '../lib/types'
import { accelerateGithubUrl, resolveGithubPrefix } from '../lib/githubUrl'
import { formatBytes } from '../lib/utils'
import { useGithubAccelStore } from '../stores/githubAccel'
import { useUiStore } from '../stores/ui'
import {
  AlertIcon,
  CheckIcon,
  ChevronRightIcon,
  ClockIcon,
  CopyIcon,
  DownloadIcon,
  GlobeIcon,
  InfoIcon,
  RefreshIcon,
  SearchIcon,
  TrashIcon,
  WrenchIcon,
  ZapIcon,
} from '../components/ui/icons'
import { Badge, Button, EmptyState } from '../components/ui/primitives'
import { Switch } from '../components/ui/Switch'
import { ConfirmDialog } from '../components/ui/Dialog'

const CATEGORY_ORDER = ['homebrew', 'github', 'python', 'node', 'rust', 'go', 'huggingface'] as const

/** 国内推荐组合：gh-proxy.com 是实测唯一能加速 GitHub 网页的前缀。 */
function recommendedConfig(current: MirrorConfig): MirrorConfig {
  return {
    ...current,
    custom: { ...current.custom },
    homebrew: 'ustc', github: 'gh-proxy-com',
    python: 'tsinghua', node: 'npmmirror', rust: 'rsproxy',
    go: 'goproxy-cn', huggingface: 'hf-mirror',
    manageShell: true, manageGit: true, manageBrewRemote: true, syncRuntime: true,
    noAutoUpdate: true, noEnvHints: true, gitSshRewrite: false,
    autoAccelerateLinks: true,
  }
}

function officialConfig(current: MirrorConfig): MirrorConfig {
  return {
    ...current,
    custom: { ...current.custom },
    homebrew: 'official', github: 'official', python: 'official', node: 'official',
    rust: 'official', go: 'official', huggingface: 'official',
    manageShell: true, manageGit: true, manageBrewRemote: true, syncRuntime: true,
    noAutoUpdate: false, noEnvHints: false, gitSshRewrite: false,
    autoAccelerateLinks: false,
  }
}

function configSignature(config: MirrorConfig): string {
  return JSON.stringify(config)
}

function formatApplied(raw: string): string {
  if (!raw) return '尚未配置'
  const date = new Date(raw)
  return Number.isNaN(date.getTime()) ? raw : date.toLocaleString('zh-CN', { hour12: false, month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' })
}

function ToggleRow({ label, desc, checked, onChange }: { label: string; desc?: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <div className="mx-toggle">
      <div className="mx-toggle__text">
        <div className="mx-toggle__label">{label}</div>
        {desc ? <div className="mx-toggle__desc">{desc}</div> : null}
      </div>
      <Switch label={label} checked={checked} onCheckedChange={onChange} />
    </div>
  )
}

function TaskCard({ step, title, desc, aside, children }: { step: string; title: string; desc: string; aside?: ReactNode; children: ReactNode }) {
  return (
    <section className="mx-card">
      <div className="mx-card__head">
        <span className="mx-card__step">{step}</span>
        <div className="mx-card__title">
          <h2>{title}</h2>
          <p>{desc}</p>
        </div>
        {aside ? <div className="mx-card__aside">{aside}</div> : null}
      </div>
      <div className="mx-card__body">{children}</div>
    </section>
  )
}

function ProbeBadge({ result, loading }: { result?: MirrorProbeResult; loading?: boolean }) {
  if (loading) return <Badge tone="neutral">测速中…</Badge>
  if (!result) return <Badge tone="neutral">未测速</Badge>
  return (
    <Badge tone={result.ok ? 'success' : 'danger'} title={result.error || `${result.url} · HTTP ${result.status}`}>
      {result.ok ? `${result.latencyMs} ms` : '不可达'}
    </Badge>
  )
}

function MirrorsSkeleton() {
  return (
    <div className="mx-skeleton" aria-busy="true" aria-label="正在加载网络与换源">
      <div className="mx-skeleton__hero"><span /><span /><span /><i /></div>
      <div className="mx-skeleton__card"><span /><span /><span /></div>
      <div className="mx-skeleton__card"><span /><span /><span /></div>
      <div className="mx-skeleton__card"><span /><span /><span /></div>
    </div>
  )
}

export function MirrorsView() {
  const toast = useUiStore((s) => s.toast)
  const [catalog, setCatalog] = useState<MirrorCatalog | null>(null)
  const [status, setStatus] = useState<MirrorStatus | null>(null)
  const [config, setConfig] = useState<MirrorConfig | null>(null)
  const [plan, setPlan] = useState<MirrorPlan | null>(null)
  const [cache, setCache] = useState<MirrorCacheInfo | null>(null)
  const [cacheError, setCacheError] = useState('')
  const [probes, setProbes] = useState<Record<string, MirrorProbeResult>>({})
  const [actions, setActions] = useState<MirrorAction[]>([])
  const [busy, setBusy] = useState('')
  const [probing, setProbing] = useState(false)
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState('')
  const [ghInput, setGhInput] = useState('')
  const [showSources, setShowSources] = useState(false)
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [showPreview, setShowPreview] = useState(false)
  const [showConflicts, setShowConflicts] = useState(false)
  const [cleanDownloads, setCleanDownloads] = useState(false)
  const [confirm, setConfirm] = useState<{ kind: 'official' | 'restore' | 'clean' } | null>(null)
  const [planSignature, setPlanSignature] = useState('')
  const [planPending, setPlanPending] = useState(false)
  const loadedRef = useRef(false)
  const autoProbeRef = useRef('')

  const refreshStatus = useCallback(async () => {
    const next = await ipc.mirrorStatus()
    setStatus(next)
    return next
  }, [])

  const loadBootstrap = useCallback(async () => {
    setLoading(true)
    setLoadError('')
    try {
      const next = await ipc.mirrorBootstrap()
      setCatalog(next.catalog)
      setStatus(next.status)
      setConfig(next.status.config)
      setCache(next.cache)
      setCacheError(next.cacheError)
      useGithubAccelStore.getState().sync(next.status.config, next.catalog)
    } catch (error) {
      const message = errorMessage(error)
      setLoadError(message)
      toast('error', `加载网络与换源失败：${message}`)
    } finally {
      setLoading(false)
    }
  }, [toast])

  useEffect(() => {
    if (loadedRef.current) return
    loadedRef.current = true
    void loadBootstrap()
  }, [loadBootstrap])

  const signature = useMemo(() => config ? configSignature(config) : '', [config])
  const appliedSignature = useMemo(() => status ? configSignature(status.config) : '', [status])
  const dirty = !!config && !!status && signature !== appliedSignature
  const setViewGuard = useUiStore((s) => s.setViewGuard)

  useEffect(() => {
    if (!dirty) {
      setViewGuard(null)
      return
    }
    const confirmLeave = () => window.confirm('还有未应用的网络配置更改，确定要离开吗？')
    setViewGuard(confirmLeave)
    const beforeUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault()
      event.returnValue = ''
    }
    window.addEventListener('beforeunload', beforeUnload)
    return () => {
      setViewGuard(null)
      window.removeEventListener('beforeunload', beforeUnload)
    }
  }, [dirty, setViewGuard])

  useEffect(() => {
    if (!advancedOpen || !config) return
    let cancelled = false
    const timer = window.setTimeout(() => {
      if (cancelled) return
      setPlanPending(true)
      void ipc.mirrorPlan(config)
        .then((next) => {
          if (cancelled) return
          setPlan(next)
          setPlanSignature(signature)
        })
        .catch((error) => { if (!cancelled) toast('error', `生成配置计划失败：${errorMessage(error)}`) })
        .finally(() => { if (!cancelled) setPlanPending(false) })
    }, 350)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [advancedOpen, config, signature, toast])

  const pendingChanges = useMemo(() => {
    if (!config || !status) return []
    const changes: string[] = []
    for (const id of CATEGORY_ORDER) {
      if (config[id] !== status.config[id]) {
        changes.push(`${catalog?.categories.find((item) => item.id === id)?.label ?? id}源`)
      }
    }
    const toggles: Array<[keyof MirrorConfig, string]> = [
      ['manageShell', 'Shell 写入'],
      ['manageGit', 'Git 代理'],
      ['manageBrewRemote', 'Homebrew 远端'],
      ['syncRuntime', '应用内下载源'],
      ['noAutoUpdate', 'Homebrew 自动更新'],
      ['noEnvHints', 'Homebrew 提示'],
      ['gitSshRewrite', 'SSH 代理'],
      ['autoAccelerateLinks', '应用内链接加速'],
    ]
    for (const [key, label] of toggles) {
      if (config[key] !== status.config[key]) changes.push(label)
    }
    if (config.shellPath !== status.config.shellPath) changes.push('Shell 路径')
    return changes
  }, [config, status, catalog])

  const githubPresets = useMemo(() => catalog?.presets.filter((preset) => preset.category === 'github') ?? [], [catalog])
  const githubPreset = useMemo(() => githubPresets.find((preset) => preset.id === config?.github), [githubPresets, config?.github])
  const githubPrefix = useMemo(() => resolveGithubPrefix(config, catalog), [config, catalog])
  const githubProbeUrl = config?.github === 'custom'
    ? config.custom.github?.trim() ?? ''
    : githubPreset?.probe ?? ''
  const ghProbe = githubProbeUrl ? probes[githubProbeUrl] : undefined
  const accelerated = useMemo(() => accelerateGithubUrl(ghInput, githubPrefix), [ghInput, githubPrefix])
  const githubHomeInput = useMemo(() => {
    const value = ghInput.trim().replace(/\/+$/, '').toLowerCase()
    return value === 'github.com' || value === 'https://github.com' || value === 'http://github.com'
      || value === 'gist.github.com' || value === 'https://gist.github.com'
  }, [ghInput])

  useEffect(() => {
    if (!githubProbeUrl) return
    const key = `${githubProbeUrl}|${status?.appliedAt ?? ''}`
    if (autoProbeRef.current === key) return
    autoProbeRef.current = key
    let cancelled = false
    setProbing(true)
    void ipc.mirrorProbe([githubProbeUrl])
      .then((results) => {
        if (cancelled) return
        setProbes((prev) => ({ ...prev, ...Object.fromEntries(results.map((result) => [result.url, result])) }))
      })
      .catch(() => undefined)
      .finally(() => { if (!cancelled) setProbing(false) })
    return () => { cancelled = true }
  }, [githubProbeUrl, status?.appliedAt])

  const openExternal = (url: string) => {
    if (url) void ipc.openExternal(url).catch((error) => toast('error', errorMessage(error)))
  }

  const applyWith = async (next: MirrorConfig, label: string) => {
    if (busy) return
    if (status && configSignature(next) === configSignature(status.config)) {
      toast('info', '当前配置已生效，无需重复应用')
      return
    }
    setBusy(label)
    try {
      const result = await ipc.mirrorApply(next)
      setActions(result.actions)
      setConfig(result.config)
      useGithubAccelStore.getState().sync(result.config, catalog)
      try {
        await refreshStatus()
      } catch {
        toast('info', '配置已生效，但状态刷新失败，请稍后重试')
      }
      const failed = result.actions.filter((action) => action.status === 'failed')
      if (failed.length) toast('error', `${label}部分失败：${failed[0].detail}`)
      else toast('success', `${label}已生效，新开终端窗口即可使用`)
      setConfirm(null)
    } catch (error) {
      toast('error', `${label}失败：${errorMessage(error)}`)
    } finally {
      setBusy('')
    }
  }

  const runProbe = async (urls: string[]) => {
    if (busy) return
    const unique = [...new Set(urls.filter(Boolean))].slice(0, 24)
    if (unique.length === 0) return
    setBusy('probe')
    setProbing(true)
    try {
      const results = await ipc.mirrorProbe(unique)
      setProbes((prev) => ({ ...prev, ...Object.fromEntries(results.map((result) => [result.url, result])) }))
    } catch (error) {
      toast('error', `测速失败：${errorMessage(error)}`)
    } finally {
      setProbing(false)
      setBusy('')
    }
  }

  const autoPickGithub = async () => {
    if (busy || !catalog) return
    const candidates = githubPresets
      .map((preset) => ({ id: preset.id, url: preset.probe, label: preset.label }))
      .filter((item) => !!item.url)
    if (candidates.length === 0) return
    setBusy('autoGithub')
    try {
      const results = await ipc.mirrorProbe(candidates.map((item) => item.url))
      setProbes((prev) => ({ ...prev, ...Object.fromEntries(results.map((result) => [result.url, result])) }))
      const best = results
        .filter((result) => result.ok && result.status > 0)
        .sort((a, b) => a.latencyMs - b.latencyMs)
        .map((result) => candidates.find((item) => item.url === result.url))
        .find((item): item is { id: string; url: string; label: string } => !!item && item.id !== 'official')
      if (!best) {
        toast('error', '所有加速网关都不可用，请检查网络或改用自定义网关')
        return
      }
      const latency = results.find((result) => result.url === best.url)?.latencyMs ?? 0
      setConfig((prev) => prev ? { ...prev, github: best.id } : prev)
      toast('success', `已优选 ${best.label}（${latency} ms），记得点击「应用更改」生效`)
    } catch (error) {
      toast('error', `自动优选失败：${errorMessage(error)}`)
    } finally {
      setBusy('')
    }
  }

  const doRestore = async () => {
    if (busy) return
    setBusy('restore')
    try {
      const result = await ipc.mirrorRestore()
      setActions(result)
      const next = await refreshStatus()
      setConfig(next.config)
      useGithubAccelStore.getState().sync(next.config, catalog)
      const failed = result.filter((action) => action.status === 'failed')
      if (failed.length) toast('error', `回滚部分失败：${failed[0].detail}`)
      else toast('success', '已回滚最近一次配置')
      setConfirm(null)
    } catch (error) {
      toast('error', `回滚失败：${errorMessage(error)}`)
    } finally {
      setBusy('')
    }
  }

  const doClean = async () => {
    if (busy) return
    setBusy('clean')
    try {
      const result = await ipc.mirrorCacheClean(cleanDownloads)
      setActions(result)
      setCache(await ipc.mirrorCacheScan().catch(() => null))
      const failed = result.filter((action) => action.status === 'failed')
      if (failed.length) toast('error', `清理部分失败：${failed[0].detail}`)
      else toast('success', 'Homebrew 缓存已清理')
      setConfirm(null)
    } catch (error) {
      toast('error', `清理失败：${errorMessage(error)}`)
    } finally {
      setBusy('')
    }
  }

  const exportScript = async () => {
    if (!config || !plan || busy) return
    try {
      const target = await save({ defaultPath: 'foru-mirrors.sh', filters: [{ name: 'Shell 脚本', extensions: ['sh', 'txt'] }] })
      if (!target) return
      await ipc.mirrorExportScript(config, target)
      toast('success', '脚本已导出')
    } catch (error) {
      toast('error', `导出失败：${errorMessage(error)}`)
    }
  }

  const currentId = (category: string) => (config?.[category as keyof MirrorConfig] as string) ?? 'official'
  const setSource = (category: string, id: string) => setConfig((prev) => prev ? ({ ...prev, [category]: id } as MirrorConfig) : prev)
  const probeOf = (url: string) => probes[url]
  const githubOn = !!config?.github && config.github !== 'official'
  const brewOn = !!config?.homebrew && config.homebrew !== 'official'
  const presetLabel = (category: string) => catalog?.presets.find((preset) => preset.category === category && preset.id === currentId(category))?.label ?? '官方源'
  const configuredCount = CATEGORY_ORDER.filter((category) => currentId(category) !== 'official').length
  const planStale = !!plan && planSignature !== signature
  const blocked = !!busy

  if (loading && !catalog) return <div className="mx-view"><MirrorsSkeleton /></div>
  if (loadError || !catalog || !status || !config) {
    return (
      <div className="mx-view">
        <EmptyState
          icon={<GlobeIcon size={22} />}
          title="暂时无法读取网络配置"
          description={loadError || '请稍后重试。已有配置不会被修改。'}
          action={<Button variant="primary" loading={loading} onClick={() => void loadBootstrap()}><RefreshIcon size={14} /> 重新加载</Button>}
        />
      </div>
    )
  }

  return (
    <div className="mx-view" data-view="mirrors">
      <header className="mx-hero">
        <div className="mx-hero__copy">
          <span className="mx-eyebrow"><GlobeIcon size={12} /> 网络与换源</span>
          <h1>网络慢，先把源换对</h1>
          <p>GitHub 加速、Homebrew 与开发工具镜像统一管理。所有改动只写入 ForU 托管区块，自动备份，随时可回滚。</p>
          <div className="mx-hero__action">
            <Button variant="primary" loading={busy === 'full'} disabled={blocked} onClick={() => void applyWith(recommendedConfig(config), '一键全量配置')}>
              <ZapIcon size={14} /> 一键全量配置
            </Button>
            <Button variant="outline" disabled={blocked} onClick={() => setConfirm({ kind: 'official' })}>恢复官方源</Button>
          </div>
          <div className="mx-hero__hint"><CheckIcon size={12} /> 推荐国内网络 · 自动备份 · 新开终端生效</div>
        </div>
        <div className="mx-status" aria-label="当前状态">
          <div className="mx-status__head">
            <span>当前配置</span>
            <Badge tone={dirty ? 'warning' : 'success'}>{dirty ? '有未应用更改' : '已应用'}</Badge>
          </div>
          <div className="mx-status__grid">
            <div className="mx-status__item">
              <span className="mx-status__key">GitHub 加速</span>
              <strong className={githubOn ? 'is-on' : ''}>{githubOn ? presetLabel('github') : '未启用'}</strong>
            </div>
            <div className="mx-status__item">
              <span className="mx-status__key">国内源</span>
              <strong>{configuredCount}<small> / 7 已启用</small></strong>
            </div>
            <div className="mx-status__item">
              <span className="mx-status__key">Homebrew</span>
              <strong>{status.brewInstalled ? (brewOn ? presetLabel('homebrew') : '官方源') : '未检测到'}</strong>
            </div>
            <div className="mx-status__item">
              <span className="mx-status__key">最近应用</span>
              <strong>{formatApplied(status.appliedAt)}</strong>
            </div>
          </div>
          <div className="mx-status__foot"><ClockIcon size={12} /> 已保留 {status.backupCount} 份备份{status.restoredAt ? ' · 最近已回滚' : ''}</div>
        </div>
      </header>

      {dirty ? (
        <div className="mx-dirty" role="status">
          <div className="mx-dirty__icon"><AlertIcon size={16} /></div>
          <div className="mx-dirty__copy">
            <strong>{pendingChanges.length} 项更改尚未应用</strong>
            <span>{pendingChanges.slice(0, 4).join('、')}{pendingChanges.length > 4 ? ` 等 ${pendingChanges.length} 项` : ''}</span>
          </div>
          <div className="mx-dirty__actions">
            <Button size="sm" disabled={blocked} onClick={() => setConfig(status.config)}>撤销</Button>
            <Button size="sm" variant="primary" loading={busy === 'apply'} disabled={blocked} onClick={() => void applyWith(config, '应用更改')}>应用更改</Button>
          </div>
        </div>
      ) : null}

      <div className="mx-cards">
        <TaskCard step="01" title="打开 GitHub" desc="粘贴仓库、Release 或 Raw 链接，通过当前网关在浏览器打开。"
          aside={<ProbeBadge result={ghProbe} loading={probing} />}>
          <div className="mx-gh__input">
            <div className="mx-gh__field">
              <SearchIcon size={14} />
              <input className="input" value={ghInput} placeholder="github.com 链接，或 user/repo"
                aria-label="GitHub 链接" onChange={(event) => setGhInput(event.target.value)}
                onKeyDown={(event) => { if (event.key === 'Enter' && accelerated) openExternal(accelerated) }} />
            </div>
            <Button variant="primary" disabled={!accelerated || blocked} onClick={() => openExternal(accelerated)}>加速打开</Button>
            <button type="button" className="mx-icon-btn" title="复制加速链接" aria-label="复制加速链接" disabled={!accelerated || blocked}
              onClick={() => accelerated && void navigator.clipboard.writeText(accelerated).then(() => toast('success', '加速链接已复制')).catch(() => toast('error', '复制失败，请手动复制'))}>
              <CopyIcon size={14} />
            </button>
          </div>
          {ghInput && accelerated ? (
            <div className="mx-gh__result"><span>加速地址</span><code title={accelerated}>{accelerated}</code></div>
          ) : ghInput && githubHomeInput ? (
            <div className="mx-gh__error"><AlertIcon size={13} /> 网关不代理 GitHub 首页，请粘贴仓库 / Release / Raw 链接，或点下方「官网直连」。</div>
          ) : ghInput ? (
            <div className="mx-gh__error"><AlertIcon size={13} /> 这不是 GitHub 链接，仅支持 github.com / raw / gist。</div>
          ) : (
            <div className="mx-gh__empty"><InfoIcon size={13} /> 支持仓库、Release、Raw 文件；也可直接输入 <code>octocat/Hello-World</code>。</div>
          )}
          <div className="mx-gh__gateway">
            <label htmlFor="mx-github-source">加速网关</label>
            <select id="mx-github-source" className="input input--sm" value={config.github} onChange={(event) => setSource('github', event.target.value)}>
              {githubPresets.map((preset) => <option key={preset.id} value={preset.id}>{preset.label}</option>)}
              <option value="custom">自定义地址</option>
            </select>
            {config.github === 'custom' ? (
              <input className="input input--sm mx-gh__custom" value={config.custom.github ?? ''} placeholder="https://proxy.example.com"
                aria-label="自定义 GitHub 网关" onChange={(event) => setConfig((prev) => prev ? { ...prev, custom: { ...prev.custom, github: event.target.value } } : prev)} />
            ) : null}
            <Button size="sm" variant="outline" loading={busy === 'probe'} disabled={blocked || !githubProbeUrl} onClick={() => void runProbe([githubProbeUrl])}>测速</Button>
            <Button size="sm" variant="outline" loading={busy === 'autoGithub'} disabled={blocked} onClick={() => void autoPickGithub()}><ZapIcon size={13} /> 自动优选</Button>
            {config.github !== status.config.github ? <Badge tone="warning">未应用</Badge> : null}
          </div>
          <div className="mx-gh__links">
            <span>常用：</span>
            <button type="button" onClick={() => openExternal(accelerateGithubUrl('https://github.com/octocat/Hello-World', githubPrefix) ?? 'https://github.com/octocat/Hello-World')}>示例仓库</button>
            <button type="button" onClick={() => openExternal(accelerateGithubUrl('https://raw.githubusercontent.com/octocat/Hello-World/master/README', githubPrefix) ?? '')}>Raw 示例</button>
            <button type="button" onClick={() => openExternal(accelerateGithubUrl('https://github.com/octocat/Hello-World/releases', githubPrefix) ?? '')}>Release 示例</button>
            <button type="button" onClick={() => openExternal('https://github.com')}>官网直连</button>
          </div>
        </TaskCard>

        <TaskCard step="02" title="配置国内源" desc="Homebrew、Python、Node、Rust、Go、Hugging Face 一次配好。"
          aside={<button type="button" className="mx-text-btn" onClick={() => setShowSources((value) => !value)}>{showSources ? '收起自定义' : '自定义源'}</button>}>
          <div className="mx-sources">
            {catalog.categories.filter((category) => category.id !== 'github').map((category) => (
              <div className="mx-source" key={category.id}>
                <span className="mx-source__name">{category.label}</span>
                <strong className="mx-source__value">{presetLabel(category.id)}</strong>
                <span className={`mx-source__dot ${currentId(category.id) === 'official' ? 'is-official' : 'is-on'}`} />
              </div>
            ))}
          </div>
          {showSources ? (
            <div className="mx-sources-edit">
              {catalog.categories.filter((category) => category.id !== 'github').map((category) => {
                const id = currentId(category.id)
                const preset = catalog.presets.find((item) => item.category === category.id && item.id === id)
                const probe = preset ? probeOf(preset.probe) : undefined
                return (
                  <div className="mx-source-edit" key={category.id}>
                    <div className="mx-source-edit__row">
                      <label htmlFor={`mx-source-${category.id}`}>{category.label}</label>
                      <select id={`mx-source-${category.id}`} className="input input--sm" value={id} onChange={(event) => setSource(category.id, event.target.value)}>
                        {catalog.presets.filter((item) => item.category === category.id).map((item) => <option key={item.id} value={item.id}>{item.label}</option>)}
                        <option value="custom">自定义地址</option>
                      </select>
                      {preset ? <button type="button" className="mx-icon-btn" title={`测速 ${category.label}`} aria-label={`测速 ${category.label}`} disabled={blocked} onClick={() => void runProbe([preset.probe])}><WrenchIcon size={13} /></button> : null}
                      <ProbeBadge result={probe} loading={busy === 'probe' && probing} />
                    </div>
                    {id === 'custom' ? (
                      <input className="input input--sm" value={config.custom[category.id] ?? ''} placeholder="https://mirror.example.com"
                        aria-label={`${category.label}自定义地址`} onChange={(event) => setConfig((prev) => prev ? { ...prev, custom: { ...prev.custom, [category.id]: event.target.value } } : prev)} />
                    ) : null}
                  </div>
                )
              })}
              <div className="mx-sources-edit__actions">
                <Button size="sm" variant="primary" disabled={!dirty || blocked} loading={busy === 'apply'} onClick={() => void applyWith(config, '应用更改')}>应用更改</Button>
                <Button size="sm" variant="outline" disabled={blocked} loading={busy === 'probe'} onClick={() => void runProbe(catalog.presets.map((preset) => preset.probe))}>测速全部候选</Button>
              </div>
            </div>
          ) : null}
        </TaskCard>

        <TaskCard step="03" title="清理 Homebrew 脏缓存" desc="换源后仍拉旧地址，通常是下载缓存没清干净。"
          aside={<Button size="sm" variant="danger" disabled={!cache?.exists || blocked} onClick={() => setConfirm({ kind: 'clean' })}><TrashIcon size={13} /> 清理缓存</Button>}>
          <div className="mx-cache">
            <div className="mx-cache__figure">
              <strong>{cache?.exists ? formatBytes(cache.bytes) : '—'}</strong>
              <span>{cache?.exists ? `${cache.fileCount} 个文件 · ${cache.path}` : cacheError || '未检测到 Homebrew 缓存'}</span>
              <button type="button" className="mx-text-btn mx-cache__refresh" disabled={blocked} onClick={() => {
                setBusy('cache')
                void ipc.mirrorCacheScan().then((next) => { setCache(next); setCacheError('') }).catch((error) => setCacheError(errorMessage(error))).finally(() => setBusy(''))
              }}><RefreshIcon size={12} /> 刷新</button>
            </div>
            <ToggleRow label="同时清理下载残留" desc="移到废纸篓，可恢复；仅清理 Homebrew 判定过期的缓存。" checked={cleanDownloads} onChange={setCleanDownloads} />
          </div>
        </TaskCard>
      </div>

      <section className="mx-advanced">
        <button type="button" className="mx-advanced__toggle" onClick={() => setAdvancedOpen((value) => !value)} aria-expanded={advancedOpen}>
          <span><WrenchIcon size={14} /> 高级设置 <small>写入范围、Shell 路径、回滚与脚本</small></span>
          <ChevronRightIcon size={14} className={advancedOpen ? 'is-open' : ''} />
        </button>
        {advancedOpen ? (
          <div className="mx-advanced__body">
            <div className="mx-advanced__group">
              <div className="mx-advanced__group-head"><h3>写入范围</h3><Badge tone={planPending || planStale ? 'warning' : 'neutral'}>{planPending || planStale ? '计划更新中' : '计划已更新'}</Badge></div>
              <div className="mx-toggle-grid">
                <ToggleRow label="写入 Shell 环境变量" checked={config.manageShell} onChange={(value) => setConfig({ ...config, manageShell: value })} />
                <ToggleRow label="配置 Git 加速" checked={config.manageGit} onChange={(value) => setConfig({ ...config, manageGit: value })} />
                <ToggleRow label="切换 Homebrew 远端" checked={config.manageBrewRemote} onChange={(value) => setConfig({ ...config, manageBrewRemote: value })} />
                <ToggleRow label="同步应用内下载" checked={config.syncRuntime} onChange={(value) => setConfig({ ...config, syncRuntime: value })} />
                <ToggleRow label="brew 不自动更新" checked={config.noAutoUpdate} onChange={(value) => setConfig({ ...config, noAutoUpdate: value })} />
                <ToggleRow label="隐藏 brew 提示" checked={config.noEnvHints} onChange={(value) => setConfig({ ...config, noEnvHints: value })} />
                <ToggleRow label="SSH 地址也走代理" checked={config.gitSshRewrite} onChange={(value) => setConfig({ ...config, gitSshRewrite: value })} />
                <ToggleRow label="应用内 GitHub 链接自动加速" desc="对话与文档里的 GitHub 链接点击时自动走当前网关" checked={config.autoAccelerateLinks} onChange={(value) => setConfig({ ...config, autoAccelerateLinks: value })} />
              </div>
            </div>
            <div className="mx-advanced__group">
              <h3>Shell 配置文件</h3>
              <div className="mx-shell">
                <code>{status.shellPath || plan?.shellPath || '自动探测'}</code>
                <input className="input input--sm" value={config.shellPath} placeholder="留空自动探测" aria-label="Shell 配置文件路径"
                  onChange={(event) => setConfig({ ...config, shellPath: event.target.value })} />
                <Button size="sm" disabled={blocked} onClick={() => setConfig({ ...config, shellPath: '' })}>自动</Button>
              </div>
            </div>
            {plan?.conflicts.length ? (
              <div className="mx-advanced__group">
                <button type="button" className="mx-conflict__toggle" onClick={() => setShowConflicts((value) => !value)}>
                  <AlertIcon size={14} /> 检测到 {plan.conflicts.length} 项已手动配置，应用后由托管区块接管（原值已备份）
                  <ChevronRightIcon size={13} className={showConflicts ? 'is-open' : ''} />
                </button>
                {showConflicts ? <ul className="mx-conflict__list">{plan.conflicts.map((item) => <li key={item}>{item}</li>)}</ul> : null}
              </div>
            ) : null}
            <div className="mx-advanced__group">
              <button type="button" className="mx-preview__toggle" onClick={() => setShowPreview((value) => !value)}>
                <ChevronRightIcon size={13} className={showPreview ? 'is-open' : ''} /> 查看将要执行的命令（{plan?.envLines.length ?? 0} 项环境变量）
              </button>
              {showPreview ? <pre className="mx-preview__code">{planStale || planPending ? '正在生成最新计划…' : plan?.preview ?? '展开高级设置后自动生成'}</pre> : null}
            </div>
            <div className="mx-advanced__actions">
              <Button variant="primary" size="sm" loading={busy === 'apply'} disabled={!dirty || blocked} onClick={() => void applyWith(config, '应用更改')}>应用更改</Button>
              <Button size="sm" disabled={!plan || planStale || planPending || blocked} onClick={() => void exportScript()}><DownloadIcon size={13} /> 导出脚本</Button>
              <Button size="sm" disabled={blocked} onClick={() => setConfirm({ kind: 'official' })}>恢复官方源</Button>
              <Button size="sm" disabled={blocked} onClick={() => setConfirm({ kind: 'restore' })}><RefreshIcon size={13} /> 回滚上次</Button>
            </div>
          </div>
        ) : null}
      </section>

      {actions.length > 0 ? (
        <section className="mx-result">
          <div className="mx-result__head">
            <h3>最近一次执行结果</h3>
            <span>{actions.filter((action) => action.status === 'ok').length} 成功 · {actions.filter((action) => action.status === 'failed').length} 失败 · {actions.filter((action) => action.status === 'skipped').length} 跳过</span>
          </div>
          <div className="mx-result__list">
            {actions.map((action, index) => (
              <div key={`${action.step}-${index}`} className="mx-result__row">
                <span className={`mx-result__dot mx-result__dot--${action.status}`} />
                <strong>{action.step}</strong><span title={action.detail}>{action.detail}</span>
                <Badge tone={action.status === 'ok' ? 'success' : action.status === 'failed' ? 'danger' : 'neutral'}>
                  {action.status === 'ok' ? '成功' : action.status === 'failed' ? '失败' : '跳过'}
                </Badge>
              </div>
            ))}
          </div>
        </section>
      ) : null}

      <div className="mx-footnote"><InfoIcon size={13} /> 配置只写入托管区块并自动备份；加速网关是第三方公益服务，请勿用于登录账号或传输敏感信息。部分网关不代理 GitHub 首页，请从仓库 / Release / Raw 链接进入。</div>

      <ConfirmDialog open={confirm?.kind === 'official'} onOpenChange={(open) => { if (!open) setConfirm(null) }}
        title="恢复官方源" description="移除写入的 Shell / Git / Homebrew 配置，恢复直连。备份会保留，可随时重新应用。"
        confirmText="确认恢复" destructive onConfirm={() => void applyWith(officialConfig(config), '恢复官方源')} />
      <ConfirmDialog open={confirm?.kind === 'restore'} onOpenChange={(open) => { if (!open) setConfirm(null) }}
        title="回滚上次配置" description="移除托管区块，并恢复上次应用时的 Shell、Git 与 Homebrew 远端。"
        confirmText="确认回滚" destructive onConfirm={() => void doRestore()} />
      <ConfirmDialog open={confirm?.kind === 'clean'} onOpenChange={(open) => { if (!open) setConfirm(null) }}
        title="清理 Homebrew 缓存"
        description={cleanDownloads ? `执行 brew cleanup --prune=all，并把 ${cache?.path ?? '缓存目录'}/downloads 移到废纸篓（可恢复）。` : '执行 brew cleanup --prune=all，只清理过期缓存，不触碰下载缓存。'}
        confirmText="确认清理" destructive onConfirm={() => void doClean()} />
    </div>
  )
}
