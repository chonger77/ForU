import { create } from 'zustand'
import { errorCode, errorMessage, friendlyErrorMessage, ipc } from '../lib/ipc'
import type { AppSettings, QuickPrompt } from '../lib/types'
import { useUiStore } from './ui'

/** 保存序号 + 串行链：在途保存返回时，期间的新编辑不能被旧快照覆盖。 */
let settingsSaveSeq = 0
let settingsSaveChain: Promise<unknown> = Promise.resolve()

export const DEFAULT_QUICK_PROMPTS: QuickPrompt[] = [
  { id: 'code-review', label: '代码审查', prompt: '请审查下面这段代码，指出潜在的 bug、性能问题和改进建议，并给出修改后的版本：\n\n' },
  { id: 'doc-summary', label: '文档总结', prompt: '请总结我添加的文档，用要点列出核心结论、关键数据和待办事项。' },
  { id: 'task-planning', label: '任务规划', prompt: '把下面的需求拆解成可执行的开发步骤，标注每步的产出、依赖和风险：\n\n' },
  { id: 'translate-polish', label: '翻译润色', prompt: '请把下面的内容翻译成自然流畅的中文，保持原意和语气：\n\n' },
  { id: 'explain-concept', label: '解释概念', prompt: '用一个生活化的类比解释下面的概念，然后给出精确定义和适用边界：\n\n' },
]

/**
 * 默认系统提示词：与后端 constants.rs 的 DEFAULT_SYSTEM_PROMPT 保持一致。
 * 该值是「界面可见、用户可改」的真实默认值，用户打开设置即可看到并修改。
 */
export const DEFAULT_SYSTEM_PROMPT =
  '你是一个运行在用户本机的私人 AI 助手。默认使用简体中文（用户要求其它语言时除外）。\n' +
  '回答应完整、充分：对知识性问题要展开讲解，给出定义、成因、要点与示例等必要细节，并用清晰的结构（分点、小标题，必要时用表格）呈现；只在用户明确要求简短时才精简。'

const defaults: AppSettings = {
  // 默认原生模式：不注入 system prompt、不覆盖采样参数、不改思考、不发工具，
  // 行为与终端 `ollama run` 一致。下面的参数值仅在切到 custom 模式时才生效。
  behaviorMode: 'native',
  temperature: 0.7,
  topP: 0.95,
  maxTokens: 4096,
  numCtx: 0,
  systemPrompt: DEFAULT_SYSTEM_PROMPT,
  reasoningEffort: 'auto',
  launchAtLogin: false,
  autoRecommend: true,
  ragEnabled: true,
  embeddingModel: 'nomic-embed-text',
  activeModelId: null,
  idleTimeoutMinutes: 0,
  catalogSource: 'both',
  quickPrompts: DEFAULT_QUICK_PROMPTS,
  modelsDir: '',
  thinkingEnabled: true,
  turboMode: false,
  llamaLoadMode: 'auto',
  llamaLazyMode: 'auto',
  llamaGpuLayers: 99,
  llamaTensorOverrides: '',
  llamaNCpuMoe: 0,
  llamaExtraArgs: '',
  searchEnabled: false,
  searchProvider: 'bing',
  searchResultCount: 5,
  contextMessages: 20,
  agentMaxRounds: 10,
  agentMaxReadKb: 256,
  agentShellTimeoutSecs: 60,
  agentMaxIndexFiles: 400,
  agentApprovalTimeoutSecs: 300,
  agentExcludedDirs: '',
  agentTestCommand: '',
  agentAutoDiagnose: true,
  agentAutoCheckpoint: true,
  agentBuiltinTools: true,
  agentDiagnoseCommand: '',
  agentSubagentProvider: '',
  agentSubagentModel: '',
  downloadConcurrency: 3,
  downloadRateLimitKbps: 0,
  downloadAutoResume: true,
  apiEnabled: false,
  apiPort: 13300,
  apiKey: '',
  closeAction: 'hide',
  topK: 0,
  minP: null,
  presencePenalty: null,
  frequencyPenalty: null,
  repeatPenalty: null,
  seed: 0,
  stop: [],
  extraBodyJson: '',
}

interface SettingsState {
  settings: AppSettings
  loading: boolean
  /** 有未落库的修改；设置页卸载时据此自动保存，避免用户改完切走丢改动。 */
  dirty: boolean
  /**
   * 上一次保存因用户拒绝钥匙串授权（permission_denied）失败。
   * 置位后禁止卸载自动保存等非主动保存路径重试，直到用户再次主动点击保存。
   */
  credentialBlocked: boolean
  load: () => Promise<void>
  update: (patch: Partial<AppSettings>) => void
  save: (next?: Partial<AppSettings>, options?: { userInitiated?: boolean }) => Promise<boolean>
}

