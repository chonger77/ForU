import { clsx, type ClassValue } from 'clsx'
import type { DownloadRequest, ModelRecord } from './types'

/**
 * 拼接 className。项目样式以语义类（btn / popover / msg--…）为主，
 * 不存在 Tailwind 原子类冲突，因此不需要 tailwind-merge 的运行时配置表；
 * 直接用 clsx 既覆盖全部调用场景，又省下约 110 KB 源码与运行时开销。
 */
export function cn(...inputs: ClassValue[]) {
  return clsx(inputs)
}

/** 单个用户消息的文本上限。主输入框与消息编辑框必须共用，避免绕过限制。 */
export const MAX_MESSAGE_CHARS = 200_000

/** 从完整仓库名还原规范主页；精选/在线下载没有粘贴链接时用它作为可复制地址。 */
export function canonicalRepoUrl(repo: string | null | undefined, source?: string | null): string | null {
  const clean = repo?.trim().replace(/^\/+|\/+$/g, '')
  if (!clean) return null
  return source?.toLowerCase() === 'modelscope'
    ? `https://www.modelscope.cn/models/${clean}`
    : `https://huggingface.co/${clean}`
}

/** 下载任务的可复制来源：原粘贴链接优先，其次规范仓库地址，最后原始直链。 */
export function downloadOriginUrl(req: DownloadRequest): string | null {
  return req.originUrl?.trim()
    || canonicalRepoUrl(req.repo, req.source)
    || req.url?.trim()
    || null
}

/** 本地模型卡片的可复制来源；旧记录没有来源字段时不伪造链接。 */
export function modelOriginUrl(model: ModelRecord): string | null {
  const clean = model.originUrl?.trim()
  if (clean) return clean
  // 无原链接时按模型来源选平台，避免 ModelScope 模型复制出 HF 链接。
  // 扫描模型的 source 可能是 local/download，此时只能按 repo 兜底生成 HF 链接。
  if (model.repo?.trim()) {
    return canonicalRepoUrl(model.repo, model.source)
  }
  return null
}

/**
 * 文件体积格式化：十进制（KB=1000B）+ 与 macOS Finder 完全一致的小数位。
 *
 * 必须与 macOS 一致：Finder 的「大小」列按 1000 进制显示，
 * 例如 8,071,295,264 字节显示为「8.07 GB」。早期这里除的是 1024 却标 GB
 * （GiB 的数值挂 GB 的名字），结果比 Finder 少 7%，用户会以为文件被截断了。
 *
 * 小数位同样照抄 macOS 的 ByteCountFormatter（.file 样式，已在真机核对）：
 * KB 用 0 位、MB 用 1 位、GB/TB 用 2 位，再去掉末尾多余的 0。
 * 于是 8,071,295,264 → 8.07 GB、3,543,441,312 → 3.54 GB、2,400,000,000 → 2.4 GB。
 */
export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || Number.isNaN(bytes)) return '—'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  const decimals = [0, 0, 1, 2, 2]
  let value = bytes
  let unit = 0
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000
    unit += 1
  }
  if (unit === 0) return `${Math.round(value)} ${units[0]}`
  let text = value.toFixed(decimals[unit])
  if (text.includes('.')) text = text.replace(/\.?0+$/, '')
  return `${text} ${units[unit]}`
}

/**
 * 内存容量格式化：二进制（1 GB = 1024³ 字节）。
 *
 * 内存与文件体积的口径必须分开：内存按 1024³ 算，才能和 macOS「关于本机」
 * 的标称容量对上（16 GB 内存机器实际 17179869184 字节 = 16 GiB）；
 * 文件体积按 1000³ 算，才能和 Finder 的「大小」列对上。
 */
export function formatGb(bytes: number | null | undefined): string {
  if (!bytes) return '—'
  return `${(bytes / 1024 / 1024 / 1024).toFixed(1)} GB`
}

export function formatTime(ts: number): string {
  const date = new Date(ts)
  return date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
}

