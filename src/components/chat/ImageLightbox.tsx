import { useCallback, useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { PlusIcon, XIcon } from '../ui/icons'
import { ZOOM_MAX, ZOOM_MIN, ZOOM_STEP, clampZoom } from '../../lib/imageZoom'

export type LightboxImage = { src: string; name: string }

/**
 * 图片查看器：点开已发送的图片后全屏预览。
 *
 * 用 portal 挂到 body：消息列表是滚动容器，浮层不能挂在它里面，
 * 否则会被 overflow 裁掉、也会被内容的层叠上下文压住。
 *
 * 交互（P5.5-E）：
 * - 缩放：工具栏 +/- / 复位，滚轮缩放，双击在 1× 与 2× 间切换；
 * - 键盘：Esc 关闭（捕获阶段拦截，避免误触应用「停止生成」）、
 *   ←/→ 多图切换、+/-/0 缩放；
 * - 加载失败：明确提示，不再显示破图占位；
 * - 焦点：打开即聚焦、Tab 约束在弹窗内、关闭后焦点归还触发元素。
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
  const dialogRef = useRef<HTMLDivElement | null>(null)

  // 打开时聚焦弹窗本身；关闭后把焦点还给打开前的元素。
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null
    dialogRef.current?.focus()
    return () => { previous?.focus?.() }
  }, [])

  // 键盘全局绑定在容器层：Esc / 左右切换。缩放键交给子视图处理（状态在里面）。
  useEffect(() => {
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

  // 焦点约束：Tab / Shift+Tab 只在弹窗内的按钮间循环，不让焦点跑到背后的对话。
  const onKeyDownTrap = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== 'Tab') return
    const root = dialogRef.current
    if (!root) return
    const focusable = Array.from(root.querySelectorAll<HTMLElement>('button:not([disabled])'))
    if (focusable.length === 0) return
    const first = focusable[0]
    const last = focusable[focusable.length - 1]
    const active = document.activeElement
    if (event.shiftKey && (active === first || active === root)) {
      event.preventDefault(); last.focus()
    } else if (!event.shiftKey && active === last) {
      event.preventDefault(); first.focus()
    }
  }

  const current = images[index]
  if (!current) return null

  return createPortal(
    <div
      className="lightbox"
      role="dialog"
      aria-modal="true"
      aria-label="图片预览"
      tabIndex={-1}
      ref={dialogRef}
      onKeyDown={onKeyDownTrap}
      onClick={onClose}
    >
      {/* key=index：切换图片时整块重建，缩放/加载失败状态自然归零，无需 effect 同步。 */}
      <LightboxView
        key={index}
        image={current}
        total={images.length}
        index={index}
        onClose={onClose}
      />
    </div>,
    document.body,
  )
}

/** 单张图片视图：持有缩放与加载失败状态，key=index 保证切图即重建。 */
function LightboxView({
  image,
  total,
  index,
  onClose,
}: {
  image: LightboxImage
  total: number
  index: number
  onClose: () => void
}) {
  const [zoom, setZoom] = useState(1)
  const [failed, setFailed] = useState(false)

  const zoomIn = useCallback(() => setZoom((z) => clampZoom(z, ZOOM_STEP)), [])
  const zoomOut = useCallback(() => setZoom((z) => clampZoom(z, -ZOOM_STEP)), [])
  const resetZoom = useCallback(() => setZoom(1), [])

  // 缩放快捷键只在本视图内绑定，避免全局绑定与切换图片生命周期错位。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === '+' || event.key === '=') { event.preventDefault(); zoomIn() }
      else if (event.key === '-' || event.key === '_') { event.preventDefault(); zoomOut() }
      else if (event.key === '0') { event.preventDefault(); resetZoom() }
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [zoomIn, zoomOut, resetZoom])

  const onWheel = (event: React.WheelEvent) => {
    event.preventDefault()
    if (event.deltaY < 0) zoomIn()
    else if (event.deltaY > 0) zoomOut()
  }

  return (
    <>
      <div className="lightbox__top">
        <div className="lightbox__tools" onClick={(event) => event.stopPropagation()}>
          <button type="button" className="lightbox__tool" onClick={zoomOut} aria-label="缩小" title="缩小（-）" disabled={zoom <= ZOOM_MIN}>
            <span className="lightbox__minus" aria-hidden>−</span>
          </button>
          <button type="button" className="lightbox__zoom" onClick={resetZoom} aria-label="重置缩放" title="重置为原比例（0）">
            {Math.round(zoom * 100)}%
          </button>
          <button type="button" className="lightbox__tool" onClick={zoomIn} aria-label="放大" title="放大（+）" disabled={zoom >= ZOOM_MAX}>
            <PlusIcon size={15} />
          </button>
        </div>
        <button
          type="button"
          className="lightbox__close"
          aria-label="关闭预览"
          title="关闭（Esc）"
          onClick={(event) => { event.stopPropagation(); onClose() }}
        >
          <XIcon size={16} />
        </button>
      </div>
      <div className="lightbox__image" onWheel={onWheel} onClick={(event) => event.stopPropagation()}>
        {failed ? (
          <div className="lightbox__error" role="status">
            图片加载失败，原文件可能已移动或删除。
            <span>{image.name}</span>
          </div>
        ) : (
          <img
            className="lightbox__img"
            src={image.src}
            alt={image.name}
            style={{ transform: `scale(${zoom})` }}
            onError={() => setFailed(true)}
            onDoubleClick={() => (zoom === 1 ? setZoom(2) : resetZoom())}
            title="双击放大 / 复位"
          />
        )}
      </div>
      <div className="lightbox__bar" onClick={(event) => event.stopPropagation()}>
        <span className="lightbox__name">{image.name}</span>
        {total > 1 ? (
          <span className="lightbox__counter">{index + 1} / {total}</span>
        ) : null}
        <span className="lightbox__hint">滚轮缩放 · 双击放大 · Esc 关闭</span>
      </div>
    </>
  )
}
