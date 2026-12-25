import { useMemo, useState } from 'react'
import { cn } from '../../lib/utils'
import {
  findLaunchArg,
  formatLaunchArgs,
  LAUNCH_ARG_PRESETS,
  parseLaunchArgs,
  QUICK_LAUNCH_ARGS,
  removeLaunchArg,
  setLaunchArg,
  type LaunchArgPreset,
} from '../../lib/launchArgs'
import { Button } from '../ui/primitives'
import { BaseButton } from "../ui/BaseButton"

/**
 * 附加启动参数编辑器：高频参数一点即加，长尾参数从下拉选择后填值。
 * 原始文本框保留手改能力，历史配置里的任意字符串也不会被编辑器破坏。
 */
export function LaunchArgsEditor({ value, onChange }: {
  value: string
  onChange: (value: string) => void
}) {
  const tokens = useMemo(() => parseLaunchArgs(value), [value])
  const [presetFlag, setPresetFlag] = useState('')
  const [customValue, setCustomValue] = useState('')

  const selected = LAUNCH_ARG_PRESETS.find((item) => item.flag === presetFlag)
  const selectedCurrent = selected ? findLaunchArg(tokens, selected.flag) : undefined
  const enabledCount = LAUNCH_ARG_PRESETS.filter((item) => findLaunchArg(tokens, item.flag) !== undefined).length

  const write = (nextTokens: string[]) => onChange(formatLaunchArgs(nextTokens))

  const toggleQuick = (preset: LaunchArgPreset) => {
    const current = findLaunchArg(tokens, preset.flag)
    write(current === undefined
      ? setLaunchArg(tokens, preset.flag, preset.default)
      : removeLaunchArg(tokens, preset.flag))
  }

  const choosePreset = (flag: string) => {
    const preset = LAUNCH_ARG_PRESETS.find((item) => item.flag === flag)
    if (!preset) return
    setPresetFlag(flag)
    setCustomValue(findLaunchArg(tokens, flag) ?? preset.default)
  }

  const applyCustom = () => {
    if (!selected) return
    write(setLaunchArg(tokens, selected.flag, customValue.trim() || selected.default))
  }

  const removeCustom = () => {
    if (!selected) return
    write(removeLaunchArg(tokens, selected.flag))
    setCustomValue(selected.default)
  }

  const groups = useMemo(() => {
    const labels: Record<LaunchArgPreset['group'], string> = {
      sampling: '采样',
      generation: '生成',
      memory: '线程与缓存',
    }
    return (['sampling', 'generation', 'memory'] as const).map((group) => ({
      group,
      label: labels[group],
      items: LAUNCH_ARG_PRESETS.filter((item) => item.group === group),
    }))
  }, [])

  return (
    <div className="launch-args">
      <div>
        <div className="launch-args__label">常用参数（点击添加 / 再点移除）</div>
        <div className="launch-args__chips">
          {QUICK_LAUNCH_ARGS.map((preset) => {
            const current = findLaunchArg(tokens, preset.flag)
            const active = current !== undefined
            return (
              <BaseButton
                key={preset.flag}
                type="button"
                className={cn('launch-arg-chip', active && 'launch-arg-chip--active')}
                title={`${preset.flag}${preset.hint ? ` · ${preset.hint}` : ''}`}
                onClick={() => toggleQuick(preset)}
              >
                <span>{active ? '' : '+ '}{preset.label}</span>
                <em>{active ? current : preset.default}</em>
              </BaseButton>
            )
          })}
        </div>
      </div>

      <div>
        <div className="launch-args__label">更多参数（选择后填值，已设置的参数会被更新）</div>
        <div className="launch-args__custom">
          <select
            className="input"
            aria-label="选择启动参数"
            value={presetFlag}
            onChange={(event) => choosePreset(event.target.value)}
          >
            <option value="">选择参数…</option>
            {groups.map(({ group, label, items }) => (
              <optgroup key={group} label={label}>
                {items.map((item) => (
                  <option key={item.flag} value={item.flag}>{item.label}（{item.flag}）</option>
                ))}
              </optgroup>
            ))}
          </select>
          <input
            className="input"
            aria-label="参数取值"
            placeholder={selected?.default ?? '取值'}
            value={customValue}
            disabled={!selected}
            onChange={(event) => setCustomValue(event.target.value)}
            onKeyDown={(event) => { if (event.key === 'Enter') applyCustom() }}
          />
          <Button size="sm" variant="outline" onClick={applyCustom} disabled={!selected}>
            {selectedCurrent === undefined ? '添加' : '更新'}
          </Button>
          <Button size="sm" variant="ghost" onClick={removeCustom} disabled={selectedCurrent === undefined}>
            移除
          </Button>
        </div>
      </div>

      <div>
        <div className="launch-args__label">原始参数（可直接手改）</div>
        <textarea
          className="input launch-args__raw"
          aria-label="附加启动参数原文"
          rows={2}
          spellCheck={false}
          placeholder="--temp 1.0 --top-p 0.95 --top-k 20 --min-p 0.01 --presence-penalty 1.5"
          value={value}
          onChange={(event) => onChange(event.target.value)}
        />
      </div>

      <div className="launch-args__meta">
        <span>已启用 {enabledCount} 项常用参数 · 不安全的开关（端口 / 模型路径 / 上下文等）会被后端忽略</span>
        <BaseButton
          type="button"
          className="launch-args__clear"
          onClick={() => onChange('')}
          disabled={!value.trim()}
        >
          清空
        </BaseButton>
      </div>
    </div>
  )
}
