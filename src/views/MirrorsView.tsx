import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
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
  ActivityIcon,
  AlertIcon,
  BoxIcon,
  ChevronRightIcon,
  ClockIcon,
  CopyIcon,
  DownloadIcon,
  GlobeIcon,
  ServerIcon,
  InfoIcon,
  RefreshIcon,
  SearchIcon,
  TrashIcon,
  WrenchIcon,
  ZapIcon,
} from '../components/ui/icons'
import { Badge, Button, EmptyState } from '../components/ui/primitives'
import { PageFrame } from '../components/layout/PageFrame'
import { Switch } from '../components/ui/Switch'
import { ConfirmDialog } from '../components/ui/Dialog'
import { BaseButton } from "../components/ui/BaseButton"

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

/** 高级开关的说明直接可见：tooltip 对触摸/键盘用户不可达，容易误开写 ~/.zshrc 等选项。 */
function ToggleRow({ label, desc, checked, onChange }: { label: string; desc?: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <div className="mx-toggle">
      <span className="mx-toggle__main">
        <span className="mx-toggle__label">{label}</span>
        {desc ? <span className="mx-toggle__desc">{desc}</span> : null}
      </span>
      <Switch label={label} checked={checked} onCheckedChange={onChange} />
    </div>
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
      <div className="mx-skeleton__head"><span /><span /></div>
      <div className="mx-skeleton__bar" />
      <div className="mx-skeleton__card" />
      <div className="mx-skeleton__card" />
      <div className="mx-skeleton__card" />
    </div>
  )
}