export const useSettingsStore = create<SettingsState>((set, get) => ({
  settings: defaults,
  loading: false,
  dirty: false,
  credentialBlocked: false,
  load: async () => {
    set({ loading: true })
    try {
      const settings = await ipc.settings()
      // 只兜底新增字段（旧配置可能缺失）。systemPrompt 完全信任后端值：
      // 后端已完成一次性迁移，且用户主动清空时必须保持为空，否则清空保存会失效。
      set({
        settings: {
          ...settings,
          reasoningEffort: settings.reasoningEffort || 'auto',
          idleTimeoutMinutes: settings.idleTimeoutMinutes ?? 0,
          quickPrompts: settings.quickPrompts ?? DEFAULT_QUICK_PROMPTS,
          modelsDir: settings.modelsDir ?? '',
          thinkingEnabled: settings.thinkingEnabled ?? true,
          turboMode: settings.turboMode ?? false,
          llamaLoadMode: settings.llamaLoadMode ?? 'auto',
          llamaLazyMode: settings.llamaLazyMode ?? 'auto',
          // 旧版输入框残留的 0 会下发 --n-gpu-layers 0（纯 CPU），把正常模型
          // 从 50-60 tok/s 压到个位数；全局层面一律按「未设置」归一到 99。
          llamaGpuLayers: settings.llamaGpuLayers > 0 ? settings.llamaGpuLayers : 99,
          llamaTensorOverrides: settings.llamaTensorOverrides ?? '',
          llamaNCpuMoe: settings.llamaNCpuMoe ?? 0,
          llamaExtraArgs: settings.llamaExtraArgs ?? '',
          searchEnabled: settings.searchEnabled ?? false,
          searchProvider: settings.searchProvider ?? 'bing',
          searchResultCount: settings.searchResultCount ?? 5,
          contextMessages: settings.contextMessages ?? 20,
          agentMaxRounds: settings.agentMaxRounds ?? 10,
          agentMaxReadKb: settings.agentMaxReadKb ?? 256,
          agentShellTimeoutSecs: settings.agentShellTimeoutSecs ?? 60,
          agentMaxIndexFiles: settings.agentMaxIndexFiles ?? 400,
          agentExcludedDirs: settings.agentExcludedDirs ?? '',
          agentTestCommand: settings.agentTestCommand ?? '',
          agentAutoDiagnose: settings.agentAutoDiagnose ?? true,
          agentAutoCheckpoint: settings.agentAutoCheckpoint ?? true,
          agentBuiltinTools: settings.agentBuiltinTools ?? true,
          agentDiagnoseCommand: settings.agentDiagnoseCommand ?? '',
          agentSubagentProvider: settings.agentSubagentProvider ?? '',
          agentSubagentModel: settings.agentSubagentModel ?? '',
          downloadConcurrency: settings.downloadConcurrency ?? 3,
          downloadRateLimitKbps: settings.downloadRateLimitKbps ?? 0,
          downloadAutoResume: settings.downloadAutoResume ?? true,
          apiEnabled: settings.apiEnabled ?? false,
          apiPort: settings.apiPort ?? 13300,
          apiKey: settings.apiKey ?? '',
          closeAction: settings.closeAction ?? 'hide',
          topK: settings.topK ?? 0,
          minP: settings.minP ?? null,
          presencePenalty: settings.presencePenalty ?? null,
          frequencyPenalty: settings.frequencyPenalty ?? null,
          repeatPenalty: settings.repeatPenalty ?? null,
          seed: settings.seed ?? 0,
          stop: settings.stop ?? [],
          extraBodyJson: settings.extraBodyJson ?? '',
        },
        dirty: false,
      })
    } catch (error) {
      useUiStore.getState().toast('error', `读取设置失败：${errorMessage(error)}`)
    } finally {
      set({ loading: false })
    }
  },
  update: (patch) => set((state) => ({ settings: { ...state.settings, ...patch }, dirty: true })),
  save: (next, options) => {
    // 用户拒绝授权后不允许自动保存/后台保存路径自动重试（例如离开设置页时的卸载保存）。
    // 只有用户再次主动点击保存（userInitiated）才清除封锁并重新请求授权。
    if (!options?.userInitiated && get().credentialBlocked) {
      return Promise.resolve(false)
    }
    if (options?.userInitiated) {
      set({ credentialBlocked: false })
    }
    const settings = { ...get().settings, ...next }
    const seq = ++settingsSaveSeq
    set({ settings })
    const task = settingsSaveChain.then(async () => {
      try {
        const saved = await ipc.saveSettings(settings)
        const current = get()
        // 保存期间用户又改了字段（update 会产生新对象）：保留本地较新值，
        // 维持 dirty 让后续自动保存真正写入；否则才用后端返回值清 dirty。
        if (seq !== settingsSaveSeq || current.settings !== settings) {
          return true
        }
        set({ settings: saved, dirty: false, credentialBlocked: false })
        return true
      } catch (error) {
        if (seq === settingsSaveSeq) {
          const code = errorCode(error)
          const blocked = code === 'permission_denied' || code === 'backend_unavailable'
          set({ dirty: true, credentialBlocked: blocked || get().credentialBlocked })
          // P3.1-D：凭据类错误（尤其 permission_denied）给出准确提示，
          // 不再把「用户拒绝钥匙串授权」误报为普通「保存设置失败」。
          useUiStore.getState().toast('error', friendlyErrorMessage(error, '保存设置失败：'))
        }
        return false
      }
    })
    settingsSaveChain = task.catch(() => undefined)
    return task
  },
}))
