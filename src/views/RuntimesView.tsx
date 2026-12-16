import { useCallback, useEffect, useRef, useState } from 'react'
import { errorMessage, ipc } from '../lib/ipc'
import type {
  ArchSupport,
  RuntimeConfig,
  RuntimeInfo,
  RuntimeInstallEvent,
  RuntimeVersionOption,
  ServiceProbeResult,
} from '../lib/types'
import { formatBytes } from '../lib/utils'
import { isCustomRuntimeVersion, isRuntimeOutdated, isVersionUnknown } from '../lib/runtimeVersion'
import { useRuntimeStore } from '../stores/runtime'
import { useUiStore } from '../stores/ui'
import {
  ActivityIcon,
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
  CpuIcon,
  DownloadIcon,
  RefreshIcon,
  ServerIcon,
  WrenchIcon,
} from '../components/ui/icons'
import { Badge, Button, Field } from '../components/ui/primitives'
import { Switch } from '../components/ui/Switch'

type Tab = 'engines' | 'network' | 'service'

const TABS: Array<{ id: Tab; label: string; desc: string; icon: typeof CpuIcon }> = [
  { id: 'engines', label: '运行时状态', desc: '版本与一键安装', icon: CpuIcon },
  { id: 'network', label: '镜像与版本', desc: '国内外网络适配', icon: WrenchIcon },
  { id: 'service', label: '服务连接', desc: '外部服务探测', icon: ServerIcon },
]

function defaultVersionFor(id: string, config: RuntimeConfig): string {
  if (id === 'mistralrs') return config.mistralrsVersion
  if (id === 'onnx') return config.onnxVersion
  if (id === 'mlx') return config.mlxVersion || '最新版'
  if (id === 'mlx-vlm') return config.mlxVlmVersion || '最新版'
  return ''
}

/** Qwen4 / 新分词器需要的 llama.cpp 最低构建号（与后端一致）。 */
const LLAMACPP_MIN_BUILD = 12973

/** 安装进度的展示态：按「运行时 id」记录，点某一版本只更新它自己。 */
interface InstallProgress {
  phase: string
  percent: number
  received: number
  total: number
  speedBps: number
  message?: string
}

const PHASE_LABEL: Record<string, string> = {
  download: '正在下载',
  extract: '正在解压',
  install: '正在安装',
  prepare: '正在准备',
  failed: '安装失败',
}

/** 与后端 version_sort_key 一致：bNNNN 直接取构建号，语义化版本按段编码。 */
function versionKey(version: string): number {
  const raw = version.trim()
  if (/^[bB]\d+/.test(raw)) {
    return Number(raw.match(/^\D*(\d+)/)?.[1] ?? 0)
  }
  if (/^\d+$/.test(raw)) return Number(raw)
  const parts = (raw.match(/\d+/g) ?? []).slice(0, 4).map((part) => Math.min(Number(part), 9999))
  if (parts.length === 0) return 0
  return parts.reduce((key, part, index) => key + part * 10000 ** (3 - index), 0)
}

