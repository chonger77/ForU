import { useEffect, useState } from 'react'
import { useModelsStore } from '../../stores/models'
import { shortModelName } from '../../lib/utils'
import { SparklesIcon } from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

/**
 * 模型加载状态条：对话区顶部唯一、紧凑的加载状态呈现。
 *
 * 设计取向「小巧不抢戏」：不是全宽横幅，而是左对齐的胶囊条，图标、模型名、
 * 阶段文案、分段进度全部收进一行，耗时在最右。加载要几十秒，它需要清晰
 * 可见，但不应像弹窗一样霸占整行——像聊天软件里的状态指示条那样自然。
 *
 * 分段进度（识别格式 → 评估内存 → 准备运行时 → 加载权重）由后端推 4 个真实
 * 阶段，前端据此画 4 段，当前段高亮流动——诚实、不造假百分比。
 */
export function LoadingProgress() {
  const state = useModelsStore((s) => s.engine.state)
  const modelName = useModelsStore((s) => s.engine.modelName ?? s.engine.modelId)
  const message = useModelsStore((s) => s.engine.message)
  const stage = useModelsStore((s) => s.engine.loadingStage)
  const total = useModelsStore((s) => s.engine.loadingTotal)
  const loadingSinceMs = useModelsStore((s) => s.engine.loadingSinceMs)
  const stopEngine = useModelsStore((s) => s.stopEngine)
  const [aborting, setAborting] = useState(false)

  /** 兜底中断：加载再慢用户也不该只能干等，点一下即停引擎并释放。 */
  const abort = () => {
    setAborting(true)
    void stopEngine().finally(() => setAborting(false))
  }

  const [elapsed, setElapsed] = useState(0)
  useEffect(() => {
    if (state !== 'loading' || !loadingSinceMs) return
    const tick = () => setElapsed(Math.max(0, Math.floor((Date.now() - loadingSinceMs) / 1000)))
    const initTimer = window.setTimeout(tick, 0)
    const timer = window.setInterval(tick, 500)
    return () => {
      window.clearTimeout(initTimer)
      window.clearInterval(timer)
    }
  }, [state, loadingSinceMs])
  const shownElapsed = state === 'loading' && loadingSinceMs ? elapsed : 0

  if (state !== 'loading') return null

  const hasStage = typeof stage === 'number' && typeof total === 'number' && total > 0
  const label = shortModelName(modelName ?? '模型')

  return (
    <div className="loading-progress" role="status" aria-live="polite">
      <span className="loading-progress__icon">
        <SparklesIcon size={14} />
      </span>

      <span className="loading-progress__model">{label}</span>

      {hasStage ? (
        <span
          className="loading-progress__track"
          role="progressbar"
          aria-label="模型加载阶段"
          aria-valuemin={0}
          aria-valuemax={total}
          aria-valuenow={stage}
        >
          {Array.from({ length: total }, (_, i) => {
            const done = i < stage
            const current = i === stage
            return (
              <span
                key={i}
                className={`loading-progress__seg${done ? ' loading-progress__seg--done' : ''}${current ? ' loading-progress__seg--current' : ''}`}
              />
            )
          })}
        </span>
      ) : (
        <span className="loading-progress__track loading-progress__track--indeterminate">
          <span className="loading-progress__sweep" />
        </span>
      )}

      <span className="loading-progress__message">{message || '正在加载模型…'}</span>

      <span className="loading-progress__elapsed">
        {shownElapsed > 0 ? `${shownElapsed}s` : ''}
      </span>

      <BaseButton
        type="button"
        className="loading-progress__abort"
        title="中断加载：停止内置引擎并释放内存"
        disabled={aborting}
        onClick={abort}
      >
        {aborting ? '中断中…' : '中断加载'}
      </BaseButton>
    </div>
  )
}
