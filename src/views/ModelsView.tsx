import { useEffect, useMemo, useRef, useState } from 'react'
import { BaseButton } from '../components/ui/BaseButton'
import { LocalModelList } from '../components/models/LocalModelList'
import { open } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc } from '../lib/ipc'
import type { CatalogModel, FileRole, FitAssessment, ModelLaunchOverrides, ModelProfile, ModelRecord, OnlineModel, ProviderConfig, ResolvedModel } from '../lib/types'
import { basenameOf, canonicalRepoUrl, downloadOriginUrl, etaText, formatBytes, formatCompact, quantLabel, speedText } from '../lib/utils'
import { allRepoFiles, filesOfGroup, groupDisplayName, modelDirName, normalizeFileGroups, representativeOfFile } from '../lib/ggufShards'
import { useModelsStore } from '../stores/models'
import { useRuntimeStore } from '../stores/runtime'
import type { DownloadItem } from '../stores/models'
import { useUiStore } from '../stores/ui'
import {
  AlertIcon,
  BoxIcon,
  DownloadIcon,
  FolderIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  ServerIcon,
  SparklesIcon,
  GlobeIcon,
  XIcon,
  TrashIcon,
  ChevronDownIcon,
  PlayIcon,
  StopIcon,
  PauseIcon,
  CheckIcon,
  CpuIcon,
  EyeIcon,
  ExternalLinkIcon,
  WrenchIcon,
  CopyIcon,
} from '../components/ui/icons'
import { Badge, Button, EmptyState, Field, LoadingState, ProgressBar, Spinner } from '../components/ui/primitives'
import { SegmentedTabs } from '../components/ui/SegmentedTabs'
import type { SegmentedTabItem } from '../components/ui/SegmentedTabs'
import { PageFrame } from '../components/layout/PageFrame'
import { AnimatedPresence, Pressable } from '../motion'

/** 长得像权重、但不能单独当模型运行的附属文件：选中后只能「仅下载」。 */
const SPECIAL_ROLES: FileRole[] = ['draft', 'adapter', 'imatrix']

/**
 * 推荐模型气泡：进入「发现 / 下载」页签即挂载弹出，60 秒无操作自动收起；
 * 切走页签或离开模型库时随卸载立即消失。
 */
function RecommendBubble({ model, busy, onDownload }: { model: CatalogModel; busy: boolean; onDownload: () => void }) {
  const [closed, setClosed] = useState(false)
  // 悬停或聚焦时暂停 60s 自动关闭，避免用户正在阅读/点击按钮时被收走。
  const remainingRef = useRef(60_000)
  const startedRef = useRef(0)
  const timerRef = useRef<number | null>(null)
  const pause = () => {
    if (timerRef.current === null) return
    window.clearTimeout(timerRef.current)
    timerRef.current = null
    remainingRef.current = Math.max(0, remainingRef.current - (Date.now() - startedRef.current))
  }
  const resume = () => {
    if (timerRef.current !== null || remainingRef.current <= 0) return
    startedRef.current = Date.now()
    timerRef.current = window.setTimeout(() => setClosed(true), remainingRef.current)
  }
  useEffect(() => {
    resume()
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current)
      timerRef.current = null
    }
  }, [])
  if (closed) return null
  return (
    <div
      className="recommend-bubble"
      role="note"
      onMouseEnter={pause}
      onMouseLeave={resume}
      onFocus={pause}
      onBlur={resume}
    >
      <span className="recommend-bubble__icon"><SparklesIcon size={14} /></span>
      <div className="recommend-bubble__main">
        <div className="recommend-bubble__title">
          按本机内存推荐
          <strong title={model.name}>{model.name}</strong>
          <Badge tone="accent">适配 {model.tierGb}GB 档</Badge>
        </div>
        <div className="recommend-bubble__desc">
          {model.quant} · 约 {model.sizeGb.toFixed(1)} GB · {model.description}
        </div>
      </div>
      <Button size="sm" variant="primary" loading={busy} loadingLabel="准备下载…" onClick={() => { onDownload(); setClosed(true) }}>
        <DownloadIcon size={12} />下载
      </Button>
      <BaseButton type="button" className="recommend-bubble__close" aria-label="关闭推荐" onClick={() => setClosed(true)}>
        <XIcon size={12} />
      </BaseButton>
    </div>
  )
}
import { ConfirmDialog, Dialog } from '../components/ui/Dialog'

type Tab = 'providers' | 'local' | 'discover' | 'resolve'
type LocalFormat = 'all' | 'gguf' | 'safetensors' | 'mlx' | 'onnx'
type DiscoverCategory = 'all' | 'chat' | 'code' | 'vision' | 'light'
type DiscoverScale = 'all' | 'small' | 'medium' | 'large'

/** 稳定的空引用：zustand v5 选择器必须返回稳定引用，否则 useSyncExternalStore 会无限重渲染。 */
const EMPTY_MODELS: ModelRecord[] = []

/**
 * 发现页本机硬件适配提示：按参数量粗估权重体积（约 0.6GB/B，Q4），
 * 与可用内存比较给出「轻松 / 可运行 / 偏紧 / 加投影」四档。仅作浏览提示，精确评估在解析页。
 */
function hardwareFit(paramsB: number | null, usableGb: number): { label: string; detail: string } {
  if (paramsB == null) return { label: '未知', detail: '参数量未知' }
  const needGb = paramsB * 0.6
  // 硬件信息尚未探测到（可用内存为 0）时只报估算体积，避免误报「放不下」。
  if (usableGb <= 0) return { label: '待探测', detail: `权重约 ${needGb.toFixed(1)} GB（Q4 估算）` }
  if (needGb <= usableGb * 0.45) return { label: '轻松', detail: `约 ${needGb.toFixed(1)} GB，内存充裕` }
  if (needGb <= usableGb * 0.8) return { label: '可运行', detail: `约 ${needGb.toFixed(1)} GB / 可用 ${usableGb.toFixed(0)} GB` }
  if (needGb <= usableGb) return { label: '偏紧', detail: `约 ${needGb.toFixed(1)} GB，建议低内存加载` }
  return { label: '放不下', detail: `约 ${needGb.toFixed(1)} GB > 可用 ${usableGb.toFixed(0)} GB` }
}

/** 上下文窗口预设档位：与后端自动档位保持一致，便于用户对照。 */
const CTX_PRESETS = [4096, 8192, 16384, 32768, 65536] as const
/** 每个模型上次手动选择的窗口（仅前端记忆；加载时随 SwitchTarget 传给后端）。 */
const MODEL_CTX_KEY = 'foru.modelCtx.v1'

function loadModelCtxMap(): Record<string, number> {
  try {
    const raw = localStorage.getItem(MODEL_CTX_KEY)
    if (!raw) return {}
    const parsed = JSON.parse(raw) as Record<string, unknown>
    const out: Record<string, number> = {}
    for (const [key, value] of Object.entries(parsed)) {
      if (typeof value === 'number' && value >= 512) out[key] = value
    }
    return out
  } catch {
    return {}
  }
}

function saveModelCtx(modelId: string, ctx: number | null) {
  try {
    const map = loadModelCtxMap()
    if (ctx === null) delete map[modelId]
    else map[modelId] = ctx
    localStorage.setItem(MODEL_CTX_KEY, JSON.stringify(map))
  } catch {
    // 非浏览器环境或配额不足时忽略：只是记忆偏好，不影响加载。
  }
}

function formatCtxLabel(ctx: number): string {
  return ctx >= 1024 ? `${Math.round(ctx / 1024)}K` : String(ctx)
}

/** 每个模型上次保存的加载策略（按模型 id 隔离，互不污染）。 */
const MODEL_LAUNCH_KEY = 'foru.modelLaunch.v1'
type LaunchProfile = 'auto' | 'fast' | 'lowmem'

function loadModelLaunchMap(): Record<string, ModelLaunchOverrides> {
  try {
    const raw = localStorage.getItem(MODEL_LAUNCH_KEY)
    if (!raw) return {}
    const parsed = JSON.parse(raw) as Record<string, unknown>
    const out: Record<string, ModelLaunchOverrides> = {}
    for (const [key, value] of Object.entries(parsed)) {
      if (value && typeof value === 'object') out[key] = value as ModelLaunchOverrides
    }
    return out
  } catch {
    return {}
  }
}

function saveModelLaunch(modelId: string, launch: ModelLaunchOverrides | null) {
  try {
    const map = loadModelLaunchMap()
    if (!launch || launch.loadMode == null) delete map[modelId]
    else map[modelId] = launch
    localStorage.setItem(MODEL_LAUNCH_KEY, JSON.stringify(map))
  } catch {
    // 记忆偏好，失败不影响加载。
  }
}

/** 把 UI 的加载策略翻译成后端参数：auto/fast 不传覆盖（走智能默认 → 全速），
 *  lowmem 传 loadMode='lowmem'（后端按模型大小智能决定是否 CPU 卸载，小模型不受影响）。 */
function overridesForProfile(profile: LaunchProfile): ModelLaunchOverrides | null {
  if (profile === 'auto' || profile === 'fast') return null
  return { loadMode: 'lowmem' }
}


/** 新建自定义外部服务的默认配置（小白友好：地址 + 协议 + 名称即可用）。 */
function blankProvider(): ProviderConfig {
  return {
    id: '',
    name: '',
    preset: 'custom',
    protocol: 'openai',
    baseUrl: 'http://127.0.0.1:8000/v1',
    apiKey: '',
    modelsPath: '/models',
    healthPath: '/models',
    startCmd: '',
    stopCmd: '',
    builtin: false,
    configured: true,
    createdAt: Date.now(),
  }
}

