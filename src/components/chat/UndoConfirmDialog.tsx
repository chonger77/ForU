import { ConfirmDialog } from '../ui/Dialog'

export type UndoConfirmItem = { path: string; action: string }

/**
 * 撤销涉及「删除新建文件」或一次性撤销多个文件时，必须二次确认；
 * 普通单文件恢复走备份，直接执行并以 toast 反馈即可。
 */
export function needsUndoConfirm(items: UndoConfirmItem[]): boolean {
  return items.length > 1 || items.some((item) => item.action === 'created')
}

export function UndoConfirmDialog({
  open,
  items,
  bulk,
  onCancel,
  onConfirm,
}: {
  open: boolean
  items: UndoConfirmItem[]
  bulk?: boolean
  onCancel: () => void
  onConfirm: () => void
}) {
  const created = items.filter((item) => item.action === 'created').length
  const edited = items.length - created
  return (
    <ConfirmDialog
      open={open}
      onOpenChange={(next) => { if (!next) onCancel() }}
      title={bulk ? '撤销本轮全部修改？' : '撤销这个新建文件？'}
      description={
        bulk
          ? `将恢复 ${edited} 个被修改的文件${created > 0 ? `，并删除 ${created} 个本轮新建的文件` : ''}。新建文件删除后无法恢复，请确认。`
          : `将删除新建的文件「${items[0]?.path ?? ''}」。此操作无法恢复，请确认。`
      }
      confirmText="确认撤销"
      destructive
      onConfirm={onConfirm}
    />
  )
}
