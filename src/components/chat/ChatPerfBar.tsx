import { useEffect, useRef, useState } from 'react'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { displayTps, formatDuration, formatTps } from '../../lib/throughput'
import { ActivityIcon, ZapIcon } from '../ui/icons'

/** 波形柱位：24 根 · 120ms 一根 ≈ 最近 3 秒。 */
const SPARK_BARS = 24
const SPARK_STEP = 3
const SPARK_W = 2
const SPARK_H = 14

/**
 * 对话性能条：常驻在输入器上方，展示本次生成的速率、首字延迟、耗时、
 * 输出 tokens、峰值与加速状态，并提供手动压缩入口。
 *
 * 消息下方不再有第二套性能 UI；上下文占用由输入器工具栏的胶囊负责，
 * 这里不重复展示，把宽度留给本次生成的实时数据。
 *
 * 只订阅轻量标量，不读 messages 正文，避免流式期间每 token 重算。
 */
export function ChatPerfBar() {
  const throughput = useChatStore((s) => s.throughput)
  const streaming = useChatStore((s) => s.streaming)
  const ttftMs = useChatStore((s) => s.ttftMs)
  const completionTokens = useChatStore((s) => s.completionTokens)
  const summary = useChatStore((s) => s.summary)
  const compressing = useChatStore((s) => s.compressing)
  const compressContext = useChatStore((s) => s.compressContext)
  const hasMessages = useChatStore((s) => s.messages.length > 0)

  const engine = useModelsStore((s) => s.engine)

  const decodeMs = throughput.elapsedMs
  const hasRun = decodeMs > 0 || streaming || ttftMs !== null

  const rate = decodeMs > 0 || streaming ? displayTps(throughput, streaming) : 0

  // 实时波形：生成中每 120ms 采样一次速率，结束后不展示旧波形。
  const rateRef = useRef(0)
  useEffect(() => {
    rateRef.current = rate
  }, [rate])
  const [trend, setTrend] = useState<number[]>([])
  useEffect(() => {
    if (!streaming) return
    const id = window.setInterval(() => {
      setTrend((prev) => {
        const next = prev.concat(rateRef.current)
        return next.length > SPARK_BARS ? next.slice(next.length - SPARK_BARS) : next
      })
    }, 120)
    return () => window.clearInterval(id)
  }, [streaming])
  const activeTrend = streaming ? trend : []

  if (!hasMessages) return null

  const tokens =
    completionTokens !== null
      ? String(completionTokens)
      : throughput.totalTokens > 0
        ? `~${Math.round(throughput.totalTokens)}`
        : null

  const accel: string[] = []
  let cpuOnly = false
  if (engine.backend?.startsWith('llama')) {
    // 加速标签必须反映真实卸载层数：旧版无条件写 Metal，设置里残留
    // llamaGpuLayers=0 时明明是纯 CPU 推理，用户却被误导去调采样参数。
    if (engine.gpuLayers === 0) {
      cpuOnly = true
      accel.push('纯 CPU（卸载 0 层）')
    } else {
      accel.push('Metal', 'Flash Attn', 'KV q8')
      if (engine.gpuLayers === -2) {
        // 大模型不再强推 99 层，交给运行时按可用内存自动分层。
        accel.push('自动分配')
      } else if (engine.gpuLayers != null && engine.gpuLayers < 99) {
        accel.push(`GPU ${engine.gpuLayers} 层`)
      }
    }
  }
  if (engine.backend?.startsWith('mlx')) accel.push('Metal · MLX')
  if (engine.turbo) accel.push('极速模式')
  if (engine.draft) accel.push('投机解码')

  const scale = Math.max(20, throughput.peak, ...activeTrend)
  const bars = activeTrend.length >= SPARK_BARS
    ? activeTrend
    : new Array<number>(SPARK_BARS - activeTrend.length).fill(0).concat(activeTrend)

  return (
    <div className="chat-perf" aria-label="生成性能">
      <span className={`chat-perf__item chat-perf__item--rate${streaming ? ' is-live' : ''}`}>
        {hasRun ? <ActivityIcon size={12} /> : <ZapIcon size={12} />}
        {hasRun ? formatTps(rate) : '就绪'}
        {hasRun ? <em>tok/s</em> : null}
      </span>
      {streaming ? (
        <svg
          className="chat-perf__spark"
          viewBox={`0 0 ${SPARK_BARS * SPARK_STEP} ${SPARK_H}`}
          preserveAspectRatio="none"
          aria-hidden
        >
          {bars.map((value, index) => {
            const h = value <= 0 ? 1.5 : Math.max(2.5, Math.min(SPARK_H, (value / scale) * SPARK_H))
            return (
              <rect
                key={index}
                x={index * SPARK_STEP}
                y={SPARK_H - h}
                width={SPARK_W}
                height={h}
                rx={1}
                className={index === bars.length - 1 ? 'is-new' : undefined}
              />
            )
          })}
        </svg>
      ) : null}
      {hasRun ? (
        <>
          <span className="chat-perf__sep" aria-hidden />
          <span className="chat-perf__item" title="从发送到第一个 token 的时间">
            首字 {ttftMs === null ? '—' : formatDuration(ttftMs)}
          </span>
          <span className="chat-perf__item" title="首字到末字的解码耗时，不含首字延迟">
            耗时 {decodeMs > 0 ? formatDuration(decodeMs) : '—'}
          </span>
          {tokens ? (
            <span className="chat-perf__item" title="本次输出 tokens">
              输出 {tokens}
            </span>
          ) : null}
          {throughput.peak > 0 ? (
            <span className="chat-perf__item" title="本次生成的峰值瞬时速率">
              峰值 {formatTps(throughput.peak)}
            </span>
          ) : null}
        </>
      ) : null}
      {accel.length > 0 ? (
        <span
          className={`chat-perf__accel${cpuOnly ? ' is-cpu' : ''}`}
          title={cpuOnly ? '当前为纯 CPU 推理，速度会明显变慢；请在设置里把 GPU 卸载层数调大' : `加速：${accel.join(' · ')}`}
        >
          {accel.join(' · ')}
        </span>
      ) : null}
      <span className="chat-perf__spacer" />
      <button
        type="button"
        className="chat-perf__action"
        disabled={compressing || streaming || !hasMessages}
        title="把较早的对话交给当前模型生成摘要，后续只发送摘要；完整记录不会删除"
        onClick={() => void compressContext()}
      >
        {compressing ? '压缩中…' : summary ? '重新压缩' : '压缩上下文'}
      </button>
    </div>
  )
}
