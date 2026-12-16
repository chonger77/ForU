import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import { save } from '@tauri-apps/plugin-dialog'
import { errorMessage, ipc, startWindowDrag } from '../../lib/ipc'
import { timeAgo } from '../../lib/utils'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useUiStore } from '../../stores/ui'
import {
  ActivityIcon,
  BoxIcon,
  BranchIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  DownloadIcon,
  FolderIcon,
  GlobeIcon,
  MoreIcon,
  PanelLeftIcon,
  PlusIcon,
  SearchIcon,
  SettingsIcon,
  TrashIcon,
  WrenchIcon,
  XIcon,
  ZapIcon,
} from '../ui/icons'
import { Button, IconButton } from '../ui/primitives'
import { ConfirmDialog, Dialog } from '../ui/Dialog'
import { SessionContextMenu } from './SessionContextMenu'
import { Tooltip } from '../ui/Tooltip'

/** 最近会话默认只展示前 N 条，其余折叠在「查看更多」里。 */
const RECENT_LIMIT = 6

/** 会话行高估算：模块级常量函数，保持虚拟器选项引用稳定。 */
const estimateRowSize = () => 36

const MULTI_ICON = (
  <svg width={14} height={14} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4">
    <path d="M2.5 4l1.3 1.3L6 3M2.5 10l1.3 1.3L6 9M8.5 4.5h5M8.5 10.5h5" />
  </svg>
)

/**
 * V6 会话侧栏：顶部内嵌红绿灯与工具，最近与文件夹分组会话，底部用户弹层
 * 只承载模型库 / 运行时中心 / 诊断中心 / 偏好设置四处导航；多选由对话区上方开关，
 * 状态与批量操作条共享。点击会话始终切回对话视图。
 */
