import { startWindowDrag } from '../../lib/ipc'

/**
 * 侧栏收起后的左窄轨：只留红绿灯与窗口拖拽区。
 *
 * 展开/收起的入口统一放在顶部第一条线上（ChatHeader 的展开按钮与
 * 侧栏内的收起按钮共用同一绝对坐标），窄轨里不再堆叠图标，
 * 避免同一个开关在两种状态下出现在两个位置。
 */
export function CompactBar() {
  return (
    <aside className="cmpbar" data-tauri-drag-region onMouseDown={startWindowDrag} />
  )
}
