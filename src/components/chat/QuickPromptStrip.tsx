import { CheckIcon } from '../ui/icons'
import { DEFAULT_QUICK_PROMPTS, useSettingsStore } from '../../stores/settings'
import { BaseButton } from "../ui/BaseButton"

/**
 * 快捷提示词条：横向可滚动的一行胶囊，点击后把对应提示词填入输入框。
 * 数据来自用户设置（可增删改查、拖动排序），空态页与输入框工具栏共用。
 */
export function QuickPromptStrip({
  onPick,
  selectedPrompt = null,
  emptyLabel = '还没有快捷提示词，可在「设置 → 快捷提示词」中添加',
  readOnly = false,
}: {
  onPick: (prompt: string) => void
  selectedPrompt?: string | null
  emptyLabel?: string
  /** 只读预览：胶囊不可点击，用于设置页的管理入口上方。 */
  readOnly?: boolean
}) {
  // 后端旧配置可能没有该字段，兜底默认值。
  const configured = useSettingsStore((s) => s.settings.quickPrompts)
  const prompts = configured?.length ? configured : DEFAULT_QUICK_PROMPTS

  if (prompts.length === 0) {
    return <div className="quick-strip quick-strip--empty">{emptyLabel}</div>
  }

  return (
    <div
      className={`quick-strip${readOnly ? ' quick-strip--readonly' : ''}`}
      role="group"
      aria-label="快捷提示词"
    >
      {prompts.map((item) => {
        const selected = !readOnly && selectedPrompt === item.prompt
        return (
          <BaseButton
            key={item.id}
            type="button"
            className={`quick-strip__chip${selected ? ' quick-strip__chip--selected' : ''}`}
            title={readOnly ? `${item.prompt}（此处为预览，请到对话页使用）` : item.prompt}
            aria-pressed={selected}
            disabled={readOnly}
            onClick={() => onPick(item.prompt)}
          >
            {selected ? <CheckIcon size={12} /> : null}
            {item.label}
          </BaseButton>
        )
      })}
    </div>
  )
}