export function ModelsView() {
  const local = useModelsStore((s) => s.local)
  const catalog = useModelsStore((s) => s.catalog)
  const recommendedId = useModelsStore((s) => s.recommendedId)
  const usableGb = useModelsStore((s) => s.usableGb)
  const activeId = useModelsStore((s) => s.activeId)
  const busyId = useModelsStore((s) => s.busyId)
  const downloads = useModelsStore((s) => s.downloads)
  const loading = useModelsStore((s) => s.loading)
  const refreshLocal = useModelsStore((s) => s.refreshLocal)
  const loadCatalog = useModelsStore((s) => s.loadCatalog)
  const switchTo = useModelsStore((s) => s.switchTo)
  const startDownload = useModelsStore((s) => s.startDownload)
  const hfPreferMirror = useRuntimeStore((s) => s.config.hfPreferMirror)
  const cancelDownload = useModelsStore((s) => s.cancelDownload)
  const pauseDownload = useModelsStore((s) => s.pauseDownload)
  const resumeDownload = useModelsStore((s) => s.resumeDownload)
  const removeDownload = useModelsStore((s) => s.removeDownload)
  const scan = useModelsStore((s) => s.scan)
  const removeModel = useModelsStore((s) => s.removeModel)
  const providers = useModelsStore((s) => s.providers)
  const loadProviders = useModelsStore((s) => s.loadProviders)
  const providerModelsById = useModelsStore((s) => s.providerModelsById)
  const providerStatusById = useModelsStore((s) => s.providerStatusById)
  const toast = useUiStore((s) => s.toast)
  const setView = useUiStore((s) => s.setView)

  const [tab, setTab] = useState<Tab>('providers')
  const [pendingDelete, setPendingDelete] = useState<ModelRecord | null>(null)
  /** 下载任务删除确认（单条或批量清空已结束），避免误删几 GB 的未完成分片。 */
  const [pendingDownloadRemove, setPendingDownloadRemove] = useState<{
    ids: string[]
    label: string
    description: string
  } | null>(null)
  const [editorOpen, setEditorOpen] = useState(false)
  const [editing, setEditing] = useState<ProviderConfig>(blankProvider())
  const [expandedProviderId, setExpandedProviderId] = useState<string | null>(null)
  const autoExpanded = useRef(false)
  const [providerQuery, setProviderQuery] = useState('')
  const [localModelQuery, setLocalModelQuery] = useState('')
  /** 本地文件按格式筛选：all 表示不筛。 */
  const [localFormat, setLocalFormat] = useState<'all' | 'gguf' | 'safetensors' | 'mlx' | 'onnx'>('all')
  /** 发现页用途分类与规模筛选。 */
  const [discoverCategory, setDiscoverCategory] = useState<'all' | 'chat' | 'code' | 'vision' | 'light'>('all')
  const [discoverScale, setDiscoverScale] = useState<'all' | 'small' | 'medium' | 'large'>('all')
  /** 本机模型能力档案：视觉 / MTP / 工具实测、推荐量化与适配评分。 */
  const [profiles, setProfiles] = useState<Record<string, ModelProfile>>({})
  const [importMenuOpen, setImportMenuOpen] = useState(false)
  // 加载本机模型前的上下文设置弹窗。GGUF 设置真实窗口，MLX 设置软上限。
  const [loadTarget, setLoadTarget] = useState<ModelRecord | null>(null)
  const [ctxChoice, setCtxChoice] = useState('auto')
  const [customCtx, setCustomCtx] = useState('8192')
  /** 本次加载策略（按模型记忆）：auto=智能默认、fast=全速、lowmem=低内存。 */
  const [launchProfile, setLaunchProfile] = useState<LaunchProfile>('auto')
  /** 非 GGUF 模型由 config.json 决定的真实窗口；null = 读取中/读不到。 */
  const [modelMaxCtx, setModelMaxCtx] = useState<number | null>(null)
  const linkInputRef = useRef<HTMLInputElement | null>(null)
  const linkCardRef = useRef<HTMLDivElement | null>(null)
  /** 下载任务区块：点「下载」成功后滚动到这里，让用户立刻看到任务进度。 */
  const dlSectionRef = useRef<HTMLDivElement | null>(null)
  const scrollToDownloads = () => {
    window.setTimeout(() => dlSectionRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' }), 120)
  }

  /** 点「加载」：GGUF 设置真实窗口；MLX 等设置软上限；其它格式直接加载。 */
  const openLoad = (model: ModelRecord) => {
    const configurable = model.format === 'gguf'
      || model.format === 'mlx'
      || model.format === 'safetensors'
    if (!configurable || !model.path) {
      void switchTo(model, model.id === activeId)
      return
    }
    const saved = loadModelCtxMap()[model.id]
    if (saved === undefined) {
      setCtxChoice('auto')
      setCustomCtx('8192')
    } else if (CTX_PRESETS.some((preset) => preset === saved)) {
      setCtxChoice(String(saved))
      setCustomCtx(String(saved))
    } else {
      setCtxChoice('custom')
      setCustomCtx(String(saved))
    }
    // 读取该模型上次保存的加载策略（按模型隔离，不会串到别的模型）。
    const savedLaunch = loadModelLaunchMap()[model.id]
    if (savedLaunch?.loadMode === 'lowmem') setLaunchProfile('lowmem')
    else if (savedLaunch?.loadMode === 'none') setLaunchProfile('fast')
    else setLaunchProfile('auto')
    setModelMaxCtx(null)
    setLoadTarget(model)
    // MLX / ONNX 的窗口由模型 config 决定：读出来展示，并限制软上限不超过它。
    if (model.format !== 'gguf') {
      const modelPath = model.path
      void ipc.modelMaxContext(modelPath)
        .then((value) => {
          if (typeof value === 'number' && value > 0) setModelMaxCtx(value)
        })
        .catch(() => undefined)
    }
  }

  /** 自定义上下文窗口内联校验：非法值不再静默回退 8192。 */
  const customCtxError = (() => {
    if (ctxChoice !== 'custom') return null
    const raw = customCtx.trim()
    const parsed = Number(raw)
    if (!raw || !Number.isInteger(parsed) || parsed < 512 || parsed > 1048576) {
      return '请输入 512 – 1,048,576 之间的整数'
    }
    if (loadTarget?.format !== 'gguf' && modelMaxCtx && parsed > modelMaxCtx) {
      return `不能超过该模型的窗口 ${modelMaxCtx.toLocaleString()}`
    }
    return null
  })()

  const confirmLoad = () => {
    if (!loadTarget) return
    if (customCtxError) {
      useUiStore.getState().toast('error', customCtxError)
      return
    }
    let ctx: number | null = null
    if (ctxChoice !== 'auto') {
      ctx = Math.floor(Number(ctxChoice === 'custom' ? customCtx : ctxChoice))
    }
    // 软上限不能超过模型真实窗口（模型自身的上限无法突破）。
    if (ctx !== null && loadTarget.format !== 'gguf' && modelMaxCtx && ctx > modelMaxCtx) {
      ctx = modelMaxCtx
    }
    saveModelCtx(loadTarget.id, ctx)
    // 按模型保存并传入本次加载参数：只影响当前模型，其它模型继续全速运行。
    const launch = overridesForProfile(launchProfile)
    saveModelLaunch(loadTarget.id, launch)
    void switchTo(loadTarget, loadTarget.id === activeId, ctx, launch)
    setLoadTarget(null)
  }

  const visibleProviders = useMemo(() => providers.filter((provider) => (
    provider.configured
    || !provider.builtin
    || providerStatusById[provider.id]?.installed
    || providerStatusById[provider.id]?.running
    || (providerModelsById[provider.id]?.length ?? 0) > 0
  )), [providers, providerStatusById, providerModelsById])

  const filteredProviders = useMemo(() => {
    const query = providerQuery.trim().toLowerCase()
    if (!query) return visibleProviders
    return visibleProviders.filter((provider) => (
      provider.name.toLowerCase().includes(query)
      || provider.baseUrl.toLowerCase().includes(query)
    ))
  }, [visibleProviders, providerQuery])

  useEffect(() => {
    if (autoExpanded.current || visibleProviders.length === 0 || Object.keys(providerStatusById).length === 0) return
    const active = visibleProviders.find((provider) => (
      provider.id === activeId || activeId?.startsWith(`${provider.id}:`)
    ))
    const running = visibleProviders.find((provider) => providerStatusById[provider.id]?.running)
    // 有模型的服务才值得展开；全都没连上时保持全部折叠，
    // 否则会把一个空服务展开成大块留白（视觉基准截图确认的空旷根因）。
    const withModels = visibleProviders.find((provider) => (providerModelsById[provider.id]?.length ?? 0) > 0)
    const target = active ?? running ?? withModels
    setExpandedProviderId(target ? target.id : null)
    autoExpanded.current = true
  }, [visibleProviders, activeId, providerStatusById, providerModelsById])

  useEffect(() => {
    // 进入模型库时同步磁盘 → 库 → 列表，兜底下载完成后 done 事件丢失导致的
    // 新模型（尤其 MLX 多文件目录）不显示问题。
    void useModelsStore.getState().syncAndRefreshLocal()
    void loadCatalog()
    void loadProviders()
  }, [refreshLocal, loadCatalog, loadProviders])

  // 是否有未结束的下载任务。作为轮询定时器的依赖：进入页面时通常没有任务，
  // 若只靠挂载时的一次判断，之后点下载就再也不会启动轮询（定时器永远是 null）。
  // 订阅 downloads 后，false→true 时这里重跑并启动定时器，任务全部结束再停。
  const hasActiveDownload = useModelsStore((s) => Object.values(s.downloads)
    .some((item) => item.status !== 'done' && item.status !== 'error' && item.status !== 'cancelled'))
  useEffect(() => {
    // Channel 的 Progress 事件可能在传输/重挂载中丢失，导致进度永远停在 0。
    // 每秒轮询后端真实进度作为兜底（含 Started 事件丢失时重建任务条目）。
    // 空闲时不启动定时器，避免白白发 IPC。
    let timer: number | null = null
    // 每次进入（含任务从无到有）先探一次：Started 事件丢失时靠它重建任务条目。
    void useModelsStore.getState().pollDownloads()
    if (hasActiveDownload) {
      timer = window.setInterval(() => {
        void useModelsStore.getState().pollDownloads()
      }, 1000)
    }
    return () => {
      if (timer !== null) window.clearInterval(timer)
    }
  }, [hasActiveDownload])

  // 本机模型能力档案：切到「本机模型」或模型/激活态变化时刷新。
  // 档案只是增强信息，失败不打扰用户（下次切页会重试）。
  useEffect(() => {
    if (tab !== 'local' || local.length === 0) return
    const timer = window.setTimeout(() => {
      void ipc.modelProfiles()
        .then((list) => {
          setProfiles(Object.fromEntries(list.map((profile) => [profile.modelId, profile])))
        })
        .catch(() => undefined)
    }, 0)
    return () => window.clearTimeout(timer)
  }, [tab, local.length, activeId])


  const online = useModelsStore((s) => s.online)
  const onlineLoading = useModelsStore((s) => s.onlineLoading)
  const onlineLoadingMore = useModelsStore((s) => s.onlineLoadingMore)
  const onlinePage = useModelsStore((s) => s.onlinePage)
  const onlineHasMore = useModelsStore((s) => s.onlineHasMore)
  const onlineSource = useModelsStore((s) => s.onlineSource)
  const onlineQuery = useModelsStore((s) => s.onlineQuery)
  const onlineError = useModelsStore((s) => s.onlineError)
  const searchOnline = useModelsStore((s) => s.searchOnline)
  const setOnlineSource = useModelsStore((s) => s.setOnlineSource)
  const [onlineInput, setOnlineInput] = useState('')
  /** 发现页「网络设置」面板：手动指定 ModelScope 站点地址与目录搜索代理。 */
  const runtimeConfig = useRuntimeStore((s) => s.config)
  const saveRuntimeConfig = useRuntimeStore((s) => s.save)
  const [netOpen, setNetOpen] = useState(false)
  const [msBaseDraft, setMsBaseDraft] = useState('')
  const [proxyDraft, setProxyDraft] = useState('')
  const [savingNet, setSavingNet] = useState(false)
  const openNetPanel = () => {
    setMsBaseDraft(runtimeConfig.modelscopeBase ?? '')
    setProxyDraft(runtimeConfig.catalogProxy ?? '')
    setNetOpen(true)
  }
  const saveNetSettings = async (msBase: string, proxy: string) => {
    const ms = msBase.trim()
    const httpProxy = proxy.trim()
    if (ms && !/^https?:\/\//i.test(ms)) {
      toast('error', 'ModelScope 地址需以 http:// 或 https:// 开头')
      return
    }
    if (httpProxy && !/^(https?|socks5):\/\//i.test(httpProxy)) {
      toast('error', '代理地址需以 http://、https:// 或 socks5:// 开头')
      return
    }
    setSavingNet(true)
    const ok = await saveRuntimeConfig({ modelscopeBase: ms, catalogProxy: httpProxy })
    setSavingNet(false)
    if (!ok) return
    toast('success', ms || httpProxy ? '网络设置已保存' : '已恢复默认网络')
    setNetOpen(false)
    if (onlineQuery) void searchOnline(onlineQuery)
  }
  // 下载中心探索能力：排序、隐藏已下载、模型详情。
  const [onlineSort, setOnlineSort] = useState<'relevance' | 'downloads' | 'likes' | 'updated'>('relevance')
  const [hideDownloadedOnline, setHideDownloadedOnline] = useState(false)
  const [onlineDetail, setOnlineDetail] = useState<OnlineModel | null>(null)
  const [diskSpace, setDiskSpace] = useState<{
    modelsDir: string
    modelsFreeBytes: number | null
    downloadsDir: string
    downloadsFreeBytes: number | null
  } | null>(null)

  // 进入发现 / 解析下载页时读取磁盘空间：下载前就能判断放不放得下。
  useEffect(() => {
    if (tab !== 'discover' && tab !== 'resolve') return
    let alive = true
    void ipc.downloadDiskSpace()
      .then((value) => { if (alive) setDiskSpace(value) })
      .catch(() => { if (alive) setDiskSpace(null) })
    return () => { alive = false }
  }, [tab])

  // 粘贴模型链接 → 解析 → 选择变体下载。已知平台（HF/hf-mirror/ModelScope）走目录 API，
  // 其它平台粘贴文件直链（.gguf/.safetensors 等）也能解析下载。
  const [linkInput, setLinkInput] = useState('')
  const [resolved, setResolved] = useState<ResolvedModel | null>(null)
  const [resolving, setResolving] = useState(false)
  const [resolveError, setResolveError] = useState<string | null>(null)
  /** 可选变体 → 实际仓库文件；分片集在这里保持成组。 */
  const repoFileGroups = useMemo(
    () => normalizeFileGroups(resolved?.files ?? [], resolved?.fileGroups),
    [resolved],
  )
  const allResolvedFiles = useMemo(() => allRepoFiles(repoFileGroups), [repoFileGroups])
  const [selectedFiles, setSelectedFiles] = useState<string[]>([])
  /** 模型目录里实际已存在的仓库文件（app 下载过 / 手动放入 / 历史遗留）。 */
  const [localHits, setLocalHits] = useState<Set<string>>(new Set())

  // 切到「本机模型」自动重扫一次：手动往模型目录放文件（如补投 mmproj）
  // 后不必再点「扫描」按钮，列表状态即时更新。
  useEffect(() => {
    if (tab === 'local') void scan()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab])

  // 有下载任务完结时重取「本地已存在文件」集合：解析行的「已下载」状态
  // 不能只靠任务记录——bundle 里的投影、手动放入的文件都以磁盘实况为准。
  // 注意：downloadList 声明在后面，这里直接用 downloads，避免 TDZ。
  const doneTaskCount = Object.values(downloads).filter((item) => item.status === 'done').length
  useEffect(() => {
    if (!resolved || doneTaskCount === 0) return
    void ipc.catalogLocalHits([
      ...allResolvedFiles,
      ...(resolved.fileDetails ?? []).map((f) => f.path),
    ])
      .then((hits) => setLocalHits(new Set(hits)))
      .catch(() => undefined)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [doneTaskCount])
  const [preparingResolved, setPreparingResolved] = useState(false)
  /** 链接下载的语义：放入模型库（可运行） / 仅下载原始文件（不在本软件运行）。 */
  const [linkMode, setLinkMode] = useState<'library' | 'files'>('library')

  /** 发现页「获取模型」：带上仓库链接切到解析页并立即解析。 */
  const openLinkResolve = (url: string) => {
    setLinkInput(url)
    setTab('resolve')
    void resolveLink(url)
  }

  const resolveLink = async (urlArg?: string) => {
    const url = (urlArg ?? linkInput).trim()
    if (!url) return
    setResolving(true)
    setResolveError(null)
    setResolved(null)
    setSelectedFiles([])
    try {
      const result = await ipc.catalogResolve(url)
      setResolved(result)
      // 解析成功后按文件名核对本地模型目录：手动放入的投影、历史下载的文件
      // 都能立刻标成「已下载」，不再出现重解析后状态不变的问题。
      setLocalHits(new Set())
      const resultGroups = normalizeFileGroups(result.files, result.fileGroups)
      void ipc.catalogLocalHits([
        ...allRepoFiles(resultGroups),
        ...(result.fileDetails ?? []).map((f) => f.path),
      ])
        .then((hits) => setLocalHits(new Set(hits)))
        .catch(() => undefined)
      // 不能加载的仓库默认进入「仅下载」语义，并预选全部原始文件；
      // 用户仍可取消勾选，只拿自己需要的权重/配置。
      if (!result.supported && result.files.length > 0) {
        setLinkMode('files')
        setSelectedFiles(allRepoFiles(resultGroups))
      } else {
        setLinkMode('library')
        setSelectedFiles(result.file ? filesOfGroup(resultGroups, result.file) : [])
      }
    } catch (error) {
      setResolveError(errorMessage(error))
    } finally {
      setResolving(false)
    }
  }

  const isBundleFormat = (format: string) => ['mlx', 'safetensors', 'onnx'].includes(format)
  /** 与后端 scanner::is_mmproj_name 对齐：投影权重不能单独聊天，只能配套主模型。 */
  const isProjectorFile = (name: string) => /\.gguf$/i.test(name) && /(mmproj|projector)/i.test(name)

  const copyLink = (url: string | null | undefined, what: string) => {
    const value = url?.trim()
    if (!value) return
    void navigator.clipboard.writeText(value)
      .then(() => toast('success', `${what}已复制`))
      .catch(() => toast('error', '复制失败，请手动复制链接'))
  }

  // 运行难度：按当前选中的变体取评估结果（bundle 的所有分片评估结果相同）。
  const fitTone: Record<string, 'success' | 'accent' | 'warning' | 'danger' | 'neutral'> = {
    easy: 'success',
    comfortable: 'accent',
    tight: 'warning',
    impossible: 'danger',
    unknown: 'neutral',
  }
  const selectedSet = new Set(selectedFiles)
  const groupOf = (representative: string) => filesOfGroup(repoFileGroups, representative)
  const representativeOf = (file: string) => representativeOfFile(repoFileGroups, file)
  /** 分片组只有全部落盘才算已下载；部分分片存在时仍允许补下其余分片。 */
  const downloadedGroup = (representative: string) => groupOf(representative).every((file) => downloaded(file))
  const queuedGroup = (representative: string) => groupOf(representative).some((file) => isQueued(file))
  const toggleFile = (representative: string) => {
    // 已下载 / 已在下载队列的分片不重复下；一次点击勾选/取消整个量化组。
    const members = groupOf(representative).filter((file) => !downloaded(file) && !isQueued(file))
    if (members.length === 0) return
    const allSelected = members.every((file) => selectedSet.has(file))
    setSelectedFiles((current) => {
      const next = new Set(current)
      for (const file of members) {
        if (allSelected) next.delete(file)
        else next.add(file)
      }
      return [...next]
    })
  }
  const selectedFitIndex = resolved ? Math.max(0, resolved.files.findIndex(
    (file) => groupOf(file).some((member) => selectedSet.has(member)),
  )) : 0
  const activeFit = resolved?.fitness?.[selectedFitIndex]
  const mainFiles = resolved?.files.filter((file) => !isProjectorFile(file)) ?? []
  const projectorFiles = resolved?.files.filter(isProjectorFile) ?? []
  /** ModelScope 的 GGUF 仓库常把同一份量化复制到 gguf / gguf-v2…gguf-v8 多个
   *  目录（重打包批次不同）。按文件名归组只保留目录版本号最高的一份，其余折叠，
   *  否则用户会看到一排排同名文件误以为是不同模型。 */
  const dirVersionRank = (path: string) => {
    const dir = path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : ''
    const m = dir.match(/(\d+)(?!.*\d)/)
    return m ? Number(m[1]) : 0
  }
  const dedupeByBasename = (files: string[]) => {
    const groups = new Map<string, string[]>()
    for (const file of files) {
      const key = (file.split('/').pop() ?? file).toLowerCase()
      const bucket = groups.get(key) ?? []
      bucket.push(file)
      groups.set(key, bucket)
    }
    const keep: string[] = []
    const dupes: string[] = []
    for (const bucket of groups.values()) {
      if (bucket.length === 1) { keep.push(bucket[0]); continue }
      const best = [...bucket].sort(
        (a, b) => dirVersionRank(b) - dirVersionRank(a) || a.length - b.length,
      )[0]
      keep.push(best)
      dupes.push(...bucket.filter((file) => file !== best))
    }
    // files 本身按体积升序，去重后保持原顺序。
    keep.sort((a, b) => files.indexOf(a) - files.indexOf(b))
    return { keep, dupes }
  }
  const mainDedup = dedupeByBasename(mainFiles)
  /** 后端给出的逐文件用途说明；解析结果里没有时退化为「主模型 / 投影」两分法。 */
  const fileDetails = resolved?.fileDetails ?? []
  const detailByPath = new Map(fileDetails.map((detail) => [detail.path, detail]))
  const roleOf = (file: string): FileRole =>
    detailByPath.get(file)?.role ?? (isProjectorFile(file) ? 'projector' : 'main')
  /** MTP / LoRA / imatrix：不能作为模型运行，选中后只会「仅下载」。 */
  const isSpecialFile = (file: string) => SPECIAL_ROLES.includes(roleOf(file))
  /** 后端已把它们从可选模型里摘掉，这里单独成组，让用户能看见并按需下载。 */
  const specialFiles = fileDetails.filter(
    (detail) => SPECIAL_ROLES.includes(detail.role) && !resolved?.files.includes(detail.path),
  )

  const fileSize = (file: string) => {
    const index = resolved?.files.indexOf(file) ?? -1
    if (index >= 0) return resolved?.fileSizes?.[index] ?? null
    return detailByPath.get(file)?.sizeBytes ?? null
  }
  const projectorBytes = projectorFiles.reduce((sum, file) => sum + (fileSize(file) ?? 0), 0)

  /**
   * 解析结果里的单个文件行：一排一个，不再把所有变体挤成横排胶囊。
   * 同一模型的不同量化文件名前缀完全相同，旧版从中间省略后看不出差别；
   * 这里把量化（Q4_K_M / BF16 等）提为主标题、完整文件名作副标题，并显式显示适配度文字。
   */
  const variantRow = (
    file: string,
    opts: {
      selected: boolean
      fit?: FitAssessment | null
      downloaded?: boolean
      projector?: boolean
      readOnly?: boolean
      /** 角色的用途说明（如 MTP 为什么不能单独运行），显示在文件名下方。 */
      note?: string
      /** 后端给出的推荐文件：在行内显示「推荐」标记。 */
      recommended?: boolean
      /** 分片组展示：去掉分片后缀的规范文件名，配合 shardCount 显示。 */
      groupName?: string
      shardCount?: number
    },
  ) => {
    const quant = quantLabel(file)
    const name = basenameOf(file)
    const size = fileSize(file)
    const displayName = opts.groupName ?? name
    const title = quant ?? displayName
    const subtitle = quant ? displayName : null
    const { selected, fit, downloaded: isDownloaded, projector, readOnly, note, recommended, shardCount } = opts
    // 实时下载状态：解析行随下载队列事件刷新（下载中百分比、暂停、校验中、失败等）。
    const task = downloadTaskFor(file)
    const busy = !!task && (task.status === 'starting' || task.status === 'downloading' || task.status === 'verifying')
    const pausedTask = task?.status === 'paused' ? task : null
    const classes = [
      'link-resolve__row',
      selected && !isDownloaded ? 'link-resolve__row--active' : '',
      projector ? 'link-resolve__row--projector' : '',
      readOnly ? 'link-resolve__row--static' : '',
      isDownloaded || busy ? 'link-resolve__row--disabled' : '',
      pausedTask ? 'link-resolve__row--paused' : '',
    ].filter(Boolean).join(' ')
    const content = (
      <>
        <span className="link-resolve__row__check" aria-hidden="true">
          {selected && !readOnly && !isDownloaded ? <CheckIcon size={12} /> : null}
        </span>
        <span className="link-resolve__row__text">
          <span className="link-resolve__row__line">
            <span className="link-resolve__row__title">{title}</span>
            {subtitle ? <span className="link-resolve__row__subtitle">{subtitle}</span> : null}
            {shardCount && shardCount > 1 ? <Badge tone="neutral">{shardCount} 个分片</Badge> : null}
            {recommended ? <Badge tone="success">推荐</Badge> : null}
          </span>
          {note ? <span className="link-resolve__row__note">{note}</span> : null}
        </span>
        <span className="link-resolve__row__meta">
          {fit ? (
            <span
              className={`link-resolve__row__fit link-resolve__row__fit--${fit.level}`}
              title={fit.detail}
            >
              <span className={`link-resolve__fit-dot link-resolve__fit-dot--${fit.level}`} />
              {fit.label}
            </span>
          ) : null}
          {isDownloaded ? (
            <Badge tone="success">已下载</Badge>
          ) : task?.status === 'verifying' ? (
            <Badge tone="accent">校验中</Badge>
          ) : task && (task.status === 'starting' || task.status === 'downloading') ? (
            <Badge tone="accent">下载中 {task.percent.toFixed(0)}%</Badge>
          ) : pausedTask ? (
            <Badge tone="warning">已暂停</Badge>
          ) : task?.status === 'error' ? (
            <Badge tone="danger">下载失败</Badge>
          ) : task?.status === 'cancelled' ? (
            <Badge tone="warning">已取消</Badge>
          ) : size != null ? (
            <span className="link-resolve__row__size">{formatBytes(size)}</span>
          ) : null}
        </span>
      </>
    )
    // 已下载 / 只读 / 下载中的行禁止勾选；暂停行点击即恢复该下载任务。
    if (readOnly || isDownloaded || busy) return <div key={file} className={classes}>{content}</div>
    if (pausedTask) {
      return (
        <BaseButton
          key={file}
          type="button"
          title="下载已暂停，点击继续该任务"
          className={classes}
          onClick={() => void resumeDownload(pausedTask.taskId)}
        >
          {content}
        </BaseButton>
      )
    }
    return (
      <BaseButton
        key={file}
        type="button"
        aria-pressed={selected}
        title={`${groupOf(file).join('\n')}${size != null ? ` · 合计 ${formatBytes(size)}` : ''}`}
        className={classes}
        onClick={() => toggleFile(file)}
      >
        {content}
      </BaseButton>
    )
  }

  /** 把一个仓库的多个文件按顺序加入下载队列；已下载/在队列里的跳过。 */
  const startRepoFiles = async (
    repo: string,
    source: string,
    files: string[],
    preferMirror: boolean,
    downloadOnly: boolean,
    originUrl?: string | null,
  ) => {
    for (const file of files) {
      if (!downloadOnly && (downloaded(file) || activeDownloadFor(file))) continue
      if (source === 'hf') {
        await startDownload({ repo, file, preferMirror, downloadOnly, originUrl })
      } else {
        const encodedRepo = repo.split('/').map(encodeURIComponent).join('/')
        await startDownload({
          url: `https://www.modelscope.cn/models/${encodedRepo}/resolve/master/${file}`,
          fileName: file,
          downloadOnly,
          originUrl,
        })
      }
    }
  }

  /** 下载目录名：分片组去掉 `-0000N-of-` 后缀，同组分片才能落进同一个模型目录。 */
  const bundleNameFor = (file: string) => modelDirName(file)
  /**
   * 多文件合并下载的目录名：只有一个主模型时用它的文件名（与视觉模型包一致），
   * 多个主模型时用仓库名，避免把两个量化塞进以其中一个命名的目录里。
   */
  const bundleDirName = (files: string[]) => {
    const mains = files.filter((file) => !isProjectorFile(file) && !isSpecialFile(file))
    if (mains.length === 1) return bundleNameFor(mains[0])
    return resolved?.repo.split('/').filter(Boolean).pop() ?? bundleNameFor(files[0])
  }
  /** 主模型 + 投影必须是一个下载任务、一个模型目录；不能再拆成两张卡片。 */
  const startVisionBundles = async (
    repo: string,
    source: string,
    revision: string | undefined,
    mains: string[],
    projectors: string[],
    preferMirror: boolean,
    downloadOnly: boolean,
    expectedSha256ByFile?: Record<string, string>,
    originUrl?: string | null,
  ) => {
    const uniqueProjectors = [...new Set(projectors)]
    if (uniqueProjectors.length === 0) return 0
    let started = 0
    if (source !== 'hf' && source !== 'modelscope') {
      // 直链没有仓库相对路径，无法安全拼出投影文件地址；调用方不会走到这里。
      return 0
    }
    for (const main of mains) {
      const extras = uniqueProjectors.filter((file) => file !== main)
      // 主模型已在本地：只补投影文件，仍落进同一个 bundle 目录。
      // 分片组要展开成全部分片，不能只下首片。
      const files = downloadedGroup(main) ? extras : [...groupOf(main), ...extras]
      if (files.length === 0) continue
      await startDownload({
        repo,
        files,
        bundleName: bundleNameFor(main),
        source,
        revision,
        preferMirror,
        downloadOnly,
        expectedSha256ByFile,
        originUrl,
      })
      started += 1
    }
    return started
  }

  /** 返回是否真正创建了下载任务：调用方据此跳转到「下载任务」页。 */
  const downloadResolved = async (withVision = false, forceDownloadOnly = false): Promise<boolean> => {
    if (!resolved || preparingResolved) return false
    const downloadOnly = forceDownloadOnly || linkMode === 'files' || !resolved.supported
    if (!resolved.supported && resolved.files.length === 0) {
      toast('error', resolved.reason)
      return false
    }
    if (effectiveSelected.length === 0) {
      toast('error', '请先勾选要下载的文件')
      return false
    }
    const bundleFormat = isBundleFormat(resolved.format)
    const isBundle = bundleFormat && !downloadOnly
    setPreparingResolved(true)
    try {
      // 多文件目录 + 仅下载：仍按 bundle 整目录落地到独立子目录，
      // 避免不同子目录里的同名配置/分片互相覆盖。
      if (downloadOnly && bundleFormat) {
        // 尊重用户对文件的勾选：只下载选中的文件，不擅自把取消勾选的分片也下下来。
        await startDownload({
          repo: resolved.repo,
          files: effectiveSelected,
          source: resolved.source,
          revision: resolved.revision,
          preferMirror: resolved.source === 'hf' && (resolved.preferMirror || hfPreferMirror),
          downloadOnly: true,
          originUrl: resolved.originUrl,
        })
        toast('info', `已开始仅下载所选 ${effectiveSelected.length} 个文件，不会加入模型库`)
        return true
      }
      // 通用直链（未知平台）：直接把 URL 交给下载器，不依赖 repo/tree API。
      if (resolved.source === 'direct' && resolved.directUrl) {
        await startDownload({
          url: resolved.directUrl,
          fileName: effectiveSelected[0] ?? resolved.file ?? undefined,
          downloadOnly,
          originUrl: resolved.originUrl,
        })
      } else if (isBundle) {
        await startDownload({
          repo: resolved.repo,
          files: resolved.files,
          source: resolved.source,
          revision: resolved.revision,
          preferMirror: resolved.source === 'hf' && (resolved.preferMirror || hfPreferMirror),
          downloadOnly,
          originUrl: resolved.originUrl,
        })
      } else {
        const preferMirror = resolved.source === 'hf' && (resolved.preferMirror || hfPreferMirror)
        // MTP / LoRA / imatrix 不能单独作为模型运行，但可以跟主模型放在同一个目录里。
        const specialSelected = effectiveSelected.filter(isSpecialFile)
        const modelFiles = effectiveSelected.filter((file) => !isSpecialFile(file))
        const pending = downloadOnly
          ? modelFiles
          : modelFiles.filter((file) => !downloaded(file) && !activeDownloadFor(file))
        // 「主模型+投影」按钮的承诺：投影必须随主模型一起下，
        // 不管用户有没有勾选投影行（旧逻辑没勾投影就只下主模型，是误导）。
        const visionProjectors = withVision
          ? projectorFiles.filter((file) => !downloaded(file) && !activeDownloadFor(file))
          : []
        const visionMains = withVision
          ? (effectiveMainFiles.length > 0
              ? effectiveMainFiles
              : mainFiles.filter((file) => downloaded(file)))
          : []
        if (pending.length === 0 && specialSelected.length === 0 && visionProjectors.length === 0) {
          toast('info', '所选文件已在本地或队列中，重新加载模型即可生效')
          return false
        }
        // 没有任何可运行的主模型时，附属文件只能「仅下载」到独立目录。
        const filesOnly = downloadOnly || pending.length === 0
        const repoSource = resolved.source === 'hf' || resolved.source === 'modelscope'
        // GGUF 分片组：一组就是一个模型，必须整组落到同一个目录；
        // 不同量化的分片不能混在一起，否则扫描与 llama.cpp 都会把它们当成一份权重。
        const shardReps = [...new Set(pending.map(representativeOf))]
          .filter((rep) => groupOf(rep).length > 1)
        let shardFileCount = 0
        for (const rep of shardReps) {
          const members = pending.filter((file) => representativeOf(file) === rep)
          if (members.length === 0) continue
          shardFileCount += members.length
          await startDownload({
            repo: resolved.repo,
            files: members,
            bundleName: bundleNameFor(rep),
            source: resolved.source,
            revision: resolved.revision,
            preferMirror,
            downloadOnly: filesOnly,
            originUrl: resolved.originUrl,
          })
        }
        const remaining = pending.filter((file) => !shardReps.includes(representativeOf(file)))
        if (shardReps.length > 0
          && remaining.length === 0 && specialSelected.length === 0 && visionProjectors.length === 0) {
          toast('info', filesOnly
            ? `已开始仅下载 ${shardFileCount} 个分片文件到 ${shardReps.length} 个独立目录，不加入模型库 · 进度见下载任务`
            : `已开始下载 ${shardReps.length} 组分片模型（共 ${shardFileCount} 个分片，每组在同一目录），进度见下载任务`)
          return true
        }
        const all = [...remaining, ...specialSelected]
        if (repoSource && all.length > 1) {
          // 勾选多个文件 = 一个模型目录：主模型 / 视觉投影 / MTP 一起下载、一起扫描，
          // 不再各自平铺到 models 根目录变成几条互不相干的记录。
          await startDownload({
            repo: resolved.repo,
            files: all,
            bundleName: bundleDirName(all),
            source: resolved.source,
            revision: resolved.revision,
            preferMirror,
            downloadOnly: filesOnly,
            originUrl: resolved.originUrl,
          })
          toast('info', filesOnly
            ? `已开始仅下载 ${all.length} 个文件到同一个目录，不加入模型库 · 进度见下载任务`
            : `已开始下载 ${all.length} 个文件到同一个模型目录（含${all.some(isProjectorFile) ? '视觉投影' : '附属权重'}），进度见下载任务`)
          return true
        }
        if (withVision && visionMains.length > 0 && visionProjectors.length > 0) {
          // 一个主模型 = 一个 bundle 任务；投影作为附属文件进入同一子目录，
          // 不再出现「主模型卡片 + mmproj 卡片」或两个独立下载项。
          // 投影取全部未下载的投影文件，不依赖勾选；主模型已下载时只补投影。
          const started = await startVisionBundles(
            resolved.repo,
            resolved.source,
            resolved.revision,
            visionMains,
            visionProjectors,
            preferMirror,
            downloadOnly,
            undefined,
            resolved.originUrl,
          )
          if (started === 0 && specialSelected.length === 0) {
            toast('info', '所选主模型已在本地或队列中，重新加载模型即可生效')
            return false
          }
          if (specialSelected.length > 0) {
            await startRepoFiles(resolved.repo, resolved.source, specialSelected, preferMirror, true, resolved.originUrl)
          }
          toast('info', downloadOnly
            ? `已开始仅下载 ${started} 组模型文件（含视觉投影），不加入模型库 · 进度见下载任务`
            : `已开始下载 ${started} 组模型文件（主模型 + 视觉投影在同一目录），完成后重新加载模型即可传图`)
          return true
        }
        if (remaining.length > 0) {
          await startRepoFiles(resolved.repo, resolved.source, remaining, preferMirror, downloadOnly, resolved.originUrl)
        }
        if (specialSelected.length > 0) {
          await startRepoFiles(resolved.repo, resolved.source, specialSelected, preferMirror, true, resolved.originUrl)
        }
        const fileCount = remaining.length + shardFileCount
        const hasProjector = remaining.some(isProjectorFile)
        toast('info', downloadOnly
          ? `已开始仅下载 ${fileCount + specialSelected.length} 个文件，不加入模型库 · 进度见下载任务`
          : hasProjector
            ? `已开始下载 ${fileCount} 个文件（含视觉投影），完成后重新加载模型即可传图`
            : specialSelected.length > 0
              ? `已开始下载 ${fileCount} 个模型文件；另有 ${specialSelected.length} 个附属文件仅下载到本地 · 进度见下载任务`
              : shardReps.length > 0
                ? `已开始下载 ${shardReps.length} 组分片模型（共 ${shardFileCount} 个分片）及 ${remaining.length} 个文件，进度见下载任务`
                : `已开始下载 ${fileCount} 个文件，进度见下载任务`)
        return true
      }
      toast('info', downloadOnly
        ? '已开始仅下载，不会加入模型库 · 进度见下载任务'
        : isBundle ? '已开始下载完整模型目录，进度见下载任务' : '已开始下载，进度见下载任务')
      return true
    } catch (error) {
      toast('error', `启动下载失败：${errorMessage(error)}`)
      return false
    } finally {
      setPreparingResolved(false)
    }
  }

  const downloadList = Object.values(downloads)
  const activeDownloadFiles = new Set(
    downloadList.filter((d) => d.status === 'downloading' || d.status === 'paused' || d.status === 'verifying' || d.status === 'starting').map((d) => d.fileName),
  )
  // 「已下载」判定：预建文件名索引（O(n) 一次），避免每张卡片线性扫描本地模型
  // 造成 O(卡片数²)。命中规则与 isDownloadedFileName 一致（精确名 / 路径末段）。
  const downloadedNameSet = useMemo(() => {
    const set = new Set<string>()
    for (const m of local) {
      const name = (m.name ?? '').toLowerCase()
      if (name) {
        set.add(name)
        // 完整仓库名 org/repo 的末段也要加入：bundle 落地后 name 是完整 repo，
        // 而「下载完整模型目录」按钮用 repo 末段判断，不加会误显示可重复下载。
        const repoTail = name.split('/').filter(Boolean).pop()
        if (repoTail) set.add(repoTail)
      }
      const path = (m.path ?? '').toLowerCase()
      if (path) {
        set.add(path)
        const tail = path.split('/').pop()
        if (tail) set.add(tail)
      }
    }
    for (const d of Object.values(downloads)) {
      // 仅下载的文件落在独立目录，不应把模型库里的同名文件误标成「已下载」。
      if (d.status !== 'done' || d.req.downloadOnly) continue
      if (d.fileName) set.add(d.fileName.toLowerCase())
      // bundle 任务（主模型+投影）的 fileName 只是主模型：req.files 里的
      // 投影/附属文件也必须全部标已下载，否则投影行永远停在「未下载」。
      for (const f of d.req.files ?? []) {
        const base = f.split('/').pop()
        if (base) set.add(base.toLowerCase())
      }
    }
    return set
  }, [local, downloads])
  const downloaded = (fileName: string | null | undefined) => {
    if (!fileName) return false
    if (localHits.has(fileName)) return true
    const base = fileName.split('/').pop()?.toLowerCase()
    if (!base) return false
    return downloadedNameSet.has(base) || downloadedNameSet.has(fileName.toLowerCase())
  }
  // 主模型已下载时可以只补下投影文件；否则必须先选一个主模型。
  const hasDownloadedMain = mainFiles.some(downloadedGroup)
  const activeDownloadFor = (fileName: string | null | undefined) => {
    if (!fileName) return undefined
    // 分片组的 bundle 任务名是规范名，仓库路径是具体分片；用任务覆盖关系判断更可靠。
    const task = downloadTaskFor(fileName)
    return task && !['done', 'error', 'cancelled'].includes(task.status) ? task : undefined
  }
  /** bundle 任务的任务名是主模型文件名去掉扩展名，需要单独识别，防止重复下载。 */
  const activeBundleFor = (mainFile: string) => {
    const name = bundleNameFor(mainFile)
    return downloadList.find((item) => (
      item.fileName === name && !['done', 'error', 'cancelled'].includes(item.status)
    ))
  }
  /** 下载任务是否覆盖某个仓库文件：bundle 任务要把 req.files 里的投影/附属也算上。 */
  const taskCoversFile = (item: DownloadItem, file: string) => {
    const base = file.split('/').pop() ?? file
    const stem = base.replace(/\.[^.]+$/, '')
    const names = [item.fileName, item.req.file, item.req.fileName, item.req.bundleName, ...(item.req.files ?? [])]
    return names.some((n) => !!n && (n === file || (n.split('/').pop() ?? '') === base || n === stem))
  }
  /** 该文件对应的未完结下载任务（含暂停/失败），用于解析行实时显示状态。 */
  const downloadTaskFor = (file: string) => downloadList.find((item) => item.status !== 'done' && taskCoversFile(item, file))
  /** 该文件是否已被队列占用（进行中的任务，失败/取消不算）：占用时禁止勾选。 */
  const isQueued = (file: string) => {
    const task = downloadTaskFor(file)
    return !!task && task.status !== 'error' && task.status !== 'cancelled'
  }
  /**
   * 有效选中集：把已下载 / 已在队列 / 已完成的文件从「已选 N 项」计数与下载按钮中剔除。
   * 用户先下了 BF16、再选 Q2_K 时，计数应只反映这次真正要下载的文件，避免误导。
   */
  const effectiveSelected = selectedFiles.filter((file) => !downloaded(file) && !isQueued(file))
  const effectiveSet = new Set(effectiveSelected)
  // 体积按「组」计算，避免把分片重复相加或只算首片。
  const effectiveGroupCount = new Set(effectiveSelected.map(representativeOf)).size
  const effectiveBytes = [...new Set(effectiveSelected.map(representativeOf))]
    .reduce((sum, rep) => sum + (fileSize(rep) ?? 0), 0)
  const effectiveMainFiles = mainFiles.filter((file) => groupOf(file).some((member) => effectiveSet.has(member)))
  const effectiveProjectorFiles = projectorFiles.filter((file) => groupOf(file).some((member) => effectiveSet.has(member)))
  const canDownloadSelected = effectiveSelected.length > 0
    && (linkMode === 'files' || !resolved?.supported || isBundleFormat(resolved?.format ?? '')
      || effectiveMainFiles.length > 0 || (hasDownloadedMain && effectiveProjectorFiles.length > 0))
  // ---- 下载中心聚合信息 ----
  const runningDownloads = downloadList.filter((item) => item.status === 'downloading' || item.status === 'starting')
  const pausedDownloads = downloadList.filter((item) => item.status === 'paused')
  const erroredDownloads = downloadList.filter((item) => item.status === 'error' || item.status === 'cancelled')
  // 页头常驻下载指示：任何 tab 下都能看到进行中 / 暂停 / 失败任务，点击跳到下载任务区。
  const activeDownloadCount = runningDownloads.length + pausedDownloads.length + erroredDownloads.length
  const goToDownloads = () => {
    setTab('resolve')
    scrollToDownloads()
  }
  const aggregateSpeed = runningDownloads.reduce((sum, item) => sum + (item.speedBps || 0), 0)
  const remainingBytes = runningDownloads.reduce(
    (sum, item) => sum + Math.max(0, (item.total ?? item.received) - item.received),
    0,
  )
  const remainingSecs = aggregateSpeed > 0 ? remainingBytes / aggregateSpeed : null

  // ---- 在线搜索结果：用途 / 规模筛选 + 排序 + 隐藏已下载 ----
  /** 用途分类：按名称与标签的关键词软匹配，全部档不过滤。 */
  const categoryKeywords: Record<Exclude<typeof discoverCategory, 'all'>, string[]> = {
    chat: ['chat', 'instruct', '对话', 'qwen', 'llama', 'gemma'],
    code: ['coder', 'code', '编程', 'deepseek'],
    vision: ['vision', 'vl', '视觉', ' multimodal', 'mmproj'],
    light: ['mini', 'small', 'light', '0.5b', '1.5b', '3b', '4b', '轻量'],
  }
  const matchCategory = (name: string, tags: string[]) => {
    if (discoverCategory === 'all') return true
    if (discoverCategory === 'light') {
      const m = name.match(/(\d+(?:\.\d+)?)\s*b/i)
      return m ? Number(m[1]) <= 4 : true
    }
    const hay = `${name} ${tags.join(' ')}`.toLowerCase()
    return categoryKeywords[discoverCategory].some((kw) => hay.includes(kw))
  }
  const matchScale = (paramsB: number | null) => {
    if (discoverScale === 'all' || paramsB == null) return true
    if (discoverScale === 'small') return paramsB <= 4
    if (discoverScale === 'medium') return paramsB > 4 && paramsB <= 14
    return paramsB > 14
  }
  const visibleOnline = online
    .filter((model) => !hideDownloadedOnline || !downloaded(model.file))
    .filter((model) => matchCategory(model.name, model.tags) && matchScale(model.paramsB))
    .slice()
    .sort((a, b) => {
      switch (onlineSort) {
        case 'downloads':
          return (b.downloads ?? -1) - (a.downloads ?? -1)
        case 'likes':
          return (b.likes ?? -1) - (a.likes ?? -1)
        case 'updated':
          return (Date.parse(b.updatedAt ?? '') || 0) - (Date.parse(a.updatedAt ?? '') || 0)
        default:
          return 0
      }
    })
  const retryDownload = (item: DownloadItem) => {
    // 轮询重建的任务拿不到原始请求（req 里 url 只是文件名），重试必然失败。
    if (item.reqReliable === false && !item.recovered) {
      toast('error', '该任务的原始下载信息已丢失，请重新解析链接后再下载')
      return
    }
    // 已完成任务的目标文件还在磁盘上，必须显式授权覆盖，否则后端会直接报错。
    void startDownload(item.status === 'done'
      ? { ...item.req, overwriteExisting: true }
      : item.req)
  }

  const recommended = catalog.find((model) => model.id === recommendedId)
  const formatFilter = (model: ModelRecord) => localFormat === 'all' || model.format === localFormat
  const filteredLocal = local.filter((model) => (
    model.name.toLowerCase().includes(localModelQuery.trim().toLowerCase()) && formatFilter(model)
  ))
  const localTotalBytes = filteredLocal.reduce((sum, model) => sum + (model.sizeBytes ?? 0), 0)
  /** 顶部统一的 Tab 与搜索框配置：搜索框语义随当前页签切换。 */
  const tabItems: SegmentedTabItem<Tab>[] = [
    { key: 'providers', label: '外部服务', count: visibleProviders.length },
    { key: 'local', label: '本地文件', count: local.length },
    { key: 'discover', label: '发现' },
    { key: 'resolve', label: '解析下载', count: runningDownloads.length || null, badgeTone: 'accent' },
  ]
  const toolbarSearch = {
    providers: {
      value: providerQuery, set: setProviderQuery,
      placeholder: '搜索外部服务名称或地址…', label: '搜索外部服务', submit: undefined as (() => void) | undefined,
    },
    local: {
      value: localModelQuery, set: setLocalModelQuery,
      placeholder: '搜索本地模型…', label: '搜索本地模型', submit: undefined as (() => void) | undefined,
    },
    discover: {
      value: onlineInput, set: setOnlineInput,
      placeholder: '搜索模型名称或仓库 ID…', label: '搜索在线模型', submit: () => void searchOnline(onlineInput),
    },
  }[tab]

  const importGguf = async () => {
    try {
      const selected = await open({ multiple: false, directory: false, filters: [{ name: 'GGUF 模型', extensions: ['gguf'] }] })
      if (typeof selected !== 'string') return
      const record = await ipc.importModel(selected)
      toast('success', `已导入 ${record.name}`)
      await refreshLocal()
    } catch (error) {
      toast('error', `导入失败：${errorMessage(error)}`)
    }
  }

  const importMlx = async () => {
    try {
      const selected = await open({ multiple: false, directory: true })
      if (typeof selected !== 'string') return
      const record = await ipc.importModel(selected)
      toast('success', `已导入 ${record.name}`)
      await refreshLocal()
    } catch (error) {
      toast('error', `导入失败：${errorMessage(error)}`)
    }
  }

  const downloadCatalog = (model: CatalogModel) => {
    void (async () => {
      try {
        const files = await ipc.catalogGgufFiles(model.repo, 'hf')
        const projector = files.find(isProjectorFile)
        if (projector && !activeBundleFor(model.file)) {
          // 精选目录的视觉投影与主模型合成一个 bundle：同一子目录、单一任务，
          // sha256 仍只校验主模型，避免把投影文件的哈希错配到主权重上。
          await startVisionBundles(
            model.repo,
            'hf',
            undefined,
            [model.file],
            [projector],
            hfPreferMirror,
            false,
            model.expectedSha256 ? { [model.file]: model.expectedSha256 } : undefined,
            canonicalRepoUrl(model.repo, 'hf'),
          )
          toast('info', '已开始下载主模型 + 视觉投影（同一模型目录），完成后重新加载即可传图')
          setTab('resolve')
          scrollToDownloads()
          return
        }
      } catch {
        // 仓库列表读取失败时退回主模型单文件下载，不阻断用户。
      }
      await startDownload({
        repo: model.repo,
        file: model.file,
        expectedSha256: model.expectedSha256,
        preferMirror: hfPreferMirror,
        originUrl: canonicalRepoUrl(model.repo, 'hf'),
      })
      setTab('resolve')
      scrollToDownloads()
    })()
  }

  // 在线搜索卡片只有一个下载按钮：先读仓库文件列表，把配套视觉投影合成一个
  // 模型包下载，避免用户下载后才发现发图失败，也避免根目录出现两个 GGUF。
  const downloadOnline = (model: import('../lib/types').OnlineModel) => {
    void (async () => {
      try {
        const files = await ipc.catalogGgufFiles(model.repo, model.source)
        const projector = files.find(isProjectorFile)
        const main = model.file && !isProjectorFile(model.file)
          ? model.file
          : files.find((file) => !isProjectorFile(file)) ?? files[0]
        if (!main) {
          toast('error', '未找到该仓库的 GGUF 文件，请到模型页面确认')
          return
        }
        if (projector && !activeBundleFor(main)) {
          await startVisionBundles(
            model.repo,
            model.source,
            undefined,
            [main],
            [projector],
            model.source === 'hf' && hfPreferMirror,
            false,
            undefined,
            canonicalRepoUrl(model.repo, model.source),
          )
          toast('info', '已开始下载主模型 + 视觉投影（同一模型目录），完成后重新加载即可传图')
          setTab('resolve')
          scrollToDownloads()
          return
        }
        if (!downloaded(main) && !activeDownloadFor(main)) {
          await startRepoFiles(model.repo, model.source, [main], model.source === 'hf' && hfPreferMirror, false, canonicalRepoUrl(model.repo, model.source))
        }
        toast('info', '已开始下载，进度见下载任务')
        setTab('resolve')
        scrollToDownloads()
      } catch (error) {
        const file = model.file
        if (!file) {
          toast('error', `读取仓库文件失败：${errorMessage(error)}`)
          return
        }
        await startRepoFiles(model.repo, model.source, [file], model.source === 'hf' && hfPreferMirror, false, canonicalRepoUrl(model.repo, model.source))
        toast('info', '已开始下载，进度见下载任务')
        setTab('resolve')
        scrollToDownloads()
      }
    })()
  }

  const openEditor = (config?: ProviderConfig) => {
    setEditing(config ? { ...config } : blankProvider())
    setEditorOpen(true)
  }

  // 页面说明与当前页签无关，所有页签常驻显示，避免切到「本地文件」后描述消失。
  return (
    <PageFrame
      title="模型库"
      desc="连接外部服务、管理本地模型文件，或从仓库解析下载。所有模型都留在本机。"
      className="page--models"
      actions={
        <div className="models-add">
          {activeDownloadCount > 0 ? (
            <BaseButton
              type="button"
              className={`download-tray${erroredDownloads.length > 0 ? ' download-tray--error' : ''}`}
              onClick={goToDownloads}
              title={erroredDownloads.length > 0
                ? `${erroredDownloads.length} 个下载失败或已取消，点击查看`
                : `${runningDownloads.length} 个下载中${pausedDownloads.length ? ` · ${pausedDownloads.length} 个已暂停` : ''}，点击查看进度`}
            >
              <DownloadIcon size={12} />
              <span>
                {runningDownloads.length > 0
                  ? `下载中 ${runningDownloads.length}`
                  : erroredDownloads.length > 0
                    ? `${erroredDownloads.length} 个下载异常`
                    : `已暂停 ${pausedDownloads.length}`}
              </span>
              {aggregateSpeed > 0 ? <span className="download-tray__speed">{speedText(aggregateSpeed)}</span> : null}
            </BaseButton>
          ) : null}
          {tab === 'providers' ? (
            <Button size="sm" variant="primary" onClick={() => openEditor()}>
              <PlusIcon size={14} />
              添加外部服务
            </Button>
          ) : tab === 'local' ? (
            <div className="models-add__menu-wrap">
              <Button size="sm" variant="primary" aria-expanded={importMenuOpen} onClick={() => setImportMenuOpen((open) => !open)}>
                <PlusIcon size={14} />
                导入本地模型
              </Button>
              {importMenuOpen ? (
                <>
                  <BaseButton type="button" className="menu-dismiss" aria-label="关闭导入菜单" onClick={() => setImportMenuOpen(false)} />
                  <div className="import-menu">
                    <BaseButton type="button" onClick={() => { setImportMenuOpen(false); void importGguf() }}>
                      <BoxIcon size={14} />
                      <span><strong>选择 GGUF 文件…</strong><small>导入单个 .gguf 模型</small></span>
                    </BaseButton>
                    <BaseButton type="button" onClick={() => { setImportMenuOpen(false); void importMlx() }}>
                      <FolderIcon size={14} />
                      <span><strong>选择 MLX 目录…</strong><small>导入完整模型文件夹</small></span>
                    </BaseButton>
                  </div>
                </>
              ) : null}
            </div>
          ) : null}
        </div>
      }
    >

        {busyId ? (
          <div className="models-busy-banner" role="status" aria-live="polite">
            正在加载模型，期间其它加载按钮暂时锁定以避免抢占中断，请稍候…
          </div>
        ) : null}

        <div className="models-toolbar">
          <div className="models-toolbar__left">
            <SegmentedTabs<Tab> items={tabItems} value={tab} onChange={setTab} ariaLabel="模型来源" />
          </div>
          {tab !== 'resolve' ? (
            <div className="models-toolbar__right">
              <label className="search-field">
                <SearchIcon size={14} />
                <input
                  value={toolbarSearch.value}
                  placeholder={toolbarSearch.placeholder}
                  aria-label={toolbarSearch.label}
                  onChange={(event) => toolbarSearch.set(event.target.value)}
                  onKeyDown={(event) => { if (event.key === 'Enter' && toolbarSearch.submit) toolbarSearch.submit() }}
                />
                {toolbarSearch.value ? (
                  <BaseButton type="button" className="search-clear" aria-label="清空搜索" onClick={() => toolbarSearch.set('')}>
                    <XIcon size={12} />
                  </BaseButton>
                ) : null}
              </label>
            </div>
          ) : null}
        </div>


        {tab === 'providers' ? (
          <section className="models-section" aria-labelledby="provider-section-title">
            <div className="models-section__head">
              <div>
                <h2 id="provider-section-title">已连接的外部服务</h2>
                <p>点击展开查看外部服务内的模型，或用主按钮启动 / 停止。</p>
              </div>
            </div>

            {filteredProviders.length === 0 ? (
              <EmptyState
                icon={<ServerIcon size={20} />}
                title={providerQuery ? '没有匹配的外部服务' : '从外部服务开始'}
                description={providerQuery ? '换个名称或地址再试试。' : '添加 Ollama、LM Studio 或任意兼容接口，即可读取外部服务中已部署的模型。未使用的预设不会显示在这里。'}
                action={providerQuery ? <Button variant="outline" onClick={() => setProviderQuery('')}>清除搜索</Button> : <Button variant="primary" onClick={() => openEditor()}><PlusIcon size={14} />添加外部服务</Button>}
              />
            ) : (
              <div className="provider-list">
                {filteredProviders.map((provider) => (
                  <ProviderCard
                    key={provider.id}
                    config={provider}
                    expanded={expandedProviderId === provider.id}
                    onToggle={() => setExpandedProviderId((current) => current === provider.id ? null : provider.id)}
                    onEdit={() => openEditor(provider)}
                  />
                ))}
              </div>
            )}

          </section>
        ) : null}

        {tab === 'local' ? (
          <section className="models-section" aria-label="本地文件">
            {local.length > 0 ? (
              <div className="models-local-bar">
                <SegmentedTabs<LocalFormat>
                  items={[
                    { key: 'all', label: '全部', count: local.length },
                    { key: 'gguf', label: 'GGUF', count: local.filter((m) => m.format === 'gguf').length || null },
                    { key: 'safetensors', label: 'Safetensors', count: local.filter((m) => m.format === 'safetensors').length || null },
                    { key: 'mlx', label: 'MLX', count: local.filter((m) => m.format === 'mlx').length || null },
                    { key: 'onnx', label: 'ONNX', count: local.filter((m) => m.format === 'onnx').length || null },
                  ]}
                  value={localFormat}
                  onChange={setLocalFormat}
                  variant="subtle"
                  size="sm"
                  ariaLabel="按格式筛选本地模型"
                />
                <span className="models-local-bar__summary">
                  <span><strong>{filteredLocal.length}</strong> 个文件</span>
                  <i className="models-local-bar__sep" aria-hidden />
                  <span>占用 <strong>{formatBytes(localTotalBytes)}</strong></span>
                  <i className="models-local-bar__sep" aria-hidden />
                  <span>可用内存 {usableGb.toFixed(1)} GB</span>
                </span>
                <Button size="sm" variant="ghost" className="models-local-bar__scan" onClick={() => void scan()} loading={loading}>
                  <RefreshIcon size={12} /> 扫描
                </Button>
              </div>
            ) : null}
            {local.length === 0 ? (
              <EmptyState
                icon={<BoxIcon size={20} />}
                title="还没有本地模型文件"
                description="扫描会查找常见模型目录；你也可以直接导入 GGUF 文件或 MLX 文件夹。"
                action={
                  <div className="models-local-empty">
                    <Button variant="primary" onClick={() => void importGguf()}><PlusIcon size={14} />导入本地模型</Button>
                    <Button variant="outline" onClick={() => setTab('discover')}><GlobeIcon size={14} />去发现页下载</Button>
                    <Button variant="ghost" onClick={() => void scan()} loading={loading}><RefreshIcon size={14} />扫描本地</Button>
                  </div>
                }
              />
            ) : filteredLocal.length === 0 ? (
              <EmptyState
                icon={<SearchIcon size={20} />}
                title="没有匹配的模型"
                description="换个关键词或格式再试试。"
                action={<Button variant="outline" onClick={() => { setLocalModelQuery(''); setLocalFormat('all') }}>清除筛选</Button>}
              />
            ) : (
              <LocalModelList
                models={filteredLocal}
                profiles={profiles}
                activeId={activeId}
                busyId={busyId}
                usableGb={usableGb}
                onLoad={openLoad}
                onReveal={(model) => void ipc.revealModel(model.id).catch((error) => toast('error', errorMessage(error)))}
                onCopyPath={(path) => void navigator.clipboard.writeText(path).then(() => toast('success', '路径已复制'))}
                onCopyLink={(url) => copyLink(url, '来源链接')}
                onDelete={setPendingDelete}
              />
            )}
          </section>
        ) : null}

        {tab === 'discover' ? (
          <div className="download-center">
            <div className="online-search">
              <div className="discover-filters">
                <div className="discover-filters__group" role="group" aria-label="按用途筛选">
                  <span className="discover-filters__label">用途</span>
                  <SegmentedTabs<DiscoverCategory>
                    items={[
                      { key: 'all', label: '推荐' },
                      { key: 'chat', label: '对话' },
                      { key: 'code', label: '编程' },
                      { key: 'vision', label: '视觉' },
                      { key: 'light', label: '轻量' },
                    ]}
                    value={discoverCategory}
                    onChange={setDiscoverCategory}
                    variant="subtle"
                    size="sm"
                    ariaLabel="按用途筛选"
                  />
                </div>
                <div className="discover-filters__group" role="group" aria-label="按规模筛选">
                  <span className="discover-filters__label">规模</span>
                  <SegmentedTabs<DiscoverScale>
                    items={[
                      { key: 'all', label: '不限' },
                      { key: 'small', label: '≤ 4B' },
                      { key: 'medium', label: '4–14B' },
                      { key: 'large', label: '> 14B' },
                    ]}
                    value={discoverScale}
                    onChange={setDiscoverScale}
                    variant="subtle"
                    size="sm"
                    ariaLabel="按规模筛选"
                  />
                </div>
              </div>
              <div className="online-search__bar">
                <div className="source-switch" role="group" aria-label="搜索来源">
                  {([
                    { id: 'both', label: '全部' },
                    { id: 'hf', label: 'Hugging Face' },
                    { id: 'modelscope', label: 'ModelScope' },
                  ] as const).map((s) => (
                    <BaseButton
                      key={s.id}
                      type="button"
                      className={`source-switch__item${onlineSource === s.id ? ' source-switch__item--active' : ''}`}
                      aria-pressed={onlineSource === s.id}
                      onClick={() => {
                        setOnlineSource(s.id)
                        if (onlineQuery) void searchOnline(onlineQuery, s.id)
                      }}
                    >{s.label}</BaseButton>
                  ))}
                </div>
                <Button variant="primary" loading={onlineLoading} onClick={() => void searchOnline(onlineInput)}>
                  <SearchIcon size={14} />搜索
                </Button>
                <Button
                  variant="ghost"
                  className={netOpen ? 'online-net__trigger--open' : undefined}
                  title="配置代理或 ModelScope 镜像站点地址"
                  onClick={() => (netOpen ? setNetOpen(false) : openNetPanel())}
                >
                  <GlobeIcon size={14} />网络设置
                </Button>
              </div>
              {netOpen ? (
                <div className="online-net">
                  <label className="online-net__field">
                    <span>ModelScope 站点</span>
                    <input
                      value={msBaseDraft}
                      placeholder="默认 www.modelscope.cn，可填镜像 / 反代地址"
                      onChange={(event) => setMsBaseDraft(event.target.value)}
                      onKeyDown={(event) => { if (event.key === 'Enter') void saveNetSettings(msBaseDraft, proxyDraft) }}
                    />
                  </label>
                  <label className="online-net__field">
                    <span>HTTP 代理</span>
                    <input
                      value={proxyDraft}
                      placeholder="如 http://127.0.0.1:7890，留空直连"
                      onChange={(event) => setProxyDraft(event.target.value)}
                      onKeyDown={(event) => { if (event.key === 'Enter') void saveNetSettings(msBaseDraft, proxyDraft) }}
                    />
                  </label>
                  <div className="online-net__actions">
                    <Button size="sm" variant="primary" loading={savingNet} onClick={() => void saveNetSettings(msBaseDraft, proxyDraft)}>保存并重试</Button>
                    <Button size="sm" variant="ghost" onClick={() => setView('mirrors')}>镜像与网络设置 →</Button>
                    {(runtimeConfig.modelscopeBase || runtimeConfig.catalogProxy) ? (
                      <Button size="sm" variant="ghost" onClick={() => { setMsBaseDraft(''); setProxyDraft(''); void saveNetSettings('', '') }}>
                        恢复默认
                      </Button>
                    ) : null}
                  </div>
                </div>
              ) : null}
            </div>

            {online.length === 0 && !onlineLoading && !onlineError ? (
              <div className="online-suggestions">
                <span>试试：</span>
                {['Qwen3-Coder', 'GLM-4.6', 'DeepSeek-R1', 'Gemma 3', 'Llama 3.3', 'MiniMax-M2'].map((keyword) => (
                  <BaseButton
                    type="button"
                    className="online-suggestion"
                    key={keyword}
                    onClick={() => {
                      setOnlineInput(keyword)
                      void searchOnline(keyword)
                    }}
                  >
                    {keyword}
                  </BaseButton>
                ))}
              </div>
            ) : null}

            {online.length > 0 ? (
              <div className="online-toolbar">
                <span className="online-toolbar__count">
                  {visibleOnline.length} 个结果{hideDownloadedOnline ? `（已隐藏 ${online.length - visibleOnline.length} 个已下载）` : ''}
                </span>
                <label className="online-toolbar__field">
                  排序
                  <select
                    aria-label="搜索结果排序"
                    value={onlineSort}
                    onChange={(event) => setOnlineSort(event.target.value as typeof onlineSort)}
                  >
                    <option value="relevance">相关性</option>
                    <option value="downloads">下载量</option>
                    <option value="likes">点赞数</option>
                    <option value="updated">最近更新</option>
                  </select>
                </label>
                <label className="online-toolbar__toggle">
                  <input
                    type="checkbox"
                    checked={hideDownloadedOnline}
                    onChange={(event) => setHideDownloadedOnline(event.target.checked)}
                  />
                  隐藏已下载
                </label>
              </div>
            ) : null}
          </div>
        ) : null}

        {tab === 'resolve' ? (
          <div className="download-center">
            <div className="link-resolve" ref={linkCardRef}>
              <div className="link-resolve__top">
                <div className="link-resolve__title">已有模型链接？直接粘贴</div>
                <div className="link-resolve__modes" role="group" aria-label="下载用途">
                  <BaseButton
                    type="button"
                    className={`link-resolve__mode${linkMode === 'library' ? ' link-resolve__mode--active' : ''}`}
                    aria-pressed={linkMode === 'library'}
                    onClick={() => setLinkMode('library')}
                    title="下载后加入本地模型库，可在本软件直接运行"
                  >
                    下载并加入模型库
                  </BaseButton>
                  <BaseButton
                    type="button"
                    className={`link-resolve__mode${linkMode === 'files' ? ' link-resolve__mode--active' : ''}`}
                    aria-pressed={linkMode === 'files'}
                    onClick={() => setLinkMode('files')}
                    title="只把文件下载到本地，不加入模型库、不在本软件运行"
                  >
                    仅下载文件
                  </BaseButton>
                </div>
              </div>
              <div className="link-resolve__bar">
                <label className="search-field">
                  <BoxIcon size={12} />
                  <input
                    ref={linkInputRef}
                    value={linkInput}
                    placeholder="粘贴模型链接或文件直链（HF / ModelScope / 任意直链）"
                    aria-label="粘贴模型链接"
                    onChange={(event) => setLinkInput(event.target.value)}
                    onKeyDown={(event) => { if (event.key === 'Enter') void resolveLink() }}
                  />
                </label>
                <Button variant="primary" loading={resolving} onClick={() => void resolveLink()}>
                  {resolving ? '解析中…' : '解析'}
                </Button>
              </div>
              <div className="link-resolve__mode-hint">
                {linkMode === 'files' ? '文件保存在 ~/.foru/downloads，不会出现在模型列表' : '支持 GGUF / MLX / Safetensors / ONNX 等可运行格式'}
              </div>

              {resolving ? (
                <div className="link-resolve__hint" role="status" aria-live="polite">
                  <Spinner size={14} /> 正在读取仓库文件列表与模型配置（直连 / 镜像竞速），完成后立即显示是否可加载与运行难度…
                </div>
              ) : null}

              {resolveError ? (
                <div className="online-error">
                  <AlertIcon size={14} />
                  <span>{resolveError}</span>
                </div>
              ) : null}

              {resolved ? (
                <div className="link-resolve__result">
                  <div className="link-resolve__head">
                    <span className="link-resolve__repo" title={resolved.repo}>{resolved.repo}</span>
                    <Badge tone={resolved.source === 'hf' ? 'accent' : 'success'}>
                      {resolved.source === 'hf' ? 'HF' : resolved.source === 'modelscope' ? 'MS' : '直链'}
                    </Badge>
                    <Badge tone={resolved.supported ? 'success' : 'danger'}>
                      {resolved.format.toUpperCase()}
                    </Badge>
                    {resolved.originUrl || canonicalRepoUrl(resolved.repo, resolved.source) ? (
                      <span className="link-resolve__srcbtns">
                        <BaseButton
                          type="button"
                          className="link-resolve__srcbtn"
                          title="在浏览器打开源页面"
                          aria-label="在浏览器打开源页面"
                          onClick={() => void ipc.openExternal(resolved.originUrl || canonicalRepoUrl(resolved.repo, resolved.source) || '').catch((error) => toast('error', `打开页面失败：${errorMessage(error)}`))}
                        >
                          <ExternalLinkIcon size={12} />
                        </BaseButton>
                        <BaseButton
                          type="button"
                          className="link-resolve__srcbtn"
                          title="复制源地址"
                          aria-label="复制源地址"
                          onClick={() => copyLink(resolved.originUrl || canonicalRepoUrl(resolved.repo, resolved.source), '源地址')}
                        >
                          <CopyIcon size={12} />
                        </BaseButton>
                      </span>
                    ) : null}
                    <Badge tone={resolved.supported ? 'success' : 'danger'}>
                      {resolved.supported ? '可加载' : '不可加载'}
                    </Badge>
                    {resolved.supported && activeFit ? (
                      <Badge tone={fitTone[activeFit.level] ?? 'neutral'} title={activeFit.detail}>
                        {activeFit.label}
                      </Badge>
                    ) : null}
                  </div>
                  <div className={`link-resolve__reason${resolved.supported ? '' : ' link-resolve__reason--warn'}`}>
                    {!resolved.supported ? <AlertIcon size={14} /> : null}
                    <span>{resolved.reason}</span>
                  </div>
                  {resolved.recommendation ? (
                    <div className="link-resolve__recommend">
                      <SparklesIcon size={14} />
                      <span>{resolved.recommendation}</span>
                    </div>
                  ) : null}
                  {resolved.supported && activeFit && activeFit.level !== 'unknown' ? (
                    <div className={`link-resolve__fit-detail link-resolve__fit-detail--${activeFit.level}`}>
                      <CpuIcon size={14} />
                      <span>{activeFit.detail}</span>
                    </div>
                  ) : null}
                  {resolved.supported && projectorFiles.length > 0 && !isBundleFormat(resolved.format) ? (
                    <div className="vision-note">
                      <SparklesIcon size={16} />
                      <div>
                        <strong>这个模型可以传图，但需要配套的视觉投影文件</strong>
                        <span>只下载主模型时发图会失败。点「下载主模型 + 视觉投影」一次下载，完成后重新加载模型即可传图。</span>
                      </div>
                    </div>
                  ) : null}
                  {!resolved.supported && resolved.files.length > 0 ? (
                    <div className="link-resolve__file-group link-resolve__file-group--raw">
                      <div className="link-resolve__file-group__title">
                        仓库原始文件 · 仅下载 <span>可多选，点击切换勾选；不加入模型库</span>
                      </div>
                      <div className="link-resolve__variants">
                        {resolved.files.map((file) => {
                          const members = groupOf(file)
                          return variantRow(file, {
                            selected: members.every((member) => selectedSet.has(member)),
                            downloaded: downloadedGroup(file),
                            groupName: groupDisplayName(members),
                            shardCount: members.length,
                          })
                        })}
                      </div>
                      <div className="link-resolve__summary">
                        已选 {effectiveGroupCount} 项 · {formatBytes(effectiveBytes)} · 文件将保存到 ~/.foru/downloads
                      </div>
                    </div>
                  ) : resolved.files.length > 1 ? (
                    isBundleFormat(resolved.format) ? (
                      <div className="link-resolve__variants">
                        {resolved.files.map((file) => {
                          const members = groupOf(file)
                          return variantRow(file, {
                            selected: false,
                            readOnly: true,
                            groupName: groupDisplayName(members),
                            shardCount: members.length,
                          })
                        })}
                      </div>
                    ) : (
                      <>
                        <div className="link-resolve__file-group">
                          <div className="link-resolve__file-group__title">
                            主模型 · 可单独聊天 <span>可多选不同量化；已下载的量化不可再选</span>
                          </div>
                          <div className="link-resolve__variants">
                            {mainDedup.keep.map((file) => {
                              const fileIndex = resolved.files.indexOf(file)
                              const detail = detailByPath.get(file)
                              const members = groupOf(file)
                              return variantRow(file, {
                                selected: members.every((member) => selectedSet.has(member)),
                                fit: resolved.fitness?.[fileIndex] ?? null,
                                downloaded: downloadedGroup(file),
                                note: detail?.detail,
                                recommended: detail?.recommended,
                                groupName: groupDisplayName(members),
                                shardCount: members.length,
                              })
                            })}
                          </div>
                          {mainDedup.dupes.length > 0 ? (
                            <details className="link-resolve__dupes">
                              <summary>其他目录的重复副本（{mainDedup.dupes.length}）· 同一量化被打包进多个目录，默认隐藏</summary>
                              <div className="link-resolve__variants">
                                {mainDedup.dupes.map((file) => {
                                  const members = groupOf(file)
                                  return variantRow(file, {
                                    selected: members.every((member) => selectedSet.has(member)),
                                    downloaded: downloadedGroup(file),
                                    note: detailByPath.get(file)?.detail,
                                    groupName: groupDisplayName(members),
                                    shardCount: members.length,
                                  })
                                })}
                              </div>
                            </details>
                          ) : null}
                        </div>
                        {projectorFiles.length > 0 ? (
                          <div className="link-resolve__file-group link-resolve__file-group--vision">
                            <div className="link-resolve__file-group__title">
                              视觉投影 · 仅传图需要 <span>不能单独聊天，需与主模型放在同一目录</span>
                            </div>
                            <div className="link-resolve__variants">
                              {projectorFiles.map((file) => {
                                const members = groupOf(file)
                                return variantRow(file, {
                                  selected: members.every((member) => selectedSet.has(member)),
                                  downloaded: downloadedGroup(file),
                                  projector: true,
                                  note: detailByPath.get(file)?.detail,
                                  recommended: detailByPath.get(file)?.recommended,
                                  groupName: groupDisplayName(members),
                                  shardCount: members.length,
                                })
                              })}
                            </div>
                          </div>
                        ) : null}
                        {specialFiles.length > 0 ? (
                          <div className="link-resolve__file-group link-resolve__file-group--special">
                            <div className="link-resolve__file-group__title">
                              加速 / 附属权重 · 需搭配主模型 <span>与主模型一起勾选会放进同一个模型目录，MTP 加载时自动尝试启用；单独勾选则仅下载到本地</span>
                            </div>
                            <div className="link-resolve__variants">
                              {specialFiles.map((detail) => variantRow(detail.path, {
                                selected: selectedSet.has(detail.path),
                                downloaded: downloaded(detail.path),
                                note: `${detail.label}：${detail.detail}`,
                                recommended: detail.recommended,
                              }))}
                            </div>
                          </div>
                        ) : null}
                        {resolved.fileSizes?.some((size) => size != null) ? (
                          <div className="link-resolve__summary">
                            共 {allResolvedFiles.length} 个文件 · 仓库合计{' '}
                            {formatBytes(
                              resolved.fileSizes.reduce((sum, size) => sum + (size ?? 0), 0),
                            )}
                            {effectiveSelected.length > 0 ? ` · 已选 ${effectiveGroupCount} 项 ${formatBytes(effectiveBytes)}` : ''}
                          </div>
                        ) : null}
                      </>
                    )
                  ) : null}
                  {fileDetails.length > 0 ? (
                    <div className="link-resolve__details">
                      <div className="link-resolve__file-group__title">
                        仓库文件明细 · 共 {fileDetails.length} 个 <span>逐个说明这个文件是做什么的</span>
                      </div>
                      <div className="link-resolve__details-list">
                        {fileDetails.map((detail) => (
                          <div key={detail.path} className="link-resolve__detail">
                            <div className="link-resolve__detail__top">
                              <span className="link-resolve__detail__name" title={detail.path}>{detail.path}</span>
                              {detail.recommended ? <Badge tone="success">推荐</Badge> : null}
                              {detail.sizeBytes != null ? (
                                <span className="link-resolve__detail__size">{formatBytes(detail.sizeBytes)}</span>
                              ) : null}
                            </div>
                            <div className="link-resolve__detail__bottom">
                              <Badge tone={detail.runnable ? 'success' : SPECIAL_ROLES.includes(detail.role) ? 'warning' : detail.role === 'projector' ? 'accent' : 'neutral'}>
                                {detail.label}
                              </Badge>
                              <span className="link-resolve__detail__text">{detail.detail}</span>
                            </div>
                          </div>
                        ))}
                      </div>
                    </div>
                  ) : null}
                  {/* 下载操作统一收进底部悬浮栏（.dl-floatbar），此处不再放内联按钮。 */}
                  {preparingResolved ? (
                    <div className="link-resolve__hint" role="status" aria-live="polite">
                      <Spinner size={14} /> 正在准备下载任务并探测文件体积…
                    </div>
                  ) : null}
                </div>
              ) : null}
            </div>


            {/* 悬浮底部下载栏：有可下载的新选中文件才出现；计数只算未下载/未排队的新选中项。 */}
            {resolved && !resolving && (effectiveSelected.length > 0 || isBundleFormat(resolved.format)) ? (
              <div className="dl-floatbar" role="toolbar" aria-label="下载操作">
                <div className="dl-floatbar__info">
                  {isBundleFormat(resolved.format)
                    ? <strong>完整模型目录 · {allResolvedFiles.length} 个文件</strong>
                    : <strong>已选 {effectiveGroupCount} 项{effectiveSelected.length > effectiveGroupCount ? `（${effectiveSelected.length} 个分片）` : ''}{effectiveBytes > 0 ? ` · ${formatBytes(effectiveBytes)}` : ''}</strong>}
                  <span className="muted">{!resolved.supported || linkMode === 'files' ? '仅下载文件，不加入模型库' : '下载后加入模型库'}</span>
                </div>
                <div className="dl-floatbar__actions">
                  {!isBundleFormat(resolved.format) && effectiveSelected.length > 0 ? (
                    <Button size="sm" variant="ghost" onClick={() => setSelectedFiles([])}>清空</Button>
                  ) : null}
                  {resolved.supported && !isBundleFormat(resolved.format) ? (
                    <Button size="sm" variant="ghost" loading={linkMode === 'files' && preparingResolved}
                      onClick={() => void (async () => { if (await downloadResolved(false, true)) { setTab('resolve'); scrollToDownloads() } })()}>
                      仅下载，不入库
                    </Button>
                  ) : null}
                  {resolved.supported && !isBundleFormat(resolved.format) && projectorFiles.length > 0 ? (
                    <Button size="sm" variant="outline" loading={preparingResolved}
                      disabled={effectiveMainFiles.length === 0
                        && !(hasDownloadedMain && projectorFiles.some((file) => !downloadedGroup(file) && !queuedGroup(file)))}
                      onClick={() => void (async () => { if (await downloadResolved(true)) { setTab('resolve'); scrollToDownloads() } })()}>
                      {effectiveMainFiles.length > 0 ? '主模型+投影' : '补下投影'}
                      {projectorBytes > 0 ? ` +${formatBytes(projectorBytes)}` : ''}
                    </Button>
                  ) : null}
                  <Button size="sm" variant="primary" loading={preparingResolved}
                    disabled={isBundleFormat(resolved.format) ? effectiveSelected.length === 0 : !canDownloadSelected}
                    onClick={() => void (async () => { if (await downloadResolved(false)) { setTab('resolve'); scrollToDownloads() } })()}>
                    <DownloadIcon size={12} />
                    {isBundleFormat(resolved.format) && !resolved.supported
                      ? `仅下载所选（${effectiveSelected.length}）`
                      : isBundleFormat(resolved.format) ? '下载完整模型目录' : `下载所选（${effectiveGroupCount}）`}
                  </Button>
                </div>
              </div>
            ) : null}

            {tab === 'resolve' && downloadList.length > 0 ? (
              <div ref={dlSectionRef} className="view__section">
                <div className="view__section-title">
                  <span>下载任务</span>
                  {downloadList.some((d) => d.status === 'done' || d.status === 'error' || d.status === 'cancelled') ? (
                    <Button
                      size="sm"
                      variant="ghost"
                      className="download-clear"
                      onClick={() => {
                        const done = downloadList.filter((d) =>
                          d.status === 'done' || d.status === 'error' || d.status === 'cancelled')
                        setPendingDownloadRemove({
                          ids: done.map((d) => d.taskId),
                          label: `清空 ${done.length} 条已结束下载`,
                          description: '将移除这些任务记录并清理它们残留的未完成文件；已下载完成的模型文件不会被删除。',
                        })
                      }}
                    >
                      <TrashIcon size={12} />清空已结束
                    </Button>
                  ) : null}
                </div>
                <div className="download-overview">
                  <div className="download-overview__main">
                    <div className="download-overview__title">
                      <strong>{runningDownloads.length}</strong> 个进行中
                      {pausedDownloads.length > 0 ? <span> · {pausedDownloads.length} 个已暂停</span> : null}
                    </div>
                    <div className="download-overview__meta">
                      {aggregateSpeed > 0 ? <span>总速度 {speedText(aggregateSpeed)}</span> : <span>等待任务开始…</span>}
                      {remainingBytes > 0 ? <span>剩余 {formatBytes(remainingBytes)} · {etaText(remainingSecs)}</span> : null}
                      {diskSpace?.modelsFreeBytes != null ? (
                        <span title={diskSpace.modelsDir}>可用空间 {formatBytes(diskSpace.modelsFreeBytes)}</span>
                      ) : null}
                    </div>
                  </div>
                  <div className="download-overview__actions">
                    {runningDownloads.length > 0 ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => runningDownloads.forEach((item) => void pauseDownload(item.taskId))}
                      >
                        <PauseIcon size={12} />全部暂停
                      </Button>
                    ) : null}
                    {pausedDownloads.length > 0 ? (
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => pausedDownloads.forEach((item) => void resumeDownload(item.taskId))}
                      >
                        <PlayIcon size={12} />全部继续
                      </Button>
                    ) : null}
                  </div>
                </div>
                <div className="choice-list">
                  {downloadList.map((item) => {
                    const running = item.status === 'downloading' || item.status === 'starting' || item.status === 'verifying'
                    const stoppable = running || item.status === 'paused'
                    // 校验中不能暂停（哈希要重算），只给取消。
                    const pausable = item.status === 'downloading' || item.status === 'starting'
                    const retryable = item.status === 'cancelled' || item.status === 'error' || item.status === 'done'
                    return (
                      <div key={item.taskId} className={`download-row${item.status === 'paused' ? ' download-row--paused' : ''}`}>
                        <div className="download-row__head">
                          <span className="truncate" title={item.req.repo || item.fileName}>
                            {item.req.repo || item.fileName}
                          </span>
                          {item.req.downloadOnly ? <Badge tone="neutral">仅下载</Badge> : null}
                          {item.removing ? <Badge tone="warning">清理中…</Badge> : null}
                          {item.status === 'done' ? <Badge tone="success">已下载</Badge>
                            : item.status === 'error' ? <Badge tone="danger">失败</Badge>
                            : item.status === 'cancelled' ? <Badge tone="warning">已取消</Badge>
                            : item.status === 'paused' ? <Badge tone="warning">已暂停</Badge>
                            : item.status === 'verifying' ? <Badge tone="accent">校验中</Badge>
                            : <Badge tone="accent">{item.percent.toFixed(0)}%</Badge>}
                        </div>
                        <ProgressBar
                          value={item.percent}
                          tone={item.status === 'error' ? 'danger' : item.status === 'done' ? 'success' : item.status === 'paused' ? 'warning' : 'accent'}
                        />
                        <div className="download-row__head">
                          <div className="download-row__meta">
                            {item.req.repo ? <span title={item.fileName}>{item.fileName}</span> : null}
                            <span>{formatBytes(item.received)}{item.total ? ` / ${formatBytes(item.total)}` : ''}</span>
                            {item.status === 'downloading' ? (
                              <><span>{speedText(item.speedBps)}</span><span>剩余 {etaText(item.etaSecs)}</span></>
                            ) : null}
                            {item.message ? <span>{item.message}</span> : null}
                          </div>
                          <div className="download-row__actions">
                            {pausable ? (
                              <Button size="sm" variant="ghost" onClick={() => void pauseDownload(item.taskId)}>
                                <PauseIcon size={12} />暂停
                              </Button>
                            ) : null}
                            {item.status === 'paused' ? (
                              <Button size="sm" variant="outline" onClick={() => void resumeDownload(item.taskId)}>
                                <PlayIcon size={12} />继续
                              </Button>
                            ) : null}
                            {stoppable ? (
                              <Button size="sm" variant="ghost" onClick={() => void cancelDownload(item.taskId)}>取消</Button>
                            ) : null}
                            {downloadOriginUrl(item.req) ? (
                              <Button
                                size="sm"
                                variant="ghost"
                                title={`复制来源链接：${downloadOriginUrl(item.req)}`}
                                onClick={() => copyLink(downloadOriginUrl(item.req), '来源链接')}
                              >
                                <CopyIcon size={12} />复制链接
                              </Button>
                            ) : null}
                            <Button
                              size="sm"
                              variant="ghost"
                              title="打开该任务的下载文件夹"
                              onClick={() => void ipc.openDownloadDir(item.fileName, item.req.downloadOnly).catch((e) => {
                                toast('error', `打开文件夹失败：${errorMessage(e)}`)
                              })}
                            >
                              <FolderIcon size={12} />文件夹
                            </Button>
                            {retryable ? (
                              <Button size="sm" variant="ghost" onClick={() => retryDownload(item)}>
                                <RefreshIcon size={12} />{item.status === 'done' ? '重新下载' : '继续下载'}
                              </Button>
                            ) : null}
                            <Button
                              size="sm"
                              variant="ghost"
                              loading={item.removing}
                              disabled={item.removing}
                              title="删除该任务，并清理它留下的未完成文件"
                              onClick={() => setPendingDownloadRemove({
                                ids: [item.taskId],
                                label: '删除下载任务',
                                description: `将移除「${item.req.repo || item.fileName}」并清理它留下的未完成文件；已下载完成的模型文件不会被删除。`,
                              })}
                            >
                              <TrashIcon size={12} />
                            </Button>
                          </div>
                        </div>
                      </div>
                    )
                  })}
                </div>
              </div>
            ) : null}

          </div>
        ) : null}

        {tab === 'discover' ? (
          <>
          <div className="download-center">
            {onlineError ? (
              <div className="online-error">
                <AlertIcon size={14} />
                <span>{onlineError}</span>
                {onlineQuery ? <Button size="sm" variant="ghost" onClick={() => void searchOnline(onlineQuery)}><RefreshIcon size={12} />重试</Button> : null}
                <Button size="sm" variant="ghost" onClick={openNetPanel}><GlobeIcon size={12} />网络设置</Button>
              </div>
            ) : onlineLoading && online.length === 0 ? (
              <LoadingState label="正在搜索在线模型…" />
            ) : visibleOnline.length === 0 ? (
              <EmptyState
                icon={<SearchIcon size={16} />}
                title={onlineQuery ? '没有匹配的模型' : '在线搜索 GGUF 模型'}
                description={hideDownloadedOnline && online.length > 0
                  ? '当前结果都已经下载到本地，取消「隐藏已下载」可以继续查看。'
                  : '从 Hugging Face 与 ModelScope 公开目录实时搜索，可一键下载到本地。不需要账号，网络不通时自动尝试镜像。'}
              />
            ) : (
              /* 多列卡片网格：名称 / 简介 / 推荐版本与大小 / 本机硬件适配提示 / 下载状态。
                 分类与规模筛选由顶部 SegmentedTabs 控制，筛选后的结果在此成网格展示。 */
              <div className="discover-grid">
                {visibleOnline.map((model) => {
                  const fit = hardwareFit(model.paramsB, usableGb)
                  const isDone = downloaded(model.file)
                  return (
                    <Pressable key={model.id} className="discover-card">
                      <div className="discover-card__head">
                        <div className="discover-card__name" title={model.name}>{model.name}</div>
                        <Badge tone={model.source === 'hf' ? 'accent' : 'success'}>{model.source === 'hf' ? 'HF' : model.source === 'modelscope' ? 'MS' : '直链'}</Badge>
                      </div>
                      <div className="discover-card__desc">{model.tags.filter((t) => !/^conversational|text-generation|gguf$/i.test(t)).slice(0, 3).join(' · ') || '公开模型仓库，可解析后按需下载。'}</div>
                      <div className="discover-card__meta">
                        {model.paramsB ? <Badge>{model.paramsB}B 参数</Badge> : null}
                        {model.file ? <Badge title={model.file}>推荐 {model.file.length > 22 ? `…${model.file.slice(-22)}` : model.file}</Badge> : null}
                        {model.downloads !== null ? <Badge tone="neutral">↓ {formatCompact(model.downloads)}</Badge> : null}
                        {isDone ? <Badge tone="success"><CheckIcon size={12} />已下载</Badge> : null}
                      </div>
                      <div className="discover-card__fit" title={fit.detail}>
                        <CpuIcon size={12} />
                        <span>本机适配 <b>{fit.label}</b> · {fit.detail}</span>
                      </div>
                      <div className="discover-card__foot">
                        <span className="discover-card__repo mono truncate" title={model.repo}>{model.repo}</span>
                        <div className="online-item__actions">
                          <BaseButton
                            type="button"
                            className="catalog-card__iconbtn"
                            title="在浏览器打开源页面"
                            aria-label="在浏览器打开源页面"
                            onClick={() => void ipc.openExternal(canonicalRepoUrl(model.repo, model.source) ?? '').catch((error) => toast('error', `打开页面失败：${errorMessage(error)}`))}
                          >
                            <ExternalLinkIcon size={12} />
                          </BaseButton>
                          <BaseButton
                            type="button"
                            className="catalog-card__iconbtn"
                            title="复制仓库地址"
                            aria-label="复制仓库地址"
                            onClick={() => copyLink(canonicalRepoUrl(model.repo, model.source), '仓库地址')}
                          >
                            <CopyIcon size={12} />
                          </BaseButton>
                          <Button size="sm" variant="ghost" onClick={() => setOnlineDetail(model)}>详情</Button>
                          {!isDone ? (
                            <Button size="sm" variant="primary" onClick={() => openLinkResolve(canonicalRepoUrl(model.repo, model.source) ?? '')}>
                              <DownloadIcon size={12} />获取
                            </Button>
                          ) : null}
                        </div>
                      </div>
                    </Pressable>
                  )
                })}
              </div>
            )}

            {onlineHasMore && !onlineLoading ? (
              <div className="online-more">
                <Button
                  variant="ghost"
                  size="sm"
                  loading={onlineLoadingMore}
                  onClick={() => void searchOnline(onlineQuery, onlineSource, onlinePage + 1)}
                >
                  <ChevronDownIcon size={12} />加载更多（第 {onlinePage + 1} 页）
                </Button>
              </div>
            ) : null}

            {catalog.length > 0 ? (
              <div className="view__section">
                <div className="view__section-title">精选目录</div>
                <div className="model-grid">
                  {catalog.map((model) => (
                    <Pressable key={model.id} className={`catalog-card${model.id === recommendedId ? ' catalog-card--recommended' : ''}`}>
                      <div className="catalog-card__head">
                        <div className="catalog-card__name">{model.name}</div>
                        {model.id === recommendedId ? <Badge tone="accent">推荐</Badge> : null}
                      </div>
                      <div className="catalog-card__desc">{model.description}</div>
                      <div className="model-card-item__meta">
                        <Badge>{model.quant}</Badge><Badge>{model.paramsB}B</Badge><Badge>{model.sizeGb.toFixed(1)} GB</Badge>
                      </div>
                      <div className="catalog-card__foot">
                        <span className="muted mono truncate" title={`${model.repo}/${model.file}`}>{model.file}</span>
                        {downloaded(model.file) ? (
                          <Badge tone="success"><CheckIcon size={12} />已下载</Badge>
                        ) : (
                          <Button size="sm" variant="primary" loading={activeDownloadFiles.has(model.file)} onClick={() => downloadCatalog(model)}><DownloadIcon size={12} />下载</Button>
                        )}
                      </div>
                    </Pressable>
                  ))}
                </div>
              </div>
            ) : null}
          </div>
          {recommended && !downloaded(recommended.file) ? (
            <RecommendBubble
              key={recommended.id}
              model={recommended}
              busy={activeDownloadFiles.has(recommended.file)}
              onDownload={() => downloadCatalog(recommended)}
            />
          ) : null}
          </>
        ) : null}

      <Dialog
        open={loadTarget !== null}
        onOpenChange={(open) => { if (!open) setLoadTarget(null) }}
        title={loadTarget ? `${loadTarget.id === activeId ? '重新加载' : '加载'} ${loadTarget.name}` : '加载模型'}
        description="设置本次加载的策略与上下文窗口。策略按当前模型单独保存，不会影响其它模型。"
        width={480}
        footer={
          <>
            <Button variant="ghost" onClick={() => setLoadTarget(null)}>取消</Button>
            <Button variant="primary" onClick={confirmLoad}>
              {loadTarget?.id === activeId ? '重新加载' : '加载'}
            </Button>
          </>
        }
      >
        {loadTarget?.format === 'gguf' ? (
          <Field
            id="load-launch-profile"
            label="加载策略"
            hint={launchProfile === 'lowmem'
              ? '按需加载并把大张量/MoE 专家放到 CPU，适合超过本机内存的大模型；小模型会自动保持纯 GPU，不牺牲速度'
              : launchProfile === 'fast'
                ? '整份权重读入内存、全部卸载到 GPU，速度最快；内存不足时可能加载失败'
                : '智能判断：装得下就全速，装不下才按需加载。不确定时选此项'}
          >
            <select id="load-launch-profile" className="input" value={launchProfile} onChange={(event) => setLaunchProfile(event.target.value as LaunchProfile)}>
              <option value="auto">自动（推荐）</option>
              <option value="fast">全速（全部进内存 / GPU）</option>
              <option value="lowmem">低内存（大模型专用）</option>
            </select>
          </Field>
        ) : null}
        <Field
          id="load-ctx-choice"
          label={loadTarget?.format === 'gguf' ? '上下文窗口' : '对话上下文上限（软上限）'}
          hint={ctxChoice === 'auto'
            ? (loadTarget?.format === 'gguf'
                ? '按模型大小与可用内存自动选择最高档位'
                : modelMaxCtx
                  ? `模型窗口 ${formatCtxLabel(modelMaxCtx)}，不额外限制`
                  : '使用模型自身窗口，不额外限制')
            : ctxChoice === 'custom'
              ? `${Number(customCtx) || 0} tokens`
              : `${formatCtxLabel(Number(ctxChoice))} · ${Number(ctxChoice).toLocaleString()} tokens`}
        >
          <select id="load-ctx-choice" className="input" value={ctxChoice} onChange={(event) => setCtxChoice(event.target.value)}>
            <option value="auto">{loadTarget?.format === 'gguf' ? '自动（推荐）' : '不限制（用模型窗口）'}</option>
            {CTX_PRESETS
              .filter((preset) => loadTarget?.format === 'gguf' || !modelMaxCtx || preset <= modelMaxCtx)
              .map((preset) => (
                <option key={preset} value={preset}>
                  {formatCtxLabel(preset)}（{preset.toLocaleString()} tokens）
                </option>
              ))}
            <option value="custom">自定义…</option>
          </select>
        </Field>
        {ctxChoice === 'custom' ? (
          <Field
            id="load-custom-ctx"
            label="自定义窗口（tokens）"
            hint={modelMaxCtx && loadTarget?.format !== 'gguf'
              ? `512 – ${modelMaxCtx.toLocaleString()}（不能超过模型窗口）`
              : '512 – 1,048,576；超过模型训练窗口时可能变慢或报错'}
          >
            <input
              id="load-custom-ctx"
              className="input mono"
              type="number"
              min={512}
              max={loadTarget?.format !== 'gguf' && modelMaxCtx ? modelMaxCtx : 1048576}
              step={1024}
              value={customCtx}
              aria-invalid={!!customCtxError}
              aria-describedby={customCtxError ? 'load-custom-ctx-error' : undefined}
              onChange={(event) => setCustomCtx(event.target.value)}
            />
            {customCtxError ? (
              <span id="load-custom-ctx-error" className="field-error" role="alert">{customCtxError}</span>
            ) : null}
          </Field>
        ) : null}
        {loadTarget?.format !== 'gguf' && modelMaxCtx ? (
          <p className="provider-form__note">
            该模型窗口由模型配置固定为 {modelMaxCtx.toLocaleString()} tokens，无法调大；
            这里设置的上限只会减少发送给模型的历史长度。
          </p>
        ) : null}
        <p className="provider-form__note">
          {loadTarget?.format === 'gguf'
            ? '仅对 GGUF 模型（内置 llama.cpp）生效。窗口越大 KV 缓存越占内存，放不下时加载会失败，可调小后重试；修改窗口需要重新加载模型。'
            : 'MLX 等运行时没有上下文参数，此项是应用侧软上限：按估算 tokens 裁剪历史并收紧输出预算，不改变模型自身窗口；估算有少量误差。'}
        </p>
      </Dialog>

      <Dialog
        open={onlineDetail !== null}
        onOpenChange={(open) => { if (!open) setOnlineDetail(null) }}
        title={onlineDetail?.name ?? ''}
        description={onlineDetail?.repo ?? ''}
        width={520}
        footer={
          <>
            <Button
              variant="ghost"
              onClick={() => {
                if (onlineDetail) {
                  void ipc.openExternal(
                    onlineDetail.source === 'hf'
                      ? `https://huggingface.co/${onlineDetail.repo}`
                      : `https://modelscope.cn/models/${onlineDetail.repo}`,
                  ).catch((error) => toast('error', `打开页面失败：${errorMessage(error)}`))
                }
              }}
            >
              在浏览器打开
            </Button>
            <Button variant="ghost" onClick={() => setOnlineDetail(null)}>关闭</Button>
            {onlineDetail && downloaded(onlineDetail.file) ? (
              <Button variant="subtle" disabled><CheckIcon size={12} />已下载</Button>
            ) : (
              <Button
                variant="primary"
                onClick={() => {
                  if (onlineDetail) {
                    void downloadOnline(onlineDetail)
                    setOnlineDetail(null)
                  }
                }}
              >
                <DownloadIcon size={12} />下载
              </Button>
            )}
          </>
        }
      >
        {onlineDetail ? (
          <div className="online-detail">
            <div className="online-detail__row"><span>来源</span><strong>{onlineDetail.source === 'hf' ? 'Hugging Face' : 'ModelScope'}</strong></div>
            <div className="online-detail__row"><span>参数量</span><strong>{onlineDetail.paramsB ? `${onlineDetail.paramsB}B` : '未知'}</strong></div>
            <div className="online-detail__row"><span>下载量</span><strong>{onlineDetail.downloads !== null ? formatCompact(onlineDetail.downloads) : '未知'}</strong></div>
            <div className="online-detail__row"><span>点赞数</span><strong>{onlineDetail.likes !== null ? onlineDetail.likes.toLocaleString() : '未知'}</strong></div>
            <div className="online-detail__row"><span>最近更新</span><strong>{onlineDetail.updatedAt ? onlineDetail.updatedAt.slice(0, 10) : '未知'}</strong></div>
            <div className="online-detail__row"><span>默认文件</span><strong className="mono">{onlineDetail.file ?? '需进入仓库选择'}</strong></div>
            {onlineDetail.tags.length > 0 ? (
              <div className="online-detail__row online-detail__row--tags">
                <span>标签</span>
                <div className="online-detail__tags">
                  {onlineDetail.tags.map((tag) => <span key={tag}>{tag}</span>)}
                </div>
              </div>
            ) : null}
            <p className="provider-form__note">
              下载前会自动检查磁盘空间，并支持断点续传、镜像回退与 sha256 校验；完成后可直接在「本地文件」里加载运行。
            </p>
          </div>
        ) : null}
      </Dialog>

      <ProviderEditor
        open={editorOpen}
        value={editing}
        onChange={setEditing}
        onClose={() => setEditorOpen(false)}
      />

      <ConfirmDialog
        open={pendingDelete !== null}
        onOpenChange={(open) => { if (!open) setPendingDelete(null) }}
        title="删除模型"
        description={pendingDelete
          ? `${pendingDelete.name}（${formatBytes(pendingDelete.sizeBytes)}）· 将删除记录及模型文件：${pendingDelete.path || '本地路径未知'}`
          : '将删除该模型记录。'}
        confirmText="删除"
        onConfirm={async () => { if (pendingDelete) await removeModel(pendingDelete) }}
      />

      <ConfirmDialog
        open={pendingDownloadRemove !== null}
        onOpenChange={(open) => { if (!open) setPendingDownloadRemove(null) }}
        title={pendingDownloadRemove?.label ?? '删除下载任务'}
        description={pendingDownloadRemove?.description ?? ''}
        confirmText="删除并清理"
        onConfirm={async () => {
          if (!pendingDownloadRemove) return
          await Promise.all(pendingDownloadRemove.ids.map((id) => removeDownload(id)))
          setPendingDownloadRemove(null)
        }}
      />
    </PageFrame>
  )
}

