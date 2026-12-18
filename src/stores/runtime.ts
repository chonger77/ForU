import { create } from 'zustand'
import { errorMessage, ipc } from '../lib/ipc'
import type { RuntimeConfig } from '../lib/types'
import { useUiStore } from './ui'

/** 与后端 RuntimeConfig::default() 对齐；界面在后端未就绪时也能正常渲染。 */
export const DEFAULT_RUNTIME_CONFIG: RuntimeConfig = {
  pipIndex: 'auto',
  pipCustom: '',
  githubProxy: '',
  hfPreferMirror: false,
  modelscopeBase: '',
  catalogProxy: '',
  mistralrsVersion: 'v0.9.5',
  mlxVersion: '',
  mlxVlmVersion: '0.8.4',
  onnxVersion: '0.20.0',
  autoCheck: false,
  lastCheckAt: '',
}

interface RuntimeStore {
  config: RuntimeConfig
  loaded: boolean
  load: () => Promise<void>
  save: (patch: Partial<RuntimeConfig>) => Promise<boolean>
  useDomesticPreset: () => Promise<boolean>
  resetNetwork: () => Promise<boolean>
}

export const useRuntimeStore = create<RuntimeStore>((set, get) => ({
  config: DEFAULT_RUNTIME_CONFIG,
  loaded: false,

  load: async () => {
    try {
      const config = await ipc.runtimeConfig()
      set({ config, loaded: true })
    } catch (error) {
      // 后端不可用时保持默认值，避免整个应用启动失败。
      set({ loaded: true })
      useUiStore.getState().toast('error', `读取运行时配置失败: ${errorMessage(error)}`)
    }
  },

  save: async (patch) => {
    const previous = get().config
    const next = { ...previous, ...patch }
    set({ config: next })
    try {
      const saved = await ipc.saveRuntimeConfig(next)
      set({ config: saved })
      return true
    } catch (error) {
      set({ config: previous })
      useUiStore.getState().toast('error', `保存运行时配置失败: ${errorMessage(error)}`)
      return false
    }
  },

  /** 国内网络一键优化：PyPI 走清华、GitHub 走代理兜底、HF 优先镜像。 */
  useDomesticPreset: async () => {
    const saved = await get().save({
      pipIndex: 'tsinghua',
      githubProxy: 'https://gh-proxy.com',
      hfPreferMirror: true,
    })
    if (saved) useUiStore.getState().toast('success', '已切换为国内网络配置')
    return saved
  },

  /** 恢复为国内外都可用的保守默认：官方 PyPI + 清华兜底、GitHub 直连、HF 直连优先。 */
  resetNetwork: async () => {
    const saved = await get().save({
      pipIndex: 'auto',
      pipCustom: '',
      githubProxy: '',
      hfPreferMirror: false,
    })
    if (saved) useUiStore.getState().toast('success', '已恢复默认网络配置')
    return saved
  },
}))
