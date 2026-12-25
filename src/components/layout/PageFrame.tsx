import type { ReactNode } from 'react'
import { useUiStore } from '../../stores/ui'
import { ChevronLeftIcon, PanelLeftIcon } from '../ui/icons'
import { IconButton } from '../ui/primitives'
import { Tooltip } from '../ui/Tooltip'
import { BaseButton } from "../ui/BaseButton"

/**
 * 非对话页的唯一一层框架。
 *
 * 之前每个子页是「ViewHeader（面包屑 + 返回对话）+ 页面自带大标题」两层，
 * 标题重复、返回入口孤零零挂在右上角。现在合并为一条标题栏：
 *   左：展开侧栏（收起态才有）· 返回对话 · 页面名
 *   右：页面级操作
 * 页面说明作为正文的第一行 lead，不再单独占一层标题。
 */
export function PageFrame({
  title,
  desc,
  actions,
  headerMeta,
  className = '',
  children,
}: {
  title: string
  desc?: string
  actions?: ReactNode
  /** 标题栏内的页面级附属信息（如任务页的工作目录胶囊），仍属于拖拽区。 */
  headerMeta?: ReactNode
  className?: string
  children: ReactNode
}) {
  const setView = useUiStore((s) => s.setView)
  const sidebarOpen = useUiStore((s) => s.sidebarOpen)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)

  return (
    <div className={`page ${className}`.trim()}>
      <header className="page__bar" data-tauri-drag-region>
        <div className="page__bar-left">
          {!sidebarOpen ? (
            <Tooltip label="展开侧栏（⌘B）">
              <IconButton label="展开侧栏" aria-expanded={sidebarOpen} className="page__toggle" onClick={toggleSidebar}>
                <PanelLeftIcon size={16} />
              </IconButton>
            </Tooltip>
          ) : null}
          <BaseButton type="button" className="page__back" onClick={() => setView('chat')}>
            <ChevronLeftIcon size={12} className="page__back-icon" />
            <span>对话</span>
          </BaseButton>
          <h1 className="page__title">{title}</h1>
          {headerMeta ? <div className="page__bar-meta">{headerMeta}</div> : null}
        </div>
        <span className="page__bar-drag" aria-hidden />
        {actions ? <div className="page__bar-actions">{actions}</div> : null}
      </header>

      <div className="page__body">
        {desc ? <p className="page__lead">{desc}</p> : null}
        {children}
      </div>
    </div>
  )
}
