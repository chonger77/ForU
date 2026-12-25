import { Badge, Button } from '../ui/primitives'
import { InstallProgress, type InstallProgressData } from './InstallProgress'
import { isRuntimeOutdated, isVersionUnknown } from '../../lib/runtimeVersion'
import type { RuntimeInfo } from '../../lib/types'

export interface ExternalVersionPanelProps {
  info: RuntimeInfo
  /** 优先取服务接口回报的运行中版本，其次取本机 CLI 版本。 */
  currentVersion: string
  reachable: boolean
  latestChecking: boolean
  updating: boolean
  restarting: boolean
  installProgress: InstallProgressData | null
  onDismissProgress: () => void
  onCheckLatest: () => void
  onProbe: () => void
  onUpdate: () => void
  onRestartService: () => void
  onOpenDownload: () => void
}

/**
 * 外部服务（如 Ollama）的版本管理面板：
 * 与主行的身份区不重复，只提供「当前版本 / 上游最新 / 本机路径」三项可查信息，
 * 以及检查更新、重新探测、应用内更新和官网兜底入口。
 */
export function ExternalVersionPanel({
  info,
  currentVersion,
  reachable,
  latestChecking,
  updating,
  restarting,
  installProgress,
  onDismissProgress,
  onCheckLatest,
  onProbe,
  onUpdate,
  onRestartService,
  onOpenDownload,
}: ExternalVersionPanelProps) {
  const hasVersion = Boolean(currentVersion) && !isVersionUnknown(currentVersion)
  const cliVersion = info.version && !isVersionUnknown(info.version) ? info.version : ''
  // 本机 CLI 已升级但运行中的服务仍是旧进程：直接提示并允许一键重启生效。
  const serviceBehindCli = hasVersion && Boolean(cliVersion) && cliVersion !== currentVersion
  const outdated = isRuntimeOutdated({
    ...info,
    installed: hasVersion,
    version: currentVersion,
  })
  const upToDate = hasVersion && Boolean(info.latest) && !outdated
  const isHomebrew = info.installMethod === 'homebrew'
  const methodLabel = isHomebrew
    ? 'Homebrew'
    : info.installMethod === 'standalone'
      ? '独立安装'
      : '未识别（自动适配）'
  const status = !hasVersion
    ? <Badge tone="neutral">版本未知</Badge>
    : serviceBehindCli
      ? <Badge tone="warning">服务运行旧版</Badge>
      : outdated
        ? <Badge tone="warning">可更新 {info.latest}</Badge>
        : upToDate
          ? <Badge tone="success">已是最新</Badge>
          : null

  return (
    <div className="rt-vpanel rt-vpanel--external">
      {installProgress ? (
        <div className="rt-vsummary">
          <InstallProgress progress={installProgress} onDismiss={onDismissProgress} />
        </div>
      ) : null}

      <div className="rt-vpanel__section">
        <div className="rt-vlist__head">
          <div className="rt-vlist__title">
            <strong>版本信息</strong>
            <span className="muted">来自本机 CLI / 服务接口与上游 Release</span>
          </div>
          <Button variant="ghost" size="sm" loading={latestChecking} onClick={onCheckLatest}>
            检查最新版本
          </Button>
        </div>
        <div className="rt-external-ver">
          <div className="rt-external-ver__item">
            <span className="rt-external-ver__label">当前版本</span>
            <span className="rt-external-ver__value">
              <strong className={`mono${hasVersion ? '' : ' is-unknown'}`}>
                {hasVersion ? currentVersion : '未检测到'}
              </strong>
              {status}
              {serviceBehindCli ? <span className="rt-external-ver__hint mono">本机 CLI {cliVersion}</span> : null}
            </span>
          </div>
          <div className="rt-external-ver__item">
            <span className="rt-external-ver__label">上游最新</span>
            <span className="rt-external-ver__value">
              <strong className="mono">{info.latest || '尚未检查'}</strong>
            </span>
          </div>
          <div className="rt-external-ver__item">
            <span className="rt-external-ver__label">本机路径</span>
            <span className="rt-external-ver__value">
              <span className="mono rt-external-ver__path" title={info.path || undefined}>
                {info.path || '未找到 Ollama 命令行（可仍通过服务接口读取版本）'}
              </span>
            </span>
          </div>
          <div className="rt-external-ver__item">
            <span className="rt-external-ver__label">安装方式</span>
            <span className="rt-external-ver__value">
              <span>{methodLabel}</span>
            </span>
          </div>
        </div>
      </div>

      <div className="rt-vpanel__section">
        <p className="rt-external-ver__note">
          {isHomebrew ? (
            <>
              检测到 Homebrew 安装，更新优先执行 <code>brew update &amp;&amp; brew upgrade ollama</code>；
              失败时自动回退 <code>ollama update</code> 或官网下载。更新完成后会自动重启运行中的服务，无需手动重启。
            </>
          ) : (
            <>
              Ollama 是独立外部服务，更新优先通过 <code>ollama update</code> 执行；
              若当前安装方式不支持，会自动回退 Homebrew 升级或官网下载，并自动重启服务使新版本生效。
            </>
          )}
          {reachable ? '' : ' 当前未连上服务，版本可能不是最新运行状态。'}
        </p>
        <div className="rt-external-ver__actions">
          {serviceBehindCli ? (
            <Button variant="primary" size="sm" loading={restarting} disabled={updating || restarting} onClick={onRestartService}>
              重启服务生效
            </Button>
          ) : (
            <Button variant="primary" size="sm" loading={updating} disabled={updating || restarting} onClick={onUpdate}>
              {isHomebrew ? '通过 Homebrew 更新' : '更新到最新版'}
            </Button>
          )}
          <Button variant="outline" size="sm" disabled={updating || restarting} onClick={onProbe}>
            重新探测
          </Button>
          <Button variant="ghost" size="sm" onClick={onOpenDownload}>
            打开官网下载
          </Button>
        </div>
      </div>
    </div>
  )
}
