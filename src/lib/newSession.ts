import { useChatStore } from '../stores/chat'
import { useUiStore } from '../stores/ui'

/**
 * UI 层新建会话入口：一律直接建「普通对话」，绝不弹系统目录框。
 *
 * 归组口径：
 * - 侧栏主「新对话」→ 不传 groupName，显式清空待归组标签，归入「普通对话」；
 * - 分组行右侧「+」→ 传 groupName，写入待归组标签，发送首条消息后归入该分组。
 *
 * 关键：必须在 createSession() 之后设置 pendingFolderTag——createSession 新建时
 * 会把该字段重置为 null，之前在调用前设置会被静默清掉，导致分组「+」失效。
 */
export async function createNewSession(options?: { groupName?: string }): Promise<string | null> {
  const id = await useChatStore.getState().createSession({
    pendingFolderTag: options?.groupName ?? null,
  })
  if (!id) return null
  useUiStore.getState().focusComposer()
  return id
}
