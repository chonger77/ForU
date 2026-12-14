import { useEffect, useMemo, useState } from 'react'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { ipc } from '../../lib/ipc'
import { formatBytes } from '../../lib/utils'
import { FileTextIcon, ImageIcon, XIcon } from '../ui/icons'
import { fileKind, kindLabel } from '../../lib/fileKind'
import { AttachmentPreview, type PreviewTarget } from './AttachmentPreview'

/** 缩略图缓存：同一个文件只读一次。 */
const thumbCache = new Map<string, string>()

/** 读取本地图片缩略图；非图片或读取失败返回 null。 */
function useThumbnail(path: string | undefined, enabled: boolean): string | null {
  const [src, setSrc] = useState<string | null>(null)
  useEffect(() => {
    if (!enabled || !path) return
    let alive = true
    void (async () => {
      const cached = thumbCache.get(path)
      const url = cached ?? (await ipc.imageDataUrl(path).catch(() => ''))
      if (!url) return
      thumbCache.set(path, url)
      if (alive) setSrc(url)
    })()
    return () => { alive = false }
  }, [path, enabled])
  return src
}

/** 单个文件卡片：缩略图（或类型图标）+ 文件名 + 类型与体积。 */
function FileCard({
  name,
  sizeBytes,
  thumb,
  onOpen,
  onRemove,
}: {
  name: string
  sizeBytes?: number
  thumb?: string | null
  onOpen: () => void
  onRemove: () => void
}) {
  const kind = fileKind(name)
  const meta = [kindLabel(kind), sizeBytes ? formatBytes(sizeBytes) : null].filter(Boolean).join(' · ')
  return (
    <span className="ctx-card">
      <button type="button" className="ctx-card__main" title={`预览 ${name}`} onClick={onOpen}>
        <span className={`ctx-card__thumb ctx-card__thumb--${kind}`}>
          {thumb ? <img src={thumb} alt="" /> : kind === 'image' ? <ImageIcon size={18} /> : <FileTextIcon size={18} />}
        </span>
        <span className="ctx-card__name" title={name}>{name}</span>
        <span className="ctx-card__meta">{meta}</span>
      </button>
      <button
        type="button"
        className="ctx-card__remove"
        aria-label={`移除 ${name}`}
        title="移除"
        onClick={onRemove}
      >
        <XIcon size={12} />
      </button>
    </span>
  )
}

/**
 * 输入框的上下文胶囊行。
 *
 * 原来这里是一块常驻的「待发送上下文」大面板：占掉输入框大半高度、
 * 展开后是按目录分组的文件清单，附件一多就把输入区整个淹没。
 * 现在改成一行文件卡片：每个待发送文件一张卡（缩略图 / 类型图标 + 文件名 +
 * 类型与体积），点开卡片可以预览内容，右上角 × 逐个移除。
 */
export function ComposerContext() {
  const attachments = useChatStore((s) => s.attachments)
  const stagedIds = useChatStore((s) => s.stagedAttachmentIds)
  const pendingImages = useChatStore((s) => s.pendingImages)
  const removeAttachment = useChatStore((s) => s.removeAttachment)
  const removePendingImage = useChatStore((s) => s.removePendingImage)
  const clearStagedAttachments = useChatStore((s) => s.clearStagedAttachments)
  const clearPendingImages = useChatStore((s) => s.clearPendingImages)
  const engineState = useModelsStore((s) => s.engine.state)
  const visionSupported = useModelsStore((s) => s.engine.capabilities.vision)
  const [preview, setPreview] = useState<PreviewTarget | null>(null)

  const staged = useMemo(
    () => attachments.filter((item) => stagedIds.includes(item.id)),
    [attachments, stagedIds],
  )

  const total = staged.length + pendingImages.length
  if (total === 0) return null

  return (
    <>
      <div className="composer-context" aria-label="本次要发送的上下文">
        {/* 视觉不支持提示并入同一条上下文区，不再单独占一行。 */}
        {pendingImages.length > 0 && engineState === 'ready' && !visionSupported ? (
          <span
            className="composer__context-chip composer__context-chip--warn"
            title="当前模型不支持图片输入；切换到视觉模型，或在模型库下载主模型 + 视觉投影（mmproj*.gguf）后重新加载"
          >
            当前模型不支持看图 · 发送前请切换
          </span>
        ) : null}

        {staged.map((item) => (
          <StagedCard key={item.id} item={item} onOpen={() => setPreview({
            name: item.name,
            path: item.path,
            mime: item.mime,
            sizeBytes: item.sizeBytes,
          })} onRemove={() => void removeAttachment(item.id)} />
        ))}

        {pendingImages.map((image) => (
          <FileCard
            key={image.id}
            name={image.name}
            thumb={image.dataUrl}
            onOpen={() => setPreview({ name: image.name, dataUrl: image.dataUrl })}
            onRemove={() => removePendingImage(image.id)}
          />
        ))}

        {total > 1 ? (
          <button
            type="button"
            className="ctx-card__clear"
            title="清空本次待发送的全部上下文"
            onClick={() => { clearStagedAttachments(); clearPendingImages() }}
          >
            全部清空
          </button>
        ) : null}
      </div>

      <AttachmentPreview target={preview} onClose={() => setPreview(null)} />
    </>
  )
}

/** 已索引附件的卡片：图片给缩略图，其余给类型图标。 */
function StagedCard({
  item,
  onOpen,
  onRemove,
}: {
  item: { id: string; name: string; path: string; mime: string; sizeBytes: number }
  onOpen: () => void
  onRemove: () => void
}) {
  const kind = fileKind(item.name)
  const thumb = useThumbnail(item.path, kind === 'image')
  return (
    <FileCard
      name={item.name}
      sizeBytes={item.sizeBytes}
      thumb={thumb}
      onOpen={onOpen}
      onRemove={onRemove}
    />
  )
}
