import type { View } from '../../lib/types'
import { useUiStore } from '../../stores/ui'
import { startWindowDrag } from '../../lib/ipc'
import { ChevronRightIcon } from '../ui/icons'
import { Tooltip } from '../ui/Tooltip'

const META: Record<Exclude<View, 'chat'>, { title: string; desc: string }> = {
  tasks: { title: 'Agent 任务', desc: '委托智能体在本地项目完成一件事' },
  models: { title: '模型库', desc: '管理本机与服务上的可用模型' },
  settings: { title: '偏好设置', desc: '推理、外观与数据都保存在本机' },
  runtimes: { title: '运行时中心', desc: '引擎版本、镜像源与服务连接' },
  mirrors: { title: '网络与换源', desc: '镜像加速、GitHub 代理与 Homebrew 治理' },
  diagnostics: { title: '诊断中心', desc: '查看服务状态与最近请求' },
}

/**
 * 非对话视图的统一导航条：与 ChatHeader 等高、同底色，
 * 让头像菜单里切换过去的页面始终有一条连贯的顶部，而不是
 * 直接把内容标题顶到窗边造成"断开"的观感。
 */
export function ViewHeader({ view }: { view: Exclude<View, 'chat'> }) {
  const setView = useUiStore((s) => s.setView)
  const meta = META[view]

  return (
    <header className="view-header" data-tauri-drag-region onMouseDown={startWindowDrag}>
      <Tooltip label="返回对话">
        <button type="button" className="view-header__back" onClick={() => setView('chat')}>
          <ChevronRightIcon size={14} className="view-header__back-icon" />
          <span>对话</span>
        </button>
      </Tooltip>
      <div className="view-header__meta">
        <strong className="view-header__title">{meta.title}</strong>
        <span className="view-header__desc">{meta.desc}</span>
      </div>
      <span className="view-header__badge">本机</span>
    </header>
  )
}
