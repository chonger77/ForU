import { useEffect, useRef, useState } from 'react'
import type { MouseEvent } from 'react'
import type { ModelProfile, ModelRecord } from '../../lib/types'
import { baseModelName, formatBytes, modelOriginUrl } from '../../lib/utils'
import { estimateLocalMemoryFit } from '../../lib/localModelFit'
import { CopyIcon, FolderIcon, TrashIcon } from '../ui/icons'
import { BaseButton } from '../ui/BaseButton'
import { Button } from '../ui/primitives'
import { Tooltip } from '../ui/Tooltip'

/** 常见组织 / 仓库前缀：标题只保留核心模型名，组织名交给副行展示。 */
const ORG_PREFIX =
  /^(mlx-community|bartowski|unsloth|TheBloke|Qwen|meta-llama|mistralai|deepseek-ai|google|nvidia|HuggingFaceTB|cpatonn|city96|llm-community)\//i

/** 本地模型列表主标题：剥离常见组织前缀与量化后缀，避免真正模型名被挤掉。 */
export function displayLocalModelName(name: string, repo?: string | null, quant?: string | null): string {
  const base = baseModelName(name, quant)
  const org = repo?.includes('/') ? repo.split('/')[0] : ''
  const dynamicPrefix = org ? new RegExp(`^${org.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/`, 'i') : null
  const stripped = base.replace(ORG_PREFIX, '').replace(dynamicPrefix ?? /$^/, '').trim()
  return stripped || base
}

/** 格式徽记短码：整行只出现一次，不再写「格式」字段。 */
export function formatBadge(format: string): string {
  switch (format.toLowerCase()) {
    case 'gguf': return 'GGUF'
    case 'mlx': return 'MLX'
    case 'safetensors': return 'ST'
    case 'onnx': return 'ONNX'
    default: return format.slice(0, 4).toUpperCase() || 'MODEL'
  }
}

/** 中间省略长路径：保留开头目录与末尾文件名，鼠标悬停 Tooltip 给全路径。 */
export function middleEllipsis(value: string, max = 42): string {
  const clean = value.replace(/\\/g, '/')
  if (clean.length <= max) return clean
  const tailLen = Math.max(1, Math.min(Math.floor(max * 0.62), clean.length - 2))
  const headLen = Math.max(0, max - tailLen - 1)
  return `${clean.slice(0, headLen)}…${clean.slice(clean.length - tailLen)}`
}

export interface LocalModelListProps {
  models: ModelRecord[]
  profiles: Record<string, ModelProfile>
  activeId: string | null
  busyId: string | null
  usableGb: number
  onLoad: (model: ModelRecord) => void
  onReveal: (model: ModelRecord) => void
  onCopyPath: (path: string) => void
  onCopyLink: (url: string) => void
  onDelete: (model: ModelRecord) => void
}

/**
 * 本地模型「全 1 级」清单：无表头 + 纯值列 + 操作全平铺。
 * 无详情抽屉、无 ⋯ 菜单、无遮罩；所有信息与管理动作在列表内一次点击直达。
 */
export function LocalModelList({
  models,
  profiles,
  activeId,
  busyId,
  usableGb,
  onLoad,
  onReveal,
  onCopyPath,
  onCopyLink,
  onDelete,
}: LocalModelListProps) {
  const busyModel = busyId ? models.find((m) => m.id === busyId) : undefined
  const busyLabel = busyModel ? displayLocalModelName(busyModel.name, busyModel.repo, busyModel.quant) : ''

  return (
    <div className="local-table" role="list" aria-label="本地模型文件">
      {models.map((model) => (
        <LocalModelRow
          key={model.id}
          model={model}
          profile={profiles[model.id]}
          active={model.id === activeId}
          busy={busyId === model.id}
          otherBusy={busyId !== null && busyId !== model.id}
          busyLabel={busyLabel}
          usableGb={usableGb}
          onLoad={() => onLoad(model)}
          onReveal={() => onReveal(model)}
          onCopyPath={onCopyPath}
          onCopyLink={onCopyLink}
          onDelete={() => onDelete(model)}
        />
      ))}
    </div>
  )
}

