import { useRef, useState } from 'react'
import { open as openDialog } from '@tauri-apps/plugin-dialog'
import { errorMessage } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ChevronDownIcon, FolderIcon, TrashIcon } from '../ui/icons'
import { Popover } from '../ui/Popover'

/** 路径最后一段，作为工作区短名。 */
function folderLabel(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean)
  return parts[parts.length - 1] || path
}

/**
 * 工作区目录胶囊：只代表当前会话挂载的本地目录。
 *
 * 只在 Agent 模式出现——对话模式是单纯对话，不展示任何工作区入口；
 * 切回对话时挂载的目录原样保留，随时切回 Agent 继续使用。
 */
export function ComposerWorkspace() {
  const workspacePath = useChatStore((s) => s.sessionConfig?.workspacePath ?? '')
  const agentMode = useChatStore((s) => s.sessionConfig?.agentMode ?? false)
  const setWorkspacePath = useChatStore((s) => s.setWorkspacePath)
  const workspaceSummary = useChatStore((s) => s.workspaceSummary)
  const toast = useUiStore((s) => s.toast)
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const anchorRef = useRef<HTMLButtonElement>(null)

  if (!agentMode) return null

  const pick = async () => {
    setBusy(true)
    try {
      const selected = await openDialog({ multiple: false, directory: true })
      if (typeof selected === 'string') await setWorkspacePath(selected)
    } catch (error) {
      toast('error', `选择文件夹失败：${errorMessage(error)}`)
    } finally {
      setBusy(false)
      setOpen(false)
    }
  }

  const remove = async () => {
    setOpen(false)
    await setWorkspacePath(null)
  }

  const meta = workspaceSummary
    ? `${workspaceSummary.fileCount} 个文件 · ${workspaceSummary.truncated ? '已截断' : '已索引'}`
    : workspacePath
      ? '正在扫描…'
      : '未挂载目录'

  return (
    <>
      <button
        ref={anchorRef}
        type="button"
        className={`composer__group${workspacePath ? ' composer__group--on' : ''}`}
        aria-label="工作区目录"
        aria-expanded={open}
        title={workspacePath ? `工作区：${workspacePath}` : '选择工作区目录'}
        onClick={() => setOpen((v) => !v)}
      >
        <FolderIcon size={13} />
        <span className="composer__group-name">{workspacePath ? folderLabel(workspacePath) : '工作区'}</span>
        <ChevronDownIcon size={11} />
      </button>

      <Popover open={open} anchorRef={anchorRef} onClose={() => setOpen(false)} width={252} className="popover--workspace">
        <div className="ws-pop__path" title={workspacePath || undefined}>
          {workspacePath || '当前会话还没有挂载目录'}
        </div>
        <div className="ws-pop__meta">{meta}</div>
        <div className="popover__sep" role="separator" />
        <button type="button" className="popover__item" disabled={busy} onClick={() => void pick()}>
          <span className="popover__item-icon"><FolderIcon size={13} /></span>
          <span className="popover__item-label">{workspacePath ? '更换目录…' : '选择目录…'}</span>
        </button>
        {workspacePath ? (
          <button type="button" className="popover__item" onClick={() => void remove()}>
            <span className="popover__item-icon"><TrashIcon size={13} /></span>
            <span className="popover__item-label">移除工作区</span>
          </button>
        ) : null}
      </Popover>
    </>
  )
}