/** 单个外部服务折叠行：默认只展示身份与状态，展开后再操作。 */
function ProviderCard({
  config,
  expanded,
  onToggle,
  onEdit,
}: {
  config: ProviderConfig
  expanded: boolean
  onToggle: () => void
  onEdit: () => void
}) {
  const status = useModelsStore((s) => s.providerStatusById[config.id] ?? null)
  const models = useModelsStore((s) => s.providerModelsById[config.id] ?? EMPTY_MODELS)
  const busy = useModelsStore((s) => s.providerBusy === config.id)
  const activeId = useModelsStore((s) => s.activeId)
  const busyId = useModelsStore((s) => s.busyId)
  const pull = useModelsStore((s) => s.pullProviderModels)
  const refreshStatus = useModelsStore((s) => s.refreshProviderStatus)
  const start = useModelsStore((s) => s.providerStart)
  const stop = useModelsStore((s) => s.providerStop)
  const switchToModel = useModelsStore((s) => s.switchToProviderModel)
  const deleteProvider = useModelsStore((s) => s.deleteProvider)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [modelQuery, setModelQuery] = useState('')
  const [copied, setCopied] = useState(false)
  const toast = useUiStore((s) => s.toast)

  const filteredModels = models.filter((model) => model.name.toLowerCase().includes(modelQuery.trim().toLowerCase()))
  const panelId = `provider-panel-${config.id}`
  const statusText = status?.running ? '运行中' : status?.installed ? '已安装' : '未连接'
  // 忽略与状态徽标重复的常规描述，仅保留异常告警（如驻留模型卸载失败）。
  const statusHint = status?.message && !/^服务(运行中|未运行)/.test(status.message) ? status.message : null
  const copyBaseUrl = () => {
    void navigator.clipboard.writeText(config.baseUrl)
      .then(() => {
        setCopied(true)
        toast('success', '服务地址已复制')
        window.setTimeout(() => setCopied(false), 1600)
      })
      .catch(() => toast('error', '复制失败，请手动复制'))
  }

  return (
    <article className={`provider-row${expanded ? ' provider-row--expanded' : ''}`} data-provider={config.id}>
      <div className="provider-row__summary">
        <BaseButton type="button" className="provider-row__toggle" aria-expanded={expanded} aria-controls={panelId} onClick={onToggle}>
          <span className="provider-row__icon"><ServerIcon size={16} /></span>
          <span className="provider-row__identity">
            <strong>{config.name}</strong>
            <small>{models.length > 0 ? `${models.length} 个模型` : config.protocol === 'ollama' ? 'Ollama 协议' : 'OpenAI 兼容'}</small>
          </span>
          <span className={`provider-state provider-state--${status?.running ? 'running' : status?.installed ? 'installed' : 'idle'}`}>
            <span className="status-dot" />{statusText}
          </span>
          <ChevronDownIcon className="provider-row__chevron" size={14} />
        </BaseButton>
        {status?.running ? (
          <Button size="sm" variant="ghost" loading={busy} onClick={() => void stop(config)}><StopIcon size={12} />停止</Button>
        ) : status?.canStart ? (
          <Button size="sm" variant="outline" loading={busy} onClick={() => void start(config)}><PlayIcon size={12} />启动</Button>
        ) : null}
      </div>

      <AnimatedPresence show={expanded} preset="reveal">
        <div className="provider-row__body" id={panelId}>
          <div className="provider-row__toolbar">
            <div className="provider-row__endpoint" title={config.baseUrl}>
              <span className="provider-row__endpoint-url mono">{config.baseUrl}</span>
              <Badge>{config.protocol === 'ollama' ? 'Ollama' : 'OpenAI'}</Badge>
              {status?.owned ? <Badge tone="success">本应用启动</Badge> : null}
              <BaseButton type="button" className="provider-row__copy" aria-label="复制服务地址" title="复制服务地址" onClick={copyBaseUrl}>
                {copied ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
              </BaseButton>
            </div>
            <span className="provider-row__spacer" />
            <Button size="sm" variant={models.length > 0 ? 'outline' : 'primary'} loading={busy} loadingLabel="请求中…" disabled={!status?.running}
              title={!status?.running ? '请先启动该外部服务再获取模型' : undefined}
              onClick={() => void pull(config)}>
              <RefreshIcon size={12} />{models.length > 0 ? '刷新模型' : '获取模型'}
            </Button>
            <Button size="sm" variant="ghost" loading={busy} loadingLabel="检测中…" onClick={() => void refreshStatus(config)} title="刷新外部服务状态"><RefreshIcon size={12} />检测状态</Button>
            <Button size="sm" variant="ghost" onClick={onEdit}><WrenchIcon size={12} />配置</Button>
            {config.configured ? <Button size="sm" variant="ghost" aria-label={`删除 ${config.name}`} onClick={() => setConfirmDelete(true)}><TrashIcon size={12} /></Button> : null}
          </div>
          {statusHint ? <div className="provider-row__hint">{statusHint}</div> : null}

          <div className="provider-models">
            {models.length > 0 ? (
              <div className="provider-models__head">
                <label className="search-field">
                  <SearchIcon size={12} />
                  <input value={modelQuery} onChange={(event) => setModelQuery(event.target.value)} placeholder="筛选模型" aria-label={`筛选 ${config.name} 的模型`} />
                </label>
              </div>
            ) : null}
            {models.length === 0 ? (
              <div className="provider-models__empty">
                <BoxIcon size={14} />
                <span>暂无模型</span>
              </div>
            ) : filteredModels.length === 0 ? (
              <div className="provider-models__empty"><SearchIcon size={16} /><span>没有匹配的模型</span></div>
            ) : (
              <div className="provider-models__list">
                {filteredModels.map((model) => (
                  <div key={model.id} className="provider-model">
                    <span className="provider-model__mark"><BoxIcon size={14} /></span>
                    <span className="provider-model__identity">
                      <strong title={model.name}>{model.name}</strong>
                      <small>{model.quant ?? model.format.toUpperCase()}{model.sizeBytes ? ` · ${formatBytes(model.sizeBytes)}` : ''}</small>
                    </span>
                    {model.id === activeId ? <Badge tone="success">使用中</Badge> : null}
                    <Button
                      size="sm"
                      variant={model.id === activeId ? 'subtle' : 'outline'}
                      loading={busyId === model.id}
                      disabled={busyId !== null}
                      title={busyId !== null && busyId !== model.id ? '正在加载另一个模型，完成后即可切换' : undefined}
                      onClick={() => void switchToModel(config, model, model.id === activeId)}
                    >
                      {model.id === activeId ? '重新加载' : '加载'}
                    </Button>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </AnimatedPresence>

      <ConfirmDialog
        open={confirmDelete}
        onOpenChange={setConfirmDelete}
        title="删除外部服务"
        description={`将删除「${config.name}」的配置，不会停止外部服务或删除模型文件。`}
        confirmText="删除"
        onConfirm={async () => { const saved = await deleteProvider(config.id); if (saved) setConfirmDelete(false) }}
      />
    </article>
  )
}

/** 外部服务配置编辑器：每个字段都有小白能懂的说明。 */
function ProviderEditor({
  open,
  value,
  onChange,
  onClose,
}: {
  open: boolean
  value: ProviderConfig
  onChange: (v: ProviderConfig) => void
  onClose: () => void
}) {
  const providers = useModelsStore((s) => s.providers)
  const save = useModelsStore((s) => s.saveProvider)
  const busy = useModelsStore((s) => s.providerBusy !== null)
  const [testing, setTesting] = useState(false)
  const [testResult, setTestResult] = useState<string | null>(null)
  const [formError, setFormError] = useState<string | null>(null)
  const [showKey, setShowKey] = useState(false)

  const presets = useMemo(() => providers.filter((p) => p.builtin), [providers])
  const set = (patch: Partial<ProviderConfig>) => {
    setFormError(null)
    onChange({ ...value, ...patch })
  }

  /** 为预设生成不与现有外部服务冲突的 ID。 */
  const nextPresetId = (base: string) => {
    const used = new Set(providers.map((p) => p.id))
    if (!used.has(base)) return base
    let index = 2
    while (used.has(`${base}-${index}`)) index++
    return `${base}-${index}`
  }

  const applyPreset = (id: string) => {
    const preset = presets.find((p) => p.id === id)
    if (!preset) return
    // 预设即填入 ID 与显示名，避免用户选了预设仍要手填两个字段才能保存。
    onChange({
      ...preset,
      id: value.id || nextPresetId(preset.id),
      name: value.name || `${preset.name}（自定义）`,
      builtin: false,
      configured: true,
      createdAt: value.createdAt || Date.now(),
    })
    setFormError(null)
    setTestResult(null)
  }

  /** 提交前统一 trim 并校验；错误信息显示在表单顶部，便于定位。 */
  const validate = (): ProviderConfig | null => {
    const normalized: ProviderConfig = {
      ...value,
      id: value.id.trim().toLowerCase(),
      name: value.name.trim(),
      baseUrl: value.baseUrl.trim(),
      modelsPath: value.modelsPath.trim(),
      healthPath: value.healthPath.trim(),
    }
    if (!normalized.id || !/^[a-z0-9][a-z0-9_-]*$/.test(normalized.id)) {
      setFormError('外部服务 ID 需为英文小写字母、数字、下划线或连字符，且不能为空。')
      return null
    }
    if (!normalized.name) {
      setFormError('请填写显示名称。')
      return null
    }
    if (!/^https?:\/\/\S+/i.test(normalized.baseUrl)) {
      setFormError('API 地址必须以 http:// 或 https:// 开头，例如 http://127.0.0.1:11434。')
      return null
    }
    setFormError(null)
    return normalized
  }

  const testPull = async () => {
    const target = validate()
    if (!target) return
    setTesting(true)
    setTestResult(null)
    try {
      const models = await ipc.providerModels(target)
      setTestResult(models.length > 0
        ? `连接成功，发现 ${models.length} 个模型：${models.slice(0, 5).map((m) => m.name).join('、')}${models.length > 5 ? '…' : ''}`
        : '连接成功，但该服务暂时没有已部署的模型。')
    } catch (error) {
      setTestResult(`连接失败：${errorMessage(error)}`)
    } finally {
      setTesting(false)
    }
  }

  const submit = () => {
    const target = validate()
    if (!target) return
    void save(target).then((saved) => { if (saved) onClose() })
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(o) => { if (!o) onClose() }}
      title={value.builtin ? '配置外部服务' : '添加外部服务'}
      description="按下方的说明填写即可。带示例的字段可以直接照抄修改。"
      width={620}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>取消</Button>
          <Button variant="primary" disabled={busy} onClick={submit}>保存</Button>
        </>
      }
    >
      <div className="provider-form">
        {formError ? (
          <div className="provider-form__result provider-form__result--error" role="alert">{formError}</div>
        ) : null}
        <Field id="provider-preset" label="从预设快速开始" hint="选一个常见外部服务，会自动填好大部分内容">
          <select
            id="provider-preset"
            className="input"
            value={presets.some((p) => p.preset === value.preset) ? value.preset : 'custom'}
            onChange={(e) => applyPreset(e.target.value)}
          >
            <option value="custom">自定义（新出或冷门接口）</option>
            {presets.map((p) => <option key={p.id} value={p.preset}>{p.name}</option>)}
          </select>
        </Field>

        <Field id="provider-id" label="外部服务 ID" hint="英文小写标识，不能和已有的重复，例如 my-ollama">
          <input id="provider-id" className="input mono" value={value.id} disabled={value.builtin} placeholder="my-ollama" onChange={(e) => set({ id: e.target.value.toLowerCase() })} />
        </Field>

        <Field id="provider-name" label="显示名称" hint="在列表中显示的名字，随便起，方便你辨认">
          <input id="provider-name" className="input" value={value.name} placeholder="我的 Ollama" onChange={(e) => set({ name: e.target.value })} />
        </Field>

        <Field id="provider-base-url" label="API 地址" hint="外部服务监听的地址。本机外部服务通常以 http://127.0.0.1 开头；末尾是否带 /v1 取决于外部服务">
          <input id="provider-base-url" className="input mono" value={value.baseUrl} placeholder="http://127.0.0.1:11434" onChange={(e) => set({ baseUrl: e.target.value })} />
        </Field>

        <Field id="provider-protocol" label="API 协议" hint="不确定时选 OpenAI 兼容，绝大多数新外部服务都支持；Ollama 原生协议选 Ollama">
          <select id="provider-protocol" className="input" value={value.protocol} onChange={(e) => set({ protocol: e.target.value })}>
            <option value="openai">OpenAI Chat Completions（/v1/chat/completions）</option>
            <option value="ollama">Ollama 原生（/api/chat、/api/tags）</option>
          </select>
        </Field>

        <Field id="provider-models-path" label="模型列表路径" hint="用于一键拉取模型。OpenAI 兼容一般是 /v1/models 或 /models；Ollama 是 /api/tags">
          <input id="provider-models-path" className="input mono" value={value.modelsPath} onChange={(e) => set({ modelsPath: e.target.value })} />
        </Field>

        <Field id="provider-health-path" label="健康检查路径" hint="用于判断外部服务是否已启动。留空则跳过检查；一般和模型列表路径相同即可">
          <input id="provider-health-path" className="input mono" value={value.healthPath} onChange={(e) => set({ healthPath: e.target.value })} />
        </Field>

        <Field id="provider-api-key" label="API 密钥（可选）" hint="本机外部服务通常不需要，留空即可；远程或带鉴权的网关才需要填写">
          <div className="provider-form__key">
            <input
              id="provider-api-key"
              className="input mono"
              type={showKey ? 'text' : 'password'}
              value={value.apiKey}
              placeholder="留空表示不需要"
              autoComplete="off"
              onChange={(e) => set({ apiKey: e.target.value })}
            />
            <BaseButton
              type="button"
              className="provider-form__key-toggle"
              disabled={!value.apiKey}
              title={showKey ? '隐藏密钥' : '显示密钥'}
              aria-pressed={showKey}
              onClick={() => setShowKey((v) => !v)}
            >
              <EyeIcon size={12} />
              {showKey ? '隐藏' : '显示'}
            </BaseButton>
          </div>
        </Field>

        <div className="provider-form__section">
          <div className="provider-form__section-title">在应用内启动 / 停止外部服务（可选）</div>
          <p className="provider-form__note">
            如果你希望像 Ollama 一样在这个软件里直接点按钮启动外部服务，就填写启动命令。
            命令就是你平时在终端里敲的那一行；留空表示这个外部服务需要你自己在外面启动，软件只负责连接和对话。
          </p>
          <Field id="provider-start-cmd" label="启动命令" hint="例如 ollama serve、lms server start、python -m vllm.entrypoints.openai.api_server --model 模型路径">
            <input id="provider-start-cmd" className="input mono" value={value.startCmd} placeholder="留空 = 自行在外部启动" onChange={(e) => set({ startCmd: e.target.value })} />
          </Field>
          <Field id="provider-stop-cmd" label="停止命令（可选）" hint="一般留空即可，软件会自动结束自己启动的进程；有特殊清理需求时才填">
            <input id="provider-stop-cmd" className="input mono" value={value.stopCmd} placeholder="留空 = 自动结束进程" onChange={(e) => set({ stopCmd: e.target.value })} />
          </Field>
        </div>

        <div className="provider-form__test">
          <Button size="sm" variant="outline" loading={testing} onClick={() => void testPull()}>
            <RefreshIcon size={12} />测试连接并拉取模型
          </Button>
          {testResult ? <span className={`provider-form__result${testResult.startsWith('连接失败') ? ' provider-form__result--error' : ''}`}>{testResult}</span> : null}
        </div>
      </div>
    </Dialog>
  )
}
