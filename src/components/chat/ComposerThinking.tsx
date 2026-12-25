import { useRef, useState } from 'react'
import { useModelsStore } from '../../stores/models'
import { useChatStore } from '../../stores/chat'
import { useSettingsStore } from '../../stores/settings'
import {
  THINKING_DESCRIPTIONS,
  THINKING_LABELS,
  THINKING_LEVELS,
  THINKING_SOURCE_LABELS,
  resolveThinking,
  thinkingLevelsAreBinary,
} from '../../lib/thinking'
import type { ReasoningEffort } from '../../lib/types'
import { BrainIcon, CheckIcon, ChevronDownIcon } from '../ui/icons'
import { MenuItem, MenuLabel, MenuSeparator, Popover } from '../ui/Popover'
import { BaseButton } from "../ui/BaseButton"

/**
 * 输入框里的思考档位控件。
 *
 * 本地模型的思考是首字延迟的最大变量，必须能在发送前一屏调整：
 *   - 默认跟随全局；在这里改只影响当前会话，切走即回到全局；
 *   - 「关」直接走关闭思考的请求，不再去设置页翻两层；
 *   - 模型不支持思考时禁用，而不是让用户点一个没有效果的开关。
 */
export function ComposerThinking({ compact = false }: { compact?: boolean }) {
  const settings = useSettingsStore((s) => s.settings)
  const sessionConfig = useChatStore((s) => s.sessionConfig)
  const override = useChatStore((s) => s.thinkingOverride)
  const setOverride = useChatStore((s) => s.setThinkingOverride)
  const capabilities = useModelsStore((s) => s.engine.capabilities)
  const engineState = useModelsStore((s) => s.engine.state)
  const backend = useModelsStore((s) => s.engine.backend)
  const [open, setOpen] = useState(false)
  const anchorRef = useRef<HTMLButtonElement>(null)

  const resolved = resolveThinking(settings, sessionConfig, override, capabilities)
  const unsupported = engineState === 'ready' && !resolved.available
  const valueLabel = THINKING_LABELS[resolved.level]
  const sourceLabel = THINKING_SOURCE_LABELS[resolved.source]
  // 本会话有自己的档位时，「跟随」的落点是本会话，而不是全局；文案必须说准。
  const sessionLevel = sessionConfig?.useGlobal === false ? sessionConfig.reasoningEffort : ''
  const fallbackLabel = sessionLevel ? '跟随本会话' : '跟随全局'
  const fallbackLevel: ReasoningEffort = sessionLevel || settings.reasoningEffort || 'auto'
  // 本地运行时只认开 / 关：低 / 中 / 高都会让模型思考，但不会改变思考深度。
  const binaryLevels = thinkingLevelsAreBinary(backend)

  const pick = (level: ReasoningEffort | null) => {
    setOverride(level)
    setOpen(false)
  }

  return (
    <>
      <BaseButton
        ref={anchorRef}
        type="button"
        className={`thinking-chip${compact ? ' thinking-chip--compact' : ''}${override ? ' thinking-chip--override' : ''}${open ? ' thinking-chip--open' : ''}`}
        disabled={unsupported}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={compact ? `思考档位：${unsupported ? '不支持' : valueLabel}` : undefined}
        title={unsupported
          ? '当前模型未识别思考能力，档位不会生效'
          : `思考档位：${valueLabel}（${sourceLabel}）· 点击调整`}
        onClick={() => setOpen((v) => !v)}
      >
        <BrainIcon size={14} />
        <span className="thinking-chip__label">思考</span>
        <span className="thinking-chip__value">{unsupported ? '不支持' : valueLabel}</span>
        {/* 临时覆盖不再挂文字角标，一个小圆点足够。 */}
        {!unsupported && resolved.source !== 'global' ? (
          <span className="thinking-chip__dot" aria-hidden />
        ) : null}
        <ChevronDownIcon size={12} />
      </BaseButton>

      <Popover
        open={open && !unsupported}
        anchorRef={anchorRef}
        onClose={() => setOpen(false)}
        width={252}
        className="thinking-menu"
      >
        <MenuLabel>思考档位</MenuLabel>
        <MenuItem
          icon={override === null ? <CheckIcon size={12} /> : <span className="thinking-menu__dot" />}
          label={fallbackLabel}
          hint={`当前 ${THINKING_LABELS[fallbackLevel]}`}
          active={override === null}
          onClick={() => pick(null)}
        />
        <MenuSeparator />
        {THINKING_LEVELS.map((level) => (
          <MenuItem
            key={level}
            icon={override === level ? <CheckIcon size={12} /> : <span className="thinking-menu__dot" />}
            label={THINKING_LABELS[level]}
            hint={THINKING_DESCRIPTIONS[level]}
            active={override === level}
            onClick={() => pick(level)}
          />
        ))}
        <MenuSeparator />
        <div className="thinking-menu__note">
          只影响当前会话；切换会话后回到全局设置。
        </div>
        {binaryLevels ? (
          <div className="thinking-menu__note thinking-menu__note--muted">
            当前运行时（{backend}）只支持开 / 关：低 / 中 / 高都会开启思考，但不会改变思考深度。
          </div>
        ) : null}
      </Popover>
    </>
  )
}
