import { GlobeIcon, WrenchIcon } from '../ui/icons'
import { errorMessage, ipc } from '../../lib/ipc'
import { modelSupports } from '../../lib/capabilities'
import { shortModelName } from '../../lib/utils'
import { useModelsStore } from '../../stores/models'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'

/**
 * 头部「本轮能力」控制条。
 *
 * 只保留用户每轮真正会切换的意图：联网搜索（工具开关随模型能力收进模型胶囊）。
 *   - 模型不支持工具时不再展示灰色「工具 不可用」噪音——能力事实在模型胶囊
 *     的详情里已有（看图/工具/思考等徽标），头部只留有实际效果的开关；
 *   - 模型/服务/卸载等运行时操作统一由模型胶囊承担，这里不再放危险操作。
 */
export function ModelControlBar() {
  const engine = useModelsStore((s) => s.engine)
  const setEngine = useModelsStore((s) => s.setEngine)
  const toast = useUiStore((s) => s.toast)
  const searchEnabled = useSettingsStore((s) => s.settings.searchEnabled)

  const modelName = shortModelName(engine.modelName ?? '当前模型')
  const supportsTools = modelSupports(engine.capabilities, 'tools')
  // 模型不可用工具时，联网搜索会降级成提示词注入：这一格要单独提醒。
  const toolsUnavailable = engine.state === 'ready' && !supportsTools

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

  const toggleSearch = () => {
    const next = !searchEnabled
    void useSettingsStore.getState().save({ searchEnabled: next })
      .then(() => toast(
        next && toolsUnavailable ? 'info' : 'success',
        next && toolsUnavailable
          ? '已开启全局搜索，但当前模型不可调用工具，本轮将降级为提示词注入'
          : next ? '已开启联网搜索' : '已关闭联网搜索',
      ))
      .catch(() => toast('error', '切换联网搜索失败'))
  }

  // 模型不支持工具：不渲染工具开关（无效果还会让人误以为要修什么），
  // 已开启的搜索降级提示保留在搜索 chip 的警告态里。
  if (toolsUnavailable) {
    return (
      <div className="model-control-bar" role="group" aria-label="本轮能力">
        <button
          type="button"
          className={`mchip${searchEnabled ? ' mchip--on mchip--warn' : ' mchip--off'}`}
          aria-pressed={searchEnabled}
          title={`${modelName} 不支持工具调用：联网搜索${searchEnabled ? '已开启，将降级为提示词注入' : '开启后同样会降级'}。`}
          onClick={toggleSearch}
        >
          <GlobeIcon size={12} />
          <span>搜索</span>
        </button>
      </div>
    )
  }

  return (
    <div className="model-control-bar" role="group" aria-label="本轮能力">
      <button
        type="button"
        className={`mchip${searchEnabled ? ' mchip--on' : ' mchip--off'}`}
        aria-pressed={searchEnabled}
        title={searchEnabled ? '联网搜索：已开启（模型可自动搜索）' : '联网搜索：已关闭'}
        onClick={toggleSearch}
      >
        <GlobeIcon size={12} />
        <span>搜索</span>
      </button>

      <button
        type="button"
        className={`mchip${engine.capabilities.tools ? ' mchip--on' : ' mchip--off'}`}
        aria-pressed={engine.capabilities.tools}
        title={engine.capabilities.tools
          ? '工具调用：已开启（模型可请求时间 / 计算 / 联网搜索）'
          : '工具调用：已关闭 · 点击开启'}
        onClick={() => void toggleTools()}
      >
        <WrenchIcon size={12} />
        <span>工具</span>
      </button>
    </div>
  )
}