export function timeAgo(ts: number): string {
  const diff = Date.now() - ts
  if (diff < 60_000) return '刚刚'
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`
  if (diff < 7 * 86_400_000) return `${Math.floor(diff / 86_400_000)} 天前`
  return new Date(ts).toLocaleDateString('zh-CN', { month: '2-digit', day: '2-digit' })
}

/** 视觉输入的最大边长。超过后 VLM 每轮要重编码数千视觉 token，首字会慢一个数量级。 */
const IMAGE_MAX_EDGE = 768
/** 历史图片在每轮发送都会重新解码/重绘；按 data URL 缓存结果，避免长会话越聊越慢。 */
const compactImageCache = new Map<string, string>()
const COMPACT_IMAGE_CACHE_MAX = 32

/**
 * 把 data URL 图片压到合理边长再发给模型。
 * 只降采样、不放大；PNG 保留格式（截图文字更清晰），其它格式转 JPEG。
 * 解码失败（如 WebView 不支持的 HEIC）时原样返回，不阻断发送。
 */
export async function compactImageDataUrl(dataUrl: string): Promise<string> {
  if (!dataUrl.startsWith('data:image/')) return dataUrl
  const cached = compactImageCache.get(dataUrl)
  if (cached) return cached
  const result = await compactImageDataUrlUncached(dataUrl)
  compactImageCache.delete(dataUrl)
  compactImageCache.set(dataUrl, result)
  while (compactImageCache.size > COMPACT_IMAGE_CACHE_MAX) {
    const oldest = compactImageCache.keys().next().value
    if (!oldest) break
    compactImageCache.delete(oldest)
  }
  return result
}

async function compactImageDataUrlUncached(dataUrl: string): Promise<string> {
  try {
    const image = new Image()
    image.src = dataUrl
    if (typeof image.decode === 'function') await image.decode()
    else await new Promise<void>((resolve, reject) => {
      image.onload = () => resolve()
      image.onerror = () => reject(new Error('图片解码失败'))
    })
    const width = image.naturalWidth
    const height = image.naturalHeight
    if (!width || !height || Math.max(width, height) <= IMAGE_MAX_EDGE) return dataUrl
    const scale = IMAGE_MAX_EDGE / Math.max(width, height)
    const canvas = document.createElement('canvas')
    canvas.width = Math.max(1, Math.round(width * scale))
    canvas.height = Math.max(1, Math.round(height * scale))
    const context = canvas.getContext('2d')
    if (!context) return dataUrl
    context.imageSmoothingEnabled = true
    context.imageSmoothingQuality = 'high'
    context.drawImage(image, 0, 0, canvas.width, canvas.height)
    const mime = dataUrl.slice(5, dataUrl.indexOf(';'))
    return mime === 'image/png'
      ? canvas.toDataURL('image/png')
      : canvas.toDataURL('image/jpeg', 0.86)
  } catch {
    return dataUrl
  }
}

/** 批量压缩图片 Map（历史图片按消息 id 覆盖）。 */
export async function compactImageMap(
  map: Record<string, string[]> | undefined,
): Promise<Record<string, string[]> | undefined> {
  if (!map || Object.keys(map).length === 0) return undefined
  const entries = await Promise.all(
    Object.entries(map).map(async ([id, urls]) => [id, await Promise.all(urls.map(compactImageDataUrl))] as const),
  )
  return Object.fromEntries(entries)
}

/** GGUF 分片后缀是物理存储细节，任何面向人的名称里都不该出现。 */
function stripShardSuffix(value: string): string {
  return value.replace(/-\d{1,5}-of-\d{1,5}$/i, '')
}

/**
 * 去掉路径/来源前缀，得到适合窄栏展示的模型名。
 *
 * 分片后缀（`-00001-of-00002`）在所有展示位置都要剥掉：聊天消息头部、
 * 顶栏、加载进度条都直接调用本函数，只靠模型卡片用的 baseModelName
 * 兜不住这些入口。
 */
export function shortModelName(name: string | null | undefined): string {
  if (!name) return '未选择模型'
  const cleaned = name
    .replace(/\.gguf$/i, '')
    // 仅剥离已知的「来源标记」前缀；不要误伤 Ollama 的 namespace:tag（如 gemma4:e4b-mlx），
    // 冒号前的命名空间属于模型全名的一部分，必须完整保留。
    .replace(/^(ollama|lmstudio|local):/, '')
    .trim()
  // 本地模型库按「目录/同名文件.gguf」存放时（ForU 自动导入的常见形态），
  // 去掉 .gguf 后目录名与文件名完全相同，展示两份只会横向挤占顶栏：
  // local:MiniCPM5-2B-Q4_K_M/MiniCPM5-2B-Q4_K_M.gguf → MiniCPM5-2B-Q4_K_M
  const slash = cleaned.lastIndexOf('/')
  if (slash > 0) {
    const dir = cleaned.slice(0, slash)
    const file = stripShardSuffix(cleaned.slice(slash + 1))
    if (dir === file) return file
  }
  return stripShardSuffix(cleaned)
}

/**
 * 聊天消息等场景的最终展示名：在 shortModelName 基础上，再把文件名末尾的
 * 量化标记也去掉（量化有独立徽标/性能栏，重复一遍只会挤占横向空间）。
 */
export function displayModelName(name: string | null | undefined): string {
  const short = shortModelName(name)
  const quant = quantLabel(short)
  return quant ? baseModelName(short, quant) : short
}

/**
 * 去掉名称末尾与 quant 完全一致的量化标记，得到「基础模型名」。
 *
 * 量化已经作为独立事实展示（列表徽标 / 胶囊 meta），名称里再带一遍只会挤占
 * 本就不多的横向空间：`Spark-X2.6-4B-Q4_K_M` → `Spark-X2.6-4B`。
 * 只有后缀与 quant 完全一致才剥离，避免误伤 `Qwen2.5-7B` 这类正常名字。
 */
export function baseModelName(name: string, quant?: string | null): string {
  // GGUF 分片后缀（-00001-of-00002）是物理存储细节，量化也已由独立徽标展示，
  // 两者都不该挤占标题：`Xxx-35B-IQ2_XXS-00001-of-00002.gguf` → `Xxx-35B`。
  const clean = shortModelName(name).replace(/-\d{1,5}-of-\d{1,5}$/i, '')
  const token = quant?.trim()
  if (!token) return clean
  const escaped = token.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  return clean.replace(new RegExp(`[-_.\\s]${escaped}$`, 'i'), '').trim() || clean
}

/**
 * 模型在 UI 里的展示名：优先取本地路径的文件/目录名（同一仓库不同量化也能区分），
 * 再去掉与记录 quant 一致的量化后缀。
 *
 * HF 缓存快照目录名是 40 位 commit sha，不能当名字用，此时回退到 record.name。
 */
export function modelDisplayName(model: Pick<ModelRecord, 'name' | 'path' | 'quant'>): string {
  const base = model.path ? basenameOf(model.path) : ''
  const usable = base && !/^[0-9a-f]{40}$/i.test(base) ? base : model.name
  return baseModelName(usable, model.quant)
}

/** 模型来源（org/repo）；本地导入或手工放置的模型没有来源，返回 null。 */
export function modelSourceName(model: Pick<ModelRecord, 'repo'>): string | null {
  const repo = model.repo?.trim()
  return repo ? repo : null
}

/**
 * 从 GGUF 文件名提取量化标签（如 Q4_K_M / IQ2_XXS / BF16 / F16）。
 * 用于模型库解析结果里区分同一模型的多个量化版本：这些文件名往往前缀完全相同，
 * 只有末尾量化不同，把量化单独提为主标识能一眼分辨。找不到时返回 null。
 */
export function quantLabel(fileName: string): string | null {
  // 顺序很重要：更长的模式排在前面，避免 Q4_K_M 被截成 Q4。
  const pattern = /IQ\d+_[A-Z0-9]+|Q\d+_K_[A-Z]|Q\d+_K|Q\d+_[01]|Q\d+|BF16|FP16|FP32|F16|F32/gi
  const matches = fileName.match(pattern)
  if (!matches?.length) return null
  // 量化通常在文件名末尾，取最后一个命中（分片名 -00001-of-00002 也不会干扰）。
  return matches[matches.length - 1].toUpperCase()
}

/** 取路径最后一段文件名；解析结果里的 file 可能带仓库子目录前缀。 */
export function basenameOf(fileName: string): string {
  return fileName.split('/').pop() ?? fileName
}

/** 会话列表预览文本：去掉 markdown 记号、压平空白、限长，避免长消息撑爆侧栏。 */
export function previewText(text: string | null | undefined): string {
  if (!text?.trim()) return '暂无消息'
  const clean = text
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/[#*`>[\]()]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  if (!clean) return '暂无消息'
  const max = 60
  return clean.length > max ? `${clean.slice(0, max)}…` : clean
}

/** 根据首条用户消息生成简洁会话标题（本地规则，无需调用模型）。 */
export function deriveTitle(text: string): string {
  const clean = text
    .replace(/\u200B/g, '')
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/[#*`>[\]()]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  if (!clean) return '图片对话'
  const sentence = clean.split(/[。！？!?;\n]/)[0]?.trim() || clean
  const max = 22
  return sentence.length > max ? `${sentence.slice(0, max)}…` : sentence
}

export function formatCompact(value: number): string {
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(1)}M`
  if (value >= 1_000) return `${(value / 1_000).toFixed(1)}k`
  return String(value)
}

export function speedText(bps: number): string {
  return `${formatBytes(bps)}/s`
}

export function etaText(seconds: number | null): string {
  if (seconds === null || seconds === undefined) return '—'
  if (seconds < 60) return `${seconds} 秒`
  const minutes = Math.floor(seconds / 60)
  return `${minutes} 分 ${seconds % 60} 秒`
}
