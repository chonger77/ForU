import { useState } from 'react'
import type { RuntimeInfo, RuntimeVersionOption } from '../../lib/types'
import { Badge, Button } from '../ui/primitives'
import { AnimatedBadge, AnimatedPresence } from '../../motion'
import { InstallProgress, type InstallProgressData } from './InstallProgress'
import { BaseButton } from "../ui/BaseButton"

/** Qwen4 / 新分词器需要的 llama.cpp 最低构建号（与后端 version_sort_key 一致）。 */
const LLAMACPP_MIN_BUILD = 12973
const PREVIEW_COUNT = 5

/** 与后端 version_sort_key 一致：bNNNN 取构建号，语义化版本按段编码。 */
function versionKey(version: string): number {
  const raw = version.trim()
  if (/^[bB]\d+/.test(raw)) return Number(raw.match(/^\D*(\d+)/)?.[1] ?? 0)
  if (/^\d+$/.test(raw)) return Number(raw)
  const parts = (raw.match(/\d+/g) ?? []).slice(0, 4).map((part) => Math.min(Number(part), 9999))
  if (parts.length === 0) return 0
  return parts.reduce((key, part, index) => key + part * 10000 ** (3 - index), 0)
}

export interface VersionPanelProps {
  info: RuntimeInfo
  versions: RuntimeVersionOption[]
  versionsLoading: boolean
  versionError: string
  busyKey: string
  installProgress: InstallProgressData | null
  onDismissProgress?: () => void
  versionDraft: string
  defaultVersion: string
  onDraftChange: (value: string) => void
  onInstall: (version?: string, mode?: 'upgrade' | 'install') => void
  onReloadVersions: () => void
}

/**
 * 展开态「版本管理」面板，自上而下三块，彼此有明确边界：
 *   ① 安装进度条（仅安装中显示；引擎身份/版本/路径已在主行展示，不重复一遍）
 *   ② 版本列表表头 + 默认 5 条 + 展开全部（列对齐，安装中禁用）
 *   ③ 加载 / 失败 / 空态提示与指定版本输入条（独立操作区，与列表以 hairline 分隔）
 * 只负责展示与把事件回传父级，不持有任何安装 / 网络状态。
 */
