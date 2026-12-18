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
import { isCustomRuntimeVersion, isRuntimeOutdated, isVersionUnknown } from '../lib/runtimeVersion'
import { formatBytes } from '../lib/utils'
import { useRuntimeStore } from '../stores/runtime'
import { useUiStore } from '../stores/ui'
import {
  ActivityIcon,
  CheckIcon,
  ChevronDownIcon,
  CpuIcon,
  RefreshIcon,
  ServerIcon,
  WrenchIcon,
} from '../components/ui/icons'
import { Button, Field } from '../components/ui/primitives'
import { PageFrame } from '../components/layout/PageFrame'
import { Switch } from '../components/ui/Switch'
import { SegmentedTabs, type SegmentedTabItem } from '../components/ui/SegmentedTabs'
import { Tooltip } from '../components/ui/Tooltip'
import { AnimatedPresence } from '../motion'
import { ArchSupportPanel } from '../components/runtime/ArchSupportPanel'
import { InstallProgress, type InstallProgressData } from '../components/runtime/InstallProgress'
import { VersionPanel } from '../components/runtime/VersionPanel'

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

export function RuntimesView() {
  const config = useRuntimeStore((s) => s.config)
  const loadConfig = useRuntimeStore((s) => s.load)
  const save = useRuntimeStore((s) => s.save)
  const applyDomesticPreset = useRuntimeStore((s) => s.useDomesticPreset)
  const resetNetwork = useRuntimeStore((s) => s.resetNetwork)
  const toast = useUiStore((s) => s.toast)
  const setDockHealth = useUiStore((s) => s.setDockHealth)

  const [tab, setTab] = useState<Tab>('engines')
  const [infos, setInfos] = useState<RuntimeInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [checking, setChecking] = useState(false)
  const [checkSlow, setCheckSlow] = useState(false)
  // 安装中按「具体版本」隔离：点 b13359 只让它的按钮转圈，其它按钮保持可点。
  const [busyKey, setBusyKey] = useState('')
  const [installProgress, setInstallProgress] = useState<InstallProgressData | null>(null)
  const [probes, setProbes] = useState<Record<string, ServiceProbeResult>>({})
  const [probeBusy, setProbeBusy] = useState('')
  const [versionDraft, setVersionDraft] = useState<Record<string, string>>({})
  const [archs, setArchs] = useState<ArchSupport[]>([])
  const [expandedId, setExpandedId] = useState('')
  // 所有可安装运行时共用同一套实时版本列表（后端按 id 缓存），失败只提示该行。
  const [versions, setVersions] = useState<Record<string, RuntimeVersionOption[]>>({})
  const [versionsLoadingId, setVersionsLoadingId] = useState('')
  const [versionsError, setVersionsError] = useState<Record<string, string>>({})
  const autoChecked = useRef(false)
  const versionsLoaded = useRef(false)

  // 版本列表读取失败 / 安装失败才点亮侧栏；可选服务未启动不视为运行时异常。
  const runtimeFault = Object.values(versionsError).some(Boolean) || installProgress?.phase === 'failed'
  useEffect(() => { setDockHealth({ runtimes: runtimeFault }) }, [runtimeFault, setDockHealth])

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
      const items = await ipc.runtimeVersions(id, force)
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

  // 架构查询的状态与过滤已下沉到 ArchSupportPanel，父级只负责拉取数据。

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

  const tabItems: SegmentedTabItem<Tab>[] = TABS.map((item) => ({ key: item.id, label: item.label }))

  return (
    <PageFrame title="运行时中心" className="page--runtimes">
      <SegmentedTabs<Tab> items={tabItems} value={tab} onChange={setTab} ariaLabel="运行时中心分区" />
      {/* 页签只放名字；当前分区的一句话说明放在页签下面一行，不再和标题挤在同一行。 */}
      <p className="page__lead page__lead--tight">{TABS.find((item) => item.id === tab)?.desc}</p>

      <div className="settings-view__content">
        {tab === 'engines' ? (
          <>
            <section className="rt-section rt-section--engines" aria-labelledby="rt-engines-title">
              <div className="rt-section__head">
                <div className="rt-section__title">
                  <h2 id="rt-engines-title">推理引擎</h2>
                  <p>管理本机运行时的安装、版本与更新。</p>
                </div>
                <div className="rt-section__tools">
                  <span className="rt-sync" title={config.lastCheckAt ? `上次检查 ${config.lastCheckAt}` : '尚未检查更新'}>
                    {checking && checkSlow
                      ? '网络较慢，正在尝试镜像源…'
                      : config.lastCheckAt ? `上次检查 ${config.lastCheckAt}` : '尚未检查'}
                  </span>
                  <label className="rt-auto">
                    <span>自动检查</span>
                    <Switch checked={config.autoCheck} label="自动检查更新" onCheckedChange={(value) => void save({ autoCheck: value })} />
                  </label>
                  <span className="rt-tools__sep" aria-hidden />
                  <Button variant="ghost" size="sm" onClick={() => void refresh()} disabled={loading} title="重新读取本机运行时状态">
                    <RefreshIcon size={14} />刷新状态
                  </Button>
                  <Button variant="primary" size="sm" loading={checking} disabled={checking} onClick={() => void checkUpdates()} title="检查上游是否有新版本">
                    <RefreshIcon size={14} />检查更新
                  </Button>
                </div>
              </div>
              {/* 引擎列表：主行保持「状态点 + 名称/版本 + 右贴操作」，
                  版本管理改为整行下方独立展开区块，不再挤在右侧窄列里。 */}
              <div className="rt-engines">
                {infos.map((info) => {
                  const outdated = isRuntimeOutdated(info)
                  const custom = info.installed && isCustomRuntimeVersion(info.version)
                  const unknown = info.installed && isVersionUnknown(info.version)
                  // 版本读取失败也要给可恢复入口（重装即重新探测）。
                  const needsAction = !info.installed || outdated || unknown
                  const tone = !info.installed || unknown || custom ? 'neutral' : outdated ? 'warning' : 'success'
                  const expanded = expandedId === info.id
                  const showProgress = installProgress && busyKey.startsWith(`${info.id}:`)
                  const upgradeKey = `${info.id}:${info.latest?.trim() || 'default'}`
                  // 外部服务：连接失败时主行只给简短中文状态，English 错误收进 Tooltip。
                  const isExternal = info.kind === 'external'
                  const probeResult = probes[info.id]
                  const externalOffline = isExternal && (!probeResult || !probeResult.reachable)
                  return (
                    <section
                      className={`rt-engine${expanded ? ' rt-engine--open' : ''}`}
                      key={info.id}
                      aria-label={info.name}
                    >
                      <div className="rt-engine__row">
                        <span className={`rt-dot rt-dot--${externalOffline ? 'warning' : tone}`} aria-hidden />
                        <div className="rt-engine__ident">
                          <div className="rt-engine__title">
                            <strong>{info.name}</strong>
                            <span className={`rt-engine__ver mono${unknown ? ' is-unknown' : ''}`}>
                              {!info.installed ? '未安装' : unknown ? '版本未知' : info.version}
                            </span>
                            {outdated && info.latest ? <span className="rt-chip rt-chip--warn">可更新 {info.latest}</span> : null}
                          </div>
                          <div className="rt-engine__sub">
                            {isExternal ? (
                              externalOffline ? (
                                <Tooltip label={probeResult?.message || info.note || '未检测到外部服务实例'}>
                                  <span className="rt-engine__status rt-engine__status--off">
                                    未检测到服务
                                  </span>
                                </Tooltip>
                              ) : (
                                <span className="rt-engine__status rt-engine__status--ok">已连接 · {probeResult?.modelCount ?? 0} 个模型</span>
                              )
                            ) : info.path ? (
                              <Tooltip label={`${info.path}${info.sizeBytes > 0 ? ` · ${formatBytes(info.sizeBytes)}` : ''}`}>
                                <span className="mono rt-engine__path">{info.path}</span>
                              </Tooltip>
                            ) : null}
                          </div>
                        </div>
                        <div className="rt-engine__actions">
                          {isExternal ? (
                            <Button
                              size="sm"
                              variant="outline"
                              loading={probeBusy === info.id}
                              onClick={() => void probe(info.id)}
                            >
                              重试连接
                            </Button>
                          ) : info.canInstall && needsAction ? (
                            <Button
                              variant={info.installed ? 'outline' : 'primary'}
                              size="sm"
                              loading={busyKey === upgradeKey}
                              onClick={() => void install(info, undefined, 'upgrade')}
                            >
                              {info.installed ? (outdated ? '升级' : '重装') : '安装'}
                            </Button>
                          ) : null}
                          {info.canInstall ? (
                            <button
                              type="button"
                              className="rt-engine__toggle"
                              aria-expanded={expanded}
                              aria-label={`${expanded ? '收起' : '展开'} ${info.name} 版本管理`}
                              onClick={() => setExpandedId(expanded ? '' : info.id)}
                            >
                              <ChevronDownIcon size={14} className={expanded ? 'rotate' : ''} />
                              版本
                            </button>
                          ) : null}
                        </div>
                      </div>

                      {/* 收起态进度：安装时给可见反馈，不挤在行内 */}
                      <AnimatedPresence show={Boolean(showProgress && !expanded)} preset="reveal">
                        {showProgress ? <InstallProgress progress={installProgress} /> : null}
                      </AnimatedPresence>

                      {/* 展开态：摘要与进度整合进版本面板顶部状态卡，弹性入场 */}
                      <AnimatedPresence show={expanded && info.canInstall} preset="reveal">
                        <VersionPanel
                          info={info}
                          config={config}
                          versions={versions[info.id] ?? []}
                          versionsLoading={versionsLoadingId === info.id}
                          versionError={versionsError[info.id] ?? ''}
                          busyKey={busyKey}
                          installProgress={installProgress}
                          versionDraft={versionDraft[info.id] ?? ''}
                          defaultVersion={defaultVersionFor(info.id, config)}
                          onDraftChange={(value) => setVersionDraft((prev) => ({ ...prev, [info.id]: value }))}
                          onInstall={(version, mode) => void install(info, version, mode)}
                          onReloadVersions={() => void loadVersions(info.id, true)}
                        />
                      </AnimatedPresence>
                    </section>
                  )
                })}
                {!loading && infos.length === 0 ? <p className="rt-engines__empty">暂无运行时信息。</p> : null}
              </div>
            </section>

            <ArchSupportPanel archs={archs} />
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
                  <p>GitHub 用于 llama.cpp / mistral.rs 预编译包与版本列表；未配置代理时直连失败会自动回退内置代理，配置后优先走代理。HF 镜像作为下载端点自动兜底。</p>
                </div>
              </div>
              <div className="settings-card">
                <Field label="GitHub 下载代理" hint="留空先直连再自动回退内置代理；国内推荐 https://gh-proxy.com（也兼容 https://ghproxy.net）">
                  <input
                    key={config.githubProxy}
                    className="input"
                    defaultValue={config.githubProxy}
                    placeholder="留空自动直连并回退内置代理"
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
    </PageFrame>
  )
}