export function MirrorsView() {
  const toast = useUiStore((s) => s.toast)
  const setDockHealth = useUiStore((s) => s.setDockHealth)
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
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [showPreview, setShowPreview] = useState(false)
  const [showConflicts, setShowConflicts] = useState(false)
  const [cleanDownloads, setCleanDownloads] = useState(false)
  const [confirm, setConfirm] = useState<{ kind: 'official' | 'restore' | 'clean' | 'full' } | null>(null)
  const [planSignature, setPlanSignature] = useState('')
  const [planPending, setPlanPending] = useState(false)
  const loadedRef = useRef(false)
  const autoProbeRef = useRef('')

  // 只有真实失败（加载/缓存错误、测速不可达、应用动作失败）才点亮 Dock 指示点；
  // 待应用的配置改动不算异常，避免正常编辑时满屏红点。
  const mirrorFault = !!loadError || !!cacheError
    || Object.values(probes).some((probe) => !probe.ok)
    || actions.some((action) => action.status === 'failed')
  useEffect(() => { setDockHealth({ mirrors: mirrorFault }) }, [mirrorFault, setDockHealth])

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
  const setView = useUiStore((s) => s.setView)
  const [leaveOpen, setLeaveOpen] = useState(false)
  const [pendingLeaveView, setPendingLeaveView] = useState<Parameters<typeof setView>[0] | null>(null)

  useEffect(() => {
    if (!dirty) {
      setViewGuard(null)
      return
    }
    // 有未应用更改时拦截切视图，用应用内确认框替代阻塞式 window.confirm。
    setViewGuard((view) => {
      setPendingLeaveView(view)
      setLeaveOpen(true)
      return false
    })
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
      if (failed.length) {
        toast('error', `${label}部分失败（${failed.length}/${result.actions.length}）：${failed[0].detail}${failed.length > 1 ? ` 等 ${failed.length} 项` : ''}`)
      }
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
    const all = [...new Set(urls.filter(Boolean))]
    if (all.length === 0) return
    const unique = all.slice(0, 24)
    if (all.length > unique.length) {
      toast('info', `镜像较多，本次只测速前 ${unique.length} 个（共 ${all.length} 个）`)
    }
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

  if (loading && !catalog) {
    return (
      <PageFrame title="网络与换源" desc="GitHub 加速与开发工具国内源统一管理，只写入托管区块，随时可回滚。">
        <MirrorsSkeleton />
      </PageFrame>
    )
  }
  if (loadError || !catalog || !status || !config) {
    return (
      <PageFrame title="网络与换源" desc="GitHub 加速与开发工具国内源统一管理，只写入托管区块，随时可回滚。">
        <EmptyState
          icon={<GlobeIcon size={20} />}
          title="暂时无法读取网络配置"
          description={loadError || '请稍后重试。已有配置不会被修改。'}
          action={<Button variant="primary" loading={loading} onClick={() => void loadBootstrap()}><RefreshIcon size={14} /> 重新加载</Button>}
        />
      </PageFrame>
    )
  }

  return (
    <PageFrame
      title="网络与换源"
      desc="GitHub 加速与开发工具国内源统一管理，只写入托管区块，随时可回滚。"
      actions={
        <>
          <Button variant="primary" loading={busy === 'full'} disabled={blocked} onClick={() => setConfirm({ kind: 'full' })}>
            <ZapIcon size={14} /> 一键全量配置
          </Button>
          <Button variant="outline" disabled={blocked} onClick={() => setConfirm({ kind: 'official' })}>恢复官方源</Button>
        </>
      }
    >

        <div className="mx-overview" aria-label="当前状态">
          <div className="mx-overview__card">
            <span className="mx-overview__ico"><GlobeIcon size={14} /></span>
            <span className="mx-overview__key">GitHub 加速</span>
            <strong className={githubOn ? 'is-on' : ''}>{githubOn ? presetLabel('github') : '未启用'}</strong>
          </div>
          <div className="mx-overview__card">
            <span className="mx-overview__ico"><ServerIcon size={14} /></span>
            <span className="mx-overview__key">国内源已配置</span>
            <strong>{configuredCount} <small>/ 7</small></strong>
          </div>
          <div className="mx-overview__card">
            <span className="mx-overview__ico"><BoxIcon size={14} /></span>
            <span className="mx-overview__key">Homebrew</span>
            <strong>{status.brewInstalled ? (brewOn ? presetLabel('homebrew') : '官方源') : '未检测到'}</strong>
          </div>
          <div className="mx-overview__card">
            <span className="mx-overview__ico"><ClockIcon size={14} /></span>
            <span className="mx-overview__key">最近应用</span>
            <strong>{formatApplied(status.appliedAt)}</strong>
          </div>
          <div className="mx-overview__status">
            <Badge tone={dirty ? 'warning' : 'success'}>{dirty ? '有未应用更改' : '已应用'}</Badge>
            <span title={`已保留 ${status.backupCount} 份备份${status.restoredAt ? ' · 最近已回滚' : ''}`}><ClockIcon size={12} /> {status.backupCount} 份备份</span>
          </div>
        </div>

        {dirty ? (
          <div className="mx-dirty" role="status">
            <span className="mx-dirty__icon"><AlertIcon size={14} /></span>
            <strong className="mx-dirty__count">{pendingChanges.length} 项更改尚未应用</strong>
            <span className="mx-dirty__list">{pendingChanges.slice(0, 4).join('、')}{pendingChanges.length > 4 ? ` 等 ${pendingChanges.length} 项` : ''}</span>
            <span className="mx-dirty__actions">
              <Button size="sm" disabled={blocked} onClick={() => setConfig(status.config)}>撤销</Button>
              <Button size="sm" variant="primary" loading={busy === 'apply'} disabled={blocked} onClick={() => void applyWith(config, '应用更改')}>应用更改</Button>
            </span>
          </div>
        ) : null}

        <section className="mx-panel mx-panel--gh">
          <div className="mx-panel__head">
            <div className="mx-panel__title">
              <span className="mx-panel__ico"><GlobeIcon size={14} /></span>
              <div>
                <h2>GitHub 加速</h2>
                <p>粘贴链接，走当前网关加速打开仓库、Release 与 Raw 文件。</p>
              </div>
            </div>
            <ProbeBadge result={ghProbe} loading={probing} />
          </div>
          <div className="mx-gh__input">
            <div className="mx-gh__field">
              <SearchIcon size={14} />
              <input className="input" value={ghInput} placeholder="github.com 链接，或 user/repo"
                aria-label="GitHub 链接" onChange={(event) => setGhInput(event.target.value)}
                onKeyDown={(event) => { if (event.key === 'Enter' && accelerated) openExternal(accelerated) }} />
            </div>
            <Button variant="primary" disabled={!accelerated || blocked} onClick={() => openExternal(accelerated)}>加速打开</Button>
            <BaseButton type="button" className="mx-icon-btn" title="复制加速链接" aria-label="复制加速链接" disabled={!accelerated || blocked}
              onClick={() => accelerated && void navigator.clipboard.writeText(accelerated).then(() => toast('success', '加速链接已复制')).catch(() => toast('error', '复制失败，请手动复制'))}>
              <CopyIcon size={14} />
            </BaseButton>
          </div>
          {ghInput && accelerated ? (
            <div className="mx-gh__result"><span>加速地址</span><code title={accelerated}>{accelerated}</code></div>
          ) : ghInput && githubHomeInput ? (
            <div className="mx-gh__error" role="alert"><AlertIcon size={12} /> 网关不代理 GitHub 首页，请粘贴仓库 / Release / Raw 链接，或点「官网直连」。</div>
          ) : ghInput ? (
            <div className="mx-gh__error" role="alert"><AlertIcon size={12} /> 这不是 GitHub 链接，仅支持 github.com / raw / gist。</div>
          ) : (
            <div className="mx-gh__empty">支持仓库 / Release / Raw，也可输入 <code>octocat/Hello-World</code>。</div>
          )}
          <div className="mx-gh__gateway">
            <div className="mx-gh__gateway-main">
              <label htmlFor="mx-github-source">加速网关</label>
              <select id="mx-github-source" className="input input--sm" value={config.github} onChange={(event) => setSource('github', event.target.value)}>
                {githubPresets.map((preset) => <option key={preset.id} value={preset.id}>{preset.label}</option>)}
                <option value="custom">自定义地址</option>
              </select>
              {config.github === 'custom' ? (
                <input className="input input--sm" value={config.custom.github ?? ''} placeholder="https://proxy.example.com"
                  aria-label="自定义 GitHub 网关" onChange={(event) => setConfig((prev) => prev ? { ...prev, custom: { ...prev.custom, github: event.target.value } } : prev)} />
              ) : null}
            </div>
            <div className="mx-gh__gateway-actions">
              <Button size="sm" variant="outline" loading={busy === 'probe'} disabled={blocked || !githubProbeUrl} onClick={() => void runProbe([githubProbeUrl])}><ActivityIcon size={12} /> 测速</Button>
              <Button size="sm" variant="outline" loading={busy === 'autoGithub'} disabled={blocked} onClick={() => void autoPickGithub()}><ZapIcon size={12} /> 自动优选</Button>
              {config.github !== status.config.github ? <Badge tone="warning">未应用</Badge> : null}
            </div>
          </div>
          <div className="mx-gh__links">
            <span>常用</span>
            <BaseButton type="button" onClick={() => openExternal(accelerateGithubUrl('https://github.com/octocat/Hello-World', githubPrefix) ?? 'https://github.com/octocat/Hello-World')}>示例仓库</BaseButton>
            <BaseButton type="button" onClick={() => openExternal(accelerateGithubUrl('https://raw.githubusercontent.com/octocat/Hello-World/master/README', githubPrefix) ?? '')}>Raw 示例</BaseButton>
            <BaseButton type="button" onClick={() => openExternal(accelerateGithubUrl('https://github.com/octocat/Hello-World/releases', githubPrefix) ?? '')}>Release 示例</BaseButton>
            <BaseButton type="button" onClick={() => openExternal('https://github.com')}>官网直连</BaseButton>
          </div>
        </section>

        <section className="mx-panel mx-panel--srcs">
          <div className="mx-panel__head">
            <div className="mx-panel__title">
              <span className="mx-panel__ico"><ServerIcon size={14} /></span>
              <div>
                <h2>国内源</h2>
                <p>为各开发工具选择国内镜像，配置只写入托管区块。</p>
              </div>
            </div>
            <Button size="sm" variant="ghost" loading={busy === 'probe'} disabled={blocked} onClick={() => void runProbe(catalog.presets.map((preset) => preset.probe))}><ActivityIcon size={12} /> 测速全部</Button>
          </div>
          <div className="mx-srcs">
            {catalog.categories.filter((category) => category.id !== 'github').map((category) => {
              const id = currentId(category.id)
              const preset = catalog.presets.find((item) => item.category === category.id && item.id === id)
              const probe = preset ? probeOf(preset.probe) : undefined
              return (
                <div className="mx-src" key={category.id}>
                  <div className="mx-src__info">
                    <span className={`mx-src__dot ${id === 'official' ? '' : 'is-on'}`} />
                    <div className="mx-src__labels">
                      <span className="mx-src__name">{category.label}</span>
                      <span className="mx-src__desc">{category.desc}</span>
                    </div>
                  </div>
                  <div className="mx-src__controls">
                    <select className="input input--sm mx-src__select" id={`mx-source-${category.id}`} aria-label={`${category.label}源`} value={id} onChange={(event) => setSource(category.id, event.target.value)}>
                      {catalog.presets.filter((item) => item.category === category.id).map((item) => <option key={item.id} value={item.id}>{item.label}</option>)}
                      <option value="custom">自定义地址</option>
                    </select>
                    <span className={`mx-src__probe${probe ? probe.ok ? ' is-ok' : ' is-bad' : ''}`} title={probe ? probe.error || `${probe.url} · HTTP ${probe.status}` : undefined}>
                      {probe ? (probe.ok ? `${probe.latencyMs}ms` : '不可达') : busy === 'probe' && probing && preset ? '…' : ''}
                    </span>
                    {preset ? (
                      <BaseButton type="button" className="mx-icon-btn" title={`测速 ${category.label}`} aria-label={`测速 ${category.label}`} disabled={blocked} onClick={() => void runProbe([preset.probe])}><ActivityIcon size={12} /></BaseButton>
                    ) : <span className="mx-src__slot" aria-hidden="true" />}
                  </div>
                  {id === 'custom' ? (
                    <input className="input input--sm mx-src__custom" value={config.custom[category.id] ?? ''} placeholder="https://mirror.example.com"
                      aria-label={`${category.label}自定义地址`} onChange={(event) => setConfig((prev) => prev ? { ...prev, custom: { ...prev.custom, [category.id]: event.target.value } } : prev)} />
                  ) : null}
                </div>
              )
            })}
          </div>
        </section>

        <section className="mx-panel mx-panel--cache">
          <div className="mx-panel__head">
            <div className="mx-panel__title">
              <span className="mx-panel__ico"><TrashIcon size={14} /></span>
              <div>
                <h2>Homebrew 缓存</h2>
                <p>清理过期缓存可释放磁盘空间，下载残留会先移到废纸篓。</p>
              </div>
            </div>
          </div>
          <div className="mx-cache">
            <strong className="mx-cache__size">{cache?.exists ? formatBytes(cache.bytes) : '—'}</strong>
            <span className="mx-cache__meta">{cache?.exists ? `${cache.fileCount} 个文件` : '未检测到缓存'}</span>
            <code className="mx-cache__path" title={cache?.exists ? cache.path : cacheError || '未检测到 Homebrew 缓存'}>{cache?.exists ? cache.path : cacheError}</code>
            <span className="mx-cache__tools">
              <Button size="sm" variant="ghost" disabled={blocked} onClick={() => {
                setBusy('cache')
                void ipc.mirrorCacheScan().then((next) => { setCache(next); setCacheError('') }).catch((error) => setCacheError(errorMessage(error))).finally(() => setBusy(''))
              }}><RefreshIcon size={12} /> 刷新</Button>
              <Button size="sm" variant="danger" disabled={!cache?.exists || blocked} onClick={() => setConfirm({ kind: 'clean' })}><TrashIcon size={12} /> 清理缓存</Button>
            </span>
          </div>
          <ToggleRow label="同时清理下载残留" desc="移到废纸篓，可恢复；仅清理 Homebrew 判定过期的缓存。" checked={cleanDownloads} onChange={setCleanDownloads} />
        </section>

        <section className="mx-advanced">
          <BaseButton type="button" className="mx-advanced__toggle" onClick={() => setAdvancedOpen((value) => !value)} aria-expanded={advancedOpen}>
            <span><WrenchIcon size={14} /> 高级设置</span>
            <ChevronRightIcon size={14} className={advancedOpen ? 'is-open' : ''} />
          </BaseButton>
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
                <div className="mx-shellrow">
                  <code title={status.shellPath || plan?.shellPath || undefined}>{status.shellPath || plan?.shellPath || '自动探测'}</code>
                  <input className="input input--sm" value={config.shellPath} placeholder="留空自动探测" aria-label="Shell 配置文件路径"
                    onChange={(event) => setConfig({ ...config, shellPath: event.target.value })} />
                  <Button size="sm" disabled={blocked} onClick={() => setConfig({ ...config, shellPath: '' })}>自动</Button>
                </div>
              </div>
              {plan?.conflicts.length ? (
                <div className="mx-advanced__group">
                  <BaseButton type="button" className="mx-conflict__toggle" onClick={() => setShowConflicts((value) => !value)}>
                    <AlertIcon size={14} /> 检测到 {plan.conflicts.length} 项已手动配置，应用后由托管区块接管（原值已备份）
                    <ChevronRightIcon size={12} className={showConflicts ? 'is-open' : ''} />
                  </BaseButton>
                  {showConflicts ? <ul className="mx-conflict__list">{plan.conflicts.map((item) => <li key={item}>{item}</li>)}</ul> : null}
                </div>
              ) : null}
              <div className="mx-advanced__group">
                <BaseButton type="button" className="mx-preview__toggle" onClick={() => setShowPreview((value) => !value)}>
                  <ChevronRightIcon size={12} className={showPreview ? 'is-open' : ''} /> 查看将要执行的命令（{plan?.envLines.length ?? 0} 项环境变量）
                </BaseButton>
                {showPreview ? <pre className="mx-preview__code">{planStale || planPending ? '正在生成最新计划…' : plan?.preview ?? '展开高级设置后自动生成'}</pre> : null}
              </div>
              <div className="mx-advanced__actions">
                <Button variant="primary" size="sm" loading={busy === 'apply'} disabled={!dirty || blocked} onClick={() => void applyWith(config, '应用更改')}>应用更改</Button>
                <Button size="sm" disabled={!plan || planStale || planPending || blocked} onClick={() => void exportScript()}><DownloadIcon size={12} /> 导出脚本</Button>
                <Button size="sm" disabled={blocked} onClick={() => setConfirm({ kind: 'restore' })}><RefreshIcon size={12} /> 回滚上次</Button>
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

        <div className="mx-footnote"><InfoIcon size={12} /> 配置只写入托管区块并自动备份；加速网关是第三方公益服务，请勿用于登录账号或传输敏感信息。</div>

      <ConfirmDialog open={confirm?.kind === 'full'} onOpenChange={(open) => { if (!open) setConfirm(null) }}
        title="一键全量配置" description="将把推荐配置写入 Shell（~/.zshrc）、Git 与 Homebrew 远端，并备份现有配置。随时可回滚或恢复官方源。"
        confirmText="确认应用" destructive={false} tone="info" onConfirm={() => applyWith(recommendedConfig(config), '一键全量配置')} />
      <ConfirmDialog open={confirm?.kind === 'official'} onOpenChange={(open) => { if (!open) setConfirm(null) }}
        title="恢复官方源" description="移除写入的 Shell / Git / Homebrew 配置，恢复直连。备份会保留，可随时重新应用。"
        confirmText="确认恢复" destructive onConfirm={() => applyWith(officialConfig(config), '恢复官方源')} />
      <ConfirmDialog open={confirm?.kind === 'restore'} onOpenChange={(open) => { if (!open) setConfirm(null) }}
        title="回滚上次配置" description="移除托管区块，并恢复上次应用时的 Shell、Git 与 Homebrew 远端。"
        confirmText="确认回滚" destructive onConfirm={() => doRestore()} />
      <ConfirmDialog open={confirm?.kind === 'clean'} onOpenChange={(open) => { if (!open) setConfirm(null) }}
        title="清理 Homebrew 缓存"
        description={cleanDownloads ? `执行 brew cleanup --prune=all，并把 ${cache?.path ?? '缓存目录'}/downloads 移到废纸篓（可恢复）。` : '执行 brew cleanup --prune=all，只清理过期缓存，不触碰下载缓存。'}
        confirmText="确认清理" destructive onConfirm={() => doClean()} />
      <ConfirmDialog
        open={leaveOpen}
        onOpenChange={(open) => {
          setLeaveOpen(open)
          if (!open) setPendingLeaveView(null)
        }}
        title="放弃未应用的网络配置？"
        description="当前修改尚未保存，离开后这些更改将丢失。"
        confirmText="放弃并离开"
        tone="warning"
        onConfirm={async () => {
          setLeaveOpen(false)
          const target = pendingLeaveView
          setPendingLeaveView(null)
          // 先撤销未应用修改并解除守卫，再执行跳转，避免守卫再次拦截。
          if (status) setConfig(status.config)
          setViewGuard(null)
          if (target) setView(target)
        }}
      />
    </PageFrame>
  )
}
