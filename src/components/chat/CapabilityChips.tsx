import { errorMessage, ipc } from '../../lib/ipc'
import { modelSupports } from '../../lib/capabilities'
import { useModelsStore } from '../../stores/models'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { GlobeIcon, WrenchIcon, XIcon } from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

/**
 * 图四：联网搜索 / 工具调用开启后，在输入框内冒出可点掉的小标签。
 * 关闭态完全不渲染（不占工具栏位置）；点 × 即关闭对应开关。
 * 开关本体收在「+」菜单里（见 ComposerAddMenu），这里只做状态回显与快捷关闭。
 */
export function CapabilityChips() {
  const engine = useModelsStore((s) => s.engine)
  const setEngine = useModelsStore((s) => s.setEngine)
  const searchEnabled = useSettingsStore((s) => s.settings.searchEnabled)
  const toast = useUiStore((s) => s.toast)
  const supportsTools = modelSupports(engine.capabilities, 'tools')
  const toolsOn = engine.capabilities.tools && engine.state === 'ready' && supportsTools

  const turnOffSearch = () => {
    void useSettingsStore.getState().save({ searchEnabled: false }).catch(() => toast('error', '关闭联网搜索失败'))
  }

  const turnOffTools = async () => {
    const next = { ...engine.capabilities, tools: false }
    try {
      setEngine(await ipc.engineSetCapabilities(next))
    } catch (error) {
      toast('error', `关闭工具调用失败：${errorMessage(error)}`)
    }
  }

  if (!searchEnabled && !toolsOn) return null

  return (
    <span className="cap-chips" aria-label="已开启的本轮能力">
      {searchEnabled ? (
        <BaseButton type="button" className="cap-chip" title="点击关闭联网搜索" onClick={turnOffSearch}>
          <GlobeIcon size={12} />
          <span>联网</span>
          <XIcon size={12} />
        </BaseButton>
      ) : null}
      {toolsOn ? (
        <BaseButton type="button" className="cap-chip" title="点击关闭工具调用" onClick={() => void turnOffTools()}>
          <WrenchIcon size={12} />
          <span>工具</span>
          <XIcon size={12} />
        </BaseButton>
      ) : null}
    </span>
  )
}
