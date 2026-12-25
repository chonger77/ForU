import { useEffect, useRef, useState } from 'react'
import { open } from '@tauri-apps/plugin-dialog'
import {
  BookIcon,
  CheckIcon,
  FileTextIcon,
  FolderIcon,
  GlobeIcon,
  ImageIcon,
  PaperclipIcon,
  SparklesIcon,
  TrashIcon,
  UserIcon,
  WrenchIcon,
  ZapIcon,
} from '../ui/icons'
import { MenuItem, MenuLabel, MenuSeparator, Popover } from '../ui/Popover'
import { ConfirmDialog } from '../ui/Dialog'
import { errorMessage, ipc } from '../../lib/ipc'
import { modelSupports } from '../../lib/capabilities'
import { useChatStore } from '../../stores/chat'
import { useLibraryStore } from '../../stores/library'
import { useModelsStore } from '../../stores/models'
import { DEFAULT_QUICK_PROMPTS, useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { ROLE_PRESETS } from '../../lib/roles'
import { useActiveRole } from '../../lib/useActiveRole'
import { BaseButton } from "../ui/BaseButton"

type View = 'root' | 'add' | 'files' | 'library' | 'roles' | 'modes' | 'skills'

/** 体积显示：KB / MB / GB。 */
function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`
}

/**
 * 输入框的「+」菜单：所有能往本轮对话里加东西的入口都收在这里。
 *
 * 结构对齐参考设计的一级分类：
 * - 添加文件：本地文件 / 本地文件夹 / 资料库 / 图片；
 * - 引用对话中的文件：已在会话里索引过的附件；
 * - 截图提问；
 * - 模式 / 专家 / 技能：分别对应行为模式、角色预设、快捷提示词。
 *
 * 二级内容用同一个浮层切换视图，不叠第二层浮层，避免贴边时定位跑偏。
 */
export function ComposerAddMenu({
  onPickFile,
  onPickFolder,
  onPickImages,
  onScreenshot,
  onUsePrompt,
}: {
  onPickFile: () => void
  onPickFolder: () => void
  onPickImages: () => void
  onScreenshot: () => void
  /** 技能（快捷提示词）被选中：把内容填进输入框。 */
  onUsePrompt: (text: string) => void
}) {
  const [open_, setOpen] = useState(false)
  const [view, setView] = useState<View>('root')
  const [pendingDeleteLibrary, setPendingDeleteLibrary] = useState<{ id: string; name: string } | null>(null)
  const [pendingRole, setPendingRole] = useState<{ id: string; label: string; prompt: string } | null>(null)
  const anchorRef = useRef<HTMLButtonElement>(null)

  const attachments = useChatStore((s) => s.attachments)
  const stagedIds = useChatStore((s) => s.stagedAttachmentIds)
  const toggleStagedAttachment = useChatStore((s) => s.toggleStagedAttachment)
  const stageAllAttachments = useChatStore((s) => s.stageAllAttachments)
  const clearStagedAttachments = useChatStore((s) => s.clearStagedAttachments)
  const sessionConfig = useChatStore((s) => s.sessionConfig)
  const updateSessionConfig = useChatStore((s) => s.updateSessionConfig)

  const libraryItems = useLibraryStore((s) => s.items)
  const libraryLoad = useLibraryStore((s) => s.load)
  const libraryImport = useLibraryStore((s) => s.importPaths)
  const libraryRemove = useLibraryStore((s) => s.remove)
  const libraryAttach = useLibraryStore((s) => s.attachToSession)

  const toast = useUiStore((s) => s.toast)
  const quickPrompts = useSettingsStore((s) => s.settings.quickPrompts)

  // 图四：联网搜索 / 工具调用两个本轮开关从顶栏收进「+」菜单。
  const engine = useModelsStore((s) => s.engine)
  const setEngine = useModelsStore((s) => s.setEngine)
  const searchEnabled = useSettingsStore((s) => s.settings.searchEnabled)
  const supportsTools = modelSupports(engine.capabilities, 'tools')
  const toolsOn = engine.capabilities.tools
  const toolsUnavailable = engine.state === 'ready' && !supportsTools

  const toggleSearch = () => {
    const next = !searchEnabled
    void useSettingsStore.getState().save({ searchEnabled: next }).then(() => toast(
      next && toolsUnavailable ? 'info' : 'success',
      next && toolsUnavailable
        ? '已开启联网搜索，但当前模型不可调用工具，将降级为提示词注入'
        : next ? '已开启联网搜索' : '已关闭联网搜索',
    )).catch(() => toast('error', '切换联网搜索失败'))
  }

  const toggleTools = async () => {
    if (engine.state !== 'ready') {
      toast('info', '请先加载模型再设置工具调用')
      return
    }
    const next = { ...engine.capabilities, tools: !engine.capabilities.tools }
    try {
      const status = await ipc.engineSetCapabilities(next)
      setEngine(status)
      toast('success', next.tools ? '已开启工具调用' : '已关闭工具调用')
    } catch (error) {
      toast('error', `切换工具调用失败：${errorMessage(error)}`)
    }
  }

  const close = () => {
    setOpen(false)
    setView('root')
  }

  const { roleId } = useActiveRole(sessionConfig?.systemPrompt)
  const behaviorMode = sessionConfig?.behaviorMode ?? ''
  const prompts = quickPrompts?.length ? quickPrompts : DEFAULT_QUICK_PROMPTS

  // 打开资料库视图时才拉列表：菜单不常开，不值得每次都读一遍磁盘。
  useEffect(() => {
    if (view === 'library') void libraryLoad()
  }, [view, libraryLoad])

  const importLibraryFiles = async () => {
    try {
      const selected = await open({
        multiple: true,
        directory: false,
        filters: [
          {
            name: '可入库文件与图片',
            extensions: [
              'txt', 'md', 'markdown', 'json', 'csv', 'log', 'toml', 'yaml', 'yml',
              'rs', 'ts', 'tsx', 'js', 'jsx', 'py', 'go', 'java', 'c', 'h', 'cpp', 'css', 'html',
              'pdf', 'png', 'jpg', 'jpeg', 'gif', 'webp',
            ],
          },
        ],
      })
      const paths = Array.isArray(selected) ? selected : selected ? [selected] : []
      if (paths.length === 0) return
      const count = await libraryImport(paths)
      toast('success', count > 0 ? `已导入 ${count} 个文件到资料库` : '这些文件已在资料库里')
    } catch (error) {
      toast('error', `导入资料库失败：${error instanceof Error ? error.message : String(error)}`)
    }
  }

  const importLibraryFolder = async () => {
    try {
      const selected = await open({ multiple: false, directory: true })
      if (typeof selected !== 'string') return
      const count = await libraryImport([selected])
      toast('success', count > 0 ? `已导入 ${count} 个文件到资料库` : '该文件夹里没有可入库的文件')
    } catch (error) {
      toast('error', `导入文件夹失败：${error instanceof Error ? error.message : String(error)}`)
    }
  }

  const attachLibraryItem = async (id: string, name: string) => {
    try {
      await libraryAttach(id)
      toast('success', `已引用「${name}」到当前对话`)
    } catch (error) {
      toast('error', `引用失败：${error instanceof Error ? error.message : String(error)}`)
    }
  }

  const removeLibraryItem = async (id: string, name: string) => {
    try {
      await libraryRemove(id)
      toast('success', `已从资料库移除「${name}」`)
    } catch (error) {
      toast('error', `移除失败：${error instanceof Error ? error.message : String(error)}`)
    }
  }

  return (
    <>
      <BaseButton
        ref={anchorRef}
        type="button"
        className={`composer__add${open_ ? ' composer__add--open' : ''}`}
        aria-label="添加内容"
        aria-expanded={open_}
        aria-haspopup="menu"
        title="添加内容"
        onClick={() => { setOpen((v) => !v); setView('root') }}
      >
        <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
          <path d="M8 3.5v9M3.5 8h9" />
        </svg>
      </BaseButton>

      <Popover open={open_} anchorRef={anchorRef} onClose={close} width={272} className="popover--menu">
        {view === 'root' ? (
          <>
            <MenuLabel>本轮能力</MenuLabel>
            <MenuItem
              icon={<GlobeIcon size={14} />}
              label="联网搜索"
              hint={searchEnabled ? '已开启' : '关闭'}
              active={searchEnabled}
              trailing={searchEnabled ? <CheckIcon size={12} /> : undefined}
              onClick={toggleSearch}
            />
            <MenuItem
              icon={<WrenchIcon size={14} />}
              label="工具调用"
              hint={toolsUnavailable ? '模型不支持' : toolsOn ? '已开启' : '关闭'}
              active={toolsOn && !toolsUnavailable}
              trailing={toolsOn && !toolsUnavailable ? <CheckIcon size={12} /> : undefined}
              onClick={() => void toggleTools()}
            />
            <MenuSeparator />
            <MenuLabel>添加到对话</MenuLabel>
            <MenuItem
              icon={<PaperclipIcon size={14} />}
              label="添加文件…"
              hint="本地 / 资料库"
              onClick={() => setView('add')}
            />
            <MenuItem
              icon={<FileTextIcon size={14} />}
              label="引用对话中的文件…"
              hint={attachments.length > 0 ? `${attachments.length} 个` : '暂无'}
              onClick={() => setView('files')}
            />
            <MenuItem icon={<ImageIcon size={14} />} label="粘贴截图提问" hint="⌘V / Ctrl+V" onClick={() => { close(); onScreenshot() }} />
            <MenuSeparator />
            <MenuItem
              icon={<ZapIcon size={14} />}
              label="模式…"
              hint={behaviorMode === 'custom' ? '自定义参数' : behaviorMode === 'native' ? '原生默认' : '跟随全局'}
              onClick={() => setView('modes')}
            />
            <MenuItem
              icon={<UserIcon size={14} />}
              label="专家…"
              hint={roleId ? ROLE_PRESETS.find((r) => r.id === roleId)?.label : '未设置'}
              onClick={() => setView('roles')}
            />
            <MenuItem icon={<SparklesIcon size={14} />} label="技能…" hint="快捷提示词" onClick={() => setView('skills')} />
          </>
        ) : null}

        {view === 'add' ? (
          <>
            <MenuLabel>添加文件</MenuLabel>
            <MenuItem icon={<PaperclipIcon size={14} />} label="本地文件…" hint="随消息发送" onClick={() => { close(); onPickFile() }} />
            <MenuItem icon={<FolderIcon size={14} />} label="本地文件夹…" hint="索引进本轮上下文" onClick={() => { close(); onPickFolder() }} />
            <MenuItem icon={<BookIcon size={14} />} label="资料库…" hint="跨会话复用" onClick={() => setView('library')} />
            <MenuItem icon={<ImageIcon size={14} />} label="图片…" hint="随消息发送" onClick={() => { close(); onPickImages() }} />
            <MenuSeparator />
            <MenuItem label="返回" onClick={() => setView('root')} />
          </>
        ) : null}

        {view === 'files' ? (
          <>
            <MenuLabel>引用对话中的文件</MenuLabel>
            {attachments.length === 0 ? (
              <div className="popover__empty">本会话还没有索引过的文件。先用「本地文件」添加。</div>
            ) : (
              <>
              <BaseButton
                type="button"
                className="popover__item"
                onClick={() => {
                  // 全部已选则一键清空，否则一次性全选——文件多时免去逐个点击。
                  if (stagedIds.length === attachments.length) clearStagedAttachments()
                  else stageAllAttachments()
                }}
              >
                <span className="popover__check">{stagedIds.length === attachments.length ? '✓' : ''}</span>
                <span className="popover__item-label">
                  {stagedIds.length === attachments.length ? '取消全选' : '全选文件'}
                </span>
                <span className="popover__item-hint">{stagedIds.length}/{attachments.length}</span>
              </BaseButton>
              <MenuSeparator />
              {attachments.map((item) => {
                const checked = stagedIds.includes(item.id)
                return (
                  <BaseButton
                    key={item.id}
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={checked}
                    className={`popover__item${checked ? ' popover__item--active' : ''}`}
                    onClick={() => toggleStagedAttachment(item.id)}
                  >
                    <span className="popover__check">{checked ? '✓' : ''}</span>
                    <span className="popover__item-label">{item.name}</span>
                    <span className="popover__item-hint">{item.chunkCount} 段</span>
                  </BaseButton>
                )
              })}
              </>
            )}
            <MenuSeparator />
            <MenuItem label="返回" onClick={() => setView('root')} />
          </>
        ) : null}

        {view === 'library' ? (
          <>
            <MenuLabel>资料库</MenuLabel>
            <MenuItem icon={<PaperclipIcon size={14} />} label="导入文件…" onClick={() => void importLibraryFiles()} />
            <MenuItem icon={<FolderIcon size={14} />} label="导入文件夹…" onClick={() => void importLibraryFolder()} />
            <MenuSeparator />
            {libraryItems.length === 0 ? (
              <div className="popover__empty">资料库还是空的。导入后可在任意会话里直接引用。</div>
            ) : (
              libraryItems.map((item) => (
                <div key={item.id} className="popover__row">
                  <BaseButton
                    type="button"
                    role="menuitem"
                    className="popover__item popover__item--grow"
                    title={`引用到当前对话：${item.name}`}
                    onClick={() => void attachLibraryItem(item.id, item.name)}
                  >
                    <span className="popover__item-icon"><FileTextIcon size={14} /></span>
                    <span className="popover__item-label">{item.name}</span>
                    <span className="popover__item-hint">{formatSize(item.sizeBytes)}</span>
                  </BaseButton>
                  <BaseButton
                    type="button"
                    className="popover__row-action"
                    aria-label={`从资料库移除 ${item.name}`}
                    title="从资料库移除"
                    onClick={() => setPendingDeleteLibrary({ id: item.id, name: item.name })}
                  >
                    <TrashIcon size={12} />
                  </BaseButton>
                </div>
              ))
            )}
            <MenuSeparator />
            <MenuItem label="返回" onClick={() => setView('add')} />
          </>
        ) : null}

        {view === 'roles' ? (
          <>
            <MenuLabel>专家</MenuLabel>
            {ROLE_PRESETS.map((role) => (
              <MenuItem
                key={role.id}
                icon={<UserIcon size={14} />}
                label={role.label}
                hint={role.tag}
                active={role.id === roleId}
                onClick={() => {
                  const currentPrompt = sessionConfig?.systemPrompt?.trim() ?? ''
                  const customPrompt = currentPrompt.length > 0
                    && !ROLE_PRESETS.some((preset) => preset.prompt === currentPrompt)
                  if (customPrompt && role.id !== roleId) {
                    setPendingRole({ id: role.id, label: role.label, prompt: role.prompt })
                  } else {
                    void updateSessionConfig({ systemPrompt: role.prompt })
                  }
                  close()
                }}
              />
            ))}
            <MenuSeparator />
            <MenuItem label="返回" onClick={() => setView('root')} />
          </>
        ) : null}

        {view === 'modes' ? (
          <>
            <MenuLabel>模式</MenuLabel>
            <MenuItem
              label="跟随全局"
              active={behaviorMode === ''}
              onClick={() => { void updateSessionConfig({ behaviorMode: '' }); close() }}
            />
            <MenuItem
              label="原生默认"
              hint="模型自适应"
              active={behaviorMode === 'native'}
              onClick={() => { void updateSessionConfig({ behaviorMode: 'native' }); close() }}
            />
            <MenuItem
              label="自定义参数"
              hint="手动调温度等"
              active={behaviorMode === 'custom'}
              onClick={() => { void updateSessionConfig({ behaviorMode: 'custom' }); close() }}
            />
            <MenuSeparator />
            <MenuItem label="返回" onClick={() => setView('root')} />
          </>
        ) : null}

        {view === 'skills' ? (
          <>
            <MenuLabel>技能 · 快捷提示词</MenuLabel>
            {prompts.map((prompt) => (
              <MenuItem
                key={prompt.id}
                icon={<SparklesIcon size={14} />}
                label={prompt.label}
                hint={prompt.prompt.slice(0, 18)}
                onClick={() => {
                  onUsePrompt(prompt.prompt)
                  close()
                }}
              />
            ))}
            <MenuSeparator />
            <MenuItem label="返回" onClick={() => setView('root')} />
          </>
        ) : null}
      </Popover>

      <ConfirmDialog
        open={pendingDeleteLibrary !== null}
        onOpenChange={(next) => { if (!next) setPendingDeleteLibrary(null) }}
        title="从资料库删除文件？"
        description={`将删除资料库中的「${pendingDeleteLibrary?.name ?? ''}」及其索引，已发送的历史消息不受影响。`}
        confirmText="删除"
        onConfirm={async () => {
          if (pendingDeleteLibrary) await removeLibraryItem(pendingDeleteLibrary.id, pendingDeleteLibrary.name)
          setPendingDeleteLibrary(null)
        }}
      />

      <ConfirmDialog
        open={pendingRole !== null}
        onOpenChange={(next) => { if (!next) setPendingRole(null) }}
        title="切换专家会覆盖自定义系统提示词？"
        description={`当前会话有自定义系统提示词，切换到「${pendingRole?.label ?? ''}」将替换它。若需保留，请先复制现有提示词。`}
        confirmText="切换专家"
        destructive={false}
        tone="warning"
        onConfirm={async () => {
          if (pendingRole) await updateSessionConfig({ systemPrompt: pendingRole.prompt })
          setPendingRole(null)
        }}
      />
    </>
  )
}