function LocalModelRow({
  model,
  profile,
  active,
  busy,
  otherBusy,
  busyLabel,
  usableGb,
  onLoad,
  onReveal,
  onCopyPath,
  onCopyLink,
  onDelete,
}: {
  model: ModelRecord
  profile?: ModelProfile
  active: boolean
  busy: boolean
  otherBusy: boolean
  busyLabel: string
  usableGb: number
  onLoad: () => void
  onReveal: () => void
  onCopyPath: (path: string) => void
  onCopyLink: (url: string) => void
  onDelete: () => void
}) {
  const [copied, setCopied] = useState(false)
  const copyTimer = useRef<number | null>(null)
  useEffect(() => () => {
    if (copyTimer.current !== null) window.clearTimeout(copyTimer.current)
  }, [])

  const displayName = displayLocalModelName(model.name, model.repo, model.quant)
  const origin = modelOriginUrl(model)
  const path = model.path ?? ''
  const fit = estimateLocalMemoryFit(model, usableGb)
  const source = model.repo ? model.repo.split('/')[0] : '本机'
  const hints = [
    profile?.recommendedQuant ? `建议 ${profile.recommendedQuant}` : null,
    model.hasProjector || profile?.vision ? '视觉' : null,
    profile?.tools === true ? '工具' : null,
    profile?.mtp ? 'MTP' : null,
  ].filter(Boolean) as string[]

  const flashCopied = () => {
    setCopied(true)
    if (copyTimer.current !== null) window.clearTimeout(copyTimer.current)
    copyTimer.current = window.setTimeout(() => setCopied(false), 1500)
  }
  const copyPath = (event: MouseEvent) => {
    event.stopPropagation()
    if (!path) return
    onCopyPath(path)
    flashCopied()
  }
  const copyAction = (event: MouseEvent) => {
    event.stopPropagation()
    // 有来源仓库链接：单击复制链接，Shift+点击复制本地路径；
    // 纯本地未关联仓库：单击直接复制本地路径，不渲染灰掉的死按钮。
    if (origin && !event.shiftKey) onCopyLink(origin)
    else if (path) copyPath(event)
  }
  const copyLabel = origin && path
    ? '复制来源链接（Shift+点击复制本地路径）'
    : origin
      ? '复制来源链接'
      : path
        ? '点击复制本地路径'
        : '无可复制内容'
  const primaryTooltip = otherBusy
    ? `正在加载 ${busyLabel || '另一个模型'}，完成后即可切换`
    : active
      ? busy ? '正在重新加载' : '当前使用中，点击重新加载'
      : busy ? '正在加载' : '加载该模型'

  return (
    <div
      className={`local-table__row${active ? ' local-table__row--active' : ''}`}
      role="listitem"
      aria-label={displayName}
    >
      {/* 第 1 列 · 上半：格式徽记 + 核心模型名 */}
      <div className="local-table__ident">
        <Tooltip label={model.name}>
          <span className={`local-table__badge local-table__badge--${model.format.toLowerCase()}`}>
            {formatBadge(model.format)}
          </span>
        </Tooltip>
        <Tooltip label={model.name}>
          <span className="local-table__name">{displayName}</span>
        </Tooltip>
      </div>

      {/* 第 1 列 · 下半：来源 + 中间省略路径（点击即复制）+ 轻量提示 */}
      <div className="local-table__path">
        <span className="local-table__source" title={model.repo ?? undefined}>{source}</span>
        {path ? (
          <Tooltip label={copied ? '已复制本地路径' : '点击复制本地路径'}>
            <BaseButton
              type="button"
              className={`local-table__path-btn${copied ? ' is-copied' : ''}`}
              title={path}
              aria-label={`复制本地路径：${path}`}
              onClick={copyPath}
            >
              <span className="local-table__path-text">
                {copied ? '已复制' : middleEllipsis(path)}
              </span>
            </BaseButton>
          </Tooltip>
        ) : null}
        {hints.map((hint) => <span className="local-table__hint" key={hint}>{hint}</span>)}
        <span className={`local-table__fit-hint local-table__fit-hint--${fit.tone}`}>
          {fit.advice}
        </span>
      </div>

      {/* 第 2–4 列：纯值规格，无行内重复标签 */}
      <div className="local-table__specs">
        <span className="local-table__cell--params" title="参数量">
          {model.paramsB ? `${model.paramsB}B` : '—'}
        </span>
        <span className="local-table__cell--quant" title={model.quant ? `量化 ${model.quant}` : undefined}>
          {model.quant ?? '—'}
        </span>
        <span className="local-table__cell--size" title={formatBytes(model.sizeBytes)}>
          {formatBytes(model.sizeBytes)}
        </span>
      </div>

      {/* 第 5 列：单一口径进度条 + 百分比 + 悬停明细 */}
      <div className="local-table__fit">
        <Tooltip label={fit.detail}>
          <span
            className="local-table__fit-inner"
            role="progressbar"
            aria-label="预估内存占用"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={fit.percent}
            aria-valuetext={fit.detail}
          >
            <span className="local-table__fit-track" aria-hidden="true">
              <i
                className={`local-table__fit-fill local-table__fit-fill--${fit.tone}`}
                style={{ width: `${Math.min(100, fit.percent)}%` }}
              />
            </span>
            <span className={`local-table__fit-label local-table__fit-label--${fit.tone}`}>
              {fit.label}
            </span>
          </span>
        </Tooltip>
        <span className={`local-table__fit-advice local-table__fit-advice--${fit.tone}`}>
          {fit.advice}
        </span>
      </div>

      {/* 第 6 列：主操作 + 定位 + 复制 + 删除，全部 1 级常驻 */}
      <div className="local-table__actions">
        <Tooltip label={primaryTooltip}>
          {active ? (
            <BaseButton
              type="button"
              className="local-table__primary local-table__live"
              disabled={busy || otherBusy}
              aria-label={busy ? '正在重新加载' : '当前使用中，点击重新加载'}
              onClick={(event) => { event.stopPropagation(); onLoad() }}
            >
              <span className="local-table__live-dot" aria-hidden />
              {busy ? '加载中' : '使用中'}
            </BaseButton>
          ) : (
            <Button
              size="sm"
              variant="outline"
              className="local-table__primary"
              loading={busy}
              disabled={otherBusy}
              onClick={(event) => { event.stopPropagation(); onLoad() }}
            >
              {busy ? '加载中' : '加载'}
            </Button>
          )}
        </Tooltip>

        <Tooltip label="在 Finder 中显示">
          <BaseButton
            type="button"
            className="local-table__icon-btn"
            disabled={!path}
            aria-label={`在 Finder 中显示 ${displayName}`}
            onClick={(event) => { event.stopPropagation(); onReveal() }}
          >
            <FolderIcon size={14} />
          </BaseButton>
        </Tooltip>

        <Tooltip label={copyLabel}>
          <BaseButton
            type="button"
            className="local-table__icon-btn"
            disabled={!origin && !path}
            aria-label={origin ? `复制 ${displayName} 来源链接` : `复制 ${displayName} 本地路径`}
            onClick={copyAction}
          >
            <CopyIcon size={14} />
          </BaseButton>
        </Tooltip>

        <Tooltip label="删除模型">
          <BaseButton
            type="button"
            className="local-table__icon-btn local-table__icon-btn--danger"
            aria-label={`删除 ${displayName}`}
            onClick={(event) => { event.stopPropagation(); onDelete() }}
          >
            <TrashIcon size={14} />
          </BaseButton>
        </Tooltip>
      </div>
    </div>
  )
}
