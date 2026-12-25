import { useRef, useState } from 'react'
import { open } from '@tauri-apps/plugin-dialog'
import { AGENT_MODE_OPTIONS, patchOf, resolveMode } from '../../lib/agentMode'
import { errorMessage } from '../../lib/ipc'
import {
  folderLabel,
  groupNameForPath,
  loadRecentWorkspaces,
} from '../../lib/recentWorkspaces'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import {
  CheckIcon,
  ChevronDownIcon,
  FolderIcon,
  ShieldIcon,
  TrashIcon,
} from '../ui/icons'
import { MenuItem, MenuLabel, MenuSeparator, Popover } from '../ui/Popover'
import { BaseButton } from '../ui/BaseButton'

/** 目录选择防重入锁：连点「选择本地文件夹…」不会叠出多个系统目录框。 */
let pickingFolder = false

/**
 * 托盘上行分组条的显示条件：
 * - 新对话（还没发过消息）始终显示，方便先选目录再发送；
 * - 已归组、正在使用工作区、或曾挂载过工作区的会话显示入口，
 *   这样「移除工作区」回到普通对话后，仍可直接重新选择工作区；
 * - 从未选过工作区且已发送消息的普通对话隐藏，不在生成区上方留分组条。
 */
export function useComposerGroupPickerVisible(): boolean {
  const messageCount = useChatStore((s) => s.messages.length)
  const folderTag = useChatStore((s) => (s.currentId ? s.folderTags[s.currentId] : ''))
  const pendingFolderTag = useChatStore((s) => s.pendingFolderTag)
  const agentMode = useChatStore((s) => s.sessionConfig?.agentMode ?? false)
  const workspacePath = useChatStore((s) => s.sessionConfig?.workspacePath ?? '')
  const usedWorkspace = useChatStore((s) => (s.currentId ? Boolean(s.workspaceUsedSessions[s.currentId]) : false))
  return (
    messageCount === 0 ||
    Boolean(folderTag || pendingFolderTag || usedWorkspace) ||
    (agentMode && workspacePath !== '')
  )
}

/**
 * 分组浮层：不提供手动归类/新建分组，全部按工作区目录自动归类。
 * 选目录 = 自动绑定分组并开启 Agent；「移除工作区」= 自动移出分组，回到普通对话，
 * 但仍保留本行的重新选择入口。
 */
export function ComposerGroupMenu({
  onPickRecent,
  onPickLocalFolder,
  onRemoveWorkspace,
  active,
  busy,
  currentGroup,
  workspacePath,
}: {
  onPickRecent: (path: string) => void
  onPickLocalFolder: () => void
  onRemoveWorkspace: () => void
  /** 当前是否挂载了工作区。 */
  active: boolean
  /** 正在打开系统目录框。 */
  busy: boolean
  /** 当前会话已归入的分组。 */
  currentGroup?: string
  /** 当前工作区路径，用于高亮。 */
  workspacePath?: string
}) {
  const recent = loadRecentWorkspaces()

  return (
    <>
      <MenuLabel>{active ? '切换工作区目录' : '选择工作区目录'}</MenuLabel>
      {recent.map((path) => {
        const group = groupNameForPath(path) ?? folderLabel(path)
        const isCurrent = active && path === workspacePath
        return (
          <BaseButton
            key={path}
            type="button"
            className="popover__item"
            title={path}
            onClick={() => onPickRecent(path)}
          >
            <span className="popover__item-icon"><FolderIcon size={12} /></span>
            <span className="popover__item-label truncate">{group}</span>
            {isCurrent ? (
              <span className="popover__item-hint"><CheckIcon size={12} /></span>
            ) : (
              <span className="popover__item-hint">自动归类</span>
            )}
          </BaseButton>
        )
      })}
      <MenuItem
        icon={<FolderIcon size={12} />}
        label={busy ? '正在选择…' : active ? '更换目录…' : '选择本地文件夹…'}
        hint="自动按目录归类并开启 Agent"
        onClick={onPickLocalFolder}
      />
      {active ? (
        <>
          <MenuSeparator />
          <MenuItem
            icon={<TrashIcon size={12} />}
            label="移除工作区"
            hint="回到普通对话，可重新选择"
            onClick={onRemoveWorkspace}
          />
        </>
      ) : null}
      {!active && currentGroup ? (
        <div className="thinking-menu__note">
          当前分组「{currentGroup}」由侧栏归组；选择目录后将自动绑定该分组。
        </div>
      ) : null}
    </>
  )
}

/** 本地权限三档：与右栏工作区权限共用 resolveMode / patchOf，不另起分支。 */
export function ComposerPermissionMenu({
  mode,
  onPick,
}: {
  mode: 'ask' | 'edit' | 'auto'
  onPick: (mode: 'ask' | 'edit' | 'auto') => void
}) {
  return (
    <>
      <MenuLabel>本地权限</MenuLabel>
      {AGENT_MODE_OPTIONS.map((option) => (
        <MenuItem
          key={option.mode}
          icon={<ShieldIcon size={14} />}
          label={option.label}
          hint={option.hint}
          stacked
          active={mode === option.mode}
          trailing={mode === option.mode ? <CheckIcon size={14} /> : null}
          onClick={() => onPick(option.mode)}
        />
      ))}
    </>
  )
}

