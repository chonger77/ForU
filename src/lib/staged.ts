import type { PendingImage } from './types'

/** 未发送的暂存状态：待发送图片 / 已勾选附件 / 文件夹标签。 */
export interface StagedState {
  pendingImages: PendingImage[]
  stagedAttachmentIds: string[]
  pendingFolderTag: string | null
}

export function stagedHasContent(state: StagedState): boolean {
  return state.pendingImages.length > 0
    || state.stagedAttachmentIds.length > 0
    || !!state.pendingFolderTag
}

/** 解析后端 KV 保存的暂存 JSON；损坏或结构不符时返回 null，不阻塞会话加载。 */
export function parsePersistedStaged(raw: string | null | undefined): StagedState | null {
  if (!raw) return null
  try {
    const parsed = JSON.parse(raw) as Partial<StagedState>
    if (!Array.isArray(parsed.pendingImages) || !Array.isArray(parsed.stagedAttachmentIds)) {
      return null
    }
    const pendingImages = parsed.pendingImages.filter(
      (img): img is PendingImage =>
        typeof img === 'object' && img !== null
        && typeof (img as PendingImage).id === 'string'
        && typeof (img as PendingImage).name === 'string'
        && typeof (img as PendingImage).dataUrl === 'string',
    )
    return {
      pendingImages,
      stagedAttachmentIds: parsed.stagedAttachmentIds.filter((id): id is string => typeof id === 'string'),
      pendingFolderTag: typeof parsed.pendingFolderTag === 'string' ? parsed.pendingFolderTag : null,
    }
  } catch {
    return null
  }
}
