import { useUiStore } from '../../stores/ui'
import { AlertIcon, CheckIcon, InfoIcon, XIcon } from './icons'

export function Toasts() {
  const toasts = useUiStore((s) => s.toasts)
  const dismiss = useUiStore((s) => s.dismissToast)
  if (toasts.length === 0) return null
  return (
    <div className="toasts toasts--top" role="status" aria-live="polite">
      {toasts.map((toast) => (
        <div key={toast.id} className={`toast toast--${toast.kind}`}>
          <span className="toast__icon">
            {toast.kind === 'success' ? (
              <CheckIcon size={15} />
            ) : toast.kind === 'error' ? (
              <AlertIcon size={15} />
            ) : (
              <InfoIcon size={15} />
            )}
          </span>
          <span className="toast__text">{toast.message}</span>
          <button
            className="toast__close"
            aria-label="关闭提示"
            onClick={() => dismiss(toast.id)}
          >
            <XIcon size={13} />
          </button>
        </div>
      ))}
    </div>
  )
}
