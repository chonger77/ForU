import { startWindowDrag } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { PanelLeftIcon, PlusIcon } from '../ui/icons'
import { IconButton } from '../ui/primitives'

/**
 * 侧栏收起后的左窄栏：红绿灯拖拽区 + 悬浮展开 + 新建对话。
 * V10 交互：
 * - 只有鼠标悬浮在「展开侧栏」按钮上才触发浮层侧栏；
 * - 鼠标离开整个 .sb-dock 才延迟退场（由外层容器管理），因此可以从按钮
 *   自然滑入浮层侧栏，不会中途消失；
 * - 新建对话按钮始终可见；顶栏图标不带 tooltip，hover 干净无浅色小框。
 */
export function CompactBar() {
  const createSession = useChatStore((s) => s.createSession)
  const toggleSidebar = useUiStore((s) => s.toggleSidebar)
  const setSidebarHover = useUiStore((s) => s.setSidebarHover)
  const cancelSidebarClose = useUiStore((s) => s.cancelSidebarClose)

  return (
    <aside className="cmpbar">
      <div className="cmpbar__chrome" data-tauri-drag-region onMouseDown={startWindowDrag}>
        <div className="cmpbar__drag" aria-hidden />
        <div className="cmpbar__actions">
          <IconButton
            label="切换侧栏"
            noTitle
            onMouseEnter={() => { cancelSidebarClose(); setSidebarHover(true) }}
            onClick={toggleSidebar}
          >
            <PanelLeftIcon size={20} />
          </IconButton>
          <IconButton
            label="新建对话"
            noTitle
            onClick={() => { void createSession() }}
          >
            <PlusIcon size={20} />
          </IconButton>
        </div>
      </div>
    </aside>
  )
}
