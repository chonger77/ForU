import { useState } from 'react'
import type { QuickPrompt } from '../../lib/types'
import { DEFAULT_QUICK_PROMPTS, useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { PlusIcon, TrashIcon } from '../ui/icons'
import { Button } from '../ui/primitives'
import { Dialog } from '../ui/Dialog'
import { BaseButton } from "../ui/BaseButton"

function newId(): string {
  return `qp-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
}

/**
 * 快捷提示词管理弹窗：增删改查 + 拖动排序。
 * 修改直接写入 settings store，由调用方在关闭时统一 save() 持久化。
 */
export function QuickPromptManager({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const settings = useSettingsStore((s) => s.settings)
  const update = useSettingsStore((s) => s.update)
  const save = useSettingsStore((s) => s.save)
  const toast = useUiStore((s) => s.toast)

  // 本地工作副本，点「保存」才写回并持久化；取消则丢弃。
  const [draft, setDraft] = useState<QuickPrompt[] | null>(null)
  const [dragIndex, setDragIndex] = useState<number | null>(null)
  const [overIndex, setOverIndex] = useState<number | null>(null)

  const items = draft ?? settings.quickPrompts ?? DEFAULT_QUICK_PROMPTS

  const patch = (next: QuickPrompt[]) => setDraft(next)

  const addItem = () => {
    patch([...items, { id: newId(), label: '新提示词', prompt: '' }])
  }

  const changeItem = (index: number, field: 'label' | 'prompt', value: string) => {
    patch(items.map((item, i) => (i === index ? { ...item, [field]: value } : item)))
  }

  const removeItem = (index: number) => {
    patch(items.filter((_, i) => i !== index))
  }

  const moveItem = (from: number, to: number) => {
    if (from === to || from < 0 || to < 0 || from >= items.length || to >= items.length) return
    const next = [...items]
    const [moved] = next.splice(from, 1)
    next.splice(to, 0, moved)
    patch(next)
  }

  const resetDefaults = () => patch(DEFAULT_QUICK_PROMPTS.map((item) => ({ ...item })))

  const commit = async () => {
    // 过滤空标签，prompt 可为空（等于插入空串），但至少要有标签。
    const cleaned = items
      .filter((item) => item.label.trim().length > 0)
      .map((item) => ({ ...item, label: item.label.trim(), prompt: item.prompt }))
    update({ quickPrompts: cleaned })
    const saved = await save({ quickPrompts: cleaned })
    if (!saved) return
    setDraft(null)
    onOpenChange(false)
    toast('success', `已保存 ${cleaned.length} 条快捷提示词`)
  }

  const cancel = () => {
    setDraft(null)
    setDragIndex(null)
    setOverIndex(null)
    onOpenChange(false)
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) cancel()
        else onOpenChange(true)
      }}
      title="管理快捷提示词"
      description="拖动条目可调整显示顺序；点击条目右侧的垃圾桶图标删除。保存后在对话空态页生效。"
      width={560}
      footer={
        <>
          <Button variant="ghost" onClick={resetDefaults}>恢复默认</Button>
          <Button variant="ghost" onClick={cancel}>取消</Button>
          <Button variant="primary" onClick={() => void commit()}>保存</Button>
        </>
      }
    >
      <div className="qpm-list">
        {items.length === 0 ? (
          <div className="qpm-empty">暂无提示词，点击下方「添加」新建一条。</div>
        ) : null}
        {items.map((item, index) => (
          <div
            key={item.id}
            className={`qpm-row${dragIndex === index ? ' qpm-row--dragging' : ''}${overIndex === index && dragIndex !== index ? ' qpm-row--over' : ''}`}
            draggable
            onDragStart={(e) => {
              setDragIndex(index)
              e.dataTransfer.effectAllowed = 'move'
              e.dataTransfer.setData('text/plain', String(index))
            }}
            onDragOver={(e) => {
              e.preventDefault()
              e.dataTransfer.dropEffect = 'move'
              setOverIndex(index)
            }}
            onDragLeave={() => setOverIndex((cur) => (cur === index ? null : cur))}
            onDrop={(e) => {
              e.preventDefault()
              const from = dragIndex ?? Number(e.dataTransfer.getData('text/plain'))
              moveItem(from, index)
              setDragIndex(null)
              setOverIndex(null)
            }}
            onDragEnd={() => {
              setDragIndex(null)
              setOverIndex(null)
            }}
          >
            <span className="qpm-row__handle" title="按住拖动排序" aria-hidden>⠿</span>
            <div className="qpm-row__fields">
              <input
                className="input qpm-row__label"
                value={item.label}
                maxLength={24}
                placeholder="显示名称，如：代码审查"
                onChange={(e) => changeItem(index, 'label', e.target.value)}
              />
              <textarea
                className="textarea qpm-row__prompt"
                value={item.prompt}
                rows={2}
                placeholder="点击后填入输入框的提示词内容"
                onChange={(e) => changeItem(index, 'prompt', e.target.value)}
              />
            </div>
            <BaseButton
              type="button"
              className="qpm-row__remove"
              aria-label={`删除 ${item.label || '该提示词'}`}
              title="删除"
              onClick={() => removeItem(index)}
            >
              <TrashIcon size={14} />
            </BaseButton>
          </div>
        ))}
      </div>
      <Button variant="outline" className="qpm-add" onClick={addItem}>
        <PlusIcon size={14} />
        添加提示词
      </Button>
    </Dialog>
  )
}
