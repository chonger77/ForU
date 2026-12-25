import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import { save } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc, startWindowDrag } from '../../lib/ipc'
import { timeAgo } from '../../lib/utils'
import { createNewSession } from '../../lib/newSession'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { pushEscHandler, useUiStore } from '../../stores/ui'
import {
  ActivityIcon,
  BoxIcon,
  BranchIcon,
  ChatPlusIcon,
  CheckIcon,
  ChevronDownIcon,
  DownloadIcon,
  FolderIcon,
  GlobeIcon,
  MoreIcon,
  MultiSelectIcon,
  PanelLeftIcon,
  PlusIcon,
  SearchIcon,
  SortIcon,
  SettingsIcon,
  TrashIcon,
  WrenchIcon,
  XIcon,
  ZapIcon,
} from '../ui/icons'
import { Button, IconButton } from '../ui/primitives'
import { AnimatedBadge } from '../../motion'
import { ConfirmDialog, Dialog } from '../ui/Dialog'
import { SessionContextMenu } from './SessionContextMenu'
import { Tooltip } from '../ui/Tooltip'
import { BaseButton } from "../ui/BaseButton"

/** 最近会话默认只展示前 N 条，其余折叠在「查看更多」里。 */
const RECENT_LIMIT = 8
/** 分组默认展开的会话条数：超出后显示「加载更多」，避免一个文件夹占满整屏。 */
const GROUP_PREVIEW = 6

/** 会话行高估算：模块级常量函数，保持虚拟器选项引用稳定。 */
const estimateRowSize = () => 36

/** 底部 Dock 六个图标统一描边与尺寸，避免不同图标视觉密度忽轻忽重。 */
const DOCK_ICON = { size: 16, strokeWidth: 1.6 } as const

type Session = ReturnType<typeof useChatStore.getState>['sessions'][number]

/**
 * 侧栏（重构版）
 *
 * 结构自上而下，每个功能区独占一行，不把图标塞进标题行：
 *   chrome（红绿灯留白 + 收起）
 *   → 品牌（产品图标 + ForU 名称）
 *   → 新对话（主按钮，整行）
 *   → 搜索（整行，常驻）
 *   → 批量操作条（仅多选态出现）
 *   → 普通对话 / 分组 两个分区
 *   → 底部 6 图标 Dock
 *
 * 分组父行 hover 直接给「在此新建对话」按钮，其余操作收进 ⋯ 菜单。
 */
