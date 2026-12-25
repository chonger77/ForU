import { memo, useEffect, useRef, useState } from 'react'
import { useShallow } from 'zustand/react/shallow'
import { open } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc } from '../../lib/ipc'
import type { AttachmentRecord, MessageRecord, ToolCallEntry } from '../../lib/types'
import { displayModelName, formatBytes, formatTime, MAX_MESSAGE_CHARS } from '../../lib/utils'
import { fileKind, kindLabel } from '../../lib/fileKind'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { pushEscHandler, useUiStore } from '../../stores/ui'
import {
  BranchIcon,
  CheckIcon,
  CopyIcon,
  FileTextIcon,
  ImageIcon,
  PaperclipIcon,
  PencilIcon,
  RefreshIcon,
  SendIcon,
  TrashIcon,
  UserIcon,
  XIcon,
} from '../ui/icons'
import { ImageLightbox, type LightboxImage } from './ImageLightbox'
import { AttachmentPreview, type PreviewTarget } from './AttachmentPreview'
import { Markdown } from './Markdown'
import { THINKING_LABELS } from '../../lib/thinking'
import { ThinkingBlock } from './ThinkingBlock'
import { parseToolMeta } from '../../lib/agentTools'
import { AgentActivity } from './AgentActivity'
import { BaseButton } from "../ui/BaseButton"

const NO_TOOL_CALLS: ToolCallEntry[] = []
/** 消息被删除但父列表 id 尚未刷新的过渡帧使用的稳定占位，避免 undefined 访问。 */
const EMPTY_MESSAGE: MessageRecord = {
  id: '',
  sessionId: '',
  role: 'assistant',
  content: '',
  tokenCount: null,
  createdAt: 0,
  toolCallsJson: null,
  thinking: null,
}

/** 纯图片消息的占位正文：界面上不显示它，只显示图片卡片。 */
const IMAGE_ONLY_TEXT = '（图片）'

/** 编辑态里可增删的图片。 */
type EditImage = { id: string; name: string; dataUrl: string }

/** 从剪贴板事件里取出图片文件（files 与 items 两条路径都尝试）。 */
function imagesFromClipboard(event: React.ClipboardEvent): File[] {
  const out: File[] = []
  const data = event.clipboardData
  if (!data) return out
  for (const file of Array.from(data.files ?? [])) {
    if (file.type.startsWith('image/')) out.push(file)
  }
  if (out.length === 0) {
    for (const item of Array.from(data.items ?? [])) {
      if (item.kind === 'file' && item.type.startsWith('image/')) {
        const file = item.getAsFile()
        if (file) out.push(file)
      }
    }
  }
  return out
}

/** 把本地 File 读成 data URL。 */
function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result))
    reader.onerror = () => reject(reader.error ?? new Error('读取文件失败'))
    reader.readAsDataURL(file)
  })
}

/**
 * 首 token 到达前的等待计时：独立订阅 streamStartedAt，每秒只重渲染自己，
 * 不污染父组件 memo。首字到达后气泡切到正文分支，组件自然卸载。
 */
function WaitElapsed({ waitingLabel }: { waitingLabel?: string }) {
  const startedAt = useChatStore((s) => s.streamStartedAt)
  // 后端 Waiting 事件上报的阶段文案（模型加载中 / 已就绪生成中）：
  // 只在本组件订阅，阶段变化不会触发整个气泡重渲染。
  const waitStage = useChatStore((s) => s.waitStage)
  const waitMessage = useChatStore((s) => s.waitMessage)
  const [seconds, setSeconds] = useState(0)
  useEffect(() => {
    if (startedAt === null) return
    const tick = () => setSeconds(Math.max(0, Math.round((Date.now() - startedAt) / 1000)))
    tick()
    const timer = window.setInterval(tick, 500)
    return () => window.clearInterval(timer)
  }, [startedAt])
  const stageText = waitStage === 'loading'
    ? (waitMessage || '模型加载中…')
    : waitMessage || waitingLabel
  // 复用 LoadingProgress 的分段轨道：后端没报阶段时给确定性扫光，不造假进度。
  const knownStage = waitStage === 'loading' ? 1 : waitStage === 'waiting' ? 2 : -1
  if (startedAt === null || (seconds < 1 && !stageText)) return null
  return (
    <span className="stream-waiting__elapsed">
      <span className="loading-progress__track" aria-label="等待阶段">
        {knownStage >= 0
          ? Array.from({ length: 3 }, (_, i) => (
              <span
                key={i}
                className={`loading-progress__seg${i < knownStage ? ' loading-progress__seg--done' : ''}${i === knownStage ? ' loading-progress__seg--current' : ''}`}
              />
            ))
          : <span className="loading-progress__sweep" />}
      </span>
      {stageText ? <span className="stream-waiting__stage">{stageText}</span> : null}
      {seconds >= 1 ? `已等待 ${seconds} 秒${seconds >= 15 ? '（首次生成或深度思考可能较慢）' : ''}` : ''}
    </span>
  )
}