/**
 * 输入框外托盘上行：分组入口 +（挂载工作区后）本地权限入口。
 *
 * 分组不需要手动归类：选择本地目录时按「已绑定分组 → 当前分组 → 目录短名」自动归类，
 * 并自动进入 Agent 模式；移除工作区时同步解除分组归属，直接回到普通对话，
 * 但保留选择入口，可随时重新挂载工作区。
 */
export function ComposerGroupPicker() {
  const currentId = useChatStore((s) => s.currentId)
  const folderTags = useChatStore((s) => s.folderTags)
  const pendingFolderTag = useChatStore((s) => s.pendingFolderTag)
  const setWorkspacePath = useChatStore((s) => s.setWorkspacePath)
  const updateSessionConfig = useChatStore((s) => s.updateSessionConfig)
  const sessionConfig = useChatStore((s) => s.sessionConfig)
  const toast = useUiStore((s) => s.toast)

  const [menu, setMenu] = useState<'group' | 'permission' | null>(null)
  const [busy, setBusy] = useState(false)
  const groupRef = useRef<HTMLButtonElement>(null)
  const permissionRef = useRef<HTMLButtonElement>(null)

  const workspacePath = sessionConfig?.workspacePath ?? ''
  const agentMode = sessionConfig?.agentMode ?? false
  const active = agentMode && workspacePath !== ''
  const currentGroup = (currentId ? folderTags[currentId] : '') || pendingFolderTag || ''
  const mode = resolveMode(sessionConfig)
  const currentMode = AGENT_MODE_OPTIONS.find((item) => item.mode === mode) ?? AGENT_MODE_OPTIONS[1]

  const closeMenu = () => setMenu(null)

  /** 选目录即自动归类：绑定分组优先，已归组的会话沿用当前分组，否则按目录短名建组。 */
  const pickRecent = async (path: string) => {
    closeMenu()
    const boundGroup = groupNameForPath(path)
    const groupName = boundGroup ?? (currentGroup || undefined)
    await setWorkspacePath(path, { groupName })
  }

  const pickLocalFolder = async () => {
    if (pickingFolder) return
    pickingFolder = true
    setBusy(true)
    try {
      const selected = await open({ multiple: false, directory: true })
      if (typeof selected === 'string') {
        closeMenu()
        await pickRecent(selected)
      }
    } catch (error) {
      toast('error', `选择文件夹失败：${errorMessage(error)}`)
    } finally {
      setBusy(false)
      pickingFolder = false
    }
  }

  /** 移除工作区由 store 统一解除分组归属，回到普通对话；入口本行保留。 */
  const removeWorkspace = () => {
    closeMenu()
    void setWorkspacePath(null)
  }

  /** 权限档位与右栏共用同一套 patch，切换后继续保持 Agent 与工作区。 */
  const pickPermission = (next: 'ask' | 'edit' | 'auto') => {
    closeMenu()
    void updateSessionConfig(patchOf(next))
  }

  return (
    <div className="composer-deck-row">
      <div className="composer-deck-row__lead">
        <BaseButton
          ref={groupRef}
          type="button"
          className={`composer-picker${active ? ' composer-picker--agent' : ''}${menu === 'group' ? ' is-open' : ''}`}
          aria-haspopup="menu"
          aria-expanded={menu === 'group'}
          title={active ? `工作区：${workspacePath}` : '选择目录：自动按目录归类并开启 Agent'}
          onClick={() => setMenu((value) => (value === 'group' ? null : 'group'))}
        >
          <FolderIcon size={16} />
          <span className="composer-picker__label">
            {currentGroup || (active ? folderLabel(workspacePath) : '') || '选择分组'}
          </span>
          <ChevronDownIcon size={14} />
        </BaseButton>

        <Popover
          open={menu === 'group'}
          anchorRef={groupRef}
          onClose={closeMenu}
          width={296}
          className="composer-picker__pop"
        >
          <ComposerGroupMenu
            active={active}
            busy={busy}
            currentGroup={currentGroup}
            workspacePath={workspacePath}
            onPickRecent={(path) => void pickRecent(path)}
            onPickLocalFolder={() => void pickLocalFolder()}
            onRemoveWorkspace={removeWorkspace}
          />
        </Popover>

        {active ? (
          <>
            <span className="composer-deck-row__sep" aria-hidden />
            <BaseButton
              ref={permissionRef}
              type="button"
              className={`composer-picker composer-picker--perm${menu === 'permission' ? ' is-open' : ''}`}
              aria-haspopup="menu"
              aria-expanded={menu === 'permission'}
              title={`本地权限：${currentMode.label} — ${currentMode.hint}`}
              onClick={() => setMenu((value) => (value === 'permission' ? null : 'permission'))}
            >
              <ShieldIcon size={16} />
              <span className="composer-picker__label">{currentMode.chip}</span>
              <ChevronDownIcon size={14} />
            </BaseButton>

            <Popover
              open={menu === 'permission'}
              anchorRef={permissionRef}
              onClose={closeMenu}
              width={296}
              className="composer-picker__pop"
            >
              <ComposerPermissionMenu mode={mode} onPick={pickPermission} />
            </Popover>
          </>
        ) : null}
      </div>
    </div>
  )
}
