import { useEffect, useRef, useState, type ReactNode } from 'react'
import { open } from '@tauri-apps/plugin-dialog'
import { errorMessage, errorCode, credentialErrorMessage, ipc } from '../lib/ipc'
import { configClient } from '../lib/configClient'
import type { AppSettings, CliAgentInfo, CliInstallStatus, HwInfo, SearchProvider } from '../lib/types'
import { formatGb } from '../lib/utils'
import { useModelsStore } from '../stores/models'
import { DEFAULT_SYSTEM_PROMPT, useSettingsStore } from '../stores/settings'
import { useUiStore, CODE_THEMES } from '../stores/ui'
import { SEASON_OPTIONS, seasonalEnabled, type SeasonalPreference } from '../lib/seasonalTheme'
import {
  ActivityIcon,
  CheckIcon,
  ChevronRightIcon,
  CopyIcon,
  CpuIcon,
  FolderIcon,
  MonitorIcon,
  KeyboardIcon,
  MoonIcon,
  RefreshIcon,
  ServerIcon,
  SettingsIcon,
  SparklesIcon,
  SunIcon,
  WrenchIcon,
  ZapIcon,
} from '../components/ui/icons'
import { Badge, Button, Field } from '../components/ui/primitives'
import { PageFrame } from '../components/layout/PageFrame'
import { Switch } from '../components/ui/Switch'
import { QuickPromptManager } from '../components/chat/QuickPromptManager'
import { RoleSelector } from '../components/chat/RoleSelector'
import { McpServersPanel } from '../components/settings/McpServersPanel'
import { LspServersPanel } from '../components/settings/LspServersPanel'
import { LaunchArgsEditor } from '../components/settings/LaunchArgsEditor'
import { CredentialRecoveryPanel } from '../components/settings/CredentialRecoveryPanel'
import { useActiveRole } from '../lib/useActiveRole'
import { BaseButton } from "../components/ui/BaseButton"

type Category = 'general' | 'appearance' | 'model' | 'service' | 'chat' | 'agent' | 'advanced'
type Theme = 'system' | 'dark' | 'light'

const CATEGORIES: Array<{ id: Category; label: string; desc: string; icon: typeof SettingsIcon }> = [
  // 描述控制在 8 字以内：导航列宽约 128px，12px 字号下超过 9 字就会折行并留下孤字。
  { id: 'general', label: '通用', desc: '启动与模型来源', icon: SettingsIcon },
  { id: 'appearance', label: '外观', desc: '主题与界面', icon: SunIcon },
  { id: 'model', label: '模型参数', desc: '行为与生成设置', icon: SparklesIcon },
  { id: 'service', label: '服务连接', desc: '服务与当前模型', icon: ServerIcon },
  { id: 'chat', label: '聊天', desc: '附件与提示词', icon: ActivityIcon },
  { id: 'agent', label: '智能体', desc: '工作区与工具', icon: WrenchIcon },
  { id: 'advanced', label: '高级', desc: '硬件、API 与数据', icon: CpuIcon },
]

function SettingsSection({ title, desc, action, children }: {
  title: string
  desc?: string
  action?: ReactNode
  children: ReactNode
}) {
  return (
    <section className="settings-section">
      <div className="settings-section__head">
        <div>
          <h2>{title}</h2>
          {desc ? <p>{desc}</p> : null}
        </div>
        {action ? <div className="settings-section__action">{action}</div> : null}
      </div>
      <div className="settings-card">{children}</div>
    </section>
  )
}

/**
 * 数字输入保留用户正在编辑的原始文本（如「04」），只在失焦时归一化。
 * 直接把 value={Number(...)} 回写会让前导 0 被删掉后立刻补回来；
 * 同理，每次按键即钳制会让「128」只能先变成 min 再改写。
 * step < 1 时按小数位数归一化（如 Min P 的 0.01）。
 */
function ClampedNumberInput({ label, value, min, max, step = 1, className = 'input', onValue }: {
  label: string
  value: number
  min: number
  max: number
  step?: number
  className?: string
  onValue: (value: number) => void
}) {
  const [draft, setDraft] = useState(String(value))
  const decimals = step < 1 ? Math.max(0, -Math.floor(Math.log10(step))) : 0
  const factor = 10 ** decimals
  // 外部值变化时（重置 / 他处修改）同步草稿；仅在失焦后同步，避免打断正在输入的「04」。
  const focusedRef = useRef(false)
  useEffect(() => {
    if (!focusedRef.current) setDraft(String(value))
  }, [value])
  return (
    <input
      className={className}
      aria-label={label}
      type="number"
      min={min}
      max={max}
      step={step}
      value={draft}
      onFocus={() => { focusedRef.current = true }}
      onBlurCapture={() => { focusedRef.current = false }}
      onChange={(event) => setDraft(event.target.value)}
      onBlur={() => {
        const parsed = Number(draft)
        const normalized = draft.trim() !== '' && Number.isFinite(parsed)
          ? Math.max(min, Math.min(max, Math.round(parsed * factor) / factor))
          : value
        setDraft(String(normalized))
        onValue(normalized)
      }}
    />
  )
}

