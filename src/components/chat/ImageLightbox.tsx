import { useEffect } from 'react'
import { createPortal } from 'react-dom'
import { XIcon } from '../ui/icons'

export type LightboxImage = { src: string; name: string }

/**
 * 图片查看器：点开已发送的图片后全屏预览。
 *
 * 用 portal 挂到 body：消息列表是滚动容器，浮层不能挂在它里面，
 * 否则会被 overflow 裁掉、也会被内容的层叠上下文压住。
 */
export function ImageLightbox({
  images,
  index,
  onClose,
  onNavigate,
}: {
  images: LightboxImage[]
  index: number
  onClose: () => void
  onNavigate: (next: number) => void
}) {
  useEffect(() => {
    // 捕获阶段拦截 Esc：应用的全局 Esc 是「停止生成」，
    // 预览打开时按 Esc 只能关预览，不能顺手把这一轮生成停掉。
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        onClose()
        return
      }
      if (images.length < 2) return
      if (event.key === 'ArrowLeft') {
        event.preventDefault()
        event.stopPropagation()
        onNavigate((index - 1 + images.length) % images.length)
      } else if (event.key === 'ArrowRight') {
        event.preventDefault()
        event.stopPropagation()
        onNavigate((index + 1) % images.length)
      }
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [images.length, index, onClose, onNavigate])

  const current = images[index]
  if (!current) return null

  return createPortal(
    <div
      className="lightbox"
      role="dialog"
      aria-modal="true"
      aria-label="图片预览"
      tabIndex={-1}
      onClick={onClose}
    >
      <button
        type="button"
        className="lightbox__close"
        aria-label="关闭预览"
        onClick={(event) => { event.stopPropagation(); onClose() }}
      >
        <XIcon size={16} />
      </button>
      <img
        className="lightbox__image"
        src={current.src}
        alt={current.name}
        onClick={(event) => event.stopPropagation()}
      />
      <div className="lightbox__bar" onClick={(event) => event.stopPropagation()}>
        <span className="lightbox__name">{current.name}</span>
        {images.length > 1 ? (
          <span className="lightbox__counter">{index + 1} / {images.length}</span>
        ) : null}
      </div>
    </div>,
    document.body,
  )
}
