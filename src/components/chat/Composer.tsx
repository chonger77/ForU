import { memo, useEffect, useRef, useState } from 'react'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { open } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc } from '../../lib/ipc'
import { MAX_MESSAGE_CHARS } from '../../lib/utils'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useUiStore } from '../../stores/ui'
import {
  ArrowRightIcon,
  ClockIcon,
  FileTextIcon,
} from '../ui/icons'
import { ComposerAddMenu } from './ComposerAddMenu'
import { ComposerContext } from './ComposerContext'
import { ComposerGroupPicker, useComposerGroupPickerVisible } from './ComposerGroupPicker'
import { ComposerQueue } from './ComposerQueue'
import { ComposerSeasonalDecor, useResolvedSeason } from './ComposerSeasonalDecor'
import { ComposerThinking } from './ComposerThinking'
import { ContextMeter } from './ContextMeter'
import { CapabilityChips } from './CapabilityChips'
import { BaseButton } from "../ui/BaseButton"
import { dataUrlBytes, isImageFileName, MAX_IMAGE_BYTES } from '../../lib/fileKind'

/** 把本地 File 读成 data URL。 */
function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result))
    reader.onerror = () => reject(reader.error ?? new Error('读取文件失败'))
    reader.readAsDataURL(file)
  })
}

/** 从剪贴板事件中提取图片文件（files 与 items 两条路径都尝试）。 */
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

/**
 * 输入框。
 *
 * 用 React.memo 包住：它是 ChatView 的子组件，而 ChatView 订阅了 messages，
 * 流式输出期间 ChatView 每个 token 都会重渲染。没有 memo 时输入框会被
 * 连带重渲染（重建模型列表 Map 等）。onSend 必须由父组件保持引用稳定。
 */