function ThemePreview({ theme }: { theme: Theme }) {
  const resolved = theme === 'system'
    ? window.matchMedia?.('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
    : theme
  return (
    <span className={`theme-preview theme-preview--${resolved}`} aria-hidden>
      <span className="theme-preview__sidebar"><i /><i /><i /></span>
      <span className="theme-preview__main">
        <span className="theme-preview__top" />
        <span className="theme-preview__bubble" />
        <span className="theme-preview__line" />
        <span className="theme-preview__line theme-preview__line--short" />
      </span>
    </span>
  )
}

export function SettingsView() {
  const settings = useSettingsStore((s) => s.settings)
  const { roleId: globalRoleId } = useActiveRole(settings.systemPrompt)
  const loading = useSettingsStore((s) => s.loading)
  const dirty = useSettingsStore((s) => s.dirty)
  const credentialBlocked = useSettingsStore((s) => s.credentialBlocked)
  const load = useSettingsStore((s) => s.load)
  const update = useSettingsStore((s) => s.update)
  const save = useSettingsStore((s) => s.save)
  const openOnboarding = useUiStore((s) => s.openOnboarding)
  const toast = useUiStore((s) => s.toast)
  const theme = useUiStore((s) => s.theme)
  const setTheme = useUiStore((s) => s.setTheme)
  const fxLevel = useUiStore((s) => s.fxLevel)
  const setFxLevel = useUiStore((s) => s.setFxLevel)
  const seasonalDecor = useUiStore((s) => s.seasonalDecor)
  const setSeasonalDecor = useUiStore((s) => s.setSeasonalDecor)
  const codeTheme = useUiStore((s) => s.codeTheme)
  const setCodeTheme = useUiStore((s) => s.setCodeTheme)
  const setView = useUiStore((s) => s.setView)
  const setShortcutsOpen = useUiStore((s) => s.setShortcutsOpen)

  const [category, setCategory] = useState<Category>('general')
  const [hw, setHw] = useState<HwInfo | null>(null)
  const [modelsDir, setModelsDir] = useState('')
  const [saving, setSaving] = useState(false)
  const [extraBodyError, setExtraBodyError] = useState('')
  const [autostartBusy, setAutostartBusy] = useState(false)
  const [embedChecking, setEmbedChecking] = useState(false)
  const [embedResult, setEmbedResult] = useState('')
  const [cliStatus, setCliStatus] = useState<CliInstallStatus | null>(null)
  const [cliAgents, setCliAgents] = useState<CliAgentInfo[]>([])
  const [cliBusy, setCliBusy] = useState(false)
  const [cliCopied, setCliCopied] = useState('')
  const [quickManagerOpen, setQuickManagerOpen] = useState(false)
  /** 新生成的 API Key 只显示一次，明文保存在本地 state；复制由用户点击触发。 */
  const [freshApiKey, setFreshApiKey] = useState('')
  const external = useModelsStore((s) => s.external)
  const providers = useModelsStore((s) => s.providers)
  const providerStatuses = useModelsStore((s) => s.providerStatusById)
  const services = useModelsStore((s) => s.services)
  const engine = useModelsStore((s) => s.engine)
  // 后端 /v1/models 返回 engine.modelId，外部客户端据此填写 Model 字段。
  // 引擎未加载时回退到已选模型：API 首个请求会自动把它拉起。
  const apiModelId = engine.modelId ?? engine.modelName ?? settings.activeModelId ?? ''
  const ollamaModels = external?.ollama ?? []

  useEffect(() => {
    void load()
    void ipc.hwProbe().then(setHw).catch(() => setHw(null))
    void ipc.modelsDir().then(setModelsDir).catch(() => setModelsDir(''))
    void ipc.autostartEnabled()
      .then((enabled) => useSettingsStore.setState((s) => ({ settings: { ...s.settings, launchAtLogin: enabled } })))
      .catch(() => undefined)
    void ipc.cliStatus().then(setCliStatus).catch(() => setCliStatus(null))
    void ipc.cliAgents().then(setCliAgents).catch(() => setCliAgents([]))
  }, [load])

  useEffect(() => () => {
    // 用户拒绝过 Keychain 授权后，离开页面不自动重试保存；等用户下次主动保存。
    const store = useSettingsStore.getState()
    if (store.dirty && !store.credentialBlocked) void store.save()
  }, [])

  const toggleAutostart = async (enabled: boolean) => {
    setAutostartBusy(true)
    try {
      const saved = await ipc.autostartSet(enabled)
      update({ launchAtLogin: saved.launchAtLogin })
      toast('success', enabled ? '已设置开机自启' : '已取消开机自启')
    } catch (error) {
      toast('error', `设置开机自启失败：${errorMessage(error)}`)
    } finally {
      setAutostartBusy(false)
    }
  }

  const checkEmbedding = async () => {
    setEmbedChecking(true)
    setEmbedResult('正在校验…')
    try {
      setEmbedResult(await ipc.embeddingCheck(settings.embeddingModel))
    } catch (error) {
      setEmbedResult(`校验失败：${errorMessage(error)}`)
    } finally {
      setEmbedChecking(false)
    }
  }

  const installCli = async () => {
    setCliBusy(true)
    try {
      const status = await ipc.cliInstall()
      setCliStatus(status)
      if (status.installed) {
        toast('success', status.inPath ? 'foru 命令已安装，可直接在终端使用' : '已安装，请将安装目录加入 PATH')
      } else {
        toast('error', status.message)
      }
    } catch (error) {
      toast('error', `安装失败：${errorMessage(error)}`)
    } finally {
      setCliBusy(false)
    }
  }

  const copyCliCommand = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text)
      setCliCopied(label)
      window.setTimeout(() => setCliCopied(''), 1600)
    } catch {
      toast('error', '复制失败，请手动复制')
    }
  }

  /** 主动保存（点「重试」时用）：允许清除上次拒绝授权后的封锁，重新请求一次授权。 */
  const persist = async () => {
    setSaving(true)
    const saved = await save(undefined, { userInitiated: true })
    setSaving(false)
    if (saved) toast('success', '设置已保存')
  }

  // 自动保存：改动停手 700ms 后落库。标题栏因此不再需要「保存设置」按钮，
  // 只在保存失败（凭据授权被拒等）时才给一个「重试」。
  useEffect(() => {
    if (!dirty || loading) return
    const timer = window.setTimeout(() => { void save() }, 700)
    return () => window.clearTimeout(timer)
    // settings 每次 update 都会换新对象，用它做依赖即天然的去抖。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [dirty, loading, settings])

  const visibleProviders = providers.filter((provider) => (
    provider.configured
    || !provider.builtin
    || providerStatuses[provider.id]?.installed
    || providerStatuses[provider.id]?.running
    || (provider.id === 'ollama' && services.ollama?.installed)
    || (provider.id === 'lmstudio' && services.lmstudio?.installed)
  ))
  const isProviderRunning = (id: string) => {
    if (id === 'ollama') return providerStatuses[id]?.running ?? services.ollama?.running ?? false
    if (id === 'lmstudio') return providerStatuses[id]?.running ?? services.lmstudio?.running ?? false
    return providerStatuses[id]?.running ?? false
  }
  const runningCount = visibleProviders.filter((provider) => isProviderRunning(provider.id)).length
  const engineReady = engine.state === 'ready'
  const prompts = settings.quickPrompts ?? []

  return (
    <PageFrame
      title="偏好设置"
      actions={
        <>
          {/* 保存状态只做「发生了什么」的提示，不再配一个常驻的保存按钮。 */}
          <span
            className={`page__status${credentialBlocked ? ' page__status--error' : dirty ? ' page__status--dirty' : ''}`}
            role="status"
          >
            {loading ? (
              '正在读取…'
            ) : saving ? (
              '正在保存…'
            ) : credentialBlocked ? (
              <>
                <span className="page__status-dot" />
                保存失败
                <BaseButton type="button" className="page__status-retry" onClick={() => void persist()}>重试</BaseButton>
              </>
            ) : dirty ? (
              <>
                <span className="page__status-dot" />
                即将自动保存
              </>
            ) : (
              '已自动保存'
            )}
          </span>
          <Button variant="ghost" size="sm" onClick={openOnboarding}>
            <SparklesIcon size={14} />重新引导
          </Button>
        </>
      }
    >
      <div className="settings-view__body">
        <nav className="settings-nav" aria-label="设置分类">
          {CATEGORIES.map((item) => {
            const Icon = item.icon
            return (
              <BaseButton
                key={item.id}
                type="button"
                className={`settings-nav__item${category === item.id ? ' settings-nav__item--active' : ''}`}
                aria-current={category === item.id ? 'page' : undefined}
                onClick={() => setCategory(item.id)}
              >
                <Icon size={16} />
                <span className="settings-nav__text">
                  <span className="settings-nav__label">{item.label}</span>
                  <span className="settings-nav__desc">{item.desc}</span>
                </span>
              </BaseButton>
            )
          })}
          {/* 系统三页（运行时 / 换源 / 诊断）已回到侧栏 Dock 一级直达，这里不再重复入口。 */}
        </nav>

        <div className="settings-view__content" data-category={category}>
          {/* 分类名与说明已经在左侧导航里给过一遍，右侧不再重复一层标题。 */}

          {category === 'general' ? (
            <>
              <SettingsSection title="启动与性能" desc="控制应用启动方式，以及内置引擎何时释放内存。">
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">开机自动启动</div>
                    <div className="setting-row__desc">登录系统后在本机后台启动 ForU。</div>
                  </div>
                  <Switch label="开机自动启动" checked={settings.launchAtLogin} disabled={autostartBusy}
                    onCheckedChange={(checked) => void toggleAutostart(checked)} />
                </div>
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">启动时推荐模型</div>
                    <div className="setting-row__desc">根据可用内存推荐适合本机的模型档位。</div>
                  </div>
                  <Switch label="启动时推荐模型" checked={settings.autoRecommend}
                    onCheckedChange={(checked) => {
                      update({ autoRecommend: checked })
                      const models = useModelsStore.getState()
                      if (checked) void models.loadCatalog(true)
                      else useModelsStore.setState({ recommendedId: null })
                    }} />
                </div>
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">关闭窗口时</div>
                    <div className="setting-row__desc">
                      {settings.closeAction === 'quit'
                        ? '点红叉直接退出程序，并清理引擎与后台服务。'
                        : '点红叉只隐藏窗口，程序继续在后台运行；点 Dock 图标可重新打开，需从 Dock 菜单手动退出。'}
                    </div>
                  </div>
                  <select className="input" aria-label="关闭窗口时" value={settings.closeAction}
                    onChange={(event) => update({ closeAction: event.target.value as AppSettings['closeAction'] })}>
                    <option value="hide">隐藏到 Dock（后台运行）</option>
                    <option value="quit">完全退出程序</option>
                  </select>
                </div>
                <div className="settings-fields-grid">
                  <Field label="模型空闲自动卸载"
                    hint={settings.idleTimeoutMinutes === 0 ? '从不' : `${settings.idleTimeoutMinutes} 分钟`}>
                    <select className="input" aria-label="模型空闲自动卸载" value={settings.idleTimeoutMinutes}
                      onChange={(event) => update({ idleTimeoutMinutes: Number(event.target.value) })}>
                      <option value={0}>从不（模型常驻内存）</option>
                      <option value={5}>空闲 5 分钟</option>
                      <option value={15}>空闲 15 分钟</option>
                      <option value={30}>空闲 30 分钟</option>
                      <option value={60}>空闲 1 小时</option>
                      <option value={120}>空闲 2 小时</option>
                    </select>
                  </Field>
                  <Field label="在线模型目录来源" hint="模型库搜索默认来源">
                    <select className="input" aria-label="在线模型目录来源" value={settings.catalogSource}
                      onChange={(event) => {
                        const source = event.target.value as AppSettings['catalogSource']
                        update({ catalogSource: source })
                        useModelsStore.getState().setOnlineSource(source)
                      }}>
                      <option value="both">全部（Hugging Face + ModelScope）</option>
                      <option value="hf">Hugging Face（自动镜像兜底）</option>
                      <option value="modelscope">ModelScope</option>
                    </select>
                  </Field>
                </div>
                <div className="settings-inline-note">
                  <CpuIcon size={14} />
                  自动卸载只停止内置引擎，不会删除模型或会话；下次对话会重新加载。
                </div>
              </SettingsSection>
              <div className="settings-callout">
                <span className="settings-callout__icon"><SparklesIcon size={16} /></span>
                <div><strong>需要重新选择模型？</strong><p>重新引导会检查硬件并推荐模型，不会改动现有会话与设置。</p></div>
                <Button variant="outline" size="sm" onClick={openOnboarding}>开始引导</Button>
              </div>
            </>
          ) : null}

          {category === 'appearance' ? (
            <>
            <SettingsSection title="界面主题" desc="选择后立即生效，并自动保存在本机。">
              <div className="theme-choices" role="group" aria-label="界面主题">
                {([
                  { id: 'system' as const, label: '跟随系统', desc: '随 macOS 外观自动切换', icon: MonitorIcon },
                  { id: 'light' as const, label: '浅色', desc: '明亮、清晰的日间界面', icon: SunIcon },
                  { id: 'dark' as const, label: '深色', desc: '柔和、低干扰的夜间界面', icon: MoonIcon },
                ]).map((item) => {
                  const Icon = item.icon
                  return (
                    <BaseButton
                      key={item.id}
                      type="button"
                      className={`theme-choice${theme === item.id ? ' theme-choice--active' : ''}`}
                      aria-pressed={theme === item.id}
                      onClick={() => setTheme(item.id)}
                    >
                      <ThemePreview theme={item.id} />
                      <span className="theme-choice__text">
                        <span><strong><Icon size={14} />{item.label}</strong>{theme === item.id ? <span className="theme-choice__check"><CheckIcon size={12} /></span> : null}</span>
                        <small>{item.desc}</small>
                      </span>
                    </BaseButton>
                  )
                })}
              </div>
              <div className="settings-inline-note"><MonitorIcon size={14} />跟随系统时，ForU 会随 macOS 的浅色与深色外观自动切换。</div>
            </SettingsSection>

            <SettingsSection title="代码块配色" desc="只改代码块底色与语法着色，不影响整体界面；选择后立即生效并保存在本机。">
              <div className="code-themes" role="group" aria-label="代码块配色">
                {CODE_THEMES.map((item) => (
                  <BaseButton
                    key={item.id}
                    type="button"
                    className={`code-theme${codeTheme === item.id ? ' code-theme--active' : ''}`}
                    aria-pressed={codeTheme === item.id}
                    data-code-theme={item.id}
                    onClick={() => setCodeTheme(item.id)}
                  >
                    <span className="code-theme__preview">
                      <span className="code-theme__line">
                        <span className="ct-kw">const</span> <span className="ct-var">sum</span> <span className="ct-op">=</span> <span className="ct-num">42</span>
                      </span>
                      <span className="code-theme__line">
                        <span className="ct-kw">return</span> <span className="ct-fn">sum</span> <span className="ct-comment">// 平均分</span>
                      </span>
                    </span>
                    <span className="code-theme__meta">
                      <strong>{item.label}</strong>
                      {codeTheme === item.id ? <CheckIcon size={12} /> : null}
                    </span>
                    <span className="code-theme__desc">{item.desc}</span>
                  </BaseButton>
                ))}
              </div>
            </SettingsSection>

            <SettingsSection title="界面特效" desc="柔和玻璃氛围的动效强度：只影响界面，不占用模型资源，也不影响生成性能。">
              <div className="fx-choices" role="group" aria-label="界面特效强度">
                {([
                  { id: 'full' as const, label: '完整', desc: '氛围光斑缓慢漂移，玻璃质感完整呈现', icon: ZapIcon },
                  { id: 'lite' as const, label: '精简', desc: '保留静态氛围光斑，关闭漂移动画', icon: SparklesIcon },
                  { id: 'off' as const, label: '关闭', desc: '纯色背景，去掉全部氛围装饰', icon: MonitorIcon },
                ]).map((item) => {
                  const Icon = item.icon
                  return (
                    <BaseButton
                      key={item.id}
                      type="button"
                      className={`fx-choice${fxLevel === item.id ? ' fx-choice--active' : ''}`}
                      aria-pressed={fxLevel === item.id}
                      onClick={() => setFxLevel(item.id)}
                    >
                      <strong><Icon size={14} />{item.label}</strong>
                      <small>{item.desc}</small>
                    </BaseButton>
                  )
                })}
              </div>
              <div className="settings-inline-note"><ZapIcon size={14} />完整模式下仅在启动/切换视图时播放一次扫描动画；对话流式渲染不参与任何额外动画。</div>
            </SettingsSection>

            <SettingsSection title="对话框季节装饰" desc="四季拥有各自的对话框材质、顶缘轮廓与飘落粒子，纯 CSS 动画，不拦截操作、不参与推理。">
              <div className="setting-row">
                <div className="setting-row__main">
                  <div className="setting-row__label">启用季节装饰</div>
                  <div className="setting-row__desc">冬霜晶、春瓣脉、夏水波、秋叶纹，随季节切换整套内部框质感；关闭后输入框只剩纯净底色。</div>
                </div>
                <Switch
                  label="启用季节装饰"
                  checked={seasonalEnabled(seasonalDecor)}
                  onCheckedChange={(checked) => setSeasonalDecor(checked ? 'auto' : 'off')}
                />
              </div>
              {seasonalEnabled(seasonalDecor) ? (
                <div className="fx-choices" role="group" aria-label="季节">
                  {([
                    { id: 'auto' as const, label: '跟随日期', desc: '冬雪 / 春樱 / 夏光 / 秋叶', icon: SparklesIcon },
                    ...SEASON_OPTIONS.map((item) => ({ ...item, icon: ZapIcon as typeof ZapIcon })),
                  ] satisfies Array<{ id: SeasonalPreference; label: string; desc: string; icon: typeof ZapIcon }>).map((item) => {
                    const Icon = item.icon
                    return (
                      <BaseButton
                        key={item.id}
                        type="button"
                        className={`fx-choice${seasonalDecor === item.id ? ' fx-choice--active' : ''}`}
                        aria-pressed={seasonalDecor === item.id}
                        onClick={() => setSeasonalDecor(item.id)}
                      >
                        <strong><Icon size={14} />{item.label}</strong>
                        <small>{item.desc}</small>
                      </BaseButton>
                    )
                  })}
                </div>
              ) : null}
              <div className="settings-inline-note"><SparklesIcon size={14} />精简特效只保留当前季节的静态内部框与顶缘轮廓；关闭特效或系统开启「减少动态效果」时自动收起飘落粒子。</div>
            </SettingsSection>
            <SettingsSection title="快捷键" desc="集中查看全局与输入快捷键，也可按 ⌘? 随时呼出。">
              <Button variant="outline" size="sm" onClick={() => setShortcutsOpen(true)}>
                <KeyboardIcon size={14} /> 查看快捷键一览
              </Button>
            </SettingsSection>
            </>
          ) : null}

          {category === 'model' ? (
            <>
              <SettingsSection title="思考开关" desc="对所有支持思考的模型生效，包括原生默认模式。">
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">允许模型思考</div>
                    <div className="setting-row__desc">关闭后模型不再输出思考过程，回复更快；开启后按模型自身或下方思考等级正常思考。</div>
                  </div>
                  <Switch label="允许模型思考" checked={settings.thinkingEnabled}
                    onCheckedChange={(checked) => update({ thinkingEnabled: checked })} />
                </div>
                <div className="settings-inline-note"><SparklesIcon size={14} />此开关优先级高于参数策略与思考等级；也可在输入框工具栏快速切换。</div>
              </SettingsSection>

              <SettingsSection title="推理性能" desc="对所有模式生效；缩短 prompt 是降低首字延迟最直接的方法。">
                <Field label="上下文消息数" hint={`最近 ${settings.contextMessages} 条（4-60）`}>
                  <ClampedNumberInput label="上下文消息数" value={settings.contextMessages} min={4} max={60} step={2}
                    onValue={(contextMessages) => update({ contextMessages })} />
                </Field>
                <div className="settings-inline-note"><SparklesIcon size={14} />默认 20 条。MLX 会自动缓存未变化的历史前缀，因此多轮对话不会重复 prefill；需要超长上下文时再调高。</div>
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">极速模式 <Badge tone="warning">实验性</Badge></div>
                    <div className="setting-row__desc">
                      加大 llama.cpp 的 batch / ubatch，并一次性读入内存（--load-mode none）以压榨吐字速度；
                      内存占用更高，加载失败会自动回退标准参数。仅影响内置 llama.cpp（GGUF），修改后需重新加载模型。
                      同目录的 MTP / 草稿权重复用不受此开关影响，始终自动启用。
                    </div>
                  </div>
                  <Switch
                    label="极速模式"
                    checked={Boolean(settings.turboMode)}
                    onCheckedChange={(checked) => update({ turboMode: checked })}
                  />
                </div>
              </SettingsSection>

              <SettingsSection
                title="引擎通用参数"
                desc="仅对内置 llama.cpp（GGUF）生效。加载策略已改为按模型设置，见下方说明。"
              >
                <div className="settings-inline-note settings-inline-note--accent">
                  <SparklesIcon size={14} />
                  <span>
                    <strong>大模型加载不动？</strong> 请在「模型库」点某个模型的「加载」按钮，
                    在弹窗里把「加载策略」选为<strong>低内存</strong>。该设置只作用于这一个模型——
                    不会拖慢你原本跑得很快的小模型。留「自动」则系统会自己判断装不装得下。
                  </span>
                </div>
                <div className="settings-fields-grid">
                  <Field label="GPU 卸载层数" hint="全局默认 1–999 层，清空恢复 99（全部卸载）。旧设置里残留的 0 会被忽略；需要纯 CPU 请在单个模型的加载弹窗里设置">
                    {/* 组件内部已在失焦时同步外部值，无需动态 key（会重建 input 打断焦点）。 */}
                    <ClampedNumberInput
                      label="GPU 卸载层数"
                      value={settings.llamaGpuLayers > 0 ? settings.llamaGpuLayers : 99}
                      min={1}
                      max={999}
                      onValue={(llamaGpuLayers) => update({ llamaGpuLayers })}
                    />
                  </Field>
                  <Field
                    className="settings-field--wide"
                    label="附加启动参数"
                    hint="透传给 llama-server 的默认值，对所有模型生效；点选即可添加，无需手打"
                  >
                    <LaunchArgsEditor
                      value={settings.llamaExtraArgs ?? ''}
                      onChange={(llamaExtraArgs) => update({ llamaExtraArgs })}
                    />
                  </Field>
                </div>
                <div className="settings-inline-note">
                  <SparklesIcon size={14} />
                  MoE 专家层 CPU 卸载、逐层词嵌入覆盖、mmap/lazy 等「低内存」参数已移到每个模型的加载弹窗，
                  按模型独立保存；采样参数也可在上方「生成参数」中设置（需切到自定义策略）。
                </div>
              </SettingsSection>

              <SettingsSection title="参数策略" desc="决定采样参数与系统提示词是否覆盖模型默认；与「会话模式」「审批权限」是相互独立的维度。">
                <div className="behavior-choices" role="radiogroup" aria-label="参数策略">
                  <BaseButton type="button" role="radio" aria-checked={settings.behaviorMode === 'native'}
                    className={`behavior-choice${settings.behaviorMode === 'native' ? ' behavior-choice--active' : ''}`}
                    onClick={() => update({ behaviorMode: 'native' })}>
                    <span className="behavior-choice__radio" />
                    <span><strong>原生默认 <Badge tone="accent">推荐</Badge></strong><small>沿用模型自带的采样参数与系统默认值；输入框的思考开关、联网搜索仍按全局开关生效。</small></span>
                  </BaseButton>
                  <BaseButton type="button" role="radio" aria-checked={settings.behaviorMode === 'custom'}
                    className={`behavior-choice${settings.behaviorMode === 'custom' ? ' behavior-choice--active' : ''}`}
                    onClick={() => update({ behaviorMode: 'custom' })}>
                    <span className="behavior-choice__radio" />
                    <span><strong>自定义参数</strong><small>使用下方参数与系统提示词，覆盖模型默认行为。</small></span>
                  </BaseButton>
                </div>
                {settings.behaviorMode === 'native' ? (
                  <div className="settings-inline-note"><SparklesIcon size={14} />不覆盖采样参数与系统提示词；但输入框的「思考」「搜索」开关始终生效（默认关闭思考以加快首字响应）。</div>
                ) : null}
              </SettingsSection>

              <SettingsSection title="生成参数" desc={settings.behaviorMode === 'native' ? '参数会保留，但仅在自定义策略下发送。' : '以下设置会应用于新的对话请求。'}
                action={<Badge tone={settings.behaviorMode === 'native' ? 'neutral' : 'success'}>{settings.behaviorMode === 'native' ? '当前未生效' : '已生效'}</Badge>}>
                <div className={`settings-inactive-wrap${settings.behaviorMode === 'native' ? ' settings-inactive-wrap--off' : ''}`}>
                <div className="settings-fields-grid">
                  <Field label="温度" hint={settings.temperature.toFixed(2)}>
                    <input className="range" aria-label="温度" type="range" min={0} max={2} step={0.05} value={settings.temperature}
                      onChange={(event) => update({ temperature: Number(event.target.value) })} />
                  </Field>
                  <Field label="Top P" hint={settings.topP.toFixed(2)}>
                    <input className="range" aria-label="Top P" type="range" min={0.05} max={1} step={0.01} value={settings.topP}
                      onChange={(event) => update({ topP: Number(event.target.value) })} />
                  </Field>
                  <Field label="最大输出 tokens" hint="单次回复上限">
                    <ClampedNumberInput label="最大输出 tokens" value={settings.maxTokens} min={64} max={32768} step={64}
                      onValue={(maxTokens) => update({ maxTokens })} />
                  </Field>
                  <Field label="上下文长度 num_ctx" hint={settings.numCtx === 0 ? '沿用模型默认' : `${settings.numCtx} tokens`}>
                    <ClampedNumberInput label="上下文长度 num_ctx" value={settings.numCtx} min={0} max={262144} step={1024}
                      onValue={(numCtx) => update({ numCtx })} />
                  </Field>
                  <Field label="Top K" hint={settings.topK === 0 ? '沿用模型默认' : `候选数 ${settings.topK}`}>
                    <ClampedNumberInput label="Top K" value={settings.topK} min={0} max={100000} step={1}
                      onValue={(topK) => update({ topK })} />
                  </Field>
                  <Field label="Min P" hint={settings.minP == null ? '沿用模型默认' : `阈值 ${settings.minP.toFixed(2)}`}>
                    <ClampedNumberInput label="Min P" value={settings.minP ?? 0.05} min={0} max={1} step={0.01}
                      onValue={(minP) => update({ minP })} />
                    {settings.minP != null ? (
                      <div className="field-actions">
                        <Button variant="ghost" size="sm" onClick={() => update({ minP: null })}>恢复默认</Button>
                      </div>
                    ) : null}
                  </Field>
                  <Field label="随机种子" hint={settings.seed === 0 ? '每次随机' : `固定 ${settings.seed}`}>
                    <ClampedNumberInput label="随机种子" value={settings.seed} min={0} max={Number.MAX_SAFE_INTEGER} step={1}
                      onValue={(seed) => update({ seed })} />
                  </Field>
                </div>
                <div className="settings-fields-grid">
                  <Field label="存在惩罚" hint={settings.presencePenalty === null ? '沿用模型默认' : settings.presencePenalty.toFixed(2)}>
                    <input className="range" aria-label="存在惩罚" type="range" min={-2} max={2} step={0.05}
                      value={settings.presencePenalty ?? 0}
                      onChange={(event) => update({ presencePenalty: Number(event.target.value) })} />
                    {settings.presencePenalty != null ? (
                      <div className="field-actions">
                        <Button variant="ghost" size="sm" onClick={() => update({ presencePenalty: null })}>恢复默认</Button>
                      </div>
                    ) : null}
                  </Field>
                  <Field label="频率惩罚" hint={settings.frequencyPenalty === null ? '沿用模型默认' : settings.frequencyPenalty.toFixed(2)}>
                    <input className="range" aria-label="频率惩罚" type="range" min={-2} max={2} step={0.05}
                      value={settings.frequencyPenalty ?? 0}
                      onChange={(event) => update({ frequencyPenalty: Number(event.target.value) })} />
                    {settings.frequencyPenalty != null ? (
                      <div className="field-actions">
                        <Button variant="ghost" size="sm" onClick={() => update({ frequencyPenalty: null })}>恢复默认</Button>
                      </div>
                    ) : null}
                  </Field>
                  <Field label="重复惩罚" hint={settings.repeatPenalty === null ? '沿用模型默认（Ollama）' : settings.repeatPenalty.toFixed(2)}>
                    <input className="range" aria-label="重复惩罚" type="range" min={0} max={2} step={0.05}
                      value={settings.repeatPenalty ?? 1}
                      onChange={(event) => update({ repeatPenalty: Number(event.target.value) })} />
                    {settings.repeatPenalty != null ? (
                      <div className="field-actions">
                        <Button variant="ghost" size="sm" onClick={() => update({ repeatPenalty: null })}>恢复默认</Button>
                      </div>
                    ) : null}
                  </Field>
                </div>
                <Field label="停止序列" hint="每行一个，命中即结束生成；留空沿用模型默认">
                  <textarea className="textarea" aria-label="停止序列" rows={3} value={settings.stop.join('\n')}
                    placeholder={'例如：\n<|end|>\n</s>'}
                    onChange={(event) => update({ stop: event.target.value.split('\n').map((s) => s.trim()).filter(Boolean) })} />
                </Field>
                <Field label="额外请求参数（JSON）" hint="逃生舱：透传后端支持的其它字段，非法 JSON 将被忽略">
                  <textarea className="textarea" aria-label="额外请求参数" rows={3} value={settings.extraBodyJson}
                    aria-invalid={!!extraBodyError}
                    placeholder={'例如：{"min_p": 0.05, "typical_p": 0.9}'}
                    onChange={(event) => {
                      const value = event.target.value
                      try {
                        if (value.trim()) JSON.parse(value)
                        setExtraBodyError('')
                      } catch {
                        setExtraBodyError('JSON 格式有误，保存后将被忽略')
                      }
                      update({ extraBodyJson: value })
                    }} />
                  {extraBodyError ? <div className="field-error" role="alert">{extraBodyError}</div> : null}
                </Field>
                <Field label="系统提示词" hint={settings.behaviorMode === 'native' ? '仅自定义模式注入' : '对每个会话生效'}>
                  <RoleSelector
                    currentRoleId={globalRoleId}
                    emptyLabel={settings.systemPrompt.trim() ? '自定义提示词' : '选择角色'}
                    onSelect={(prompt) => update({ systemPrompt: prompt })}
                  />
                  <textarea className="textarea textarea--prompt" aria-label="系统提示词" rows={8} value={settings.systemPrompt}
                    placeholder="留空则不注入系统提示词"
                    onChange={(event) => update({ systemPrompt: event.target.value })} />
                  <div className="field-actions">
                    <Button variant="ghost" size="sm" onClick={() => update({ systemPrompt: DEFAULT_SYSTEM_PROMPT })}>恢复默认</Button>
                    <span className="setting-row__desc">清空后完全不注入系统提示词。</span>
                  </div>
                </Field>
                </div>
                <Field label="思考等级" hint="全局默认；原生模式下也生效">
                  <select className="input" aria-label="思考等级" value={settings.reasoningEffort}
                    onChange={(event) => update({ reasoningEffort: event.target.value as AppSettings['reasoningEffort'] })}>
                    <option value="auto">模型默认（跟随模型）</option>
                    <option value="off">关闭（回复最快）</option>
                    <option value="low">低（快速思考）</option>
                    <option value="medium">中（均衡）</option>
                    <option value="high">高（深度思考）</option>
                  </select>
                </Field>
              </SettingsSection>
            </>
          ) : null}

          {category === 'service' ? (
            <>
              <SettingsSection title="当前内置引擎" desc="查看正在使用的模型与后端服务。">
                <div className={`settings-engine${engineReady ? ' settings-engine--ready' : ''}`}>
                  <span className="settings-engine__icon"><CpuIcon size={20} /></span>
                  <div className="settings-engine__text">
                    <span>当前模型</span>
                    <strong title={engine.modelName ?? engine.modelId ?? undefined}>{engine.modelName ?? engine.modelId ?? '尚未加载模型'}</strong>
                    <small>{engine.backend ?? '未选择后端'}</small>
                  </div>
                  <span className={`settings-engine__state settings-engine__state--${engineReady ? 'ready' : engine.state === 'error' ? 'error' : 'idle'}`}>
                    <span className="settings-engine__state-dot" />{engineReady ? '运行中' : engine.state === 'error' ? '需要处理' : '未就绪'}
                  </span>
                  {!engineReady ? <Button variant="outline" size="sm" onClick={() => setView('models')}>选择模型</Button> : null}
                </div>
              </SettingsSection>
              <SettingsSection title="服务连接" desc="服务模型、启停操作和连接配置统一在模型库管理。"
                action={<Button variant="outline" size="sm" onClick={() => setView('models')}><ServerIcon size={14} />管理服务</Button>}>
                <div className="settings-service__overview">
                  <div className="settings-service__stat"><strong>{visibleProviders.length}</strong><span>已配置服务</span></div>
                  <div className="settings-service__stat"><strong>{runningCount}</strong><span>正在运行</span></div>
                  <div className="settings-service__privacy"><CheckIcon size={14} /><span>连接仅在本机完成</span></div>
                </div>
                <div className="settings-service-list">
                  {visibleProviders.length === 0 ? (
                    <div className="settings-service__empty"><ServerIcon size={20} /><div><strong>还没有已配置的服务</strong><span>前往模型库添加 Ollama、LM Studio 或自定义服务。</span></div><Button variant="outline" size="sm" onClick={() => setView('models')}>添加服务</Button></div>
                  ) : visibleProviders.map((provider) => {
                    const running = isProviderRunning(provider.id)
                    return (
                      <BaseButton type="button" className="settings-service-row" key={provider.id} data-provider-settings={provider.id} onClick={() => setView('models')} aria-label={`管理 ${provider.name}`}>
                        <span className="settings-service-row__icon"><ServerIcon size={14} /></span>
                        <span className="settings-service-row__text"><strong>{provider.name}</strong><small title={provider.baseUrl}>{provider.baseUrl}</small></span>
                        <span className={`settings-service-row__state${running ? ' is-running' : ''}`}><span />{running ? '运行中' : '未运行'}</span>
                        <ChevronRightIcon size={14} className="settings-service-row__chevron" />
                      </BaseButton>
                    )
                  })}
                </div>
              </SettingsSection>
            </>
          ) : null}

          {category === 'chat' ? (
            <>
              <SettingsSection title="联网搜索" desc="开启后模型可在对话中自动调用内置搜索，无需配置 API Key。">
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">启用联网搜索</div>
                    <div className="setting-row__desc">模型遇到实时信息或不确定的事实时会自动搜索，并在回答中给出来源链接。</div>
                  </div>
                  <Switch label="启用联网搜索" checked={settings.searchEnabled}
                    onCheckedChange={(checked) => update({ searchEnabled: checked })} />
                </div>
                <div className="settings-fields-grid">
                  <Field label="搜索来源" hint="必应中国国内可直连，无需密钥">
                    <select className="input" aria-label="搜索来源" value={settings.searchProvider}
                      onChange={(event) => update({ searchProvider: event.target.value as SearchProvider })}>
                      <option value="bing">必应中国（推荐）</option>
                      <option value="duckduckgo">DuckDuckGo</option>
                      <option value="baidu">百度</option>
                    </select>
                  </Field>
                  <Field label="注入结果条数" hint="每次搜索提供给模型的条数">
                    <ClampedNumberInput label="注入结果条数" value={settings.searchResultCount} min={1} max={10} step={1}
                      onValue={(searchResultCount) => update({ searchResultCount })} />
                  </Field>
                </div>
                <div className="settings-inline-note"><CheckIcon size={14} />搜索结果仅在本机处理并随对话发送给当前模型，不上传聊天记录；网络不通时会自动回退到必应。</div>
              </SettingsSection>

              <SettingsSection title="附件检索" desc="从文本附件中检索相关内容，补充到对话上下文。">
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">启用本地检索（RAG）</div>
                    <div className="setting-row__desc">关闭后附件仍可发送，但不会参与检索注入。</div>
                  </div>
                  <Switch label="启用附件检索" checked={settings.ragEnabled}
                    onCheckedChange={(checked) => update({ ragEnabled: checked })} />
                </div>
                <div className="settings-inline-note"><CheckIcon size={14} />检索数据保存在本机 SQLite，不会调用云端服务。</div>
              </SettingsSection>
              <SettingsSection title="快捷提示词" desc="显示在对话空态页与「+」菜单的技能视图，方便快速开始。"
                action={<Badge tone="neutral">{prompts.length} 条</Badge>}>
                {prompts.length > 0 ? (
                  <div className="settings-prompt-list" role="list" aria-label="快捷提示词预览">
                    {prompts.map((prompt) => (
                      <div className="settings-prompt" role="listitem" key={prompt.id}>
                        <strong>{prompt.label}</strong>
                        <span title={prompt.prompt}>{prompt.prompt || '（空白提示词）'}</span>
                      </div>
                    ))}
                  </div>
                ) : (
                  <div className="settings-service__empty"><SparklesIcon size={20} /><div><strong>暂无快捷提示词</strong><span>添加后可一键填入输入框。</span></div></div>
                )}
                <Button variant="outline" onClick={() => setQuickManagerOpen(true)}><SettingsIcon size={14} />管理快捷提示词</Button>
              </SettingsSection>
            </>
          ) : null}

          {category === 'agent' ? (
            <>
              <SettingsSection
                title="智能体运行限制"
                desc="工作区由每个会话在右栏「智能体与工作区」里单独授权；这里控制工具调用的全局上限。"
              >
                <div className="settings-fields-grid">
                  <Field label="最多工具轮次" hint="2-24；越大越能连续读文件、改代码并验证，但耗时更长">
                    <ClampedNumberInput label="最多工具轮次" value={settings.agentMaxRounds} min={2} max={24} step={1}
                      onValue={(agentMaxRounds) => update({ agentMaxRounds })} />
                  </Field>
                  <Field label="单次读取上限" hint="KB；超出时模型会用 offset/limit 分段读取">
                    <ClampedNumberInput label="单次读取上限 KB" value={settings.agentMaxReadKb} min={8} max={2048} step={1}
                      onValue={(agentMaxReadKb) => update({ agentMaxReadKb })} />
                  </Field>
                  <Field label="命令超时" hint="秒；执行构建、测试时的硬上限">
                    <ClampedNumberInput label="命令超时秒数" value={settings.agentShellTimeoutSecs} min={5} max={600} step={1}
                      onValue={(agentShellTimeoutSecs) => update({ agentShellTimeoutSecs })} />
                  </Field>
                  <Field label="清单文件上限" hint="工作区清单最多列出多少个文件，超出后用工具继续浏览">
                    <ClampedNumberInput label="清单文件上限" value={settings.agentMaxIndexFiles} min={50} max={5000} step={1}
                      onValue={(agentMaxIndexFiles) => update({ agentMaxIndexFiles })} />
                  </Field>
                  <Field label="审批超时" hint="秒；等待你确认写文件/执行命令的时限，超时按拒绝处理">
                    <ClampedNumberInput label="审批超时秒数" value={settings.agentApprovalTimeoutSecs} min={30} max={900} step={1}
                      onValue={(agentApprovalTimeoutSecs) => update({ agentApprovalTimeoutSecs })} />
                  </Field>
                </div>
                <Field label="追加忽略目录" hint="逗号分隔；与内置的 node_modules / .git / target / dist 等合并">
                  <input
                    className="input"
                    aria-label="追加忽略目录"
                    placeholder="例如：fixtures, generated, .output"
                    value={settings.agentExcludedDirs}
                    onChange={(event) => update({ agentExcludedDirs: event.target.value })}
                  />
                </Field>
                <Field
                  label="默认测试命令"
                  hint="「提交前检查」里预填的命令；失败后可让模型修复并自动复跑，例如 pnpm test / cargo test"
                >
                  <input
                    className="input"
                    aria-label="默认测试命令"
                    placeholder="例如：pnpm test"
                    spellCheck={false}
                    value={settings.agentTestCommand}
                    onChange={(event) => update({ agentTestCommand: event.target.value })}
                  />
                </Field>
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">内置工具调用</div>
                    <div className="setting-row__desc">
                      模型不支持原生 tool calling 时，改用本地文本协议（&lt;tool_call&gt;）调用工具；读写、审批、诊断与回灌链路完全一样，无需任何外部端点。支持原生工具调用的模型不受影响。
                    </div>
                  </div>
                  <Switch
                    label="内置工具调用"
                    checked={settings.agentBuiltinTools}
                    onCheckedChange={(checked) => update({ agentBuiltinTools: checked })}
                  />
                </div>
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">写操作前自动检查点</div>
                    <div className="setting-row__desc">
                      每个回合第一次改文件前，对整个工作区的文本文件做一次快照；可在右栏「检查点时间线」一键回退到任意回合之前，覆盖 shell / MCP 工具的写入。快照保存在本机，最多保留 12 个。
                    </div>
                  </div>
                  <Switch
                    label="写操作前自动检查点"
                    checked={settings.agentAutoCheckpoint}
                    onCheckedChange={(checked) => update({ agentAutoCheckpoint: checked })}
                  />
                </div>
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">写操作后自动诊断</div>
                    <div className="setting-row__desc">
                      模型改完文件后自动运行项目检查（cargo check / tsc），把新增错误注入下一轮并展示在诊断面板；需要工作区权限允许执行命令。
                    </div>
                  </div>
                  <Switch
                    label="写操作后自动诊断"
                    checked={settings.agentAutoDiagnose}
                    onCheckedChange={(checked) => update({ agentAutoDiagnose: checked })}
                  />
                </div>
                <Field
                  label="自动诊断命令"
                  hint="留空 = 按项目类型自动检测（Cargo.toml / tsconfig.json / go.mod）；也可填更严格的检查，例如 cargo clippy"
                >
                  <input
                    className="input"
                    aria-label="自动诊断命令"
                    placeholder="留空自动检测，例如 cargo check"
                    spellCheck={false}
                    value={settings.agentDiagnoseCommand}
                    onChange={(event) => update({ agentDiagnoseCommand: event.target.value })}
                  />
                </Field>
                <Field
                  label="子智能体外部服务"
                  hint="留空 = 子智能体跟随主对话模型；选一个已配置的外部服务，就能让调查任务跑在另一个模型上"
                >
                  <select
                    className="input"
                    aria-label="子智能体外部服务"
                    value={settings.agentSubagentProvider}
                    onChange={(event) => update({ agentSubagentProvider: event.target.value })}
                  >
                    <option value="">跟随主对话模型</option>
                    {providers.map((provider) => (
                      <option key={provider.id} value={provider.id}>{provider.name}（{provider.id}）</option>
                    ))}
                  </select>
                </Field>
                <Field
                  label="子智能体模型"
                  hint="与子智能体外部服务同时填写才生效；通过该外部服务的 OpenAI 兼容协议或 Ollama 协议调用，主对话模型不受影响"
                >
                  <input
                    className="input"
                    aria-label="子智能体模型"
                    list="subagent-model-options"
                    placeholder="例如：qwen2.5:7b"
                    spellCheck={false}
                    value={settings.agentSubagentModel}
                    onChange={(event) => update({ agentSubagentModel: event.target.value })}
                  />
                  <datalist id="subagent-model-options">
                    {ollamaModels.map((model) => (
                      <option key={model.id} value={model.id} />
                    ))}
                  </datalist>
                </Field>
                <div className="settings-inline-note">
                  <CheckIcon size={14} />
                  智能体的读写都被限制在会话选择的工作区内；覆盖或修改文件前会自动备份到本机数据目录。
                </div>
              </SettingsSection>

              <SettingsSection
                title="MCP 工具"
                desc="接入本机第三方工具服务；发现的工具会与内置工具一起出现在智能体调用清单里。"
              >
                <McpServersPanel />
              </SettingsSection>
              <SettingsSection
                title="LSP 语言服务器"
                desc="为编码智能体提供语义级定义跳转、引用查找与实时诊断；配置只在本机保存。"
              >
                <LspServersPanel />
              </SettingsSection>
            </>
          ) : null}

          {category === 'advanced' ? (
            <>
              <SettingsSection title="本机硬件" desc="用于估算内存预算与推荐模型档位。">
                {hw ? (
                  <>
                    <div className="settings-hardware-grid">
                      <div className="settings-hardware-item"><span>芯片 / 架构</span><strong title={`${hw.cpuBrand || hw.arch} · ${hw.arch}`}>{hw.cpuBrand || hw.arch}</strong><small>{hw.arch}</small></div>
                      <div className="settings-hardware-item"><span>物理内存</span><strong>{formatGb(hw.totalMemoryBytes)}</strong><small>设备总内存</small></div>
                      <div className="settings-hardware-item"><span>可用预算</span><strong>{formatGb(hw.usableMemoryBytes)}</strong><small>扣除系统预留</small></div>
                      <div className="settings-hardware-item"><span>推荐档位</span><strong>{hw.recommendedTierGb} GB</strong><small>推理性能系数 {hw.throughputRatio.toFixed(2)}×</small></div>
                    </div>
                    <div className="settings-hardware-grid settings-hardware-grid--full">
                      <div className="settings-hardware-item"><span>CPU 核心</span><strong>{hw.cpuCores} 核</strong><small>逻辑核心数</small></div>
                      <div className="settings-hardware-item"><span>计算平台</span><strong>{hw.appleSilicon ? 'Apple Silicon' : 'Intel Mac'}</strong><small>{hw.appleSilicon ? 'Metal 加速' : '通用计算'}</small></div>
                      <div className="settings-hardware-item"><span>操作系统</span><strong title={`${hw.osName} ${hw.osVersion}`}>{hw.osVersion}</strong><small>{hw.osName} {hw.arch}</small></div>
                      <div className="settings-hardware-item"><span>系统可用内存</span><strong>{formatGb(hw.availableMemoryBytes)}</strong><small>当前空闲</small></div>
                      {/* 内存类一律用二进制口径（与上面的「物理内存」一致），
                          文件体积才用十进制（与 Finder 一致）。 */}
                      <div className="settings-hardware-item"><span>其他应用占用</span><strong>{formatGb(hw.otherAppsBytes)}</strong><small>已分配给其他进程</small></div>
                      <div className="settings-hardware-item"><span>界面内存预算</span><strong>{hw.memBudgetMib} MiB</strong><small>本应用常驻预留</small></div>
                      <div className="settings-hardware-item"><span>KV 缓存预算</span><strong>{formatGb(hw.estimatedKvBytes)}</strong><small>按默认上下文估算</small></div>
                      <div className="settings-hardware-item"><span>默认上下文</span><strong>{hw.defaultCtx.toLocaleString('en-US')}</strong><small>tokens</small></div>
                    </div>
                    <div className="capability-row"><Badge tone={hw.appleSilicon ? 'success' : 'warning'}>{hw.appleSilicon ? 'Apple Silicon' : 'Intel Mac'}</Badge><Badge>{hw.osName} {hw.osVersion}</Badge></div>
                  </>
                ) : <div className="panel-empty">正在读取硬件信息…</div>}
              </SettingsSection>

              <SettingsSection title="凭据与恢复" desc="系统钥匙串中的密钥状态、一致性诊断与加密恢复包。">
                <CredentialRecoveryPanel />
              </SettingsSection>

              <SettingsSection title="嵌入模型" desc="预留配置。当前附件检索使用本机词法检索，不会调用此模型。"
                action={<Badge tone="neutral">预留</Badge>}>
                <div className="embed-config">
                  <input className="input" aria-label="嵌入模型" list="embed-model-options" value={settings.embeddingModel}
                    placeholder="nomic-embed-text"
                    onChange={(event) => { update({ embeddingModel: event.target.value }); setEmbedResult('') }} />
                  <datalist id="embed-model-options">{ollamaModels.map((model) => <option key={model.id} value={model.id} />)}</datalist>
                  <Button variant="outline" loading={embedChecking} onClick={() => void checkEmbedding()}>可用性自检</Button>
                </div>
                {embedResult ? <div className="embed-result">{embedResult}</div>
                  : ollamaModels.length > 0 ? <div className="embed-suggest">本机可用：{ollamaModels.map((model) => model.id).join('、')}</div> : null}
              </SettingsSection>

              <SettingsSection title="API 服务"
                desc="对外提供 OpenAI 兼容接口，供 Cline / Cursor 等客户端调用本机模型。"
                action={<Badge tone={settings.apiEnabled ? 'success' : 'neutral'}>{settings.apiEnabled ? '已启用' : '未开启'}</Badge>}>
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">启用 API 服务</div>
                    <div className="setting-row__desc">仅监听 127.0.0.1，不暴露到局域网；开启后引擎不会空闲卸载。</div>
                  </div>
                  <Switch label="启用 API 服务" checked={settings.apiEnabled}
                    onCheckedChange={(checked) => update({ apiEnabled: checked })} />
                </div>
                {settings.apiEnabled ? (
                  <>
                    <Field label="端口" hint="1024-65535；保存后自动重启监听">
                      <ClampedNumberInput label="API 端口" value={settings.apiPort} min={1024} max={65535} step={1} className="input mono"
                        onValue={(apiPort) => update({ apiPort })} />
                    </Field>
                    <Field label="API Key" hint="仅显示掩码；点击「复制」时才从系统钥匙串读取真实 Key。首次使用需显式生成；已有 Key 不会被覆盖。">
                      <div className="embed-config">
                        {freshApiKey ? (
                          <>
                            <input className="input mono" readOnly aria-label="新生成的 API Key" value={freshApiKey} />
                            <Button variant="outline"
                              onClick={() => void navigator.clipboard.writeText(freshApiKey)
                                .then(() => toast('success', 'API Key 已复制'))
                                .catch(() => toast('error', '复制失败，请手动选择复制'))}>
                              <CopyIcon size={14} />复制
                            </Button>
                            <Button variant="ghost" onClick={() => setFreshApiKey('')}>已保存</Button>
                          </>
                        ) : (
                          <>
                            <input className="input mono" readOnly aria-label="API Key" value={settings.apiKey} placeholder={settings.apiKey ? '' : '尚未设置 — 请点击「生成 Key」'} />
                            {settings.apiKey ? (
                              <Button variant="outline"
                                onClick={() => void configClient.secretGet('user', 'apiKey')
                                  .then((key) => navigator.clipboard.writeText(key))
                                  .then(() => toast('success', 'API Key 已复制'))
                                  .catch(() => toast('error', '读取或复制失败，请确认系统凭据可用'))}>
                                <CopyIcon size={14} />复制
                              </Button>
                            ) : (
                              <Button variant="outline"
                                onClick={() => void configClient.apiKeyGenerate()
                                  .then(async (key) => {
                                    // 只显示一次明文，不再静默写入剪贴板。
                                    setFreshApiKey(key)
                                    await load()
                                    toast('success', 'API Key 已生成，请妥善保存')
                                  })
                                  .catch((error: unknown) => {
                                    // P3.1-D：优先用结构化 code 精确提示（含 permission_denied）。
                                    const code = errorCode(error)
                                    const hint = credentialErrorMessage(code)
                                      ?? (code === 'prior_configuration_exists'
                                        ? '检测到曾配置记录，请用恢复包恢复，避免旧客户端失效'
                                        : '生成失败，请确认系统凭据服务可用')
                                    toast('error', hint)
                                  })}>
                                生成 Key
                              </Button>
                            )}
                          </>
                        )}
                      </div>
                    </Field>
                    <Field label="模型名称" hint="可直接复制到 Cline / Cursor 等客户端的 Model 字段；未加载模型时显示已选模型。">
                      <div className="embed-config">
                        <input className="input mono" readOnly aria-label="模型名称" value={apiModelId} placeholder="请先在模型库加载模型" />
                        <Button variant="outline" disabled={!apiModelId}
                          onClick={() => void navigator.clipboard.writeText(apiModelId)
                            .then(() => toast('success', '模型名称已复制'))
                            .catch(() => toast('error', '复制失败，请手动复制'))}>
                          <CopyIcon size={14} />复制
                        </Button>
                      </div>
                    </Field>
                    <div className="settings-inline-note"><CheckIcon size={14} />Base URL：http://127.0.0.1:{settings.apiPort}/v1 · 模型名称：{apiModelId || '尚未加载'} · 内置引擎未加载时首个请求会自动加载上次模型。</div>
                  </>
                ) : null}

                <div className="cli-guide">
                  <div className="cli-guide__head">
                    <ServerIcon size={14} />
                    <div className="cli-guide__head-text">
                      <strong>在终端使用 foru 命令</strong>
                      <span>像 Ollama 一样，从命令行启动内置引擎并接入 AI Agent</span>
                    </div>
                    <Badge tone={cliStatus?.installed ? 'success' : 'neutral'}>
                      {cliStatus?.installed ? '已安装' : cliStatus === null ? '检测中' : '未安装'}
                    </Badge>
                  </div>

                  {!cliStatus?.installed ? (
                    <div className="cli-guide__install">
                      <div className="cli-guide__install-text">
                        {cliStatus?.message ?? '正在检测 foru 命令…'}
                        {cliStatus?.pathDir ? <code>{cliStatus.pathDir}</code> : null}
                      </div>
                      <Button variant="primary" loading={cliBusy} disabled={cliBusy || !cliStatus?.sourceAvailable}
                        onClick={() => void installCli()}>
                        <SparklesIcon size={14} />一键安装 foru 命令
                      </Button>
                    </div>
                  ) : (
                    <div className="cli-guide__install cli-guide__install--done">
                      <div className="cli-guide__install-text">
                        <CheckIcon size={14} />命令位置：<code>{cliStatus.linkPath}</code>
                        {!cliStatus.inPath ? <span className="cli-guide__warn">该目录不在 PATH 中，请在 ~/.zshrc 添加 <code>export PATH="{cliStatus.pathDir}:$PATH"</code> 后重开终端。</span> : null}
                        {cliStatus.inPath ? <span>运行 <code>foru help</code> 验证；若当前终端提示找不到命令，先执行 <code>rehash</code> 或新开终端。</span> : null}
                      </div>
                      <Button variant="outline" loading={cliBusy} disabled={cliBusy}
                        onClick={() => void installCli()}>重新安装</Button>
                    </div>
                  )}

                  <details className="settings-disclosure cli-guide__disclosure">
                    <summary><ChevronRightIcon size={14} />终端命令与用法说明</summary>
                    <div className="settings-disclosure__body cli-guide__body">
                      <div className="cli-guide__cmd">
                        <div className="cli-guide__cmd-head">
                          <strong>在终端直接跑模型</strong>
                          <BaseButton type="button" className="cli-guide__copy" onClick={() => void copyCliCommand('foru run 1', 'run')}>
                            {cliCopied === 'run' ? '已复制' : '复制'}
                          </BaseButton>
                        </div>
                        <code>foru run 1</code>
                        <p>像 ollama run 一样直接在终端对话：<code>foru run &lt;模型&gt;</code> 或省略参数弹出选择菜单。进入后流式输出、多轮对话；思考模型的推理过程会以暗色显示并计时，<code>/think off</code> 可隐藏、<code>--no-think</code> 可默认关闭。<code>/help</code> 查看命令，左右方向键移动光标、上下方向键翻历史，<code>/use</code> 切换模型，<code>/status</code> / <code>/unload</code> / <code>/stop</code> 查看或停止内置引擎模型，<code>/bye</code> 或 Ctrl+D 退出（内置引擎保持运行）。内置引擎未起时会自动后台拉起并显示模型加载进度，退出后继续常驻，不重复加载模型。</p>
                      </div>

                      <div className="cli-guide__cmd">
                        <div className="cli-guide__cmd-head">
                          <strong>启动内置引擎 API 服务</strong>
                          <BaseButton type="button" className="cli-guide__copy" onClick={() => void copyCliCommand('foru serve', 'serve')}>
                            {cliCopied === 'serve' ? '已复制' : '复制'}
                          </BaseButton>
                        </div>
                        <code>foru serve</code>
                        <p>纯终端可用：<code>foru models</code> 列出本机模型 → <code>foru use 1</code> 选择模型 → <code>foru serve</code> 启动。也可直接 <code>foru serve --model 1</code> 一步完成。仅监听 127.0.0.1，Ctrl+C 停止；若端口上已有 ForU 内置引擎服务，会打印地址和 Key 并退出（带 <code>--model</code> 时还会切换模型）。需要第二个实例用 <code>--port 13301</code>。</p>
                        <div className="cli-guide__hint">其他命令：<code>foru status</code> 查看内置引擎状态与当前加载的模型 · <code>foru unload</code> 只卸载模型 · <code>foru stop</code> 停止内置引擎并释放内存 · <code>foru models</code> 模型库 · <code>foru env</code> 导出环境变量 · <code>foru help</code> 全部帮助</div>
                      </div>

                      <div className="cli-guide__cmd">
                        <div className="cli-guide__cmd-head">
                          <strong>不用 launch，直接运行 Agent</strong>
                          <BaseButton type="button" className="cli-guide__copy" onClick={() => void copyCliCommand('eval "$(foru env)"', 'env')}>
                            {cliCopied === 'env' ? '已复制' : '复制'}
                          </BaseButton>
                        </div>
                        <code>eval "$(foru env)"</code>
                        <p>把本机服务的 Key / Base URL / 模型名导入当前终端，之后直接敲 <code>codex</code> / <code>kimi</code> 等即可。Codex、Pi、OpenCode、MiMo 的配置已内联 Key，无需这一步。</p>
                      </div>

                      <div className="cli-guide__cmd">
                        <div className="cli-guide__cmd-head">
                          <strong>一键配置并启动 AI Agent</strong>
                          <BaseButton type="button" className="cli-guide__copy" onClick={() => void copyCliCommand('foru launch qwen', 'launch')}>
                            {cliCopied === 'launch' ? '已复制' : '复制'}
                          </BaseButton>
                        </div>
                        <code>foru launch &lt;agent&gt;</code>
                        <p>不带 <code>--model</code> 时，会先弹出一个本机模型编号菜单让你选择，再写配置、等服务与模型都加载完成后启动 Agent（类似 Ollama）。脚本里可加 <code>--yes</code> 沿用当前模型；只写配置用 <code>--config-only</code>，列出全部用 <code>foru agents</code>。配置写到各 Agent 真实读取的位置（OpenCode / MiMo / Muse / Goose 用 <code>~/.config/&lt;agent&gt;</code>），已有配置先备份再尽量合并保留。MiMo 启动后可用 <code>mimo models</code> 确认本地模型已出现。</p>
                        <div className="cli-guide__agents">
                          {cliAgents.length > 0 ? cliAgents.map((agent) => (
                            <BaseButton key={agent.key} type="button" className="cli-guide__agent"
                              title={`复制：foru launch ${agent.key}`}
                              onClick={() => void copyCliCommand(`foru launch ${agent.key}`, agent.key)}>
                              <span className="cli-guide__agent-name">{agent.display}</span>
                              <code>foru launch {agent.key}</code>
                              {cliCopied === agent.key ? <span className="cli-guide__agent-copied">已复制</span> : null}
                            </BaseButton>
                          )) : <span className="cli-guide__hint">正在读取 Agent 列表…</span>}
                        </div>
                        <div className="cli-guide__hint">接入方式：Claude Code / Codex / Gemini CLI / Muse Code 通过内置协议网关；其余 8 个直连 OpenAI 兼容接口。所有 Agent 的读写文件、执行命令都依赖本地模型具备原生工具调用能力。</div>
                      </div>
                    </div>
                  </details>
                </div>
              </SettingsSection>

              <SettingsSection title="本地数据" desc="模型文件与会话数据库只保存在这台设备。">
                <Field label="模型目录" hint="下载与扫描的默认位置；修改后需保存并重新扫描">
                  <input className="input mono" aria-label="模型目录" value={settings.modelsDir || modelsDir}
                    placeholder={modelsDir}
                    onChange={(event) => update({ modelsDir: event.target.value.trim() })} />
                </Field>
                <div className="settings-data-actions">
                  <Button variant="outline" onClick={() => void (async () => {
                    const picked = await open({ directory: true, multiple: false, title: '选择模型目录' })
                    if (typeof picked === 'string' && picked) {
                      update({ modelsDir: picked })
                      const saved = await save({ modelsDir: picked })
                      if (!saved) return
                      void ipc.modelsDir().then(setModelsDir).catch(() => undefined)
                      toast('success', '模型目录已切换')
                    }
                  })().catch((error) => toast('error', errorMessage(error)))}><FolderIcon size={14} />选择目录</Button>
                  <Button variant="outline" onClick={() => void (async () => {
                    const saved = await save()
                    if (!saved) return
                    void ipc.modelsDir().then(setModelsDir).catch(() => undefined)
                    await useModelsStore.getState().syncAndRefreshLocal()
                    toast('success', '已保存并重新扫描模型目录')
                  })().catch((error) => toast('error', errorMessage(error)))}>保存并扫描</Button>
                  <Button variant="outline" onClick={() => void ipc.openModelsDir().catch((error) => toast('error', errorMessage(error)))}><FolderIcon size={14} />在 Finder 中打开</Button>
                  <Button variant="ghost" onClick={() => void navigator.clipboard.writeText(settings.modelsDir || modelsDir).then(() => toast('success', '路径已复制')).catch((error) => toast('error', errorMessage(error)))}>复制路径</Button>
                  <Button variant="ghost" onClick={() => void useModelsStore.getState().syncAndRefreshLocal().then((ok) => { if (ok) toast('success', '已重新扫描模型目录') })}><RefreshIcon size={14} />重新扫描</Button>
                </div>
                <div className="settings-inline-note">通过 <code>hf download</code> 下载的 Hugging Face 缓存模型（HF_HOME / ~/.cache/huggingface/hub）会在重新扫描时自动加入模型库，无需复制到此目录。</div>
                <div className="settings-data-row"><span><strong>会话数据库</strong><small>SQLite · WAL 模式</small></span><code>应用数据目录 / local.db</code></div>
              </SettingsSection>

              <SettingsSection
                title="下载策略"
                desc="并发数与限速对所有下载任务生效；未完成的任务会保留在磁盘上，重启后可继续。"
              >
                <Field label="同时下载数" hint="1-8；默认 3。调高会更快塞满带宽，但单个任务进度会更慢">
                  <ClampedNumberInput label="同时下载数" value={settings.downloadConcurrency} min={1} max={8} step={1}
                    onValue={(downloadConcurrency) => update({ downloadConcurrency })} />
                </Field>
                <Field label="下载限速" hint="KB/s，0 表示不限速；所有任务共享这一份带宽预算">
                  <ClampedNumberInput label="下载限速 KB/s" value={settings.downloadRateLimitKbps} min={0} max={1024 * 1024} step={128}
                    onValue={(downloadRateLimitKbps) => update({ downloadRateLimitKbps })} />
                </Field>
                <div className="setting-row">
                  <div className="setting-row__main">
                    <div className="setting-row__label">重启后自动续传</div>
                    <div className="setting-row__desc">启动时自动继续上次未完成的下载；关闭后需在下载中心手动点继续。</div>
                  </div>
                  <Switch
                    label="重启后自动续传"
                    checked={settings.downloadAutoResume}
                    onCheckedChange={(checked) => update({ downloadAutoResume: checked })}
                  />
                </div>
                <div className="settings-inline-note">
                  未完成的分片（.part / .part.segN）留在磁盘上，续传按字节偏移继续；暂停中的任务不会占用下载并发名额。
                </div>
              </SettingsSection>
            </>
          ) : null}
        </div>
      </div>
      <QuickPromptManager open={quickManagerOpen} onOpenChange={setQuickManagerOpen} />
    </PageFrame>
  )
}
