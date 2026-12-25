/** 文件类别：决定卡片图标、配色与预览方式。 */

export type FileKind = 'image' | 'pdf' | 'md' | 'text' | 'code' | 'data' | 'file'

const IMAGE_EXT = /\.(png|jpe?g|gif|webp|bmp|heic|heif)$/i

/** 单张待发送图片的体积上限（与 chat store 的 MAX_PENDING_IMAGE_BYTES 保持一致）。 */
export const MAX_IMAGE_BYTES = 20 * 1024 * 1024

/** 全站统一的图片扩展名判断，拖放 / 文件选择 / 图片选择共用同一口径。 */
export function isImageFileName(name: string): boolean {
  return IMAGE_EXT.test(`.${(name.split('.').pop() ?? '').toLowerCase()}`)
}

/** 由 dataUrl 估算原图字节数，用于在只有路径没有 size 的拖放路径做体积校验。 */
export function dataUrlBytes(dataUrl: string): number {
  const comma = dataUrl.indexOf(',')
  return Math.floor((comma >= 0 ? dataUrl.length - comma - 1 : dataUrl.length) * 3 / 4)
}

/** 依扩展名判断文件类别。 */
export function fileKind(name: string): FileKind {
  const ext = (name.split('.').pop() ?? '').toLowerCase()
  if (IMAGE_EXT.test(`.${ext}`)) return 'image'
  if (ext === 'pdf') return 'pdf'
  if (ext === 'md' || ext === 'markdown') return 'md'
  if (ext === 'txt' || ext === 'log') return 'text'
  if (ext === 'json' || ext === 'csv' || ext === 'toml' || ext === 'yaml' || ext === 'yml') return 'data'
  if (['ts', 'tsx', 'js', 'jsx', 'py', 'rs', 'go', 'java', 'c', 'h', 'cpp', 'css', 'html', 'sh'].includes(ext)) return 'code'
  return 'file'
}

/** 卡片上的类型标签：PDF / MD / TXT … */
export function kindLabel(kind: FileKind): string {
  switch (kind) {
    case 'image': return 'IMG'
    case 'pdf': return 'PDF'
    case 'md': return 'MD'
    case 'text': return 'TXT'
    case 'data': return 'DATA'
    case 'code': return 'CODE'
    default: return 'FILE'
  }
}

/** 该类别能否在应用内直接展开内容。 */
export function isPreviewable(kind: FileKind): boolean {
  return kind === 'image' || kind === 'md' || kind === 'text' || kind === 'code' || kind === 'data'
}
