import { useRef, useState } from 'react'
import { open as openDialog } from '@tauri-apps/plugin-dialog'
import { errorMessage } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ChatIcon, ChevronDownIcon, WrenchIcon } from '../ui/icons'
import { MenuItem, MenuLabel, MenuSeparator, Popover } from '../ui/Popover'

/**
 * 会话模式切换：单个紧凑的「对话 ⌄ / Agent ⌄」下拉，取代原先并排两个按钮。
 *
 *   - 对话：普通问答，模型不会改动任何文件；
 *   - Agent 编码：没有工作区时自动弹文件夹选择（选中即扫描并启用智能体，
 *     默认手动审批）；已有工作区直接启用。
 */
export function ComposerModeSwitch() {
  const config = useChatStore((s) => s.sessionConfig)
  const update = useChatStore((s) => s.updateSessionConfig)
  const setWorkspacePath = useChatStore((s) => s.setWorkspacePath)
  const toast = useUiStore((s) => s.toast)
  const [busy, setBusy] = useState(false)
  const [open, setOpen] = useState(false)
  const anchorRef = useRef<HTMLButtonElement>(null)

  const agentOn = (config?.agentMode ?? false) && !!config?.workspacePath

  const enableAgent = async () => {
    if (config?.workspacePath) {
      await update({ agentMode: true })
      return
    }
    setBusy(true)
    try {
      const selected = await openDialog({ multiple: false, directory: true })
      if (typeof selected !== 'string') return
      // setWorkspacePath 内部会扫描目录并自动开启智能体。
      await setWorkspacePath(selected)
    } catch (error) {
      toast('error', `选择文件夹失败：${errorMessage(error)}`)
    } finally {
      setBusy(false)
    }
  }

  const pick = (mode: 'chat' | 'agent') => {
    if (mode === 'agent') {
      if (!agentOn) void enableAgent()
    } else if (agentOn) {
      void update({ agentMode: false })
    }
    setOpen(false)
  }

  return (
    <>
      <button
        ref={anchorRef}
        type="button"
        className={`mode-dropdown${agentOn ? ' mode-dropdown--agent' : ''}`}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={busy}
        title={busy
          ? '正在选择工作区文件夹…'
          : agentOn
            ? 'Agent 编码：模型可读写工作区文件'
            : '对话模式：普通问答，模型不会改动任何文件'}
        onClick={() => setOpen((v) => !v)}
      >
        {agentOn ? <WrenchIcon size={13} /> : <ChatIcon size={13} />}
        <span>{agentOn ? 'Agent' : '对话'}</span>
        <ChevronDownIcon size={11} />
      </button>
      <Popover open={open} anchorRef={anchorRef} onClose={() => setOpen(false)} width={250} className="popover--menu">
        <MenuLabel>会话模式</MenuLabel>
        <MenuItem
          icon={<ChatIcon size={14} />}
          label="对话"
          hint="普通问答，不改文件"
          active={!agentOn}
          onClick={() => pick('chat')}
        />
        <MenuItem
          icon={<WrenchIcon size={14} />}
          label="Agent 编码"
          hint={agentOn ? '已启用 · 点击保持' : '选文件夹后启用'}
          active={agentOn}
          onClick={() => pick('agent')}
        />
        <MenuSeparator />
        <div className="thinking-menu__note">
          {agentOn ? '切换回对话会保留已挂载的工作区。' : '启用 Agent 需先选择一个本地项目文件夹。'}
        </div>
      </Popover>
    </>
  )
}