export const Composer = memo(function Composer({ onSend }: { onSend: (text: string) => void }) {
  const draft = useChatStore((s) => s.draft)
  const setDraft = useChatStore((s) => s.setDraft)
  const streaming = useChatStore((s) => s.streaming)
  const streamSessionId = useChatStore((s) => s.streamSessionId)
  const currentId = useChatStore((s) => s.currentId)
  const stagedIds = useChatStore((s) => s.stagedAttachmentIds)
  const pendingImages = useChatStore((s) => s.pendingImages)
  const addAttachment = useChatStore((s) => s.addAttachment)
  const addPendingImage = useChatStore((s) => s.addPendingImage)
  const addPendingImages = useChatStore((s) => s.addPendingImages)
  const addFolderAttachments = useChatStore((s) => s.addFolderAttachments)
  const stop = useChatStore((s) => s.stop)
  const enqueueSend = useChatStore((s) => s.enqueueSend)
  const engine = useModelsStore((s) => s.engine)
  const busyId = useModelsStore((s) => s.busyId)
  const toast = useUiStore((s) => s.toast)
  const composerAction = useUiStore((s) => s.composerAction)
  const clearComposerAction = useUiStore((s) => s.clearComposerAction)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  // 高度自适应 rAF 句柄：合并连续按键的 layout 读写，避免每次按键强制回流。
  const autosizeRafRef = useRef(0)
  // 上次已写库的草稿：内容未变时跳过写库，减少长草稿反复写 SQLite。
  const lastSavedDraftRef = useRef<{ sessionId: string; text: string } | null>(null)
  // 输入法组字锁：部分输入法在按回车确认候选词时，keydown 的 isComposing 已是 false，
  // 且 keyCode 也不同，单靠 isComposing 会误发送。用 composition 事件 + 时间窗兜底。
  const composingRef = useRef(false)
  const composedAtRef = useRef(0)
  const [dragging, setDragging] = useState(false)
  const dragDepth = useRef(0)
  // 只有本会话在生成才压缩输入栏；别的会话后台生成时，这里保持正常输入态。
  const streamHere = streaming && streamSessionId === currentId
  const compactGeneration = streamHere && !draft && pendingImages.length === 0 && stagedIds.length === 0
  const workspacePath = useChatStore((s) => s.sessionConfig?.workspacePath ?? '')
  const agentMode = useChatStore((s) => s.sessionConfig?.agentMode ?? false)
  const showGroupPicker = useComposerGroupPickerVisible()
  const season = useResolvedSeason()
  // @ 文件引用：候选列表按会话缓存，避免每次按键都扫一遍工作区。
  const [mention, setMention] = useState<{ start: number; query: string } | null>(null)
  const [mentionFiles, setMentionFiles] = useState<string[]>([])
  const [mentionIndex, setMentionIndex] = useState(0)
  const mentionCacheRef = useRef<{ sessionId: string; files: string[] } | null>(null)
  // 高度自适应：用 rAF 把「写 height=auto → 读 scrollHeight → 写回」合并到一帧，
  // 连续按键只触发一次布局计算，消除逐键 layout thrashing。
  useEffect(() => {
    if (autosizeRafRef.current) cancelAnimationFrame(autosizeRafRef.current)
    autosizeRafRef.current = requestAnimationFrame(() => {
      autosizeRafRef.current = 0
      const el = textareaRef.current
      if (!el) return
      el.style.height = 'auto'
      el.style.height = `${Math.min(el.scrollHeight, 220)}px`
    })
    return () => {
      if (autosizeRafRef.current) cancelAnimationFrame(autosizeRafRef.current)
    }
  }, [draft])

  // 草稿持久化：800ms 防抖；内容未变跳过；超长草稿降频到 2s，避免大字符串
  // 每 500ms 反复写 SQLite。
  useEffect(() => {
    if (!currentId) return
    const last = lastSavedDraftRef.current
    if (last && last.sessionId === currentId && last.text === draft) return
    const delay = draft.length > 20_000 ? 2000 : 800
    const timer = window.setTimeout(() => {
      void ipc.chatSetDraft(currentId, draft).then(() => {
        lastSavedDraftRef.current = { sessionId: currentId, text: draft }
      }).catch(() => undefined)
    }, delay)
    return () => window.clearTimeout(timer)
  }, [draft, currentId])

  // 原生拖放：Tauri WebView 下 HTML5 DataTransfer 的 File.path 不可靠，
  // 用窗口级原生事件拿到真实本地路径，再交给后端索引（图片则读成 data URL 入待发送队列）。
  useEffect(() => {
    let unlisten: (() => void) | undefined
    let cancelled = false
    let win: ReturnType<typeof getCurrentWindow>
    try {
      win = getCurrentWindow()
    } catch {
      // 非 Tauri 环境（如浏览器预览）下忽略原生拖放监听。
      return
    }
    try {
      win
      .onDragDropEvent((event) => {
        if (cancelled) return
        const payload = event.payload
        if (payload.type === 'enter' || payload.type === 'over') {
          setDragging(true)
          return
        }
        if (payload.type === 'leave') {
          setDragging(false)
          return
        }
        if (payload.type !== 'drop') return
        setDragging(false)
        const paths = payload.paths ?? []
        if (paths.length === 0) return
        void (async () => {
          const imageItems: Array<{ name: string; dataUrl: string }> = []
          for (const path of paths) {
            if (isImageFileName(path)) {
              try {
                const dataUrl = await ipc.imageDataUrl(path)
                if (dataUrlBytes(dataUrl) > MAX_IMAGE_BYTES) {
                  toast('error', `「${path.split(/[\\/]/).pop() ?? '图片'}」超过 20MB，无法作为图片发送`)
                  continue
                }
                const name = path.split(/[\\/]/).pop() ?? '图片'
                imageItems.push({ name, dataUrl })
              } catch (error) {
                toast('error', `读取图片失败：${errorMessage(error)}`)
              }
              continue
            }
            // 拖进来的可能是整个文件夹：按目录批量索引，而不是当成单个文件。
            const isDir = await ipc.pathIsDir(path).catch(() => false)
            if (isDir) await addFolderAttachments(path)
            else await addAttachment(path)
          }
          if (imageItems.length > 0) addPendingImages(imageItems)
        })().catch((error) => toast('error', `拖入文件失败：${errorMessage(error)}`))
      })
      .then((off) => {
        if (cancelled) off()
        else unlisten = off
      })
      .catch(() => undefined)
    } catch {
      // 原生拖放 API 不可用时，HTML5 onDrop 兜底仍然工作。
    }
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [addAttachment, addFolderAttachments, addPendingImages, toast])

  const submit = () => {
    const text = draft.trim()
    if (!text && pendingImages.length === 0) return
    // 与按钮的 disabled 条件保持一致：引擎已失败时 Enter 不能绕过守卫直接发送。
    if (engine.state === 'error') {
      toast('error', '模型服务异常，请在顶部重新加载模型后再发送')
      return
    }
    // 生成中：不打断本轮，而是排进队列，本轮结束后自动补发。
    // 用户可以边看回答边把后续问题排好，并用「插队」调整下一条先发谁。
    if (streaming) {
      void enqueueSend(text)
      return
    }
    // 能力面板显示不支持视觉时，别让用户发了图才收到后端拒绝。
    if (
      pendingImages.length > 0 &&
      engine.state === 'ready' &&
      !engine.capabilities.vision
    ) {
      toast('error', '当前模型不支持看图，请切换到视觉模型或移除图片后再发送')
      return
    }
    // 模型加载/切换窗口期：不直接发送（后端 loading 会报「正在加载中」错误），
    // 改为缓冲进队列，ready 后自动按序补发。图片/附件/草稿一并快照清空。
    if (engine.state === 'loading' || busyId !== null) {
      void enqueueSend(text)
      return
    }
    onSend(text)
  }

  // 加载中允许点击发送以进入队列；生成中也允许——此时的作用是「排队发送」。
  // idle 也要可点：submit 会直接发送，后端 ensure_ready 自动加载模型；
  // 否则按钮灰掉但 Enter 仍能发，同一操作两种入口行为相反。
  const canSend =
    (draft.trim().length > 0 || pendingImages.length > 0) &&
    engine.state !== 'error'
  const canQueue = canSend && streaming

  /**
   * 光标前是否是 `@查询`：是则打开工作区文件候选。
   * `@` 必须在行首或空白之后，查询里不含空白，避免邮箱地址和代码注解误触发。
   */
  const syncMention = (text: string, caret: number) => {
    // @ 引用工作区文件属于 Agent 能力：纯对话模式不触发。
    if (!agentMode || !workspacePath || !currentId) {
      setMention(null)
      return
    }
    const upto = text.slice(0, caret)
    const at = upto.lastIndexOf('@')
    const before = at > 0 ? upto[at - 1] : ''
    const query = at >= 0 ? upto.slice(at + 1) : ''
    if (at < 0 || (before && !/\s/.test(before)) || /\s/.test(query)) {
      setMention(null)
      return
    }
    setMention({ start: at, query })
    setMentionIndex(0)
    const cached = mentionCacheRef.current
    if (cached?.sessionId === currentId) {
      setMentionFiles(cached.files)
      return
    }
    void ipc
      .workspaceMentions(currentId, '', 200)
      .then((files) => {
        mentionCacheRef.current = { sessionId: currentId, files }
        setMentionFiles(files)
      })
      .catch(() => setMentionFiles([]))
  }

  const mentionMatches = mention
    ? mentionFiles
        .filter((file) => file.toLowerCase().includes(mention.query.toLowerCase()))
        .slice(0, 8)
    : []

  /** 把 `@查询` 替换成 `@路径 `，光标落在路径之后，方便继续输入。 */
  const applyMention = (path: string) => {
    const caret = textareaRef.current?.selectionStart ?? draft.length
    const start = mention?.start ?? caret
    const next = `${draft.slice(0, start)}@${path} ${draft.slice(caret)}`
    setDraft(next.slice(0, MAX_MESSAGE_CHARS))
    setMention(null)
    const pos = Math.min(start + path.length + 2, next.length)
    requestAnimationFrame(() => {
      const node = textareaRef.current
      if (!node) return
      node.focus()
      node.setSelectionRange(pos, pos)
    })
  }

  const ingestFiles = async (files: File[]) => {
    const imageItems: Array<{ name: string; dataUrl: string }> = []
    for (const file of files) {
      if (file.type.startsWith('image/')) {
        // 20MB 是视觉输入的预算，不能套在文件附件上：否则拖入大 PDF/日志
        // 会被当成「超限图片」直接丢弃，永远进不了附件索引流程。
        if (file.size > MAX_IMAGE_BYTES) {
          toast('error', `「${file.name}」超过 20MB，无法作为图片发送`)
          continue
        }
        imageItems.push({ name: file.name || `图片-${Date.now()}.png`, dataUrl: await readAsDataUrl(file) })
        continue
      }
      // 非图片：Tauri 下 File 可能带本地路径，走后端索引。
      const localFile = file as File & { path?: string }
      if (localFile.path) {
        await addAttachment(localFile.path)
      } else {
        toast('info', `「${file.name}」请使用工具栏的附件按钮添加`)
      }
    }
    if (imageItems.length > 0) addPendingImages(imageItems)
  }

  const pickFile = async () => {
    try {
      const selected = await open({
        multiple: true,
        directory: false,
        filters: [
          {
            name: '可索引文件与图片',
            extensions: [
              'txt', 'md', 'markdown', 'json', 'csv', 'log', 'toml', 'yaml', 'yml',
              'rs', 'ts', 'tsx', 'js', 'jsx', 'py', 'go', 'java', 'c', 'h', 'cpp', 'css', 'html',
              'pdf', 'png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'heic', 'heif',
            ],
          },
        ],
      })
      const paths = Array.isArray(selected) ? selected : selected ? [selected] : []
      for (const p of paths) {
        if (isImageFileName(p)) {
          const dataUrl = await ipc.imageDataUrl(p)
          if (dataUrlBytes(dataUrl) > MAX_IMAGE_BYTES) {
            toast('error', `「${p.split(/[\\/]/).pop() ?? '图片'}」超过 20MB，无法作为图片发送`)
            continue
          }
          addPendingImage(p.split(/[\\/]/).pop() ?? '图片', dataUrl)
        } else {
          await addAttachment(p)
        }
      }
    } catch (error) {
      toast('error', `选择文件失败：${errorMessage(error)}`)
    }
  }

  const pickFolder = async () => {
    try {
      const selected = await open({ multiple: false, directory: true })
      if (typeof selected === 'string') await addFolderAttachments(selected)
    } catch (error) {
      toast('error', `选择文件夹失败：${errorMessage(error)}`)
    }
  }

  const pickImages = async () => {
    try {
      const selected = await open({
        multiple: true,
        directory: false,
        filters: [{ name: '图片', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'heic', 'heif'] }],
      })
      const paths = Array.isArray(selected) ? selected : selected ? [selected] : []
      const items: Array<{ name: string; dataUrl: string }> = []
      for (const p of paths) {
        try {
          const dataUrl = await ipc.imageDataUrl(p)
          if (dataUrlBytes(dataUrl) > MAX_IMAGE_BYTES) {
            toast('error', `「${p.split(/[\\/]/).pop() ?? '图片'}」超过 20MB，无法作为图片发送`)
            continue
          }
          items.push({ name: p.split(/[\\/]/).pop() ?? '图片', dataUrl })
        } catch (error) {
          toast('error', `读取图片失败：${errorMessage(error)}`)
        }
      }
      if (items.length > 0) addPendingImages(items)
    } catch (error) {
      toast('error', `选择图片失败：${errorMessage(error)}`)
    }
  }

  // 新建 / 切换 / 删除会话、点选空态建议后由 ui store 请求聚焦输入框。
  const focusComposerTick = useUiStore((s) => s.focusComposerTick)
  useEffect(() => {
    if (focusComposerTick > 0) textareaRef.current?.focus()
  }, [focusComposerTick])

  // 侧栏快捷入口发起的一次性动作，由输入框消费后立即清除。
  useEffect(() => {
    if (!composerAction) return
    if (composerAction === 'image') void pickImages()
    clearComposerAction()
    textareaRef.current?.focus()
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 仅在动作变化时触发一次
  }, [composerAction])

  // 粘贴：剪贴板图片进入待发送队列（files/items 双路径兼容）。
  const onPaste = (event: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const images = imagesFromClipboard(event)
    if (images.length === 0) return
    event.preventDefault()
    // 图文混排粘贴：只取图片会让说明文字凭空消失。先把纯文本并入草稿，
    // 再走图片队列；纯图片时 text 为空，行为与原来一致。
    const text = event.clipboardData.getData('text/plain').trim()
    if (text) {
      const merged = draft ? `${draft}\n${text}` : text
      setDraft(merged.slice(0, MAX_MESSAGE_CHARS))
    }
    void ingestFiles(images).catch((error) => toast('error', `粘贴图片失败：${errorMessage(error)}`))
  }

  // HTML5 拖放兜底：原生事件不可用时仍能处理（普通浏览器 / 预览环境）。
  const onDrop = (event: React.DragEvent<HTMLDivElement>) => {
    event.preventDefault()
    dragDepth.current = 0
    setDragging(false)
    const files = Array.from(event.dataTransfer?.files ?? [])
    if (files.length === 0) return
    void ingestFiles(files).catch((error) => toast('error', `拖入文件失败：${errorMessage(error)}`))
  }

  return (
    <div className="composer">
      {/* 排队面板：生成中/加载窗口期排队的消息在这里管理（插队、编辑、删除）。 */}
      <ComposerQueue />

      {/* 普通态只有 .composer__inner 这一张圆角输入卡；
          分组 / Agent 态才由 .composer__deck 变成紧凑二层暗面，
          上行只放一枚自动归类的分组芯片；季节氛围层始终贴在最外层顶沿。 */}
      <div
        className={`composer__deck${showGroupPicker ? '' : ' composer__deck--bare'}`}
        data-season={season === 'off' ? undefined : season}
      >
        <ComposerSeasonalDecor />
        {showGroupPicker ? <ComposerGroupPicker /> : null}

        <div
          className={`composer__inner${compactGeneration ? ' composer__inner--generating' : ''}${dragging ? ' composer__inner--dragging' : ''}`}
          onDragEnter={(event) => {
            event.preventDefault()
            dragDepth.current += 1
            setDragging(true)
          }}
          onDragOver={(event) => event.preventDefault()}
          onDragLeave={(event) => {
            event.preventDefault()
            dragDepth.current -= 1
            if (dragDepth.current <= 0) {
              dragDepth.current = 0
              setDragging(false)
            }
          }}
          onDrop={onDrop}
        >
          {dragging ? (
            <div className="composer__drop-overlay">松开以添加文件 / 图片到当前对话</div>
          ) : null}

          {/* 待发送的文件 / 图片与视觉不支持提示：统一收成单条紧凑上下文区，支持一键清空。 */}
          <ComposerContext />

          <textarea
            ref={textareaRef}
            className="composer__textarea"
            value={draft}
            rows={1}
            placeholder={
              streamHere
                ? (compactGeneration ? '正在生成…' : '输入后按 Enter 加入队列，本轮结束后自动发送…')
                : streaming
                  ? '另一会话正在后台生成，输入后按 Enter 排队发送…'
                  : '随时提问，@ 可提及，/ 可执行操作'
            }
            onChange={(event) => {
              const value = event.target.value.slice(0, MAX_MESSAGE_CHARS)
              setDraft(value)
              syncMention(value, event.target.selectionStart)
            }}
            onBlur={() => setMention(null)}
            onPaste={onPaste}
            onCompositionStart={() => { composingRef.current = true }}
            onCompositionEnd={() => {
              composingRef.current = false
              composedAtRef.current = Date.now()
            }}
            onKeyDown={(event) => {
              // @ 引用候选优先：↑↓ 选择、Enter/Tab 插入、Esc 关闭，不触发发送。
              if (mention && mentionMatches.length > 0 && !event.nativeEvent.isComposing) {
                if (event.key === 'ArrowDown') {
                  event.preventDefault()
                  setMentionIndex((index) => (index + 1) % mentionMatches.length)
                  return
                }
                if (event.key === 'ArrowUp') {
                  event.preventDefault()
                  setMentionIndex((index) => (index - 1 + mentionMatches.length) % mentionMatches.length)
                  return
                }
                if (event.key === 'Enter' || event.key === 'Tab') {
                  event.preventDefault()
                  applyMention(mentionMatches[Math.min(mentionIndex, mentionMatches.length - 1)])
                  return
                }
                if (event.key === 'Escape') {
                  event.preventDefault()
                  setMention(null)
                  return
                }
              }
              if (event.key !== 'Enter' || event.shiftKey) return
              // 三重保护：原生 isComposing、keyCode 229（IME 处理中）、以及刚结束组字的时间窗。
              if (
                event.nativeEvent.isComposing ||
                event.keyCode === 229 ||
                composingRef.current ||
                Date.now() - composedAtRef.current < 80
              ) {
                return
              }
              event.preventDefault()
              submit()
            }}
          />

          {mention && mentionMatches.length > 0 ? (
            <div className="composer__mentions" role="listbox" aria-label="引用工作区文件">
              <div className="composer__mentions-head">引用文件 · ↑↓ 选择 · Enter 插入</div>
              {mentionMatches.map((file, index) => (
                <BaseButton
                  key={file}
                  type="button"
                  role="option"
                  aria-selected={index === mentionIndex}
                  className={`composer__mention${index === mentionIndex ? ' composer__mention--active' : ''}`}
                  // mousedown 时插入并阻止默认行为，避免 textarea 先失焦导致点击丢失。
                  onMouseDown={(event) => {
                    event.preventDefault()
                    applyMention(file)
                  }}
                >
                  <FileTextIcon size={12} />
                  <span className="composer__mention-path">{file}</span>
                </BaseButton>
              ))}
            </div>
          ) : null}

          <div className="composer__bar">
            <div className="composer__tools">
              {/* 左段：+ 附件 · ✨ 模型名 · 思考档位，严格左对齐。 */}
              <ComposerAddMenu
                onPickFile={() => void pickFile()}
                onPickFolder={() => void pickFolder()}
                onPickImages={() => void pickImages()}
                onScreenshot={() => {
                  textareaRef.current?.focus()
                  toast('info', '直接粘贴截图即可提问（⌘V / Ctrl+V）')
                }}
                onUsePrompt={(text) => {
                  // 草稿非空时追加而非覆盖，避免误丢用户已经写好的内容。
                  const current = draft.trim()
                  const next = current ? `${current}\n\n${text}` : text
                  setDraft(next.slice(0, MAX_MESSAGE_CHARS))
                  textareaRef.current?.focus()
                }}
              />
              <ComposerThinking compact />
              <CapabilityChips />
              <ContextMeter quietWhenEmpty />

              {pendingImages.length > 0 ? (
                <span className="composer__hint">{pendingImages.length} 张图片待发送</span>
              ) : null}
              {/* 其它会话在后台生成：给一条安静提示，此时发送会排进该会话队列。 */}
              {streaming && !streamHere ? (
                <span className="composer__hint">另一会话正在后台生成回复…</span>
              ) : null}
            </div>
            <div className="composer__actions">
              {/* 右段：只保留圆形箭头发送键，严格右对齐。 */}
              {draft.length > 2000 ? <span className="composer__hint composer__hint--count">{draft.length} 字</span> : null}
              {/* 单按钮状态机（无文字，只有图标）：
                  - 空闲：纸飞机发送（空草稿禁用）；
                  - 生成中且没输入内容：停止方块；
                  - 生成中又输入了内容：切回纸飞机（点击=排队），清空输入再回到停止。 */}
              {streamHere && !canSend ? (
                <BaseButton
                  type="button"
                  className="composer__send composer__send--stop"
                  aria-label="停止生成"
                  title="停止生成（Esc）"
                  onClick={() => void stop()}
                >
                  <span className="composer__stop-glyph" aria-hidden="true" />
                </BaseButton>
              ) : streaming ? (
                /* 排队态：与发送态同为图标钮，但换钟表图标 + 「排队」文字，
                   不再与纸飞机同形，避免被误以为会打断当前生成。 */
                <BaseButton
                  type="button"
                  className={`composer__send composer__send--queue${canQueue ? ' composer__send--armed' : ''}`}
                  aria-label="加入队列"
                  title="加入队列：本轮回答结束后自动发送（Enter 同效）"
                  disabled={!canQueue}
                  onClick={submit}
                >
                  <ClockIcon size={14} />
                  <span className="composer__send-label">排队</span>
                </BaseButton>
              ) : (
                <BaseButton
                  type="button"
                  className={`composer__send${canSend ? ' composer__send--armed' : ''}`}
                  aria-label="发送"
                  title="发送（Enter）· 换行用 Shift + Enter"
                  disabled={!canSend}
                  onClick={submit}
                >
                  <ArrowRightIcon size={14} />
                </BaseButton>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  )
})
