import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { ROLE_PRESETS, getRolePreset } from '../../lib/roles'
import { CheckIcon, ChevronDownIcon, UserIcon } from '../ui/icons'

/**
 * 角色选择器：一键给模型指定专业角色，把对应预设写入系统提示词。
 *
 * 交互：点击展开角色列表（含一句话定位说明），选中后立即回调 onSelect(preset)，
 * 由父级把 prompt 写入当前层级（会话级或全局）的 systemPrompt。选择器本身
 * 展示当前生效的角色名（由父级传入 currentRoleId，用于回显）。
 *
 * 菜单用 portal 渲染到 body：它原本是面板内的绝对定位元素，会被右栏滚动容器
 * 裁掉一半，靠近面板底部时根本点不到后半段选项。
 *
 * 可复用：会话配置（RightPanel）与全局设置（SettingsView）共用同一个组件。
 */
export function RoleSelector({
  currentRoleId,
  onSelect,
  disabled,
  inline = false,
  emptyLabel = '选择角色',
}: {
  currentRoleId: string | null
  onSelect: (prompt: string, roleId: string) => void
  disabled?: boolean
  /** 紧凑形态：放进标题行右端，只占按钮宽度。 */
  inline?: boolean
  /** 当前提示词不匹配任何预设时的回显文案（如「自定义」）。 */
  emptyLabel?: string
}) {
  const [open, setOpen] = useState(false)
  const [menuStyle, setMenuStyle] = useState<{ top: number; left: number; width: number; maxHeight: number } | null>(null)
  const triggerRef = useRef<HTMLButtonElement>(null)
  const current = currentRoleId ? getRolePreset(currentRoleId) : undefined

  // 菜单跟随触发器定位；面板滚动、窗口缩放时实时更新，避免菜单与按钮脱节。
  useLayoutEffect(() => {
    if (!open) return
    const update = () => {
      const el = triggerRef.current
      if (!el) return
      const rect = el.getBoundingClientRect()
      const margin = 12
      const width = Math.max(rect.width, 240)
      const left = Math.min(Math.max(rect.left, margin), Math.max(margin, window.innerWidth - width - margin))
      const below = window.innerHeight - rect.bottom - margin
      const above = rect.top - margin
      // 下方放不下 320px 时改到上方展开，两个方向都不够才压缩高度。
      const openUp = below < 220 && above > below
      const maxHeight = Math.max(160, Math.min(320, openUp ? above : below))
      setMenuStyle({
        top: openUp ? rect.top - 6 - maxHeight : rect.bottom + 6,
        left,
        width,
        maxHeight,
      })
    }
    update()
    window.addEventListener('scroll', update, true)
    window.addEventListener('resize', update)
    return () => {
      window.removeEventListener('scroll', update, true)
      window.removeEventListener('resize', update)
    }
  }, [open])

  // Esc 只关菜单，不让全局 Esc 顺带停止正在进行的生成。
  useEffect(() => {
    if (!open) return
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return
      event.preventDefault()
      event.stopPropagation()
      setOpen(false)
      triggerRef.current?.focus()
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [open])

  return (
    <div className={`role-selector${inline ? ' role-selector--inline' : ''}`}>
      <button
        ref={triggerRef}
        type="button"
        className="role-selector__trigger"
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        <span className="role-selector__icon">
          <UserIcon size={14} />
        </span>
        <span className="role-selector__label">
          {current ? current.label : emptyLabel}
        </span>
        <ChevronDownIcon size={14} className={open ? 'role-selector__chev role-selector__chev--open' : 'role-selector__chev'} />
      </button>

      {open
        ? createPortal(
            <>
              <div className="role-selector__scrim" onClick={() => setOpen(false)} />
              <div
                className="role-selector__menu role-selector__menu--portal"
                role="listbox"
                style={
                  menuStyle
                    ? { top: menuStyle.top, left: menuStyle.left, width: menuStyle.width, maxHeight: menuStyle.maxHeight }
                    : { visibility: 'hidden' }
                }
              >
                {ROLE_PRESETS.map((role) => {
                  const active = role.id === currentRoleId
                  return (
                    <button
                      key={role.id}
                      type="button"
                      role="option"
                      aria-selected={active}
                      className={`role-selector__item${active ? ' role-selector__item--active' : ''}`}
                      onClick={() => {
                        onSelect(role.prompt, role.id)
                        setOpen(false)
                      }}
                    >
                      <span className="role-selector__item-label">{role.label}</span>
                      <span className="role-selector__item-tag">{role.tag}</span>
                      {active ? <CheckIcon size={13} className="role-selector__item-check" /> : null}
                    </button>
                  )
                })}
              </div>
            </>,
            document.body,
          )
        : null}
    </div>
  )
}