/** 有界解析缓存：避免流式 token 触发重渲染时反复 JSON.parse 历史工具调用与图片。 */
const PARSE_CACHE_LIMIT = 200
const storedCallsCache = new Map<string, ToolCallEntry[]>()
const storedImagesCache = new Map<string, LightboxImage[]>()

function cacheSet<T>(cache: Map<string, T>, key: string, value: T) {
  cache.delete(key)
  cache.set(key, value)
  while (cache.size > PARSE_CACHE_LIMIT) {
    const oldest = cache.keys().next().value
    if (oldest === undefined) break
    cache.delete(oldest)
  }
}

function parseStoredCalls(json: string | null): ToolCallEntry[] {
  if (!json) return []
  const cached = storedCallsCache.get(json)
  if (cached) return cached
  try {
    const parsed: unknown = JSON.parse(json)
    if (!Array.isArray(parsed)) return []
    const calls = parsed.map((raw, index) => {
      const item = raw as Record<string, unknown>
      // 兼容修复前入库的原始工具调用：字段名是 function.arguments（字符串），
      // 没有 name/result。旧的搜索结果当时未落库，只能提示重新提问。
      const fn = item.function as Record<string, unknown> | undefined
      const name = typeof item.name === 'string'
        ? item.name
        : typeof fn?.name === 'string' ? fn.name : 'tool'
      let args = item.arguments
      if (args === undefined && typeof fn?.arguments === 'string') {
        try {
          args = JSON.parse(fn.arguments)
        } catch {
          args = fn.arguments
        }
      }
      return {
        id: String(item.id ?? `stored-${index}`),
        name,
        arguments: args,
        result: item.result,
        // 新落库记录带 meta；旧记录没有该字段，保留 undefined 走降级展示。
        meta: parseToolMeta(item.meta),
        durationMs: typeof item.durationMs === 'number' ? item.durationMs : undefined,
      }
    })
    cacheSet(storedCallsCache, json, calls)
    return calls
  } catch {
    return []
  }
}

/** 解析消息里随附的附件 id 列表；旧消息/非法 JSON 一律当作没有附件。 */
function parseAttachmentIds(json: string | null | undefined): string[] {
  if (!json) return []
  try {
    const parsed: unknown = JSON.parse(json)
    return Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === 'string') : []
  } catch {
    return []
  }
}

/**
 * 图片缩略图缓存：同一路径只读一次，滚动/重渲染不重复走 IPC。
 *
 * 必须有上界：ipc.imageDataUrl 返回的是原图的完整 base64（一张 8MB 的截图
 * 约等于 10.7MB 字符串）。无界缓存会把用户看过的每一张图都留在内存里直到
 * 进程结束——翻几十条带图消息就能吃掉几百 MB。这里按字符数做 LRU 淘汰。
 */
const thumbCache = new Map<string, string>()
/** 缩略图缓存字符数上限（约 24MB base64）。 */
const THUMB_CACHE_MAX_CHARS = 24 * 1024 * 1024
/** 当前缓存占用的字符数。 */
let thumbCacheChars = 0