export function RuntimesView() {
  const config = useRuntimeStore((s) => s.config)
  const loadConfig = useRuntimeStore((s) => s.load)
  const save = useRuntimeStore((s) => s.save)
  const applyDomesticPreset = useRuntimeStore((s) => s.useDomesticPreset)
  const resetNetwork = useRuntimeStore((s) => s.resetNetwork)
  const toast = useUiStore((s) => s.toast)

  const [tab, setTab] = useState<Tab>('engines')
  const [infos, setInfos] = useState<RuntimeInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [checking, setChecking] = useState(false)
  const [checkSlow, setCheckSlow] = useState(false)
  // 安装中按「具体版本」隔离：点 b13359 只让它的按钮转圈，其它按钮保持可点。
  const [busyKey, setBusyKey] = useState('')
  const [installProgress, setInstallProgress] = useState<InstallProgress | null>(null)
  const [probes, setProbes] = useState<Record<string, ServiceProbeResult>>({})
  const [probeBusy, setProbeBusy] = useState('')
  const [versionDraft, setVersionDraft] = useState<Record<string, string>>({})
  const [archs, setArchs] = useState<ArchSupport[]>([])
  const [archQuery, setArchQuery] = useState('')
  const [expandedId, setExpandedId] = useState('')
  // 所有可安装运行时共用同一套实时版本列表（后端按 id 缓存），失败只提示该行。
  const [versions, setVersions] = useState<Record<string, RuntimeVersionOption[]>>({})
  const [versionsLoadingId, setVersionsLoadingId] = useState('')
  const [versionsError, setVersionsError] = useState<Record<string, string>>({})
  const autoChecked = useRef(false)
  const versionsLoaded = useRef(false)

  const refresh = useCallback(async () => {
    setLoading(true)
    try {
      setInfos(await ipc.runtimeList())
    } catch (error) {
      toast('error', `读取运行时状态失败: ${errorMessage(error)}`)
    } finally {
      setLoading(false)
    }
  }, [toast])

  // 每个运行时的可安装版本都实时拉取（llama.cpp 走 atom，pip 类走配置的镜像），
  // 后端按 id 缓存 10 分钟；静默失败，只在该行显示提示与手动刷新入口。
  const loadVersions = useCallback(async (id: string, force = false) => {
    if (!force && versions[id]?.length) return
    setVersionsLoadingId(id)
    setVersionsError((prev) => ({ ...prev, [id]: '' }))
    try {
      const items = await ipc.runtimeVersions(id)
      setVersions((prev) => ({ ...prev, [id]: items }))
    } catch (error) {
      setVersionsError((prev) => ({ ...prev, [id]: errorMessage(error) }))
    } finally {
      setVersionsLoadingId('')
    }
  }, [versions])

  // 后台静默检查：进页面自动触发时用，不占用按钮转圈、不弹 toast，避免用户
  // 「什么都没干却看到一直在转」。手动点按钮才给完整反馈。
  const checkUpdates = useCallback(async (opts?: { silent?: boolean }) => {
    const silent = opts?.silent === true
    if (!silent) {
      setChecking(true)
      setCheckSlow(false)
    }
    // 超过 3 秒还没完成就提示正在走镜像源，让用户知道「在动，不是卡死」。
    const slowTimer = silent ? null : window.setTimeout(() => setCheckSlow(true), 3000)
    try {
      setInfos(await ipc.runtimeCheckUpdates())
      void loadConfig()
      if (!silent) toast('success', '版本检查完成')
    } catch (error) {
      if (!silent) toast('error', `检查更新失败: ${errorMessage(error)}`)
    } finally {
      if (slowTimer !== null) window.clearTimeout(slowTimer)
      setCheckSlow(false)
      if (!silent) setChecking(false)
    }
  }, [loadConfig, toast])

  useEffect(() => {
    void loadConfig()
    let active = true
    void ipc.runtimeList()
      .then((items) => { if (active) setInfos(items) })
      .catch((error) => toast('error', `读取运行时状态失败: ${errorMessage(error)}`))
      .finally(() => { if (active) setLoading(false) })
    return () => { active = false }
  }, [loadConfig, toast])

  useEffect(() => {
    if (autoChecked.current || !config.autoCheck || loading) return
    autoChecked.current = true
    // 自动检查静默进行：不转圈、不弹窗，只在拿到新版本后刷新列表。
    void checkUpdates({ silent: true })
  }, [checkUpdates, config.autoCheck, loading])

  // 进入「运行时状态」页时静默拉一次所有运行时的实时版本；后端有缓存，
  // 重复打开页面不会反复打网络。失败不弹窗，展开面板里给出刷新入口。
  useEffect(() => {
    if (tab !== 'engines' || versionsLoaded.current || infos.length === 0) return
    versionsLoaded.current = true
    void Promise.resolve().then(() => {
      for (const info of infos) {
        if (info.canInstall) void loadVersions(info.id)
      }
    })
  }, [tab, infos, loadVersions])

  // 架构清单只依赖本机运行时的 models 目录，进入本页拉一次即可。
  useEffect(() => {
    if (tab !== 'engines') return
    let active = true
    void ipc.runtimeArchSupport()
      .then((items) => { if (active) setArchs(items) })
      .catch((error) => toast('error', `读取架构支持失败: ${errorMessage(error)}`))
    return () => { active = false }
  }, [tab, toast])

  const install = async (info: RuntimeInfo, requestedVersion?: string, mode: 'upgrade' | 'install' = 'install') => {
    if (!info.canInstall) return
    // 升级语义：明确安装在线检查到的最新版，绝不能用「版本锁定」里的旧值，
    // 否则 MLX-VLM 锁定 0.8.4、latest 是 0.8.5 时点升级会退回 0.8.4。
    // 重装/指定版本才走草稿或锁定值。
    const version = (mode === 'upgrade' && info.latest)
      ? info.latest.trim()
      : requestedVersion?.trim() || versionDraft[info.id]?.trim() || undefined
    // busyKey 精确到一个版本，避免同一行所有「安装」按钮一起转圈。
    const key = `${info.id}:${version ?? 'default'}`
    if (busyKey) return // 同一时刻只允许一个安装，防止误触重复下载
    setBusyKey(key)
    setInstallProgress(null)
    const onEvent = (event: RuntimeInstallEvent) => {
      if (event.event === 'starting') {
        setInstallProgress({
          phase: 'prepare',
          percent: 0,
          received: 0,
          total: 0,
          speedBps: 0,
          message: event.data.message,
        })
      } else if (event.event === 'progress') {
        setInstallProgress({
          phase: event.data.phase,
          percent: event.data.percent,
          received: event.data.received,
          total: event.data.total,
          speedBps: event.data.speedBps,
          message: event.data.message,
        })
      } else if (event.event === 'failed') {
        setInstallProgress({
          phase: 'failed',
          percent: 0,
          received: 0,
          total: 0,
          speedBps: 0,
          message: event.data.message,
        })
      }
    }
    try {
      const updated = await ipc.runtimeInstall(info.id, version, onEvent)
      setInfos((prev) => prev.map((item) => (item.id === updated.id ? updated : item)))
      toast('success', `${info.name} 已安装 / 更新（${updated.version || version || '最新'}）`)
    } catch (error) {
      toast('error', `安装失败: ${errorMessage(error)}`)
    } finally {
      setBusyKey('')
      setInstallProgress(null)
    }
  }

  // 架构查询：输入 model_type 即时过滤；留空时展示「只有 mlx-vlm 有」的那批。
  // 两个运行时的命名不统一（mlx-lm 用 lfm2-vl，mlx-vlm 用 lfm2_vl），查询时
  // 把连字符与下划线视作等价，避免同一架构因为写法不同而搜不到。
  const normalizeArch = (value: string) => value.trim().toLowerCase().replace(/-/g, '_')
  const archKeyword = normalizeArch(archQuery)
  const archMatches = archKeyword
    ? archs.filter((item) => normalizeArch(item.modelType).includes(archKeyword))
    : archs.filter((item) => item.vlmOnly)
  const archLmCount = archs.filter((item) => item.mlxLm).length
  const archVlmCount = archs.filter((item) => item.mlxVlm).length

  const probe = async (id: string) => {
    setProbeBusy(id)
    try {
      const result = await ipc.runtimeProbeService(id)
      setProbes((prev) => ({ ...prev, [id]: result }))
    } catch (error) {
      toast('error', `探测失败: ${errorMessage(error)}`)
    } finally {
      setProbeBusy('')
    }
  }

  const pinned = (
    id: keyof Pick<RuntimeConfig, 'mistralrsVersion' | 'mlxVersion' | 'mlxVlmVersion' | 'onnxVersion'>,
    label: string,
    hint: string,
  ) => (
    <Field key={id} label={label} hint={hint}>
      <input
        className="input"
        defaultValue={config[id]}
        placeholder="留空使用默认版本"
        onBlur={(event) => {
          const value = event.target.value.trim()
          if (value !== config[id]) void save({ [id]: value })
        }}
      />
    </Field>
  )

  return (
    <div className="settings-view runtimes-view">
      <div className="settings-view__head">
        <div>
          <h1>运行时中心</h1>
        </div>
        <Button variant="ghost" size="sm" onClick={() => void refresh()} disabled={loading}>
          <RefreshIcon size={14} />刷新
        </Button>
      </div>

      <div className="runtime-tabs" role="tablist" aria-label="运行时中心分区">
        {TABS.map((item) => {
          const Icon = item.icon
          return (
            <button
              key={item.id}
              type="button"
              role="tab"
              aria-selected={tab === item.id}
              className={`runtime-tab${tab === item.id ? ' runtime-tab--active' : ''}`}
              onClick={() => setTab(item.id)}
            >
              <Icon size={15} />
              <span className="runtime-tab__text"><strong>{item.label}</strong><small>{item.desc}</small></span>
            </button>
          )
        })}
      </div>

      <div className="settings-view__content">
        {tab === 'engines' ? (
          <>
            <section className="settings-section">
              <div className="settings-section__head">
                <div><h2>推理引擎</h2></div>
                <div className="settings-section__action runtime-head__tools">
                  <span className="runtime-head__check muted">
                    {checking && checkSlow
                      ? '网络较慢，正在尝试镜像源…'
                      : config.lastCheckAt ? `上次检查 ${config.lastCheckAt}` : '尚未检查'}
                  </span>
                  <label className="runtime-head__auto">
                    <span>自动检查</span>
                    <Switch checked={config.autoCheck} label="自动检查更新" onCheckedChange={(value) => void save({ autoCheck: value })} />
                  </label>
                  <Button variant="ghost" size="sm" loading={checking} disabled={checking} onClick={() => void checkUpdates()}>
                    {checking ? '检查中' : <><RefreshIcon size={14} />检查更新</>}
                  </Button>
                </div>
              </div>
              {/* 引擎列表：主行保持「状态点 + 名称/版本 + 右贴操作」，
                  版本管理改为整行下方独立展开区块，不再挤在右侧窄列里。 */}
              <div className="settings-card runtime-rows">
                {infos.map((info) => {
                  const outdated = isRuntimeOutdated(info)
                  const custom = info.installed && isCustomRuntimeVersion(info.version)
                  const unknown = info.installed && isVersionUnknown(info.version)
                  // 版本读取失败也要给一个可恢复的操作入口（重装即可重新探测）。
                  const needsAction = !info.installed || outdated || unknown
                  const tone = !info.installed || unknown || custom ? 'neutral' : outdated ? 'warning' : 'success'
                  const expanded = expandedId === info.id
                  const versionItems = versions[info.id] ?? []
                  const versionError = versionsError[info.id] ?? ''
                  const showProgress = busyKey.startsWith(`${info.id}:`) && installProgress
                  const upgradeKey = `${info.id}:${info.latest?.trim() || 'default'}`
                  return (
                    <div className={`runtime-engine${expanded ? ' runtime-engine--open' : ''}`} key={info.id}>
                      <div className="runtime-row2">
                        <span className={`rt-dot rt-dot--${tone}`} aria-hidden />
                        <div className="runtime-row2__main">
                          <div className="runtime-row2__title">
                            <strong>{info.name}</strong>
                            {/* 版本独立成徽标并禁止截断，避免 llama-se... 这种看不出版本号的展示 */}
                            <span className={`runtime-row2__ver mono${unknown ? ' is-unknown' : ''}`}>
                              {!info.installed ? '未安装' : unknown ? '版本未知' : info.version}
                            </span>
                            {info.latest && !needsAction && !custom ? (
                              <Badge tone="success">已是最新</Badge>
                            ) : null}
                            {outdated && info.latest ? (
                              <Badge tone="warning">可更新 {info.latest}</Badge>
                            ) : null}
                            {unknown ? <Badge tone="warning">需重装以读取版本</Badge> : null}
                            {custom ? <Badge tone="neutral">自定义版本</Badge> : null}
                          </div>
                          <div className="runtime-row2__meta">
                            {info.path ? (
                              <span className="mono runtime-row2__path" title={`${info.path}${info.sizeBytes > 0 ? ` · ${formatBytes(info.sizeBytes)}` : ''}`}>
                                {info.path}{info.sizeBytes > 0 ? ` · ${formatBytes(info.sizeBytes)}` : ''}
                              </span>
                            ) : null}
                          </div>
                        </div>
                        {info.canInstall ? (
                          <div className="runtime-row2__actions">
                            {needsAction ? (
                              <Button
                                variant={info.installed ? 'outline' : 'primary'}
                                size="sm"
                                loading={busyKey === upgradeKey}
                                onClick={() => void install(info, undefined, 'upgrade')}
                              >
                                {info.installed ? (outdated ? '升级' : '重装') : '安装'}
                              </Button>
                            ) : null}
                            <button
                              type="button"
                              className="runtime-row2__toggle"
                              aria-expanded={expanded}
                              onClick={() => setExpandedId(expanded ? '' : info.id)}
                            >
                              <ChevronDownIcon size={14} className={expanded ? 'rotate' : ''} />
                              版本
                            </button>
                          </div>
                        ) : null}
                      </div>

                      {/* 安装进度：明确展示阶段、百分比、速度，让用户看得见「在真下载」。 */}
                      {showProgress ? (
                        <div className="runtime-install-progress">
                          <div className="runtime-install-progress__head">
                            <span>
                              <strong>{PHASE_LABEL[installProgress.phase] ?? installProgress.phase}</strong>
                              {installProgress.phase === 'download' && installProgress.total > 0
                                ? <span className="mono"> {formatBytes(installProgress.received)} / {formatBytes(installProgress.total)}</span>
                                : null}
                            </span>
                            <span className="mono">
                              {installProgress.phase === 'download'
                                ? `${installProgress.percent.toFixed(0)}%`
                                : installProgress.speedBps > 0
                                  ? formatBytes(installProgress.speedBps) + '/s'
                                  : ''}
                            </span>
                          </div>
                          <div className="runtime-install-progress__bar">
                            <div
                              className={`runtime-install-progress__fill${installProgress.phase !== 'download' ? ' is-indeterminate' : ''}`}
                              style={installProgress.phase === 'download' ? { width: `${installProgress.percent}%` } : undefined}
                            />
                          </div>
                          <div className="runtime-install-progress__hint muted">
                            {installProgress.message
                              ? <span className="mono">{installProgress.message}</span>
                              : installProgress.phase === 'failed'
                                ? '安装失败，请看上方提示'
                                : installProgress.speedBps > 0 && installProgress.phase === 'download'
                                  ? `速度 ${formatBytes(installProgress.speedBps)}/s · 使用配置中的 GitHub 代理`
                                  : installProgress.phase === 'prepare'
                                    ? '正在准备安装环境，请稍候…'
                                    : '正在安装，请稍候…'}
                          </div>
                        </div>
                      ) : null}

                      {expanded && info.canInstall ? (
                        <div className="runtime-version-panel">
                          {info.note ? <p className="runtime-version-panel__note">{info.note}</p> : null}
                          <div className="runtime-version-panel__head">
                            <div>
                              <strong>可安装版本</strong>
                              <span className="muted">
                                实时来自{info.id === 'llamacpp' || info.id === 'mistralrs' ? ' GitHub Releases' : ' pip 镜像'}，新版本发布后自动出现
                              </span>
                            </div>
                            <Button
                              variant="ghost"
                              size="sm"
                              loading={versionsLoadingId === info.id}
                              onClick={() => void loadVersions(info.id, true)}
                            >
                              <RefreshIcon size={13} />刷新版本
                            </Button>
                          </div>
                          {versionError ? (
                            <p className="runtime-version-panel__error">
                              <AlertIcon size={13} /> 版本列表获取失败：{versionError}
                              {'；可到「镜像与版本」调整代理 / pip 源后刷新，或在下方手动输入版本号安装'}
                            </p>
                          ) : null}
                          {versionsLoadingId === info.id && versionItems.length === 0 ? (
                            <p className="muted runtime-version-panel__empty">正在获取实时版本…</p>
                          ) : null}
                          {!versionsLoadingId && !versionError && versionItems.length === 0 ? (
                            <p className="muted runtime-version-panel__empty">
                              暂无可用版本。点「刷新版本」重试；也可在下方手动输入版本号安装。
                            </p>
                          ) : null}
                          {versionItems.length > 0 ? (
                            <div className="runtime-version-grid">
                              {versionItems.map((v) => {
                                const isCurrent = versionKey(info.version) === v.build
                                  || info.version.trim().replace(/^v/i, '') === v.version.replace(/^v/i, '')
                                const isLatest = v.build === Math.max(...versionItems.map((x) => x.build))
                                const isBusy = busyKey === `${info.id}:${v.version}`
                                return (
                                  <div className={`runtime-version-card${isCurrent ? ' is-current' : ''}`} key={v.version}>
                                    <span className="mono runtime-version-card__ver">{v.version}</span>
                                    <span className="runtime-version-card__date muted">{v.releasedAt || '日期未知'}</span>
                                    <span className="runtime-version-card__badges">
                                      {isLatest ? <Badge tone="accent">最新</Badge> : null}
                                      {info.id === 'llamacpp' && v.build >= LLAMACPP_MIN_BUILD && !isLatest
                                        ? <Badge tone="success">支持 Qwen4</Badge> : null}
                                      {isCurrent ? <Badge tone="neutral">当前</Badge> : null}
                                    </span>
                                    <Button
                                      variant={isCurrent ? 'ghost' : 'outline'}
                                      size="sm"
                                      loading={isBusy}
                                      disabled={Boolean(busyKey) && !isBusy}
                                      onClick={() => void install(info, v.version)}
                                    >
                                      {isBusy ? '安装中' : isCurrent ? '重装' : <><DownloadIcon size={13} />安装</>}
                                    </Button>
                                  </div>
                                )
                              })}
                            </div>
                          ) : null}
                          <div className="runtime-version-custom">
                            <span className="muted">指定版本（版本号 / b 号 / 分支地址）</span>
                            <input
                              className="input runtime-card__version"
                              aria-label={`${info.name} 指定版本`}
                              placeholder={`默认 ${defaultVersionFor(info.id, config) || '稳定版'}`}
                              value={versionDraft[info.id] ?? ''}
                              onChange={(event) => setVersionDraft((prev) => ({ ...prev, [info.id]: event.target.value }))}
                            />
                            <Button
                              variant="ghost"
                              size="sm"
                              loading={busyKey === `${info.id}:${versionDraft[info.id]?.trim() || 'default'}`}
                              disabled={Boolean(busyKey)}
                              onClick={() => void install(info)}
                            >
                              {info.installed ? '重新安装' : '安装指定版本'}
                            </Button>
                          </div>
                        </div>
                      ) : null}
                    </div>
                  )
                })}
                {!loading && infos.length === 0 ? <p className="muted runtime-rows__empty">暂无运行时信息。</p> : null}
              </div>
            </section>

            <section className="settings-section">
              <div className="settings-section__head">
                <div><h2>架构支持</h2></div>
                <div className="settings-section__action">
                  <span className="runtime-arch__count mono">mlx-lm {archLmCount} · mlx-vlm {archVlmCount}</span>
                </div>
              </div>
              <div className="settings-card">
                <input
                  className="input runtime-arch__query"
                  value={archQuery}
                  placeholder="输入 model_type 查询承载后端，如 qwen3_vl；留空列出仅 MLX-VLM 支持的架构"
                  aria-label="查询架构"
                  onChange={(event) => setArchQuery(event.target.value)}
                />
                {archs.length > 0 ? (
                  <div className="runtime-arch__list">
                    {archMatches.slice(0, 40).map((item) => (
                      <div className="runtime-arch__row" key={item.modelType}>
                        <span className="mono runtime-arch__name">{item.modelType}</span>
                        {item.vlmOnly ? <Badge tone="accent" title="只有 MLX-VLM 有实现">仅 MLX-VLM</Badge> : null}
                        <span className="runtime-arch__badges">
                          {item.mlxLm ? <Badge tone="success">mlx-lm</Badge> : null}
                          {item.mlxVlm ? <Badge tone="success">mlx-vlm</Badge> : null}
                        </span>
                        <span className="muted runtime-arch__note">
                          {item.backend === 'mlx-lm'
                            ? '纯文本优先走 mlx-lm，更快更稳'
                            : item.backend === 'mlx-vlm'
                              ? '需 MLX-VLM ≥ 0.8.4'
                              : '本机未实现，建议改用 GGUF 版本'}
                        </span>
                      </div>
                    ))}
                    {archMatches.length > 40 ? (
                      <p className="muted runtime-arch__foot">共 {archMatches.length} 条匹配，仅显示前 40 条。</p>
                    ) : null}
                    {archMatches.length === 0 ? (
                      <p className="muted runtime-arch__foot">
                        {archKeyword ? '没有匹配的架构；可尝试升级 MLX-VLM 或改用该模型的 GGUF 版本。' : '没有「仅 MLX-VLM 提供」的架构条目。'}
                      </p>
                    ) : null}
                  </div>
                ) : null}
              </div>
            </section>
          </>
        ) : null}

        {tab === 'network' ? (
          <>
            <section className="settings-section">
              <div className="settings-section__head">
                <div>
                  <h2>Python 依赖源</h2>
                  <p>MLX 与 ONNX 运行时通过 pip 安装。默认双源在国内外都能用；国内可选纯镜像加速。</p>
                </div>
              </div>
              <div className="settings-card">
                <Field label="pip 安装源" hint="auto = 官方源优先、清华源兜底；切换后下次安装 / 升级生效">
                  <select
                    className="input"
                    value={config.pipIndex}
                    onChange={(event) => void save({ pipIndex: event.target.value })}
                  >
                    <option value="auto">自动（国内外通用）</option>
                    <option value="official">PyPI 官方</option>
                    <option value="tsinghua">清华大学镜像（国内）</option>
                    <option value="aliyun">阿里云镜像（国内）</option>
                    <option value="custom">自定义地址</option>
                  </select>
                </Field>
                {config.pipIndex === 'custom' ? (
                  <Field label="自定义 PyPI 地址" hint="例如 https://pypi.example.com/simple">
                    <input
                      key={config.pipCustom}
                      className="input"
                      defaultValue={config.pipCustom}
                      placeholder="https://pypi.example.com/simple"
                      onBlur={(event) => {
                        const value = event.target.value.trim()
                        if (value !== config.pipCustom) void save({ pipCustom: value })
                      }}
                    />
                  </Field>
                ) : null}
              </div>
            </section>

            <section className="settings-section">
              <div className="settings-section__head">
                <div>
                  <h2>GitHub 与 Hugging Face</h2>
                  <p>GitHub 仅用于下载 mistral.rs 预编译包；直连失败才会使用代理。HF 镜像作为下载端点自动兜底。</p>
                </div>
              </div>
              <div className="settings-card">
                <Field label="GitHub 下载代理" hint="留空直连；国内可填 https://ghproxy.net 或 https://gh-proxy.com">
                  <input
                    key={config.githubProxy}
                    className="input"
                    defaultValue={config.githubProxy}
                    placeholder="留空表示直连"
                    onBlur={(event) => {
                      const value = event.target.value.trim().replace(/\/+$/, '')
                      if (value !== config.githubProxy) void save({ githubProxy: value })
                    }}
                  />
                </Field>
                <div className="runtime-row">
                  <span>
                    HF 下载优先走镜像
                    <small className="runtime-row__hint">关闭时直连优先、镜像兜底；开启后优先 hf-mirror.com</small>
                  </span>
                  <Switch
                    checked={config.hfPreferMirror}
                    label="Hugging Face 优先镜像"
                    onCheckedChange={(value) => void save({ hfPreferMirror: value })}
                  />
                </div>
              </div>
            </section>

            <section className="settings-section">
              <div className="settings-section__head">
                <div>
                  <h2>版本锁定</h2>
                  <p>固定版本可避免上游升级后 CLI 参数变化导致启动失败；需要新特性时在这里改版本号再升级。</p>
                </div>
              </div>
              <div className="settings-card settings-card--grid">
                {pinned('mistralrsVersion', 'mistral.rs 版本', '例如 v0.9.5')}
                {pinned('mlxVersion', 'mlx-lm 版本', '留空跟随最新版')}
                {pinned('mlxVlmVersion', 'mlx-vlm 版本', '留空跟随内置下限（≥ 0.8.4）')}
                {pinned('onnxVersion', 'onnxruntime-genai 版本', '例如 0.20.0')}
              </div>
            </section>

            <section className="settings-section">
              <div className="settings-section__head">
                <div><h2>网络预设</h2><p>一键切换，所有配置保存在本机数据库。</p></div>
              </div>
              <div className="settings-card runtime-presets">
                <Button variant="primary" size="sm" onClick={() => void applyDomesticPreset()}>国内网络优化</Button>
                <Button variant="ghost" size="sm" onClick={() => void resetNetwork()}>恢复默认</Button>
                <span className="runtime-presets__hint">国内优化会切到 gh-proxy / 清华源 / npmmirror 等镜像；恢复默认改回官方源。</span>
              </div>
            </section>
          </>
        ) : null}

        {tab === 'service' ? (
          <section className="settings-section">
            <div className="settings-section__head">
              <div>
                <h2>外部服务连通性</h2>
                <p>连不上模型时先在这里探测，区分「服务未启动」与「端口 / 地址配置错误」。</p>
              </div>
            </div>
            <div className="settings-card">
              {[
                { id: 'ollama', name: 'Ollama', detail: 'http://127.0.0.1:11434/api/tags' },
                { id: 'openai', name: 'OpenAI 兼容服务', detail: 'http://127.0.0.1:1234/v1/models（LM Studio 等）' },
              ].map((service) => {
                const result = probes[service.id]
                return (
                  <div className="runtime-probe" key={service.id}>
                    <div className="runtime-probe__info">
                      <strong>{service.name}</strong>
                      <span className="muted mono">{service.detail}</span>
                      {result ? (
                        <span className={result.reachable ? 'runtime-probe__ok' : 'runtime-probe__fail'}>
                          {result.reachable ? <CheckIcon size={12} /> : null}
                          {result.message}
                        </span>
                      ) : null}
                    </div>
                    <Button variant="ghost" size="sm" loading={probeBusy === service.id} onClick={() => void probe(service.id)}>
                      <ActivityIcon size={13} />探测
                    </Button>
                  </div>
                )
              })}
            </div>
          </section>
        ) : null}
      </div>
    </div>
  )
}