/** 分组默认展开的会话条数：超出后显示「加载更多」，避免一个文件夹占满整屏。 */
const GROUP_PREVIEW = 6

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
  const createSession = useChatStore((s) => s.createSession)
  const forkSession = useChatStore((s) => s.forkSession)
  const renameSession = useChatStore((s) => s.renameSession)
  const deleteSession = useChatStore((s) => s.deleteSession)
  const deleteSessions = useChatStore((s) => s.deleteSessions)
  const loadSessions = useChatStore((s) => s.loadSessions)
  const tagSessionFolder = useChatStore((s) => s.tagSessionFolder)
  const untagSessionFolder = useChatStore((s) => s.untagSessionFolder)
  const renameFolder = useChatStore((s) => s.renameFolder)
  const deleteFolder = useChatStore((s) => s.deleteFolder)
  const setPendingFolderTag = useChatStore((s) => s.setPendingFolderTag)

  const setSidebarHover = useUiStore((s) => s.setSidebarHover)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const setView = useUiStore((s) => s.setView)
  const view = useUiStore((s) => s.view)
  const toast = useUiStore((s) => s.toast)
  const searchFocusTick = useUiStore((s) => s.searchFocusTick)
  const selectMode = useUiStore((s) => s.selectMode)
  const setSelectMode = useUiStore((s) => s.setSelectMode)
  // 底部 Dock 角标：进行中的下载数与引擎异常状态。
  const activeDownloads = useModelsStore((s) => {
    let n = 0
    for (const item of Object.values(s.downloads)) {
      if (item.status !== 'done' && item.status !== 'cancelled' && item.status !== 'error') n += 1
    }
    return n
  })
  const engineState = useModelsStore((s) => s.engine.state)
  const searchRef = useRef<HTMLInputElement>(null)

  const [query, setQuery] = useState('')
  // 搜索默认收起为图标，点开才渲染输入框；⌘K（searchFocusTick）同样会展开。
  const [searchOpen, setSearchOpen] = useState(false)
  const [recentOpen, setRecentOpen] = useState(true)
  const [showAllRecent, setShowAllRecent] = useState(false)
  // 分组默认折叠、按需展开：避免分组内成百上千条会话一次性渲染（P1-14）。
  const [expandedGroups, setExpandedGroups] = useState<Set<string>>(() => new Set())
  /** 文件夹级操作：更多菜单、增删改、以及「加载更多」的展开状态。 */
  const [groupMenu, setGroupMenu] = useState<string | null>(null)
  const [renaming, setRenaming] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const [showAllGroups, setShowAllGroups] = useState<Set<string>>(() => new Set())
  const [asc, setAsc] = useState(false)
  const [renameId, setRenameId] = useState<string | null>(null)
  const [renameText, setRenameText] = useState('')
  const [deleteId, setDeleteId] = useState<string | null>(null)
  const [selected, setSelected] = useState<Set<string>>(new Set())
  const [batchDeleteOpen, setBatchDeleteOpen] = useState(false)
  const [batchMoveOpen, setBatchMoveOpen] = useState(false)

  /** 批量移动分组：把所选会话统一归入 / 移出文件夹。 */
  const moveSelected = (name: string | null) => {
    for (const id of selected) {
      if (name) tagSessionFolder(id, name)
      else untagSessionFolder(id)
    }
  }
  // 会话操作菜单：右击会话行或点「⋯」都会打开同一份菜单。
  const [menu, setMenu] = useState<{
    session: (typeof sessions)[number]
    at: { x: number; y: number } | null
  } | null>(null)
  const menuAnchorRef = useRef<HTMLElement | null>(null)

  useEffect(() => {
    if (searchFocusTick === 0) return
    setSearchOpen(true)
    window.setTimeout(() => searchRef.current?.focus(), 0)
  }, [searchFocusTick])

  // 搜索交给后端 FTS：本地只保留最近 300 条，第 301 条之后的会话必须靠后端检索。
  // query 变化时防抖请求后端；结果直接就是过滤后的集合，这里只做排序。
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
  // 仅在非搜索态生效（搜索时应严格按相关度/时间），且保持每个会话只出现一次。
  const clustered = useMemo(() => {
    const byParent = new Map<string, typeof ordered>()
    for (const s of ordered) {
      if (!s.parentSessionId) continue
      const bucket = byParent.get(s.parentSessionId) ?? []
      bucket.push(s)
      byParent.set(s.parentSessionId, bucket)
    }
    const out: typeof ordered = []
    const emitted = new Set<string>()
    for (const s of ordered) {
      if (emitted.has(s.id)) continue
      out.push(s)
      emitted.add(s.id)
      // 该会话作为父时，紧跟它的直接子分支（子分支可以再有自己的子分支，递归展开）。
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
    // 父会话已 deleted 的孤儿分支：byId 里存在但未被父带出，补到末尾。
    for (const s of ordered) if (!emitted.has(s.id)) out.push(s)
    return out
  }, [ordered])

  const displayOrdered = query ? ordered : clustered
  // 已归入分组的会话不再出现在「最近」：同一条会话双重占位是列表噪音的主因。
  // 搜索态例外——用户明确要找某条会话时，无论归没归组都要出现。
  const ungrouped = useMemo(
    () => displayOrdered.filter((session) => !folderTags[session.id]),
    [displayOrdered, folderTags],
  )
  const recent = showAllRecent || query ? displayOrdered : ungrouped.slice(0, RECENT_LIMIT)
  const hiddenCount = Math.max(0, (query ? ordered.length : ungrouped.length) - recent.length)

  const grouped = useMemo(() => {
    const map = new Map<string, typeof ordered>()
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

  const visibleIds = ordered.map((s) => s.id)
  const allSelected = visibleIds.length > 0 && visibleIds.every((id) => selected.has(id))

  /** 已有分组名：会话右键菜单里的「移动到分组」用。 */
  const groupNames = useMemo(
    () => [...new Set(Object.values(folderTags).filter(Boolean))],
    [folderTags],
  )

  type Row = { kind: 'session'; session: (typeof sessions)[number] }
  const rows = useMemo<Row[]>(() => recent.map((session) => ({ kind: 'session' as const, session })), [recent])
  const virtualize = rows.length > 60
  const listRef = useRef<HTMLDivElement>(null)
  // key 用会话 id（不能用下标）：会话删除/插入时下标会整体位移。
  // 用 useCallback 固定引用，避免每次渲染都让虚拟器的测量缓存失效。
  const getItemKey = useCallback((index: number) => rows[index]?.session.id ?? index, [rows])
  // eslint-disable-next-line react-hooks/incompatible-library -- TanStack Virtual 返回的稳定实例不会造成 stale UI
  const rowVirtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => listRef.current,
    estimateSize: estimateRowSize,
    overscan: 10,
    getItemKey,
  })

  /** 收起态下点击任意条目：执行动作后立即收起悬浮侧栏，并关闭头像菜单。 */
  const dismiss = () => { if (flyout) setSidebarHover(false) }
  const navigate = <T extends () => void>(action: T) => { action(); dismiss() }

  // 修复：点击历史会话必须切回对话视图，否则停留在模型/设置/诊断页。
  const pickSession = (id: string) => navigate(() => { setView('chat'); void selectSession(id) })
  const startNew = () => navigate(() => { setView('chat'); void createSession() })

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
    setPendingFolderTag(name)
    navigate(() => { setView('chat') })
    const id = await createSession()
    if (id) tagSessionFolder(id, name)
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

  const removeFolder = (name: string) => deleteFolder(name)

  const exitSelectMode = () => { setSelectMode(false); setSelected(new Set()) }

  const toggleSelected = (id: string) => {
    setSelected((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  const toggleSelectAll = () => setSelected(allSelected ? new Set() : new Set(visibleIds))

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

  const openRename = (id: string, title: string) => { setRenameId(id); setRenameText(title) }

  const renderSession = (session: (typeof sessions)[number], nested = false) => (
    <div
      key={`${nested ? 'g' : 'r'}-${session.id}`}
      className={`side-session${session.id === currentId ? ' side-session--active' : ''}${selectMode && selected.has(session.id) ? ' side-session--selected' : ''}${nested ? ' side-session--nested' : ''}`}
      role="button"
      tabIndex={0}
      aria-current={session.id === currentId ? 'true' : undefined}
      aria-pressed={selectMode ? selected.has(session.id) : undefined}
      title={`${session.title}${session.lastMessage ? ` — ${session.lastMessage}` : ''}`}
      onClick={() => { if (selectMode) toggleSelected(session.id); else pickSession(session.id) }}
      onContextMenu={(event) => {
        // 右击会话 = 打开操作菜单：这是参考设计里的主交互。
        if (selectMode) return
        event.preventDefault()
        menuAnchorRef.current = event.currentTarget
        setMenu({ session, at: { x: event.clientX, y: event.clientY } })
      }}
      onKeyDown={(event) => {
        if (event.target instanceof HTMLElement && event.target.closest('button, input, textarea, select, a')) return
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault()
          if (selectMode) toggleSelected(session.id)
          else pickSession(session.id)
        }
      }}
    >
      {selectMode ? (
        <span className={`checkbox${selected.has(session.id) ? ' checkbox--checked' : ''}`}>
          {selected.has(session.id) ? <CheckIcon size={11} /> : null}
        </span>
      ) : null}
      {session.parentSessionId ? (
        <BranchIcon size={12} className="side-session__branch" />
      ) : null}
      <span className="side-session__title">{session.title}</span>
      {/* 时间与「⋯」共用右侧同一个位置：悬浮时时间淡出、按钮淡入，
          两者不重叠，也不会出现压在时间上的深色方块。 */}
      <span className="side-session__tail">
        <span className="side-session__time">{timeAgo(session.updatedAt)}</span>
        {/* 行内图标收进右键菜单了：四个图标（尤其删除）贴在一起太容易误触。
            这里只留一个中性的「⋯」入口——点开就是同一份菜单，右击会话行也一样。 */}
        {!selectMode ? (
          <button
            type="button"
            className="side-session__more"
            aria-label={`${session.title} 的更多操作`}
            title="更多操作（也可直接右击会话）"
            onClick={(event) => {
              event.stopPropagation()
              menuAnchorRef.current = event.currentTarget
              setMenu({ session, at: null })
            }}
          >
            <MoreIcon size={13} />
          </button>
        ) : null}
      </span>
    </div>
  )

  return (
    <aside
      className={`sidebar sidebar--flyout-safe${flyout ? ' sidebar--flyout' : ''}${
        closing ? ' sidebar--flyout-closing' : ''
      }`}
      onAnimationEnd={(event) => {
        if (closing && event.animationName.includes('v10-fly-out')) onExitEnd?.()
      }}
    >
      <div className="sb-chrome" data-tauri-drag-region onMouseDown={startWindowDrag}>
        {/* 工具图标贴在红绿灯右侧的第一个位置：与收起窄轨里第一个图标同一角落，
            展开/收起时按钮不会跳到侧栏另一端。flyout 悬浮态不显示工具图标。 */}
        {!flyout ? (
          <div className="sb-chrome__tools">
            <Tooltip label="收起侧栏">
              <IconButton label="收起侧栏" onClick={toggleSidebar}>
                <PanelLeftIcon size={19} />
              </IconButton>
            </Tooltip>
          </div>
        ) : null}
        {/* 品牌名并入顶部拖拽条，不再单独占一行。 */}
        <span className="sb-chrome__brand">ForU</span>
        <div className="sb-chrome__drag" aria-hidden />
      </div>

      <div className="side-topbar">
        <button type="button" className="side-new-chat" onClick={startNew}>
          <span className="side-new-chat__icon"><PlusIcon size={13} /></span>
          <span>新对话</span>
          <kbd>⌘N</kbd>
        </button>
        {/* 搜索收成一个图标按钮：点开才出现输入框，⌘K 同样直达。 */}
        <Tooltip label="搜索会话（⌘K）">
          <IconButton label="搜索会话" active={searchOpen || !!query} onClick={() => {
            setSearchOpen((v) => !v)
            if (query) setQuery('')
            window.setTimeout(() => searchRef.current?.focus(), 0)
          }}>
            <SearchIcon size={15} />
          </IconButton>
        </Tooltip>
      </div>

      {searchOpen ? (
        <label className="sidebar__search">
          <SearchIcon size={13} />
          <input
            ref={searchRef}
            value={query}
            placeholder="搜索会话…"
            aria-label="搜索会话"
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => { if (event.key === 'Escape') { setQuery(''); setSearchOpen(false) } }}
          />
          <button type="button" className="sidebar__search-clear" aria-label="关闭搜索" onClick={() => { setQuery(''); setSearchOpen(false) }}>
            <XIcon size={12} />
          </button>
        </label>
      ) : null}

      <div className="sidebar__scroll">
        {/* 多选态直接占用「最近」标题行：原先多选条与标题行上下叠成两排，
            控件重复、视线被切碎。现在同一行里完成「全选 / 已选 / 批量操作 / 退出」。 */}
        <div className={`side-recent-head${selectMode ? ' side-recent-head--select' : ''}`}>
          {selectMode ? (
            <>
              <button
                type="button"
                className="selectbar__check"
                title={allSelected ? '取消全选' : '全选'}
                onClick={toggleSelectAll}
              >
                <span className={`checkbox${allSelected ? ' checkbox--checked' : ''}`}>
                  {allSelected ? <CheckIcon size={11} /> : null}
                </span>
                全选
              </button>
              {selected.size > 0 ? <span className="selectbar__count">已选 {selected.size}</span> : null}
              {/* 批量移动分组：与单条右键菜单能力对齐。 */}
              <span className="selectbar__move">
                <button
                  type="button"
                  className="selectbar__move-btn"
                  disabled={selected.size === 0}
                  onClick={() => setBatchMoveOpen((v) => !v)}
                >
                  移入分组
                </button>
                {batchMoveOpen ? (
                  <div className="side-group-menu selectbar__move-menu" role="menu">
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => { moveSelected(null); setBatchMoveOpen(false) }}
                    >
                      未分组
                    </button>
                    {groupNames.map((name) => (
                      <button
                        key={name}
                        type="button"
                        role="menuitem"
                        onClick={() => { moveSelected(name); setBatchMoveOpen(false) }}
                      >
                        {name}
                      </button>
                    ))}
                  </div>
                ) : null}
              </span>
            </>
          ) : (
            <button type="button" className="side-recent-head__toggle" onClick={() => setRecentOpen((v) => !v)}>
              {recentOpen ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
              <span>最近</span>
              <span className="side-recent-head__count">{ungrouped.length}</span>
            </button>
          )}
          <div className="side-recent-head__tools">
            {selectMode ? (
              <>
                <Tooltip label="导出所选">
                  <IconButton label="导出所选" disabled={selected.size === 0} onClick={() => {
                    void (async () => { for (const id of selected) await exportOne(id) })()
                  }}><DownloadIcon size={13} /></IconButton>
                </Tooltip>
                <Tooltip label="删除所选">
                  <IconButton label="删除所选" disabled={selected.size === 0} onClick={() => setBatchDeleteOpen(true)}><TrashIcon size={14} /></IconButton>
                </Tooltip>
                <Tooltip label="退出多选">
                  <IconButton label="退出多选" onClick={exitSelectMode}><XIcon size={13} /></IconButton>
                </Tooltip>
              </>
            ) : (
              <>
                <Tooltip label="多选会话">
                  <IconButton label="多选会话" active={selectMode} onClick={() => { setSelectMode(!selectMode); setSelected(new Set()) }}>
                    {MULTI_ICON}
                  </IconButton>
                </Tooltip>
                <Tooltip label={asc ? '最新的在前' : '最早的在前'}>
                  <IconButton label="切换排序" onClick={() => setAsc((v) => !v)}>
                    <svg width={13} height={13} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4"><path d="M4 3v10m0 0l-2-2m2 2l2-2M10 13V3m0 0L8 5m2-2l2 2" /></svg>
                  </IconButton>
                </Tooltip>
              </>
            )}
          </div>
        </div>

        {recentOpen ? (
          <div className="sidebar__list" ref={listRef}>
            {rows.length === 0 ? (
              <div className="sidebar__empty">{query ? '没有匹配的会话' : '还没有会话，点击「新对话」开始'}</div>
            ) : virtualize ? (
              <div className="session-list__spacer" style={{ height: rowVirtualizer.getTotalSize(), position: 'relative' }}>
                {rowVirtualizer.getVirtualItems().map((row) => (
                  <div key={row.key} data-index={row.index} ref={rowVirtualizer.measureElement} className="session-list__row" style={{ position: 'absolute', top: 0, left: 0, width: '100%', transform: `translateY(${row.start}px)` }}>
                    {renderSession(rows[row.index].session)}
                  </div>
                ))}
              </div>
            ) : rows.map((row) => <div key={row.session.id}>{renderSession(row.session)}</div>)}
            {hiddenCount > 0 ? (
              <button type="button" className="side-more" onClick={() => setShowAllRecent(true)}>
                查看更多（{hiddenCount}）
              </button>
            ) : null}
            {showAllRecent && !query && ungrouped.length > RECENT_LIMIT ? (
              <button type="button" className="side-more" onClick={() => setShowAllRecent(false)}>收起</button>
            ) : null}
          </div>
        ) : null}

        {grouped.length > 0 && !query ? (
          <>
            <div className="side-section-title side-section-title--groups">分组</div>
            <div className="side-groups">
              {grouped.map((group) => (
                <div
                  key={group.name}
                  className={`side-group-folder${groupMenu === group.name ? ' side-group-folder--menu' : ''}`}
                  onMouseLeave={() => { if (groupMenu === group.name) setGroupMenu(null) }}
                >
                  <div className="side-group-folder__head">
                    {renaming === group.name ? (
                      <input
                        className="side-group-folder__rename"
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
                      <button
                        type="button"
                        className="side-group-folder__toggle"
                        title={group.name}
                        aria-expanded={expandedGroups.has(group.name)}
                        onClick={() => toggleGroup(group.name)}
                      >
                        <ChevronDownIcon
                          size={12}
                          className={`side-group-folder__chevron${expandedGroups.has(group.name) ? '' : ' is-collapsed'}`}
                          aria-hidden
                        />
                        <FolderIcon size={14} className="side-group-folder__icon" />
                        <span className="truncate">{group.name}</span>
                        <span className="side-group-folder__count">{group.items.length}</span>
                      </button>
                    )}

                    {/* 次级操作（在此新建 / 重命名 / 解散）统一收进 ⋯ 菜单。 */}
                    <div className="side-group-folder__actions">
                      <button
                        type="button"
                        className="side-group-folder__act"
                        aria-label={`${group.name} 的更多操作`}
                        title="文件夹操作"
                        onClick={() => setGroupMenu(groupMenu === group.name ? null : group.name)}
                      >
                        <MoreIcon size={13} />
                      </button>
                    </div>
                  </div>

                  {groupMenu === group.name ? (
                    <div className="side-group-menu" role="menu">
                      <button type="button" role="menuitem" onClick={() => void newChatInGroup(group.name)}>
                        在此新建对话
                      </button>
                      <button type="button" role="menuitem" onClick={() => startRename(group.name)}>
                        重命名分组
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        className="side-group-menu__danger"
                        onClick={() => {
                          removeFolder(group.name)
                          setGroupMenu(null)
                        }}
                      >
                        解散分组
                      </button>
                    </div>
                  ) : null}

                  {/* 子项统一缩进并加一条竖向引导线，一眼看出挂在哪个文件夹下 */}
                  {expandedGroups.has(group.name) ? (
                    <div className="side-group-folder__children">
                      {(showAllGroups.has(group.name) ? group.items : group.items.slice(0, GROUP_PREVIEW)).map((session) => renderSession(session, true))}
                      {group.items.length > GROUP_PREVIEW && !showAllGroups.has(group.name) ? (
                        <button
                          type="button"
                          className="side-group-folder__more"
                          onClick={() => setShowAllGroups((prev) => new Set(prev).add(group.name))}
                        >
                          加载更多（{group.items.length - GROUP_PREVIEW}）
                        </button>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              ))}
            </div>
          </>
        ) : null}
      </div>

      {/* 底部系统导航 Dock：一级页面直接平铺，不再藏在头像弹层里。 */}
      <nav className="sb-dock-nav" aria-label="系统导航">
        <button
          type="button"
          className={`sb-dock-btn${view === 'tasks' ? ' sb-dock-btn--active' : ''}`}
          aria-label="Agent 任务"
          title="Agent 任务 · 委托智能体完成本地任务"
          onClick={() => navigate(() => setView('tasks'))}
        >
          <ZapIcon size={16} />
        </button>
        <button
          type="button"
          className={`sb-dock-btn${view === 'models' ? ' sb-dock-btn--active' : ''}`}
          aria-label="模型库"
          title="模型库 · 下载与管理本地模型"
          onClick={() => navigate(() => setView('models'))}
        >
          <BoxIcon size={16} />
          {activeDownloads > 0 ? <span className="sb-dock-btn__badge">{activeDownloads > 9 ? '9+' : activeDownloads}</span> : null}
        </button>
        <button
          type="button"
          className={`sb-dock-btn${view === 'runtimes' ? ' sb-dock-btn--active' : ''}`}
          aria-label="运行时中心"
          title="运行时中心 · 引擎版本与镜像"
          onClick={() => navigate(() => setView('runtimes'))}
        >
          <WrenchIcon size={16} />
          {engineState === 'error' ? <span className="sb-dock-btn__dot" aria-hidden /> : null}
        </button>
        <button
          type="button"
          className={`sb-dock-btn${view === 'mirrors' ? ' sb-dock-btn--active' : ''}`}
          aria-label="网络与换源"
          title="网络与换源 · 镜像加速"
          onClick={() => navigate(() => setView('mirrors'))}
        >
          <GlobeIcon size={16} />
        </button>
        <button
          type="button"
          className={`sb-dock-btn${view === 'diagnostics' ? ' sb-dock-btn--active' : ''}`}
          aria-label="诊断中心"
          title="诊断中心 · 运行状态与最近请求"
          onClick={() => navigate(() => setView('diagnostics'))}
        >
          <ActivityIcon size={16} />
        </button>
        <button
          type="button"
          className={`sb-dock-btn${view === 'settings' ? ' sb-dock-btn--active' : ''}`}
          aria-label="偏好设置"
          title="偏好设置（⌘,）"
          onClick={() => navigate(() => setView('settings'))}
        >
          <SettingsIcon size={16} />
        </button>
      </nav>

      <Dialog
        open={renameId !== null}
        onOpenChange={(open) => { if (!open) setRenameId(null) }}
        title="重命名会话"
        footer={
          <>
            <Button variant="ghost" onClick={() => setRenameId(null)}>取消</Button>
            <Button variant="primary" onClick={() => { if (renameId) void renameSession(renameId, renameText); setRenameId(null) }}>保存</Button>
          </>
        }
      >
        <input
          className="input"
          value={renameText}
          autoFocus
          onChange={(event) => setRenameText(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && renameId) { void renameSession(renameId, renameText); setRenameId(null) }
          }}
        />
      </Dialog>

      <ConfirmDialog
        open={deleteId !== null}
        onOpenChange={(open) => { if (!open) setDeleteId(null) }}
        title="删除会话"
        description="会话及其消息会从本机数据库中移除，该操作不可撤销。"
        confirmText="删除"
        onConfirm={() => { if (deleteId) void deleteSession(deleteId) }}
      />

      <ConfirmDialog
        open={batchDeleteOpen}
        onOpenChange={(open) => { if (!open) setBatchDeleteOpen(false) }}
        title="批量删除会话"
        description={`将删除所选的 ${selected.size} 个会话及其全部消息，该操作不可撤销。`}
        confirmText={`删除 ${selected.size} 个`}
        onConfirm={() => {
          void deleteSessions([...selected]).then(() => { setBatchDeleteOpen(false); exitSelectMode() })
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