/** 写入缓存并按预算淘汰最旧的条目。 */
function cacheThumb(path: string, url: string): void {
  const previous = thumbCache.get(path)
  if (previous !== undefined) {
    thumbCacheChars -= previous.length
    thumbCache.delete(path)
  }
  thumbCache.set(path, url)
  thumbCacheChars += url.length
  // Map 保持插入序：第一个键就是最久未使用的。
  while (thumbCacheChars > THUMB_CACHE_MAX_CHARS) {
    const oldest = thumbCache.keys().next()
    if (oldest.done) break
    const value = thumbCache.get(oldest.value)
    thumbCache.delete(oldest.value)
    thumbCacheChars -= value?.length ?? 0
  }
}

/** 读取本地图片缩略图；非图片或读取失败返回 null。 */
function useThumb(path: string | undefined, enabled: boolean): string | null {
  const [src, setSrc] = useState<string | null>(null)
  useEffect(() => {
    if (!enabled || !path) return
    let alive = true
    void (async () => {
      const cached = thumbCache.get(path)
      if (cached !== undefined) {
        // 命中时刷新顺序（LRU）：先删后插，Map 的迭代序即最近使用序。
        thumbCache.delete(path)
        thumbCache.set(path, cached)
        if (alive) setSrc(cached)
        return
      }
      const url = await ipc.imageDataUrl(path).catch(() => '')
      if (!url) return
      cacheThumb(path, url)
      if (alive) setSrc(url)
    })()
    return () => { alive = false }
  }, [path, enabled])
  return src
}

/** 消息里的一张文件附件卡片：图片给缩略图，其余给类型图标；点开预览。 */
function MessageFileChip({ file, onOpen }: { file: AttachmentRecord; onOpen: () => void }) {
  const kind = fileKind(file.name)
  const thumb = useThumb(file.path, kind === 'image')
  return (
    <BaseButton
      type="button"
      className="msg-file-chip"
      title={`查看 ${file.name}`}
      onClick={onOpen}
    >
      <span className={`msg-file-chip__thumb msg-file-chip__thumb--${kind}`}>
        {thumb ? <img src={thumb} alt="" /> : kind === 'image' ? <ImageIcon size={14} /> : <FileTextIcon size={14} />}
      </span>
      <span className="msg-file-chip__body">
        <span className="msg-file-chip__name">{file.name}</span>
        <span className="msg-file-chip__meta">
          {kindLabel(kind)}{file.sizeBytes > 0 ? ` · ${formatBytes(file.sizeBytes)}` : ''}
        </span>
      </span>
    </BaseButton>
  )
}

/** 复制到剪贴板的 HTML 必须转义，避免消息正文里的标签被当成结构。 */
function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
}

