import { create } from 'zustand'
import { errorMessage, ipc } from '../lib/ipc'
import { resolveGithubPrefix } from '../lib/githubUrl'
import type { MirrorCatalog, MirrorConfig } from '../lib/types'
import { useUiStore } from './ui'

interface GithubAccelState {
  /** 应用内 GitHub 链接是否自动加速。 */
  enabled: boolean
  /** 当前生效的网关前缀。 */
  prefix: string
  load: () => Promise<void>
  /** 与「网络与换源」页共享同一份配置，避免重复读取 IPC。 */
  sync: (config: MirrorConfig, catalog: MirrorCatalog | null) => void
}

const DEFAULT_PREFIX = 'https://gh-proxy.com'

export const useGithubAccelStore = create<GithubAccelState>((set) => ({
  enabled: true,
  prefix: DEFAULT_PREFIX,
  load: async () => {
    try {
      const [config, catalog] = await Promise.all([ipc.mirrorConfig(), ipc.mirrorCatalog()])
      set({
        enabled: config.autoAccelerateLinks !== false,
        prefix: resolveGithubPrefix(config, catalog),
      })
    } catch (error) {
      useUiStore.getState().toast('error', `读取 GitHub 加速配置失败：${errorMessage(error)}`)
    }
  },
  sync: (config, catalog) => set({
    enabled: config.autoAccelerateLinks !== false,
    prefix: resolveGithubPrefix(config, catalog),
  }),
}))
