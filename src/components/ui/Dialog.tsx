import * as RadixDialog from '@radix-ui/react-dialog'
import { AnimatePresence, motion } from 'motion/react'
import { useState, type ReactNode } from 'react'
import { fadeVariants, popVariants, springPop } from '../../motion/presets'
import { friendlyErrorMessage } from '../../lib/ipc'
import { useUiStore } from '../../stores/ui'
import { AlertIcon, CheckIcon, InfoIcon, XIcon } from './icons'
import { Button, IconButton } from './primitives'

type DialogTone = 'neutral' | 'info' | 'success' | 'warning' | 'danger'

const toneIcons: Record<DialogTone, ReactNode> = {
  // neutral 为常规确认/表单弹窗，不抢视觉；info 才显示信息图标。
  neutral: null,
  info: <InfoIcon size={20} />,
  success: <CheckIcon size={20} />,
  warning: <AlertIcon size={20} />,
  danger: <AlertIcon size={20} />,
}

export function Dialog({
  open,
  onOpenChange,
  title,
  description,
  children,
  footer,
  width = 440,
  tone = 'neutral',
  icon,
  showCloseButton = true,
  closeDisabled = false,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description?: string
  children?: ReactNode
  footer?: ReactNode
  width?: number
  tone?: DialogTone
  icon?: ReactNode
  showCloseButton?: boolean
  closeDisabled?: boolean
}) {
  const resolvedIcon = icon === undefined ? toneIcons[tone] : icon
  const hasIcon = resolvedIcon !== null && resolvedIcon !== false && resolvedIcon !== undefined

  return (
    <RadixDialog.Root open={open} onOpenChange={onOpenChange}>
      <AnimatePresence>
        {open ? (
          <RadixDialog.Portal forceMount>
            <RadixDialog.Overlay asChild>
              <motion.div
                className="dialog-overlay"
                variants={fadeVariants}
                initial="hidden"
                animate="visible"
                exit="exit"
              />
            </RadixDialog.Overlay>
            <div className="dialog-layer">
              <RadixDialog.Content
                asChild
                onEscapeKeyDown={(event) => { if (closeDisabled) event.preventDefault() }}
                onPointerDownOutside={(event) => { if (closeDisabled) event.preventDefault() }}
                onInteractOutside={(event) => { if (closeDisabled) event.preventDefault() }}
              >
                <motion.div
                  className={`dialog dialog--${tone}`}
                  style={{ maxWidth: width, transformOrigin: 'center center' }}
                  variants={popVariants}
                  initial="hidden"
                  animate="visible"
                  exit="exit"
                  transition={springPop}
                >
                  <div className="dialog__header">
                    {hasIcon ? (
                      <div className="dialog__icon" aria-hidden="true">
                        {resolvedIcon}
                      </div>
                    ) : null}
                    <div className="dialog__heading">
                      <RadixDialog.Title className="dialog__title">{title}</RadixDialog.Title>
                      {description ? (
                        <RadixDialog.Description className="dialog__desc">
                          {description}
                        </RadixDialog.Description>
                      ) : null}
                    </div>
                    {showCloseButton ? (
                      <RadixDialog.Close asChild>
                        <IconButton
                          label="关闭对话框"
                          className="dialog__close"
                          disabled={closeDisabled}
                        >
                          <XIcon size={16} />
                        </IconButton>
                      </RadixDialog.Close>
                    ) : null}
                  </div>
                  {children ? <div className="dialog__body">{children}</div> : null}
                  {footer ? <div className="dialog__footer">{footer}</div> : null}
                </motion.div>
              </RadixDialog.Content>
            </div>
          </RadixDialog.Portal>
        ) : null}
      </AnimatePresence>
    </RadixDialog.Root>
  )
}

export function ConfirmDialog({
  open,
  onOpenChange,
  title,
  description,
  confirmText = '确认',
  cancelText = '取消',
  destructive = true,
  loading = false,
  tone = destructive ? 'danger' : 'neutral',
  icon,
  onConfirm,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description?: string
  confirmText?: string
  cancelText?: string
  destructive?: boolean
  loading?: boolean
  tone?: DialogTone
  icon?: ReactNode
  onConfirm: () => void | Promise<void>
}) {
  const [pending, setPending] = useState(false)
  const busy = loading || pending

  const handleOpenChange = (nextOpen: boolean) => {
    if (!nextOpen) setPending(false)
    onOpenChange(nextOpen)
  }

  const confirm = async () => {
    if (busy) return
    setPending(true)
    try {
      await onConfirm()
      handleOpenChange(false)
    } catch (error) {
      // 失败时保持弹窗打开，并给出兜底错误提示（调用方可能只抛错未 toast）。
      console.error('[ConfirmDialog] 确认操作失败', error)
      useUiStore.getState().toast('error', friendlyErrorMessage(error, '操作失败：'))
    } finally {
      setPending(false)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={handleOpenChange}
      title={title}
      description={description}
      tone={tone}
      icon={icon}
      closeDisabled={busy}
      footer={
        <>
          <Button variant="ghost" disabled={busy} onClick={() => handleOpenChange(false)}>
            {cancelText}
          </Button>
          <Button
            variant={destructive ? 'danger' : 'primary'}
            loading={busy}
            onClick={() => void confirm()}
          >
            {confirmText}
          </Button>
        </>
      }
    />
  )
}
