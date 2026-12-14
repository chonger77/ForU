import { useRef, useState } from 'react'
import type { SessionConfig } from '../../lib/types'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import {
  CheckIcon,
  ChevronDownIcon,
  EyeIcon,
  PencilIcon,
  SettingsIcon,
  ZapIcon,
} from '../ui/icons'
import { MenuItem, Popover } from '../ui/Popover'

/** 编码模式：由工作区权限 + 自动批准组合而成，避免两套开关各说各的。 */
type AgentMode = 'ask' | 'edit' | 'auto'

interface ModeOption {
  mode: AgentMode
  label: string
  /** 工具栏胶囊上的短标签：模式切换已经说了 Agent，这里不再重复前缀。 */
  chip: string
  hint: string
  icon: React.ReactNode
}

/** 对标 Codex 的三档批准方式：手动审批 / 自动审批 / 完全访问。 */
const OPTIONS: ModeOption[] = [
  {
    mode: 'ask',
    label: '问询（只读）',
    chip: '只读',
    hint: '可以浏览、搜索、解释代码，但不会改动任何文件',
    icon: <EyeIcon size={13} />,
  },
  {
    mode: 'edit',
    label: '手动审批',
    chip: '需确认',
    hint: '能新建和修改文件，每次写入或执行命令前由你确认',
    icon: <PencilIcon size={13} />,
  },
  {
    mode: 'auto',
    label: '完全访问',
    chip: '自动',
    hint: '不经审批，直接改文件并运行命令（危险命令仍被拦截）',
    icon: <ZapIcon size={13} />,
  },
]

function resolveMode(config: SessionConfig | null): AgentMode {
  if (!config) return 'edit'
  if (config.agentPermission === 'read') return 'ask'
  if (config.agentPermission === 'full' && config.agentAutoApprove) return 'auto'
  return 'edit'
}

function patchOf(mode: AgentMode): Partial<SessionConfig> {
  if (mode === 'ask') return { agentMode: true, agentPermission: 'read', agentAutoApprove: false }
  if (mode === 'auto') return { agentMode: true, agentPermission: 'full', agentAutoApprove: true }
  return { agentMode: true, agentPermission: 'edit', agentAutoApprove: false }
}

/**
 * 输入框里的 Agent 批准方式切换（对标 Codex 的 approval popover）。
 *
 * 只在 Agent 编码模式（ComposerModeSwitch 已启用智能体 + 有工作区）时渲染：
 * 对话模式没有任何文件操作可审批，不占工具栏位置。
 */
export function ComposerAgentMode() {
  const config = useChatStore((s) => s.sessionConfig)
  const update = useChatStore((s) => s.updateSessionConfig)
  const [open, setOpen] = useState(false)
  const anchorRef = useRef<HTMLButtonElement>(null)

  // 父组件已按 agentMode + workspacePath 控制渲染，这里做一层兜底。
  if (!config?.workspacePath || !config.agentMode) return null

  const mode = resolveMode(config)
  const option = OPTIONS.find((item) => item.mode === mode)
  const chipLabel = option?.chip ?? '需确认'

  const pick = (next: AgentMode) => {
    setOpen(false)
    if (next !== mode) void update(patchOf(next))
  }

  /** 「自定义」= 在右栏单独调整工作区权限与自动批准：直接打开右栏。 */
  const openCustom = () => {
    setOpen(false)
    useUiStore.getState().openRight()
  }

  return (
    <>
      <button
        ref={anchorRef}
        type="button"
        className={`thinking-chip agent-mode-chip agent-mode-chip--${mode}${open ? ' thinking-chip--open' : ''}`}
        aria-haspopup="menu"
        aria-expanded={open}
        title={`批准方式：${option?.label ?? chipLabel}`}
        onClick={() => setOpen((value) => !value)}
      >
        <span className="thinking-chip__value">{chipLabel}</span>
        <ChevronDownIcon size={10} />
      </button>

      <Popover
        open={open}
        anchorRef={anchorRef}
        onClose={() => setOpen(false)}
        width={296}
        className="thinking-menu"
      >
        <div className="agent-menu__head">
          <span>如何批准 Agent 的操作？</span>
          <button
            type="button"
            className="agent-menu__more"
            onClick={openCustom}
          >
            了解更多
          </button>
        </div>

        {OPTIONS.map((option) => (
          <MenuItem
            key={option.mode}
            icon={option.icon}
            label={option.label}
            hint={option.hint}
            active={mode === option.mode}
            stacked
            trailing={mode === option.mode ? <CheckIcon size={13} /> : null}
            onClick={() => pick(option.mode)}
          />
        ))}
        <div className="popover__sep" role="separator" />
        <MenuItem
          stacked
          icon={<SettingsIcon size={13} />}
          label="自定义"
          hint="在右栏单独调整工作区权限（只读/可改写/可执行）与自动批准开关"
          onClick={openCustom}
        />
        <div className="thinking-menu__note">
          模式会同时调整工作区权限与「自动批准」，右栏里的对应开关也会跟着变。
        </div>
      </Popover>
    </>
  )
}
