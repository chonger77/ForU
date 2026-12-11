import { create } from 'zustand'
import { ipc } from '../lib/ipc'
import type { LibraryItem } from '../lib/types'
import { useChatStore } from './chat'

/**
 * 资料库：跨会话复用的文档副本。
 *
 * 与会话附件的区别在于「谁拥有这份文件」：
 * - 会话附件指向用户硬盘上的原路径，会话删除就没了；
 * - 资料库条目是应用自己存的一份副本（~/.foru/library），原文件删了也不影响，
 *   只在「引用」到某个会话时，才把副本索引成那个会话的附件。
 *
 * 所以「+」菜单里的资料库不是空壳入口：导入一次，之后每个会话都能引用。
 */
interface LibraryState {
  items: LibraryItem[]
  loaded: boolean
  loading: boolean
  /** 读取资料库列表；已加载过则默认走缓存，force 时强制回源。 */
  load: (force?: boolean) => Promise<void>
  /** 导入本地文件 / 文件夹到资料库，返回新增条目数。 */
  importPaths: (paths: string[]) => Promise<number>
  /** 从资料库移除条目（同时删除应用数据目录里的副本）。 */
  remove: (itemId: string) => Promise<void>
  /** 引用条目到当前会话：索引成会话附件并自动加入待发送上下文。 */
  attachToSession: (itemId: string) => Promise<void>
}

export const useLibraryStore = create<LibraryState>((set, get) => ({
  items: [],
  loaded: false,
  loading: false,

  load: async (force = false) => {
    if (get().loading) return
    if (get().loaded && !force) return
    set({ loading: true })
    try {
      const items = await ipc.libraryList()
      set({ items, loaded: true })
    } catch {
      // 读不到就保持空列表：菜单照常可用，用户导入时会再拉一次。
      set({ items: [] })
    } finally {
      set({ loading: false })
    }
  },

  importPaths: async (paths) => {
    const added = await ipc.libraryImport(paths)
    await get().load(true)
    return added.length
  },

  remove: async (itemId) => {
    await ipc.libraryRemove(itemId)
    await get().load(true)
  },

  attachToSession: async (itemId) => {
    const sessionId = useChatStore.getState().currentId
    if (!sessionId) throw new Error('当前没有可用会话')
    const record = await ipc.libraryUse(sessionId, itemId)
    await useChatStore.getState().refreshAttachments()
    // 引用即暂存：用户点「引用」的意图就是「这一轮要用它」。
    useChatStore.setState((state) => ({
      stagedAttachmentIds: [...new Set([...state.stagedAttachmentIds, record.id])],
    }))
  },
}))
