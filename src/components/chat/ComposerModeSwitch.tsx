import { useRef, useState } from 'react'
import { open as openDialog } from '@tauri-apps/plugin-dialog'
import { errorMessage } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ChatIcon, WrenchIcon } from '../ui/icons'

/**
 * 对话 / Agent 编码 一键切换。
 *
 * 之前启用智能体埋在右栏三层设置里，用户根本不知道它存在；
 * 现在放在输入框工具栏第一位：
 *   - 切到「Agent 编码」：没有工作区时自动弹出文件夹选择（选中即扫描并启用
 *     智能体，默认手动审批）；已有工作区直接启用，不用去右栏翻开关。
 *   - 切回「对话」：只关闭智能体，工作区与权限配置原样保留，随时切回来。
 */
export function ComposerModeSwitch() {
  const config = useChatStore((s) => s.sessionConfig)
  const update = useChatStore((s) => s.updateSessionConfig)
  const setWorkspacePath = useChatStore((s) => s.setWorkspacePath)
  const toast = useUiStore((s) => s.toast)
  const [busy, setBusy] = useState(false)
  const anchorRef = useRef<HTMLDivElement>(null)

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
      return
    }
    if (agentOn) void update({ agentMode: false })
  }

  return (
    <div className="mode-switch" ref={anchorRef} role="group" aria-label="会话模式">
      <button
        type="button"
        className={`mode-switch__item${!agentOn ? ' mode-switch__item--active' : ''}`}
        aria-pressed={!agentOn}
        title="对话模式：普通问答，模型不会改动任何文件"
        onClick={() => pick('chat')}
      >
        <ChatIcon size={12} />
        <span>对话</span>
      </button>
      <button
        type="button"
        className={`mode-switch__item${agentOn ? ' mode-switch__item--active mode-switch__item--agent' : ''}`}
        aria-pressed={agentOn}
        disabled={busy}
        title={busy
          ? '正在选择工作区文件夹…'
          : agentOn
            ? 'Agent 编码：已启用，模型可读写工作区文件（点击关闭）'
            : 'Agent 编码：选择项目文件夹后自动启用，模型可读码、改码、跑命令'}
        onClick={() => pick('agent')}
      >
        <WrenchIcon size={12} />
        <span>Agent 编码</span>
      </button>
    </div>
  )
}
