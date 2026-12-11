/** 文件类别：决定卡片图标、配色与预览方式。 */

export type FileKind = 'image' | 'pdf' | 'md' | 'text' | 'code' | 'data' | 'file'

const IMAGE_EXT = /\.(png|jpe?g|gif|webp|bmp|heic|heif)$/i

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
