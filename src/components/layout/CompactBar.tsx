import { startWindowDrag } from '../../lib/ipc'

/**
 * 侧栏收起后的左窄轨：只留红绿灯与窗口拖拽区。
 *
 * 展开/收起的入口统一放在顶部第一条线上（ChatHeader 的展开按钮与
 * 侧栏内的收起按钮共用同一绝对坐标），窄轨里不堆叠图标；
 * 边缘悬停浮出完整侧栏承担全部导航。
 */
export function CompactBar() {
  return (
    <aside className="cmpbar" data-tauri-drag-region onMouseDown={startWindowDrag} />
  )
}
