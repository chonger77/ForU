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
 * 只保留用户每轮真正会切换的两个意图：联网搜索、工具调用。
 *   - 模型事实（看图 / 流式 / 中断 / 工具执行）移入模型胶囊的详情，
 *     不再和开关挤在同一条视觉层级里；
 *   - 不支持的项目不消失，而是虚线灰底常驻，避免用户误读成「没有这个功能」；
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

  return (
    <div className="model-control-bar" role="group" aria-label="本轮能力">
      <button
        type="button"
        className={`mchip${searchEnabled ? ' mchip--on' : ' mchip--off'}${toolsUnavailable && searchEnabled ? ' mchip--warn' : ''}`}
        aria-pressed={searchEnabled}
        title={toolsUnavailable
          ? `${modelName} 当前不可调用工具：联网搜索将降级为提示词注入。`
          : searchEnabled ? '联网搜索：已开启（模型可自动搜索）' : '联网搜索：已关闭'}
        onClick={toggleSearch}
      >
        <GlobeIcon size={12} />
        <span>搜索</span>
      </button>

      <button
        type="button"
        className={`mchip${engine.capabilities.tools ? ' mchip--on' : ' mchip--off'}${!supportsTools ? ' mchip--unavailable' : ''}${!supportsTools && engine.capabilities.tools ? ' mchip--warn' : ''}`}
        aria-pressed={engine.capabilities.tools}
        title={!supportsTools
          ? `${modelName} 不支持工具调用。开关仍可设置，供支持工具的其他模型使用。`
          : engine.capabilities.tools
            ? '工具调用：已开启（模型可请求时间 / 计算 / 联网搜索）'
            : '工具调用：已关闭（模型仍支持）· 点击开启'}
        onClick={() => void toggleTools()}
      >
        <WrenchIcon size={12} />
        <span>工具</span>
        {!supportsTools ? <span className="mchip__state">不可用</span> : null}
      </button>
    </div>
  )
}