export function VersionPanel({
  info,
  versions,
  versionsLoading,
  versionError,
  busyKey,
  installProgress,
  onDismissProgress,
  versionDraft,
  defaultVersion,
  onDraftChange,
  onInstall,
  onReloadVersions,
}: VersionPanelProps) {
  const [showAll, setShowAll] = useState(false)

  const visible = showAll ? versions : versions.slice(0, PREVIEW_COUNT)
  const hasMore = versions.length > PREVIEW_COUNT
  const showProgress = installProgress && busyKey.startsWith(`${info.id}:`)

  return (
    <div className="rt-vpanel">
      {/* 安装进度：主行已完整展示身份、版本与路径，这里只在真的有任务时出现 */}
      {showProgress ? (
        <div className="rt-vsummary">
          <InstallProgress progress={installProgress} onDismiss={onDismissProgress} />
        </div>
      ) : null}

      {/* ① 版本列表：列对齐，默认只看最新几条 */}
      <div className="rt-vpanel__section">
        <div className="rt-vlist__head">
          <div className="rt-vlist__title">
            <strong>可安装版本</strong>
            <span className="muted">来自{info.id === 'llamacpp' || info.id === 'mistralrs' ? ' GitHub Releases' : ' pip 镜像'}</span>
            <AnimatedBadge value={versions.length} className="rt-vlist__count" title={`共 ${versions.length} 个版本`} />
          </div>
          <Button variant="ghost" size="sm" loading={versionsLoading} onClick={onReloadVersions}>
            刷新
          </Button>
        </div>

        {versionError ? (
          <p className="rt-vpanel__error">
            <span>版本列表获取失败：{versionError}</span>
            <span className="muted">可到「镜像与版本」调整代理 / pip 源后刷新，或在下方手动输入版本号安装。</span>
          </p>
        ) : null}

        {versionsLoading && versions.length === 0 ? (
          <div className="rt-vpanel__placeholder">正在获取实时版本…</div>
        ) : null}
        {!versionsLoading && !versionError && versions.length === 0 ? (
          <div className="rt-vpanel__placeholder">暂无可用版本。点「刷新」重试，或在下方手动输入版本号。</div>
        ) : null}

        {visible.length > 0 ? (
          <>
            <div className="rt-vlist__cols" aria-hidden="true">
              <span>版本</span><span>发布日期</span><span>能力</span><span>操作</span>
            </div>
            <AnimatedPresence show={visible.length > 0} preset="fade">
              <div className="rt-vlist">
                {visible.map((v) => {
                  const currentBuild = versionKey(info.version)
                  // 未知/空版本号会返回 0，必须避免与 build=0 的条目误判成「当前版本」。
                  const isCurrent = (currentBuild > 0 && v.build > 0 && currentBuild === v.build)
                    || (info.installed && info.version.trim().replace(/^v/i, '') === v.version.replace(/^v/i, ''))
                  const isLatest = v.build === Math.max(...versions.map((x) => x.build))
                  const isBusy = busyKey === `${info.id}:${v.version}`
                  const disabled = Boolean(busyKey) && !isBusy
                  return (
                    <div className={`rt-vrow${isCurrent ? ' is-current' : ''}`} key={v.version}>
                      <span className="mono rt-vrow__ver">{v.version}</span>
                      <span className="rt-vrow__date muted">{v.releasedAt || '日期未知'}</span>
                      <span className="rt-vrow__tags">
                        {isLatest ? <Badge tone="accent">最新</Badge> : null}
                        {info.id === 'llamacpp' && v.build >= LLAMACPP_MIN_BUILD && !isLatest ? (
                          <Badge tone="success">Qwen4</Badge>
                        ) : null}
                        {isCurrent ? <Badge>当前</Badge> : null}
                      </span>
                      <span className="rt-vrow__action">
                        <Button
                          variant={isCurrent ? 'ghost' : 'outline'}
                          size="sm"
                          loading={isBusy}
                          disabled={disabled}
                          onClick={() => onInstall(v.version)}
                        >
                          {isBusy ? '安装中' : isCurrent ? '重装' : '安装'}
                        </Button>
                      </span>
                    </div>
                  )
                })}
              </div>
            </AnimatedPresence>
            {hasMore ? (
              <BaseButton type="button" className="rt-vlist__more" onClick={() => setShowAll((v) => !v)}>
                {showAll ? '收起版本' : `展开全部 ${versions.length} 个版本`}
              </BaseButton>
            ) : null}
          </>
        ) : null}
      </div>

      {/* ③ 指定版本：独立操作条，与列表明确分隔 */}
      <div className="rt-vcustom">
        <label className="rt-vcustom__label" htmlFor={`rt-vcustom-${info.id}`}>
          <span>指定版本</span>
          <span className="muted" id={`rt-vcustom-hint-${info.id}`}>版本号 / b 号 / 分支地址，留空按默认版本</span>
        </label>
        <input
          id={`rt-vcustom-${info.id}`}
          className="input rt-vcustom__input"
          aria-label={`${info.name} 指定版本`}
          aria-describedby={`rt-vcustom-hint-${info.id}`}
          placeholder={defaultVersion || '默认 · 稳定版'}
          value={versionDraft}
          onChange={(event) => onDraftChange(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !busyKey) {
              event.preventDefault()
              onInstall(undefined, 'install')
            }
          }}
        />
        <Button
          variant="ghost"
          size="sm"
          loading={busyKey === `${info.id}:${versionDraft.trim() || 'default'}`}
          disabled={Boolean(busyKey)}
          onClick={() => onInstall(undefined, 'install')}
        >
          {versionDraft.trim()
            ? info.installed ? '重新安装指定版本' : '安装指定版本'
            : info.installed ? '重新安装默认版本' : '安装默认版本'}
        </Button>
      </div>
    </div>
  )
}