export const MessageBubble = memo(function MessageBubble({
  messageId,
  waitingLabel,
  onRegenerate,
  onSkipThinking,
  onEdit,
  onResend,
  onFork,
  onDelete,
}: {
  messageId: string
  waitingLabel?: string
  onRegenerate?: (messageId: string) => void
  /** 思考中跳过本轮思考，关闭思考后重发。 */
  onSkipThinking?: (messageId: string) => void
  /** 返回是否成功：失败时保留编辑态与用户改动。 */
  onEdit?: (messageId: string, newContent: string, images?: string[], attachmentIds?: string[]) => Promise<boolean>
  onResend?: (messageId: string) => void
  onFork?: (messageId: string) => void
  onDelete?: (messageId: string) => void
}) {
  // 流订阅下沉：每条气泡只按 id 订阅自己的消息与流状态。父列表只传 id，
  // 因此每批 token 提交只重渲染「正在流式那一条」，其余气泡的 selector
  // 返回同一引用，zustand 直接跳过——父列表对 token 更新零响应。
  const found = useChatStore((s) => s.messages.find((m) => m.id === messageId))
  const live = useChatStore(
    useShallow((s) => ({
      streaming: s.streamId === messageId,
      thinking: s.streamId === messageId ? s.thinking : '',
      toolCalls: s.streamId === messageId ? s.toolCalls : NO_TOOL_CALLS,
    })),
  )
  const streaming = live.streaming
  const thinking = live.thinking
  const liveToolCalls = live.toolCalls
  const [copied, setCopied] = useState(false)
  const [editing, setEditing] = useState(false)
  const [editImages, setEditImages] = useState<EditImage[]>([])
  /** 编辑态里保留的原消息附件（如 md 文件）：可查看、可移除，避免「只看到图片」。 */
  const [editFiles, setEditFiles] = useState<AttachmentRecord[]>([])
  const [lightboxIndex, setLightboxIndex] = useState<number | null>(null)
  const [filePreview, setFilePreview] = useState<PreviewTarget | null>(null)
  const composingRef = useRef(false)
  const justComposedRef = useRef(false)
  const composeTimerRef = useRef<number | null>(null)
  useEffect(() => () => {
    if (composeTimerRef.current !== null) window.clearTimeout(composeTimerRef.current)
  }, [])
  // 编辑态 Esc 退出编辑并消费事件：不再依赖 App 里的类名选择器兜底，也不会误停生成。
  useEffect(() => {
    if (!editing) return
    return pushEscHandler(() => { setEditing(false); return true })
  }, [editing])
  const toast = useUiStore((s) => s.toast)
  // 仅命中本条消息的思考搜索才带出展开与高亮：其余气泡恒为 null，不会因搜索重渲染。
  const thinkingSearch = useUiStore((s) => (s.thinkingSearch?.id === messageId ? s.thinkingSearch : null))
  // 提交编辑：只有真正成功才退出编辑态；失败时保留用户改动，避免
  // 「图片超额 / IPC 失败 / 会话已切换」时原文与新内容一起消失。
  const submitEdit = async () => {
    const text = editText.trim()
    const images = editImages.map((item) => item.dataUrl)
    const fileIds = editFiles.map((item) => item.id)
    const sameText = text === message.content
    const sameImages = images.length === userImages.length
      && images.every((src, index) => src === userImages[index]?.src)
    const sameFiles = fileIds.length === userFiles.length
      && fileIds.every((id, index) => id === userFiles[index]?.id)
    if (!text && images.length === 0 && fileIds.length === 0) {
      setEditing(false)
      return
    }
    if (sameText && sameImages && sameFiles) {
      setEditing(false)
      return
    }
    const ok = await onEdit?.(message.id, text, images, fileIds)
    if (ok !== false) setEditing(false)
  }
  // 消息可能已被删除（父列表 id 尚未刷新的一帧）：安全降级为空消息，
  // 避免访问 undefined 崩溃；下一帧父列表更新后组件自然卸载。
  const message = found ?? EMPTY_MESSAGE
  const [editText, setEditText] = useState(message.content)
  const isUser = message.role === 'user'
  // 流式期间助手消息是本地占位对象、还没有后端回传的 model。
  // 用引擎当前加载的模型兜底，保证从第一个 token 起就能看到本条由哪个模型生成。
  const streamModelName = useModelsStore((s) =>
    streaming ? (s.engine.modelName ?? s.engine.modelId) : null,
  )
  const shownModel = message.model
    ? displayModelName(message.model)
    : streamModelName
      ? displayModelName(streamModelName)
      : null
  // 整轮耗时（含工具执行）：来自后端落库，刷新后依然能看到这轮花了多久。
  const elapsedText = (() => {
    const ms = message.elapsedMs
    if (!ms || ms <= 0 || isUser) return ''
    if (ms < 1000) return `${Math.max(1, Math.round(ms))}ms`
    if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`
    const minutes = Math.floor(ms / 60_000)
    return `${minutes}m ${Math.round((ms % 60_000) / 1000)}s`
  })()
  const exactTokens = message.tokenCount != null && message.tokenCount > 0 ? message.tokenCount : null
  const calls = liveToolCalls.length > 0 ? liveToolCalls : parseStoredCalls(message.toolCallsJson)
  // 所有工具调用统一交给 AgentActivity 的单一时间线；MCP/未知工具/旧数据不丢弃。
  const thinkingText = message.thinking ?? (streaming ? thinking : '')
  // 随消息发送的图片：正文里以卡片形式内联显示，可点击查看大图。
  const userImages = (() => {
    const json = message.imagesJson
    if (!json) return [] as LightboxImage[]
    const cacheKey = `${message.imageNames?.join('\0') ?? ''}\u0001${json}`
    const cached = storedImagesCache.get(cacheKey)
    if (cached) return cached
    try {
      const parsed: unknown = JSON.parse(json)
      if (!Array.isArray(parsed)) return [] as LightboxImage[]
      const images = parsed.map((raw, index) => ({
        src: String(raw),
        name: message.imageNames?.[index] ?? `图片 ${index + 1}`,
      }))
      cacheSet(storedImagesCache, cacheKey, images)
      return images
    } catch {
      return [] as LightboxImage[]
    }
  })()
  // 随消息发送的文件附件：按 id 从会话附件表里还原（历史消息同样适用）。
  // 后端已把附件 id 落库，附件记录随会话加载进 store，所以刷新/重开仍能显示。
  const userFiles = useChatStore(
    useShallow((s) => {
      const ids = parseAttachmentIds(message.attachmentIdsJson)
      if (ids.length === 0) return [] as AttachmentRecord[]
      const byId = new Map(s.attachments.map((item) => [item.id, item]))
      // 按消息里记录的原始顺序还原，即用户发送时的顺序。
      return ids.map((id) => byId.get(id)).filter(
        (item): item is AttachmentRecord => !!item,
      )
    }),
  )
  // 纯图片消息没有正文可读：正文位换成图片卡片，不显示「（图片）」占位。
  const hasBodyText = message.content.trim().length > 0 && message.content !== IMAGE_ONLY_TEXT

  // 编辑态是否真的有改动：按内容签名比较（而非仅比较数量），
  // 删一张图再换一张图（数量相同）时也能正确允许「发送修改」。
  const editImagesKey = editImages.map((item) => `${item.name}|${item.dataUrl}`).sort().join('\n')
  const originalImagesKey = userImages.map((item) => `${item.name}|${item.src}`).sort().join('\n')
  const editFilesKey = editFiles.map((item) => item.id).sort().join(',')
  const originalFilesKey = userFiles.map((item) => item.id).sort().join(',')
  const hasEditChanges = editText.trim() !== message.content.trim()
    || editImagesKey !== originalImagesKey
    || editFilesKey !== originalFilesKey

  /** 编辑态：进入编辑时把原图与原附件搬进可增删的列表。 */
  const startEdit = () => {
    setEditText(message.content === IMAGE_ONLY_TEXT ? '' : message.content)
    setEditImages(userImages.map((item, index) => ({
      id: `edit-${index}-${crypto.randomUUID()}`,
      name: item.name,
      dataUrl: item.src,
    })))
    setEditFiles([...userFiles])
    setEditing(true)
  }

  /** 编辑态：从本机选图加入消息。 */
  const pickEditImages = async () => {
    try {
      const selected = await open({
        multiple: true,
        directory: false,
        filters: [{ name: '图片', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'heic'] }],
      })
      const paths = Array.isArray(selected) ? selected : selected ? [selected] : []
      const items: EditImage[] = []
      for (const path of paths) {
        try {
          items.push({
            id: `edit-${crypto.randomUUID()}`,
            name: path.split(/[\\/]/).pop() ?? '图片',
            dataUrl: await ipc.imageDataUrl(path),
          })
        } catch (error) {
          toast('error', `读取图片失败：${errorMessage(error)}`)
        }
      }
      if (items.length > 0) setEditImages((prev) => [...prev, ...items])
    } catch (error) {
      toast('error', `选择图片失败：${errorMessage(error)}`)
    }
  }

  /** 编辑态：粘贴图片直接进消息。 */
  const onEditPaste = async (event: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const files = imagesFromClipboard(event)
    if (files.length === 0) return
    event.preventDefault()
    const items: EditImage[] = []
    for (const file of files) {
      try {
        items.push({
          id: `edit-${crypto.randomUUID()}`,
          name: file.name || `图片-${Date.now()}.png`,
          dataUrl: await readAsDataUrl(file),
        })
      } catch (error) {
        toast('error', `粘贴图片失败：${errorMessage(error)}`)
      }
    }
    if (items.length > 0) setEditImages((prev) => [...prev, ...items])
  }

  const copy = async () => {
    if (!message.content) {
      useUiStore.getState().toast('info', '本条回复没有正文内容')
      return
    }
    try {
      await navigator.clipboard.writeText(message.content)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    } catch {
      setCopied(false)
    }
  }

  /**
   * 复制用户消息：文字 + 图片 + 附件一起写入剪贴板。
   *
   * - 纯文本：正文 + 每个附件的「名称：绝对路径」，任何编辑器都能粘贴。
   * - text/html：图片直接内嵌（富文本应用粘贴后仍是图片），附件是 file:// 链接，
   *   飞书/Word/浏览器等富文本目标可以保留图片与文件引用。
   * - 浏览器不支持多格式剪贴板时退回纯文本，至少不丢文字与路径。
   */
  const copyUserMessage = async () => {
    const ids = parseAttachmentIds(message.attachmentIdsJson)
    const files = ids.length > 0
      ? useChatStore.getState().attachments.filter((item) => ids.includes(item.id))
      : []
    const text = message.content.trim()
    if (!text && userImages.length === 0 && files.length === 0) {
      useUiStore.getState().toast('info', '这条消息没有可复制的内容')
      return
    }
    const plain = [
      text,
      ...files.map((file) => `📎 ${file.name}：${file.path}`),
    ].filter(Boolean).join('\n')
    const html = [
      text ? `<div>${escapeHtml(text).replace(/\n/g, '<br>')}</div>` : '',
      ...userImages.map((img) => `<div><img src="${img.src}" alt="${escapeHtml(img.name)}"></div>`),
      ...files.map((file) => (
        `<div>📎 <a href="file://${encodeURI(file.path)}">${escapeHtml(file.name)}</a></div>`
      )),
    ].filter(Boolean).join('')
    try {
      if (typeof ClipboardItem !== 'undefined' && navigator.clipboard?.write) {
        const parts: Record<string, Blob> = {
          'text/plain': new Blob([plain], { type: 'text/plain' }),
        }
        if (html) parts['text/html'] = new Blob([html], { type: 'text/html' })
        await navigator.clipboard.write([new ClipboardItem(parts)])
      } else {
        await navigator.clipboard.writeText(plain)
      }
      setCopied(true)
      useUiStore.getState().toast('success', files.length > 0 || userImages.length > 0
        ? '已复制文字、图片与附件'
        : '已复制')
      window.setTimeout(() => setCopied(false), 1500)
    } catch {
      // 富文本写入被 WebView 拒绝时退回纯文本（仍包含附件路径）。
      try {
        await navigator.clipboard.writeText(plain)
        setCopied(true)
        window.setTimeout(() => setCopied(false), 1500)
      } catch {
        setCopied(false)
        useUiStore.getState().toast('error', '复制失败，请手动选择文字')
      }
    }
  }

  return (
    <article data-message-id={message.id} className={`msg msg--${message.role}${streaming ? ' msg--streaming' : ''}${thinkingText && !message.content ? ' msg--thinking' : ''}`}>
      <div className="msg__main">
        <div className="msg__meta">
          <span className="msg__author">
            {isUser ? <UserIcon size={12} /> : <span className="msg__author-mark" aria-hidden>F</span>}
            <span>{isUser ? '你' : 'ForU'}</span>
          </span>
          {/* 助手所用模型与作者、时间同一行紧凑展示；流式期间用引擎当前模型兜底 */}
          {!isUser && shownModel ? (
            <>
              <span className="msg__meta-sep" aria-hidden>·</span>
              <span className="msg__model" title={`本条回复由 ${shownModel} 生成`}>{shownModel}</span>
            </>
          ) : null}
          {!isUser && message.thinkingLevel ? (
            <>
              <span className="msg__meta-sep" aria-hidden>·</span>
              <span className="msg__thinking-level" title="本条回复使用的思考档位">
                思考 {THINKING_LABELS[message.thinkingLevel]}
              </span>
            </>
          ) : null}
          {!isUser && elapsedText ? (
            <>
              <span className="msg__meta-sep" aria-hidden>·</span>
              <span className="msg__elapsed" title="本轮从提问到回答结束的总耗时（含工具执行）">
                用时 {elapsedText}
              </span>
            </>
          ) : null}
          <span className="msg__time">{formatTime(message.createdAt)}</span>
          {streaming ? <span className="msg__streaming-label">生成中</span> : null}
        </div>

        {thinkingText ? (
          <ThinkingBlock
            text={thinkingText}
            active={streaming && !message.content}
            durationMs={message.thinkingDurationMs}
            onSkip={onSkipThinking ? () => onSkipThinking(message.id) : undefined}
            forceExpand={!!thinkingSearch}
            highlightQuery={thinkingSearch?.query}
          />
        ) : null}

        <AgentActivity
          calls={calls}
          streaming={streaming}
          elapsedMs={message.elapsedMs}
          messageId={message.id}
        />

        {isUser ? (
          <>
            {editing ? (
              <div className="message-edit">
                <textarea
                  className="message-edit__input"
                  value={editText}
                  autoFocus
                  rows={Math.min(12, Math.max(2, editText.split('\n').length))}
                  onChange={(e) => setEditText(e.target.value.slice(0, MAX_MESSAGE_CHARS))}
                  onPaste={(e) => void onEditPaste(e)}
                  onCompositionStart={() => {
                    composingRef.current = true
                    justComposedRef.current = false
                    if (composeTimerRef.current !== null) {
                      window.clearTimeout(composeTimerRef.current)
                      composeTimerRef.current = null
                    }
                  }}
                  onCompositionEnd={() => {
                    composingRef.current = false
                    justComposedRef.current = true
                    if (composeTimerRef.current !== null) window.clearTimeout(composeTimerRef.current)
                    composeTimerRef.current = window.setTimeout(() => {
                      justComposedRef.current = false
                      composeTimerRef.current = null
                    }, 80)
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !e.shiftKey) {
                      // 与主输入框同口径的中文 IME 三重保护：部分输入法在
                      // keydown 时 isComposing 已为 false，必须靠组字时间窗兜底。
                      if (
                        e.nativeEvent.isComposing ||
                        e.keyCode === 229 ||
                        composingRef.current ||
                        justComposedRef.current
                      ) return
                      e.preventDefault()
                      void submitEdit()
                    } else if (e.key === 'Escape') {
                      e.preventDefault()
                      setEditing(false)
                    }
                  }}
                />
                {/* 图片与文件随消息一起编辑：可删、可再加（选文件或直接粘贴）。 */}
                <div className="message-edit__images">
                  {editImages.map((img) => (
                    <div key={img.id} className="message-edit__image" title={img.name}>
                      <img src={img.dataUrl} alt={img.name} />
                      <BaseButton
                        type="button"
                        aria-label={`移除图片 ${img.name}`}
                        onClick={() => setEditImages((prev) => prev.filter((item) => item.id !== img.id))}
                      >
                        <XIcon size={12} />
                      </BaseButton>
                    </div>
                  ))}
                  {editFiles.map((file) => (
                    <div key={file.id} className="message-edit__file" title={file.path}>
                      <FileTextIcon size={12} />
                      <span className="message-edit__file-name">{file.name}</span>
                      <BaseButton
                        type="button"
                        aria-label={`移除附件 ${file.name}`}
                        onClick={() => setEditFiles((prev) => prev.filter((item) => item.id !== file.id))}
                      >
                        <XIcon size={12} />
                      </BaseButton>
                    </div>
                  ))}
                  <BaseButton type="button" className="message-edit__add" onClick={() => void pickEditImages()}>
                    <PaperclipIcon size={12} />
                    添加图片
                  </BaseButton>
                </div>
                <div className="message-edit__actions">
                  <BaseButton type="button" className="btn btn--primary btn--sm"
                    disabled={(!editText.trim() && editImages.length === 0 && editFiles.length === 0)
                      || !hasEditChanges}
                    onClick={() => void submitEdit()}>
                    发送修改
                  </BaseButton>
                  <BaseButton type="button" className="btn btn--ghost btn--sm" onClick={() => setEditing(false)}>取消</BaseButton>
                  <span className="muted">Enter 发送 · Shift+Enter 换行</span>
                </div>
              </div>
            ) : (
              /* 附件在上、正文在下：图片与文件是「先给模型看的东西」，
                 排在文字后面会让每次发送都像文字被图片截断。 */
              <div className="msg__user-body">
                {userImages.length > 0 || userFiles.length > 0 ? (
                  <div className="msg__user-attachments">
                    {userImages.map((img, index) => (
                      <BaseButton
                        key={`${img.src.slice(-24)}-${index}`}
                        type="button"
                        className="msg-image-chip"
                        title={`查看 ${img.name}`}
                        onClick={() => setLightboxIndex(index)}
                      >
                        <span className="msg-image-chip__thumb">
                          <img src={img.src} alt="" />
                        </span>
                        <span className="msg-image-chip__name">{img.name}</span>
                      </BaseButton>
                    ))}
                    {userFiles.map((file) => (
                      <MessageFileChip
                        key={file.id}
                        file={file}
                        onOpen={() => setFilePreview({
                          name: file.name,
                          path: file.path,
                          mime: file.mime,
                          sizeBytes: file.sizeBytes,
                        })}
                      />
                    ))}
                  </div>
                ) : null}
                {hasBodyText ? <span className="msg__user-text">{message.content}</span> : null}
              </div>
            )}
          </>
        ) : message.content ? (
          <>
            <div className={`msg__body${streaming ? ' msg__body--streaming' : ''}`}>
              <Markdown content={message.content} streaming={streaming} />
            </div>
          </>
        ) : streaming ? (
          <div className="stream-waiting" role="status" aria-live="polite">
            <span className="spinner spinner--sm" aria-hidden="true" />
            <span>{waitingLabel || '正在等待模型响应…'}</span>
            <WaitElapsed waitingLabel={waitingLabel} />
          </div>
        ) : thinkingText ? (
          <div className="muted">（思考已结束，但未生成正文。可关闭思考或调高最大生成长度后重试）</div>
        ) : (
          <div className="muted">（模型未返回内容）</div>
        )}

        {!streaming && (message.content || userImages.length > 0 || userFiles.length > 0 || !isUser) ? (
          <div className="msg__actions">
            {isUser && !editing ? (
              <BaseButton type="button" className="msg__action" title="编辑文字与图片后重新生成"
                onClick={startEdit}>
                <PencilIcon size={14} /><span>编辑</span>
              </BaseButton>
            ) : null}
            {isUser ? (
              <BaseButton type="button" className="msg__action" title="复制文字、图片与附件" onClick={copyUserMessage}>
                {copied ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
                <span>{copied ? '已复制' : '复制'}</span>
              </BaseButton>
            ) : null}
            {isUser ? (
              <BaseButton type="button" className="msg__action" title="重新发送（保留原消息、图片与附件）"
                disabled={editing}
                onClick={() => onResend(message.id)}>
                <SendIcon size={14} /><span>重新发送</span>
              </BaseButton>
            ) : null}
            {!isUser ? (
              <BaseButton type="button" className="msg__action" title="复制回答" onClick={copy}>
                {copied ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
                <span>{copied ? '已复制' : '复制'}</span>
              </BaseButton>
            ) : null}
            {!isUser ? (
              <BaseButton type="button" className="msg__action" title="用相同输入重新生成"
                onClick={() => onRegenerate?.(message.id)}>
                <RefreshIcon size={14} /><span>重新生成</span>
              </BaseButton>
            ) : null}
            {onFork ? (
              <BaseButton type="button" className="msg__action" title="从这里派生新会话（原会话保留）"
                onClick={() => onFork(message.id)}>
                <BranchIcon size={14} /><span>分支</span>
              </BaseButton>
            ) : null}
            {onDelete ? (
              <BaseButton type="button" className="msg__action msg__action--danger" title="删除这条消息"
                disabled={editing}
                onClick={() => onDelete(message.id)}>
                <TrashIcon size={14} /><span>删除</span>
              </BaseButton>
            ) : null}
            {exactTokens !== null ? (
              <span className="msg__tokens">{exactTokens} tokens</span>
            ) : null}
          </div>
        ) : null}
      </div>
      {lightboxIndex !== null ? (
        <ImageLightbox
          images={userImages}
          index={lightboxIndex}
          onClose={() => setLightboxIndex(null)}
          onNavigate={setLightboxIndex}
        />
      ) : null}
      <AttachmentPreview target={filePreview} onClose={() => setFilePreview(null)} />
    </article>
  )
}, (prev, next) => (
  prev.messageId === next.messageId &&
  prev.waitingLabel === next.waitingLabel &&
  prev.onRegenerate === next.onRegenerate &&
  prev.onSkipThinking === next.onSkipThinking &&
  prev.onEdit === next.onEdit &&
  prev.onResend === next.onResend &&
  prev.onFork === next.onFork &&
  prev.onDelete === next.onDelete
))
