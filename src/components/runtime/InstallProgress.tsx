import { formatBytes } from '../../lib/utils'
import { BaseButton } from '../ui/BaseButton'
import { XIcon } from '../ui/icons'

/** 与后端 install 事件对齐的展示态；由父级 RuntimesView 持有并传入。 */
export interface InstallProgressData {
  phase: string
  percent: number
  received: number
  total: number
  speedBps: number
  message?: string
}

const PHASE_LABEL: Record<string, string> = {
  download: '正在下载',
  extract: '正在解压',
  install: '正在安装',
  prepare: '正在准备',
  failed: '安装失败',
}

/**
 * 引擎安装进度：阶段 / 百分比 / 速度 / 进度条集中在同一块紧凑状态卡。
 * 收起态与展开态共用；下载阶段显示真实宽度，其余阶段用不确定态动画。
 */
export function InstallProgress({
  progress,
  onDismiss,
}: {
  progress: InstallProgressData
  onDismiss?: () => void
}) {
  const isDownload = progress.phase === 'download'
  const failed = progress.phase === 'failed'
  return (
    <div
      className={`rt-progress${failed ? ' rt-progress--failed' : ''}`}
      role={failed ? 'alert' : 'status'}
      aria-live={failed ? 'assertive' : 'polite'}
    >
      <div className="rt-progress__head">
        <span className="rt-progress__phase">
          <strong>{PHASE_LABEL[progress.phase] ?? progress.phase}</strong>
          {isDownload && progress.total > 0 ? (
            <span className="mono rt-progress__bytes">
              {formatBytes(progress.received)} / {formatBytes(progress.total)}
            </span>
          ) : null}
        </span>
        <span className="rt-progress__pct-row">
          <span className="mono rt-progress__pct">
            {isDownload
              ? `${progress.percent.toFixed(0)}%`
              : !failed && progress.speedBps > 0
                ? `${formatBytes(progress.speedBps)}/s`
                : ''}
          </span>
          {failed && onDismiss ? (
            <BaseButton
              type="button"
              className="rt-progress__dismiss"
              aria-label="关闭安装失败提示"
              title="关闭"
              onClick={onDismiss}
            >
              <XIcon size={12} />
            </BaseButton>
          ) : null}
        </span>
      </div>
      <div
        className="rt-progress__bar"
        role="progressbar"
        aria-label="安装进度"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={isDownload ? Math.round(progress.percent) : undefined}
        aria-valuetext={failed ? '安装失败' : PHASE_LABEL[progress.phase] ?? progress.phase}
      >
        <div
          className={`rt-progress__fill${isDownload || failed ? '' : ' is-indeterminate'}`}
          style={isDownload ? { width: `${progress.percent}%` } : undefined}
        />
      </div>
      <div className="rt-progress__hint">
        {progress.message ? (
          <span className="mono" title={progress.message}>{progress.message}</span>
        ) : failed ? (
          '安装失败，请查看提示或重试'
        ) : progress.speedBps > 0 && isDownload ? (
          `速度 ${formatBytes(progress.speedBps)}/s · 使用配置中的代理`
        ) : progress.phase === 'prepare' ? (
          '正在准备安装环境，请稍候…'
        ) : (
          '正在安装，请稍候…'
        )}
      </div>
    </div>
  )
}
