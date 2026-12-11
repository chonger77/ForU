import { useEffect, useMemo, useState } from 'react'
import { createPortal } from 'react-dom'
import { errorMessage, ipc } from '../../lib/ipc'
import { formatBytes } from '../../lib/utils'
import { fileKind, isPreviewable, type FileKind } from '../../lib/fileKind'
import { useUiStore } from '../../stores/ui'
import { FileTextIcon, XIcon } from '../ui/icons'
import { Markdown } from './Markdown'

export type PreviewTarget = {
  /** 展示名。 */
  name: string
  /** 本地绝对路径；待发送图片没有路径，用 dataUrl。 */
  path?: string
  dataUrl?: string
  mime?: string
  sizeBytes?: number
}

/**
 * 附件预览：点开输入框里的文件卡片后查看内容。
 *
 * 呈现为贴住窗口右缘的预览抽屉（对话在左、预览在右），不是居中弹窗：
 * 文档正文需要足够宽度与连续滚动，居中弹窗会把长文挤成一屏几行。
 *
 * 四种内容四种处理：
 *   - 图片：直接读成 data URL 展示（与消息里的图片查看器一致）；
 *   - Markdown：按正文排版渲染；
 *   - 文本 / 代码 / 数据：等宽排版，可长可短；
 *   - 其余二进制（PDF 等）：应用内不渲染，给出说明与「用系统应用打开」。
 */
export function AttachmentPreview({
  target,
  onClose,
}: {
  target: PreviewTarget | null
  onClose: () => void
}) {
  const toast = useUiStore((s) => s.toast)
  const kind = useMemo(() => fileKind(target?.name ?? ''), [target?.name])

  useEffect(() => {
    if (!target) return
    // 捕获阶段拦截 Esc：应用的全局 Esc 是「停止生成」，预览打开时只能关预览。
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return
      event.preventDefault()
      event.stopPropagation()
      onClose()
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [target, onClose])

  if (!target) return null

  const openExternally = () => {
    if (!target.path) return
    void ipc.openLocalFile(target.path).catch((e) => toast('error', `打开失败：${errorMessage(e)}`))
  }

  return createPortal(
    <div className="filepreview" role="dialog" aria-modal="true" aria-label="文件预览" onClick={onClose}>
      <div className="filepreview__panel" onClick={(event) => event.stopPropagation()}>
        <div className="filepreview__head">
          <span className="filepreview__icon"><FileTextIcon size={14} /></span>
          <span className="filepreview__title" title={target.name}>{target.name}</span>
          {target.sizeBytes ? <span className="filepreview__size">{formatBytes(target.sizeBytes)}</span> : null}
          {target.path ? (
            <button type="button" className="filepreview__action" title="用系统应用打开" onClick={openExternally}>
              用系统应用打开
            </button>
          ) : null}
          <button type="button" className="filepreview__close" aria-label="关闭预览" onClick={onClose}>
            <XIcon size={15} />
          </button>
        </div>
        <PreviewBody target={target} kind={kind} />
      </div>
    </div>,
    document.body,
  )
}

/**
 * 预览主体。单独成组件并用 key 重建：切换文件时状态自然重置，
 * 不需要在 effect 里同步清空（那会触发级联渲染）。
 */
function PreviewBody({ target, kind }: { target: PreviewTarget; kind: FileKind }) {
  const [image, setImage] = useState<string | null>(target.dataUrl ?? null)
  const [text, setText] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (target.dataUrl || !target.path) return
    let alive = true
    if (kind === 'image') {
      void ipc.imageDataUrl(target.path)
        .then((url) => { if (alive) setImage(url) })
        .catch((e) => { if (alive) setError(errorMessage(e)) })
    } else if (isPreviewable(kind)) {
      void ipc.readAttachmentText(target.path)
        .then((content) => { if (alive) setText(content) })
        .catch((e) => { if (alive) setError(errorMessage(e)) })
    }
    return () => { alive = false }
  }, [target, kind])

  return (
    <div className="filepreview__body">
      {image ? (
        <img className="filepreview__image" src={image} alt={target.name} />
      ) : text !== null ? (
        kind === 'md'
          ? <div className="filepreview__doc"><Markdown content={text} /></div>
          : <pre className="filepreview__text">{text}</pre>
      ) : error ? (
        <div className="filepreview__empty">{error}</div>
      ) : isPreviewable(kind) ? (
        <div className="filepreview__empty">正在读取…</div>
      ) : (
        <div className="filepreview__empty">
          {kind === 'pdf' ? 'PDF 等二进制文件无法在应用内渲染。' : '该类型无法在应用内预览。'}
          <br />
          点右上角「用系统应用打开」查看。
        </div>
      )}
    </div>
  )
}
