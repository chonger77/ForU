import { useCallback, useEffect, useRef, useState } from 'react'
import { errorMessage, ipc } from '../lib/ipc'
import type { ArchSupport, RuntimeConfig, RuntimeInfo, ServiceProbeResult } from '../lib/types'
import { formatBytes } from '../lib/utils'
import { isCustomRuntimeVersion, isRuntimeOutdated } from '../lib/runtimeVersion'
import { useRuntimeStore } from '../stores/runtime'
import { useUiStore } from '../stores/ui'
import {
  ActivityIcon,
  CheckIcon,
  CpuIcon,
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
  const [busyId, setBusyId] = useState('')
  const [probes, setProbes] = useState<Record<string, ServiceProbeResult>>({})
  const [probeBusy, setProbeBusy] = useState('')
  const [versionDraft, setVersionDraft] = useState<Record<string, string>>({})
  const [archs, setArchs] = useState<ArchSupport[]>([])
  const [archQuery, setArchQuery] = useState('')
  const autoChecked = useRef(false)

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

  const checkUpdates = useCallback(async () => {
    setChecking(true)
    try {
      setInfos(await ipc.runtimeCheckUpdates())
      void loadConfig()
      toast('success', '版本检查完成')
    } catch (error) {
      toast('error', `检查更新失败: ${errorMessage(error)}`)
    } finally {
      setChecking(false)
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
    void checkUpdates()
  }, [checkUpdates, config.autoCheck, loading])

  // 架构清单只依赖本机运行时的 models 目录，进入本页拉一次即可。
  useEffect(() => {
    if (tab !== 'engines') return
    let active = true
    void ipc.runtimeArchSupport()
      .then((items) => { if (active) setArchs(items) })
      .catch((error) => toast('error', `读取架构支持失败: ${errorMessage(error)}`))
    return () => { active = false }
  }, [tab, toast])

  const install = async (info: RuntimeInfo) => {
    if (!info.canInstall) return
    const version = versionDraft[info.id]?.trim() || undefined
    setBusyId(info.id)
    try {
      const updated = await ipc.runtimeInstall(info.id, version)
      setInfos((prev) => prev.map((item) => (item.id === updated.id ? updated : item)))
      toast('success', `${info.name} 已安装 / 更新`)
    } catch (error) {
      toast('error', `安装失败: ${errorMessage(error)}`)
    } finally {
      setBusyId('')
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
          <p>引擎升级、国内外镜像与外部服务连接都在这里处理，无需改动代码。</p>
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
                <div>
                  <h2>已安装的推理运行时</h2>
                  <p>llama.cpp 与 mistral.rs 为本地二进制；MLX / ONNX 为自动安装的 Python 环境；Ollama 是外部服务。</p>
                </div>
                <div className="settings-section__action">
                  <Button variant="ghost" size="sm" loading={checking} onClick={() => void checkUpdates()}>
                    <RefreshIcon size={14} />检查更新
                  </Button>
                </div>
              </div>
              <div className="runtime-list">
                {infos.map((info) => {
                  const outdated = isRuntimeOutdated(info)
                  const custom = info.installed && isCustomRuntimeVersion(info.version)
                  // 只有「未安装」或「有更新」才需要主动作；已装且最新时不该常驻按钮，
                  // 否则三张卡片高度参差、主视觉被高级操作占满（视觉基准截图确认）。
                  const needsAction = !info.installed || outdated
                  return (
                    <div className="runtime-card" key={info.id}>
                      <div className="runtime-card__head">
                        <div className="runtime-card__title">
                          <strong>{info.name}</strong>
                          <Badge tone={!info.installed || custom ? 'neutral' : outdated ? 'warning' : 'success'}>
                            {!info.installed ? '未安装' : custom ? '自定义版本' : outdated ? '可更新' : '已安装'}
                          </Badge>
                        </div>
                        <div className="runtime-card__versions">
                          <span className="mono">{info.version || '—'}</span>
                          {/* 版本与最新一致时不再重复同一个版本号，直接说结论。 */}
                          {info.latest ? (
                            <span className="muted">
                              {info.installed && !outdated && info.version === info.latest ? '已是最新' : `最新 ${info.latest}`}
                            </span>
                          ) : null}
                        </div>
                      </div>
                      {info.path ? (
                        <div className="runtime-card__path mono" title={info.path}>
                          {info.path}
                          {info.sizeBytes > 0 ? <span> · {formatBytes(info.sizeBytes)}</span> : null}
                        </div>
                      ) : null}
                      {info.note ? <p className="runtime-card__note">{info.note}</p> : null}
                      {info.canInstall ? (
                        <div className="runtime-card__actions">
                          {needsAction ? (
                            <Button
                              variant={info.installed ? 'outline' : 'primary'}
                              size="sm"
                              loading={busyId === info.id}
                              onClick={() => void install(info)}
                            >
                              {info.installed ? `升级到 ${info.latest ?? '最新版'}` : '立即安装'}
                            </Button>
                          ) : null}
                          {/* 指定版本属于低频高级操作：默认折叠，不占主视觉。 */}
                          <details className="runtime-card__more">
                            <summary>{needsAction ? '指定版本' : '重装 / 指定版本'}</summary>
                            <div className="runtime-card__more-body">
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
                                loading={busyId === info.id}
                                onClick={() => void install(info)}
                              >
                                {info.installed ? '重新安装' : '安装指定版本'}
                              </Button>
                            </div>
                          </details>
                        </div>
                      ) : null}
                    </div>
                  )
                })}
                {!loading && infos.length === 0 ? <p className="muted">暂无运行时信息。</p> : null}
              </div>
            </section>

            <section className="settings-section">
              <div className="settings-section__head">
                <div>
                  <h2>模型架构支持</h2>
                  <p>
                    输入模型 config.json 里的 model_type，立刻知道它能不能跑、由哪个后端承载——不必等加载失败才看报错。
                  </p>
                </div>
              </div>
              <div className="settings-card">
                <Field label="查询架构" hint="例如 minicpm5_moe、qwen3_vl；留空则列出「只有 MLX-VLM 提供」的架构">
                  <input
                    className="input"
                    value={archQuery}
                    placeholder="minicpm5_moe"
                    onChange={(event) => setArchQuery(event.target.value)}
                  />
                </Field>
                <div className="runtime-row">
                  <span>
                    本机已实现的架构
                    <small className="runtime-row__hint">数据直接读自运行时的 models 目录，与真实加载判定同一套</small>
                  </span>
                  <span className="mono">mlx-lm {archLmCount} · mlx-vlm {archVlmCount}</span>
                </div>
              </div>
              {archs.length > 0 ? (
                <div className="runtime-list">
                  {archMatches.slice(0, 40).map((item) => (
                    <div className="runtime-card" key={item.modelType}>
                      <div className="runtime-card__head">
                        <div className="runtime-card__title">
                          <strong className="mono">{item.modelType}</strong>
                          {item.vlmOnly ? <Badge tone="accent" title="只有 MLX-VLM 有实现">仅 MLX-VLM</Badge> : null}
                        </div>
                        <div className="runtime-card__versions">
                          {item.mlxLm ? <Badge tone="success">mlx-lm</Badge> : null}
                          {item.mlxVlm ? <Badge tone="success">mlx-vlm</Badge> : null}
                        </div>
                      </div>
                      <p className="runtime-card__note">
                        {item.backend === 'mlx-lm'
                          ? '由 MLX（mlx-lm）加载；纯文本模型优先走它，更快更稳。'
                          : item.backend === 'mlx-vlm'
                            ? '由 MLX-VLM 加载：mlx-lm 尚未实现该架构，需要 MLX-VLM 0.8.4 及以上。'
                            : '本机运行时都没有实现该架构。'}
                      </p>
                    </div>
                  ))}
                  {archMatches.length > 40 ? (
                    <p className="muted">共 {archMatches.length} 条匹配，已显示前 40 条；可用上方搜索框缩小范围。</p>
                  ) : null}
                  {archMatches.length === 0 ? (
                    <p className="muted">
                      {archKeyword
                        ? '本机运行时的 models 目录里没有匹配该关键字的架构。可尝试升级 MLX-VLM，或改用该模型的 GGUF 版本。'
                        : '当前两个运行时都实现了全部已安装架构，没有「仅 MLX-VLM 提供」的条目。'}
                    </p>
                  ) : null}
                </div>
              ) : null}
            </section>

            <section className="settings-section">
              <div className="settings-section__head">
                <div><h2>更新检查</h2><p>开启后每次进入本页自动检查一次上游版本（需要联网）。</p></div>
              </div>
              <div className="settings-card">
                <div className="runtime-row">
                  <span>进入本页时自动检查新版本</span>
                  <Switch checked={config.autoCheck} label="自动检查更新" onCheckedChange={(value) => void save({ autoCheck: value })} />
                </div>
                <div className="runtime-row">
                  <span>上次检查</span>
                  <span className="mono">{config.lastCheckAt || '尚未检查'}</span>
                </div>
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