export function Sidebar({
  flyout = false,
  closing = false,
  onExitEnd,
}: {
  flyout?: boolean
  closing?: boolean
  onExitEnd?: () => void
}) {
  const sessions = useChatStore((s) => s.sessions)
  const folderTags = useChatStore((s) => s.folderTags)
  const currentId = useChatStore((s) => s.currentId)
  const selectSession = useChatStore((s) => s.selectSession)
  const forkSession = useChatStore((s) => s.forkSession)
  const renameSession = useChatStore((s) => s.renameSession)
  const deleteSession = useChatStore((s) => s.deleteSession)
  const deleteSessions = useChatStore((s) => s.deleteSessions)
  const loadSessions = useChatStore((s) => s.loadSessions)
  const loadMoreSessions = useChatStore((s) => s.loadMoreSessions)
  const sessionsHasMore = useChatStore((s) => s.sessionsHasMore)
  const tagSessionFolder = useChatStore((s) => s.tagSessionFolder)
  const untagSessionFolder = useChatStore((s) => s.untagSessionFolder)
  const renameFolder = useChatStore((s) => s.renameFolder)
  const deleteFolder = useChatStore((s) => s.deleteFolder)

  const setSidebarHover = useUiStore((s) => s.setSidebarHover)
  const sidebarOpen = useUiStore((s) => s.sidebarOpen)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const setView = useUiStore((s) => s.setView)
  const view = useUiStore((s) => s.view)
  const toast = useUiStore((s) => s.toast)
  const searchFocusTick = useUiStore((s) => s.searchFocusTick)
  const selectMode = useUiStore((s) => s.selectMode)
  const selectedSessionIds = useUiStore((s) => s.selectedSessionIds)
  const enterSelectMode = useUiStore((s) => s.enterSelectMode)
  const exitSelectMode = useUiStore((s) => s.exitSelectMode)
  const toggleSessionSelected = useUiStore((s) => s.toggleSessionSelected)
  // 保留 Set 视图便于 O(1) 查表；唯一数据源仍是 ui store。
  const selected = new Set(selectedSessionIds)
  // 底部 Dock 角标：进行中的下载数与引擎异常状态。
  const activeDownloads = useModelsStore((s) => {
    let n = 0
    for (const item of Object.values(s.downloads)) {
      if (item.status !== 'done' && item.status !== 'cancelled' && item.status !== 'error') n += 1
    }
    return n
  })
  const engineState = useModelsStore((s) => s.engine.state)
  const dockTaskCounts = useUiStore((s) => s.dockTaskCounts)
  const dockHealth = useUiStore((s) => s.dockHealth)
  const searchRef = useRef<HTMLInputElement>(null)

  const [query, setQuery] = useState('')
  /** 搜索平时只是一个图标（在 chrome 右侧），点开或 ⌘K 才展开成一行输入。 */
  const [searchOpen, setSearchOpen] = useState(false)
  const closeSearch = () => { setQuery(''); setSearchOpen(false) }
  const [recentOpen, setRecentOpen] = useState(true)
  const [showAllRecent, setShowAllRecent] = useState(false)
  // 分组默认折叠、按需展开：避免分组内成百上千条会话一次性渲染。
  const [expandedGroups, setExpandedGroups] = useState<Set<string>>(() => new Set())
  /** 文件夹级操作：更多菜单、增删改、以及「加载更多」的展开状态。 */
  const [groupMenu, setGroupMenu] = useState<string | null>(null)
  const [pendingDissolveGroup, setPendingDissolveGroup] = useState<string | null>(null)
  const [renaming, setRenaming] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const [showAllGroups, setShowAllGroups] = useState<Set<string>>(() => new Set())
  /** 「普通对话」标题行右侧直接放多选 / 排序两个图标，点击即生效，不再经过弹框。 */
  const [asc, setAsc] = useState(false)
  const [renameId, setRenameId] = useState<string | null>(null)
  const [renameText, setRenameText] = useState('')
  const [renameBusy, setRenameBusy] = useState(false)
  const [renameError, setRenameError] = useState('')

  const submitRename = async () => {
    if (!renameId || renameBusy) return
    const title = renameText.trim()
    if (!title) { setRenameError('标题不能为空'); return }
    setRenameBusy(true)
    setRenameError('')
    try {
      await renameSession(renameId, title)
      setRenameId(null)
    } catch (error) {
      setRenameError(`重命名失败：${errorMessage(error)}`)
    } finally {
      setRenameBusy(false)
    }
  }
  const [deleteId, setDeleteId] = useState<string | null>(null)
  const [batchDeleteOpen, setBatchDeleteOpen] = useState(false)
  // 会话操作菜单：右击会话行或点「⋯」都会打开同一份菜单。
  const [menu, setMenu] = useState<{ session: Session; at: { x: number; y: number } | null } | null>(null)
  const menuAnchorRef = useRef<HTMLElement | null>(null)

  useEffect(() => {
    if (searchFocusTick === 0) return
    setSearchOpen(true)
    window.setTimeout(() => searchRef.current?.focus(), 0)
  }, [searchFocusTick])

  // 分组 ⋯ 菜单：外部点击或 Esc 关闭，避免菜单悬空不消失。
  useEffect(() => {
    if (!groupMenu) return
    const onDown = (event: MouseEvent) => {
      if (event.target instanceof Element && event.target.closest('.rail-menu, .rail-group__actions')) return
      setGroupMenu(null)
    }
    window.addEventListener('mousedown', onDown)
    const popEsc = pushEscHandler(() => { setGroupMenu(null); return true })
    return () => {
      window.removeEventListener('mousedown', onDown)
      popEsc()
    }
  }, [groupMenu])

  // 搜索交给后端 FTS：本地只保留最近 300 条，第 301 条之后的会话必须靠后端检索。
  useEffect(() => {
    const keyword = query.trim()
    const timer = window.setTimeout(() => {
      // 传空串表示显式清空搜索；无参调用用于保持当前搜索态。
      void loadSessions(keyword)
    }, keyword ? 220 : 0)
    return () => window.clearTimeout(timer)
  }, [query, loadSessions])

  const ordered = useMemo(() => {
    return [...sessions].sort((a, b) => (asc ? a.updatedAt - b.updatedAt : b.updatedAt - a.updatedAt))
  }, [sessions, asc])

  // 派生分支聚合：把同源会话紧挨父会话排列，便于在多个分支间快速切换。
  const clustered = useMemo(() => {
    const byParent = new Map<string, Session[]>()
    for (const s of ordered) {
      if (!s.parentSessionId) continue
      const bucket = byParent.get(s.parentSessionId) ?? []
      bucket.push(s)
      byParent.set(s.parentSessionId, bucket)
    }
    const out: Session[] = []
    const emitted = new Set<string>()
    for (const s of ordered) {
      if (emitted.has(s.id)) continue
      out.push(s)
      emitted.add(s.id)
      const emitChildren = (parentId: string) => {
        for (const child of byParent.get(parentId) ?? []) {
          if (emitted.has(child.id)) continue
          out.push(child)
          emitted.add(child.id)
          emitChildren(child.id)
        }
      }
      emitChildren(s.id)
    }
    for (const s of ordered) if (!emitted.has(s.id)) out.push(s)
    return out
  }, [ordered])

  const displayOrdered = query ? ordered : clustered
  // 已归入分组的会话不再出现在「普通对话」：同一条会话双重占位是列表噪音的主因。
  const ungrouped = useMemo(
    () => displayOrdered.filter((session) => !folderTags[session.id]),
    [displayOrdered, folderTags],
  )
  const recent = showAllRecent || query ? displayOrdered : ungrouped.slice(0, RECENT_LIMIT)
  const hiddenCount = Math.max(0, (query ? ordered.length : ungrouped.length) - recent.length)

  const grouped = useMemo(() => {
    const map = new Map<string, Session[]>()
    for (const session of ordered) {
      const folder = folderTags[session.id]
      if (!folder) continue
      const bucket = map.get(folder) ?? []
      bucket.push(session)
      map.set(folder, bucket)
    }
    return [...map.entries()]
      .map(([name, items]) => ({ name, items }))
      .sort((a, b) => (b.items[0]?.updatedAt ?? 0) - (a.items[0]?.updatedAt ?? 0))
  }, [ordered, folderTags])

  /** 已有分组名：会话右键菜单里的「移动到分组」用。 */
  const groupNames = useMemo(
    () => [...new Set(Object.values(folderTags).filter(Boolean))],
    [folderTags],
  )

  const rows = useMemo(() => recent.map((session) => ({ session })), [recent])
  const virtualize = rows.length > 60
  const listRef = useRef<HTMLDivElement>(null)
  const getItemKey = useCallback((index: number) => rows[index]?.session.id ?? index, [rows])
  // eslint-disable-next-line react-hooks/incompatible-library -- TanStack Virtual 返回的稳定实例不会造成 stale UI
  const rowVirtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => listRef.current,
    estimateSize: estimateRowSize,
    overscan: 10,
    getItemKey,
  })

  /** 收起态下点击任意条目：动作成功（未被离开守卫拦截）才收起悬浮侧栏。 */
  const dismiss = () => { if (flyout) setSidebarHover(false) }
  const navigate = <T extends () => boolean | void>(action: T) => {
    const ok = action() !== false
    if (ok) dismiss()
    return ok
  }

  // 点击历史会话必须切回对话视图，否则停留在模型/设置/诊断页。
  const pickSession = (id: string) => navigate(() => {
    if (!setView('chat')) return false
    void selectSession(id)
  })
  const startNew = () => navigate(() => {
    if (!setView('chat')) return false
    void createNewSession()
  })

  const toggleGroup = (name: string) => setExpandedGroups((prev) => {
    const next = new Set(prev)
    if (next.has(name)) next.delete(name)
    else next.add(name)
    return next
  })

  const humanizeName = (name: string) => {
    const parts = name.split(/[\\/]/).filter(Boolean)
    return parts[parts.length - 1] || name
  }

  /** 在指定文件夹里新建对话：新会话直接归到该分组，并展开分组让用户看到。 */
  const newChatInGroup = async (name: string) => {
    setGroupMenu(null)
    setExpandedGroups((prev) => new Set(prev).add(name))
    if (!navigate(() => setView('chat'))) return
    // 分组标签以用户点击的分组为准，不被目录名自动标签覆盖。
    await createNewSession({ groupName: name })
  }

  const startRename = (name: string) => {
    setGroupMenu(null)
    setRenameDraft(humanizeName(name))
    setRenaming(name)
  }

  const commitRename = (from: string) => {
    if (renaming !== from) return
    const next = renameDraft.trim()
    setRenaming(null)
    if (next && next !== from) renameFolder(from, next)
  }

  const exportOne = async (id: string) => {
    const session = sessions.find((s) => s.id === id)
    try {
      const target = await save({
        defaultPath: `${(session?.title ?? '对话').replace(/[\\/:*?"<>|]/g, '_')}.md`,
        filters: [{ name: 'Markdown', extensions: ['md'] }],
      })
      if (target) {
        await ipc.exportSessionSave(id, target)
        toast('success', '对话已导出')
      }
    } catch (error) {
      toast('error', `导出失败：${errorMessage(error)}`)
    }
  }

  const exportSelected = async () => {
    const ids = [...selected]
    if (ids.length === 0) return
    try {
      const target = await save({
        defaultPath: `ForU-对话导出-${ids.length}个.md`,
        filters: [{ name: 'Markdown', extensions: ['md'] }],
      })
      if (!target) return
      const exported = await ipc.exportSessionsBatchSave(ids, target)
      toast(exported === ids.length ? 'success' : 'info',
        exported === ids.length
          ? `已将 ${exported} 个对话合并导出到单个文件`
          : `已导出 ${exported}/${ids.length} 个对话，部分会话读取失败`)
    } catch (error) {
      toast('error', `批量导出失败：${errorMessage(error)}`)
    }
  }

  const openRename = (id: string, title: string) => { setRenameId(id); setRenameText(title) }

  const renderSession = (session: Session, nested = false) => (
    <div
      key={`${nested ? 'g' : 'r'}-${session.id}`}
      className={`rail-item${session.id === currentId ? ' rail-item--active' : ''}${
        selectMode && selected.has(session.id) ? ' rail-item--selected' : ''
      }${nested ? ' rail-item--nested' : ''}`}
      onContextMenu={(event) => {
        if (selectMode) return
        event.preventDefault()
        menuAnchorRef.current = event.currentTarget
        setMenu({ session, at: { x: event.clientX, y: event.clientY } })
      }}
    >
      <BaseButton
        type="button"
        className="rail-item__main"
        aria-current={session.id === currentId ? 'true' : undefined}
        aria-pressed={selectMode ? selected.has(session.id) : undefined}
        title={`${session.title}${session.lastMessage ? ` — ${session.lastMessage}` : ''}`}
        onClick={() => { if (selectMode) toggleSessionSelected(session.id); else pickSession(session.id) }}
      >
        {selectMode ? (
          <span className={`checkbox${selected.has(session.id) ? ' checkbox--checked' : ''}`}>
            {selected.has(session.id) ? <CheckIcon size={12} /> : null}
          </span>
        ) : null}
        {session.parentSessionId ? <BranchIcon size={12} className="rail-item__branch" /> : null}
        <span className="rail-item__title">{session.title}</span>
      </BaseButton>
      {/* 时间与「⋯」共用右侧同一个位置：悬浮时时间淡出、按钮淡入；
          「⋯」是主按钮的兄弟控件，不再产生嵌套 button。 */}
      <span className="rail-item__tail">
        <span className="rail-item__time">{timeAgo(session.updatedAt)}</span>
        {!selectMode ? (
          <BaseButton
            type="button"
            className="rail-item__more"
            aria-label={`${session.title} 的更多操作`}
            title="更多操作（也可直接右击会话）"
            onClick={(event) => {
              event.stopPropagation()
              menuAnchorRef.current = event.currentTarget
              setMenu({ session, at: null })
            }}
          >
            <MoreIcon size={12} />
          </BaseButton>
        ) : null}
      </span>
    </div>
  )

  return (
    <aside
      className={`rail${flyout ? ' rail--flyout' : ''}${closing ? ' rail--closing' : ''}`}
      onAnimationEnd={(event) => {
        if (closing && event.animationName.includes('fly-out')) onExitEnd?.()
      }}
    >
      <div className="rail__chrome" data-tauri-drag-region>
        {/* 搜索与收起/展开按钮同在顶栏左端一组，收起态展开按钮也在同一区域。 */}
        {/* 搜索：平时是图标，点开后在原位向左展开成输入框，不另起一行。 */}
        <div className={`rail__searchbox${searchOpen ? ' rail__searchbox--open' : ''}${flyout ? ' rail__searchbox--flyout' : ''}`}>
          {searchOpen ? (
            <span className="rail__searchbox-icon" aria-hidden><SearchIcon size={16} /></span>
          ) : (
            <Tooltip label="搜索会话（⌘K）">
              <BaseButton
                type="button"
                className="rail__searchbox-icon"
                aria-label="搜索会话"
                onClick={() => {
                  setSearchOpen(true)
                  window.setTimeout(() => searchRef.current?.focus(), 0)
                }}
              >
                <SearchIcon size={16} />
              </BaseButton>
            </Tooltip>
          )}
          {searchOpen ? (
            <>
              <input
                ref={searchRef}
                className="rail__searchbox-input"
                value={query}
                placeholder="搜索会话"
                aria-label="搜索会话"
                onChange={(event) => setQuery(event.target.value)}
                onKeyDown={(event) => { if (event.key === 'Escape') closeSearch() }}
              />
              <BaseButton type="button" className="rail__searchbox-clear" aria-label="关闭搜索" onClick={closeSearch}>
                <XIcon size={12} />
              </BaseButton>
            </>
          ) : null}
        </div>
        {!flyout ? (
          <Tooltip label="收起侧栏（⌘B）">
            <IconButton label="收起侧栏" aria-expanded={sidebarOpen} className="rail__chrome-btn" onClick={toggleSidebar}>
              <PanelLeftIcon size={16} />
            </IconButton>
          </Tooltip>
        ) : null}
        <span className="rail__chrome-drag" aria-hidden />
      </div>

      {/* 品牌行：红绿灯下方、新对话上方，图标与名称同属一条拖拽区。 */}
      <div className="rail__brand" data-tauri-drag-region onMouseDown={startWindowDrag}>
        <span className="rail__brand-mark" aria-hidden>
          <img src="/foru-avatar.png" alt="" />
        </span>
        <span className="rail__brand-name">ForU</span>
      </div>

      {/* 主操作区：新对话独占一行。 */}
      <div className="rail__actions">
        <BaseButton type="button" className="rail__new" onClick={startNew}>
          <ChatPlusIcon size={14} />
          <span>新对话</span>
          <kbd>⌘N</kbd>
        </BaseButton>
      </div>

      {/* 批量操作条：只在多选态出现，独占一行，替代把控件塞回标题行的做法。 */}
      {selectMode ? (
        <div className="rail__batch">
          <span className="rail__batch-count">{selected.size > 0 ? `已选 ${selected.size}` : '未选择'}</span>
          <span className="rail__batch-spacer" />
          <Tooltip label="导出所选">
            <IconButton
              label="导出所选"
              disabled={selected.size === 0}
              onClick={() => void exportSelected()}
            >
              <DownloadIcon size={12} />
            </IconButton>
          </Tooltip>
          <Tooltip label="删除所选">
            <IconButton label="删除所选" disabled={selected.size === 0} onClick={() => setBatchDeleteOpen(true)}>
              <TrashIcon size={14} />
            </IconButton>
          </Tooltip>
          <Tooltip label="退出多选">
            <IconButton label="退出多选" onClick={exitSelectMode}>
              <XIcon size={12} />
            </IconButton>
          </Tooltip>
        </div>
      ) : null}

      <div className="rail__scroll">
        <section className="rail-section">
          <div className="rail-section__head">
            <BaseButton
              type="button"
              className="rail-section__toggle"
              aria-expanded={recentOpen}
              onClick={() => setRecentOpen((v) => !v)}
            >
              <ChevronDownIcon size={12} className={`rail-section__chevron${recentOpen ? '' : ' is-collapsed'}`} />
              <span className="rail-section__title">普通对话</span>
            </BaseButton>
            <div className="rail-section__actions">
              <Tooltip label="多选会话">
                <BaseButton
                  type="button"
                  className="rail-icon-btn"
                  aria-label="多选会话"
                  onClick={enterSelectMode}
                >
                  <MultiSelectIcon size={14} />
                </BaseButton>
              </Tooltip>
              <Tooltip label={asc ? '排序：最早在前，点击改为最新在前' : '排序：最新在前，点击改为最早在前'}>
                <BaseButton
                  type="button"
                  className="rail-icon-btn"
                  aria-label="切换会话排序"
                  aria-pressed={asc}
                  onClick={() => setAsc((v) => !v)}
                >
                  <SortIcon size={14} />
                </BaseButton>
              </Tooltip>
            </div>
          </div>

          {recentOpen ? (
            <div className="rail__list" ref={listRef}>
              {rows.length === 0 ? (
                <div className="rail__empty">{query ? '没有匹配的会话' : '还没有会话'}</div>
              ) : virtualize ? (
                <div className="rail-list__spacer" style={{ height: rowVirtualizer.getTotalSize(), position: 'relative' }}>
                  {rowVirtualizer.getVirtualItems().map((row) => (
                    <div
                      key={row.key}
                      data-index={row.index}
                      ref={rowVirtualizer.measureElement}
                      className="rail-list__row"
                      style={{ position: 'absolute', top: 0, left: 0, width: '100%', transform: `translateY(${row.start}px)` }}
                    >
                      {renderSession(rows[row.index].session)}
                    </div>
                  ))}
                </div>
              ) : (
                rows.map((row) => <div key={row.session.id}>{renderSession(row.session)}</div>)
              )}
              {hiddenCount > 0 ? (
                <BaseButton type="button" className="rail-more" onClick={() => setShowAllRecent(true)}>
                  查看更多（{hiddenCount}）
                </BaseButton>
              ) : null}
              {showAllRecent && !query && ungrouped.length > RECENT_LIMIT ? (
                <BaseButton type="button" className="rail-more" onClick={() => setShowAllRecent(false)}>收起</BaseButton>
              ) : null}
              {/* 首屏已加载的 300 条之外还有更多会话时，翻页拉取，避免 300 条硬截断。 */}
              {sessionsHasMore ? (
                <BaseButton type="button" className="rail-more" onClick={() => void loadMoreSessions()}>
                  加载更多会话
                </BaseButton>
              ) : null}
            </div>
          ) : null}
        </section>

        {grouped.length > 0 && !query ? (
          <section className="rail-section">
            <div className="rail-section__head">
              <span className="rail-section__title rail-section__title--static">分组</span>
            </div>
            <div className="rail-groups">
              {grouped.map((group) => (
                <div
                  key={group.name}
                  className={`rail-group${groupMenu === group.name ? ' rail-group--menu' : ''}`}
                  onMouseLeave={() => { if (groupMenu === group.name) setGroupMenu(null) }}
                >
                  <div className="rail-group__head">
                    {renaming === group.name ? (
                      <input
                        className="rail-group__rename"
                        value={renameDraft}
                        autoFocus
                        aria-label="重命名分组"
                        onChange={(event) => setRenameDraft(event.target.value)}
                        onBlur={() => commitRename(group.name)}
                        onKeyDown={(event) => {
                          if (event.key === 'Enter') { event.preventDefault(); commitRename(group.name) }
                          if (event.key === 'Escape') { event.preventDefault(); setRenaming(null) }
                        }}
                      />
                    ) : (
                      <BaseButton
                        type="button"
                        className="rail-group__toggle"
                        title={group.name}
                        aria-expanded={expandedGroups.has(group.name)}
                        onClick={() => toggleGroup(group.name)}
                      >
                        <ChevronDownIcon
                          size={12}
                          className={`rail-group__chevron${expandedGroups.has(group.name) ? '' : ' is-collapsed'}`}
                          aria-hidden
                        />
                        <FolderIcon size={14} className="rail-group__icon" />
                        <span className="rail-group__name">{group.name}</span>
                      </BaseButton>
                    )}

                    {/* 父行直接给「在此新建对话」，其余次级操作收进 ⋯ 菜单。 */}
                    <div className="rail-group__actions">
                      <BaseButton
                        type="button"
                        className="rail-icon-btn"
                        aria-label={`在 ${group.name} 中新建对话`}
                        title="在此新建对话"
                        onClick={() => void newChatInGroup(group.name)}
                      >
                        <PlusIcon size={12} />
                      </BaseButton>
                      <BaseButton
                        type="button"
                        className="rail-icon-btn"
                        aria-label={`${group.name} 的更多操作`}
                        aria-haspopup="menu"
                        aria-expanded={groupMenu === group.name}
                        title="更多操作"
                        onClick={() => setGroupMenu(groupMenu === group.name ? null : group.name)}
                      >
                        <MoreIcon size={12} />
                      </BaseButton>
                    </div>
                  </div>

                  {groupMenu === group.name ? (
                    <div className="rail-menu" role="menu">
                      <BaseButton type="button" role="menuitem" onClick={() => startRename(group.name)}>
                        重命名分组
                      </BaseButton>
                      <BaseButton
                        type="button"
                        role="menuitem"
                        className="rail-menu__danger"
                        onClick={() => { setPendingDissolveGroup(group.name); setGroupMenu(null) }}
                      >
                        解散分组
                      </BaseButton>
                    </div>
                  ) : null}

                  {/* 子项只靠缩进表达层级，不再画竖向引导线。 */}
                  {expandedGroups.has(group.name) ? (
                    <div className="rail-group__children">
                      {(showAllGroups.has(group.name) ? group.items : group.items.slice(0, GROUP_PREVIEW)).map((session) => renderSession(session, true))}
                      {group.items.length > GROUP_PREVIEW && !showAllGroups.has(group.name) ? (
                        <BaseButton
                          type="button"
                          className="rail-more"
                          onClick={() => setShowAllGroups((prev) => new Set(prev).add(group.name))}
                        >
                          加载更多（{group.items.length - GROUP_PREVIEW}）
                        </BaseButton>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              ))}
            </div>
          </section>
        ) : null}
      </div>

      {/* 底部 Dock：前四项为日常工作，后两项为排障与全局设置，中间留一道轻分组线。 */}
      <nav className="rail__dock" aria-label="主导航">
        <Tooltip label={dockTaskCounts.approval > 0
          ? `Agent 任务 · ${dockTaskCounts.approval} 项待审批`
          : dockTaskCounts.running > 0 ? `Agent 任务 · ${dockTaskCounts.running} 项执行中` : 'Agent 任务'}>
          <BaseButton
            type="button"
            className={`rail-dock__btn${view === 'tasks' ? ' rail-dock__btn--active' : ''}`}
            aria-label="Agent 任务"
            aria-current={view === 'tasks' ? 'page' : undefined}
            onClick={() => navigate(() => setView('tasks'))}
          >
            <ZapIcon {...DOCK_ICON} />
            {dockTaskCounts.approval > 0 ? (
              <AnimatedBadge value={dockTaskCounts.approval} className="rail-dock__badge rail-dock__badge--warn" aria-label={`${dockTaskCounts.approval} 项待审批`}>
                {dockTaskCounts.approval > 9 ? '9+' : dockTaskCounts.approval}
              </AnimatedBadge>
            ) : dockTaskCounts.running > 0 ? (
              <AnimatedBadge value={dockTaskCounts.running} className="rail-dock__badge" aria-label={`${dockTaskCounts.running} 项执行中`}>
                {dockTaskCounts.running > 9 ? '9+' : dockTaskCounts.running}
              </AnimatedBadge>
            ) : null}
          </BaseButton>
        </Tooltip>
        <Tooltip label={activeDownloads > 0 ? `模型库 · ${activeDownloads} 项下载中` : '模型库'}>
          <BaseButton
            type="button"
            className={`rail-dock__btn${view === 'models' ? ' rail-dock__btn--active' : ''}`}
            aria-label="模型库"
            aria-current={view === 'models' ? 'page' : undefined}
            onClick={() => navigate(() => setView('models'))}
          >
            <BoxIcon {...DOCK_ICON} />
            {activeDownloads > 0 ? <AnimatedBadge value={activeDownloads} className="rail-dock__badge">{activeDownloads > 9 ? '9+' : activeDownloads}</AnimatedBadge> : null}
          </BaseButton>
        </Tooltip>
        <Tooltip label={engineState === 'error' || dockHealth.runtimes ? '运行时中心 · 有异常待处理' : '运行时中心'}>
          <BaseButton
            type="button"
            className={`rail-dock__btn${view === 'runtimes' ? ' rail-dock__btn--active' : ''}`}
            aria-label="运行时中心"
            aria-current={view === 'runtimes' ? 'page' : undefined}
            onClick={() => navigate(() => setView('runtimes'))}
          >
            <WrenchIcon {...DOCK_ICON} />
            {engineState === 'error' || dockHealth.runtimes ? <span className="rail-dock__dot" aria-hidden /> : null}
          </BaseButton>
        </Tooltip>
        <Tooltip label={dockHealth.mirrors ? '网络与换源 · 有异常待处理' : '网络与换源'}>
          <BaseButton
            type="button"
            className={`rail-dock__btn${view === 'mirrors' ? ' rail-dock__btn--active' : ''}`}
            aria-label="网络与换源"
            aria-current={view === 'mirrors' ? 'page' : undefined}
            onClick={() => navigate(() => setView('mirrors'))}
          >
            <GlobeIcon {...DOCK_ICON} />
            {dockHealth.mirrors ? <span className="rail-dock__dot" aria-hidden /> : null}
          </BaseButton>
        </Tooltip>

        <span className="rail-dock__divider" aria-hidden />

        <Tooltip label={dockHealth.diagnostics ? '诊断中心 · 有新问题' : '诊断中心'}>
          <BaseButton
            type="button"
            className={`rail-dock__btn${view === 'diagnostics' ? ' rail-dock__btn--active' : ''}`}
            aria-label="诊断中心"
            aria-current={view === 'diagnostics' ? 'page' : undefined}
            onClick={() => navigate(() => setView('diagnostics'))}
          >
            <ActivityIcon {...DOCK_ICON} />
            {dockHealth.diagnostics ? <span className="rail-dock__dot" aria-hidden /> : null}
          </BaseButton>
        </Tooltip>
        <Tooltip label="偏好设置（⌘,）">
          <BaseButton
            type="button"
            className={`rail-dock__btn${view === 'settings' ? ' rail-dock__btn--active' : ''}`}
            aria-label="偏好设置"
            aria-current={view === 'settings' ? 'page' : undefined}
            onClick={() => navigate(() => setView('settings'))}
          >
            <SettingsIcon {...DOCK_ICON} />
          </BaseButton>
        </Tooltip>
      </nav>

      <Dialog
        open={renameId !== null}
        onOpenChange={(open) => { if (!open) { setRenameId(null); setRenameError('') } }}
        title="重命名会话"
        footer={
          <>
            <Button variant="ghost" disabled={renameBusy} onClick={() => { setRenameId(null); setRenameError('') }}>取消</Button>
            <Button variant="primary" loading={renameBusy} onClick={() => void submitRename()}>保存</Button>
          </>
        }
      >
        <input
          className="input"
          aria-label="会话标题"
          value={renameText}
          autoFocus
          onChange={(event) => { setRenameText(event.target.value); setRenameError('') }}
          onKeyDown={(event) => {
            if (event.key === 'Enter') { event.preventDefault(); void submitRename() }
          }}
        />
        {renameError ? <div className="field-error">{renameError}</div> : null}
      </Dialog>

      <ConfirmDialog
        open={pendingDissolveGroup !== null}
        onOpenChange={(open) => { if (!open) setPendingDissolveGroup(null) }}
        title="解散分组？"
        description={`将移除「${pendingDissolveGroup ?? ''}」分组标签，组内对话会保留在「普通对话」列表中，不会删除。`}
        confirmText="解散分组"
        destructive={false}
        tone="warning"
        onConfirm={async () => {
          if (pendingDissolveGroup) deleteFolder(pendingDissolveGroup)
          setPendingDissolveGroup(null)
        }}
      />

      <ConfirmDialog
        open={deleteId !== null}
        onOpenChange={(open) => { if (!open) setDeleteId(null) }}
        title="删除会话"
        description="会话及其消息会从本机数据库中移除，该操作不可撤销。"
        confirmText="删除"
        onConfirm={async () => { if (deleteId) await deleteSession(deleteId) }}
      />

      <ConfirmDialog
        open={batchDeleteOpen}
        onOpenChange={(open) => { if (!open) setBatchDeleteOpen(false) }}
        title="批量删除会话"
        description={`将删除所选的 ${selected.size} 个会话及其全部消息，该操作不可撤销。`}
        confirmText={`删除 ${selected.size} 个`}
        onConfirm={async () => {
          await deleteSessions([...selected])
          setBatchDeleteOpen(false)
          exitSelectMode()
        }}
      />

      {menu ? (
        <SessionContextMenu
          open
          at={menu.at ?? undefined}
          anchorRef={menuAnchorRef}
          session={menu.session}
          groups={groupNames}
          currentGroup={folderTags[menu.session.id] ?? null}
          onClose={() => setMenu(null)}
          onRename={() => openRename(menu.session.id, menu.session.title)}
          onExport={() => { void exportOne(menu.session.id) }}
          onFork={() => { void forkSession(menu.session.id); dismiss() }}
          onMoveToGroup={(name) => {
            if (name) tagSessionFolder(menu.session.id, name)
            else untagSessionFolder(menu.session.id)
          }}
          onCreateGroup={(name) => tagSessionFolder(menu.session.id, name)}
          onDelete={() => setDeleteId(menu.session.id)}
        />
      ) : null}
    </aside>
  )
}
