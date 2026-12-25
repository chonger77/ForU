import { AnimatePresence, motion } from 'motion/react'
import { useUiStore } from '../../stores/ui'
import { popVariants } from '../../motion/presets'
import { AlertIcon, CheckIcon, InfoIcon, XIcon } from './icons'
import { BaseButton } from "./BaseButton"

export function Toasts() {
  const toasts = useUiStore((s) => s.toasts)
  const dismiss = useUiStore((s) => s.dismissToast)
  const pauseToast = useUiStore((s) => s.pauseToast)
  const resumeToast = useUiStore((s) => s.resumeToast)
  const sidebarOpen = useUiStore((s) => s.sidebarOpen)
  const errorToasts = toasts.filter((toast) => toast.kind === 'error')
  return (
    <>
      {/* status 与 alert 两个 live region 分离：错误用 assertive，其余用 polite。 */}
      <div className="sr-only" role="status" aria-live="polite" aria-atomic="false">
        {toasts.filter((toast) => toast.kind !== 'error').map((toast) => toast.message).join('；')}
      </div>
      <div className="sr-only" role="alert" aria-live="assertive" aria-atomic="false">
        {errorToasts.map((toast) => toast.message).join('；')}
      </div>
      <div className={`toasts toasts--top${sidebarOpen ? '' : ' toasts--no-sidebar'}`}>
        <AnimatePresence initial={false}>
          {toasts.map((toast) => (
            <motion.div
              key={toast.id}
              layout
              className={`toast toast--${toast.kind}`}
              variants={popVariants}
              initial="hidden"
              animate="visible"
              exit="exit"
              transition={{ duration: 0.18 }}
              onMouseEnter={() => pauseToast(toast.id)}
              onMouseLeave={() => resumeToast(toast.id, toast.kind)}
            >
          <span className="toast__icon">
            {toast.kind === 'success' ? (
              <CheckIcon size={14} />
            ) : toast.kind === 'error' ? (
              <AlertIcon size={14} />
            ) : (
              <InfoIcon size={14} />
            )}
          </span>
          <span className="toast__text">{toast.message}</span>
          {toast.count && toast.count > 1 ? (
            <span className="toast__count" title={`相同提示已合并 ${toast.count} 次`}>×{toast.count}</span>
          ) : null}
          {toast.action ? (
            <BaseButton
              type="button"
              className="toast__action"
              onClick={() => {
                dismiss(toast.id)
                toast.action?.onClick()
              }}
            >
              {toast.action.label}
            </BaseButton>
          ) : null}
          <BaseButton
            className="toast__close"
            aria-label="关闭提示"
            onClick={() => dismiss(toast.id)}
          >
            <XIcon size={12} />
          </BaseButton>
            </motion.div>
          ))}
        </AnimatePresence>
      </div>
    </>
  )
}
