import { useCallback, useEffect, useRef, useState } from 'react'
import { useShallow } from 'zustand/react/shallow'
import { useChatStore } from '../../stores/chat'
import { useModelsStore } from '../../stores/models'
import { useSettingsStore } from '../../stores/settings'
import { useUiStore } from '../../stores/ui'
import { AlertIcon } from '../ui/icons'
import { ConfirmDialog } from '../ui/Dialog'
import { Composer } from './Composer'
import { ApprovalPrompt } from './ApprovalPrompt'
import { ChatPerfBar } from './ChatPerfBar'
import { LoadingProgress } from './LoadingProgress'
import { MessageList } from './MessageList'
import { MessageSearchPanel } from './MessageSearchPanel'
import { BaseButton } from "../ui/BaseButton"

/** 根据错误消息判断当前错误是否与外部服务未启动有关。 */
// 端口只能出现在地址/连接语境里：裸 /1234/ 会把 token 数、模型名误判成
// 「LM Studio 没启动」，给出完全无关的启动按钮。
const OLLAMA_MISSING = /ollama|(?:127\.0\.0\.1|localhost|0\.0\.0\.0):11434|port\s*11434/i
const LM_STUDIO_MISSING = /lm\s*studio|(?:127\.0\.0\.1|localhost|0\.0\.0\.0):1234(?!\d)|port\s*1234(?!\d)/i

function isServiceMissingError(message: string): { missing: boolean; kind: 'ollama' | 'lmstudio' | null } {
  if (OLLAMA_MISSING.test(message)) return { missing: true, kind: 'ollama' }
  if (LM_STUDIO_MISSING.test(message)) return { missing: true, kind: 'lmstudio' }
  return { missing: false, kind: null }
}

/** 把技术化错误翻译成用户能行动的提示；原文仍可在折叠区查看。 */
function friendlyError(message: string): string {
  if (OLLAMA_MISSING.test(message)) return 'Ollama 服务未启动或无法连接。'
  if (LM_STUDIO_MISSING.test(message)) return 'LM Studio 服务未启动或无法连接。'
  if (/尚未选择模型|no model|model.*not found/i.test(message)) return '尚未选择模型，请点按会话顶部的模型名重新选择。'
  if (/超时|timeout|timed out/i.test(message)) return '模型响应超时，可重试或换用更小的模型。'
  if (/内存|memory|out of memory|oom/i.test(message)) return '本机内存不足，模型可能已被系统终止。'
  if (/only ['"]text['"] content type is supported|image input is not supported/i.test(message)) {
    return '当前模型不支持图片输入，请切换到支持视觉的模型后重试，或移除图片。'
  }
  return message
}

/** 速率 ticker 独立订阅 streaming，不订阅 throughput，避免 200ms 刷新整棵对话树。 */
function ThroughputTicker() {
  const streaming = useChatStore((s) => s.streaming)
  useEffect(() => {
    if (!streaming) return
    const timer = window.setInterval(() => useChatStore.getState().tickThroughput(), 200)
    return () => window.clearInterval(timer)
  }, [streaming])
  return null
}

/** 流式生成开始/结束的无障碍播报；正文本身不做 aria-live，避免逐 token 刷屏。 */
function StreamAnnouncer() {
  const streaming = useChatStore((s) => s.streaming)
  const prev = useRef(false)
  const [text, setText] = useState('')
  useEffect(() => {
    if (prev.current && !streaming) setText('回答已生成完成')
    else if (streaming) setText('正在生成回答…')
    prev.current = streaming
  }, [streaming])
  return <span className="sr-only" role="status" aria-live="polite">{text}</span>
}

export function ChatView() {
  // 只订阅轮次级状态：正文/思考/toolCalls 已下沉到各气泡按 id 自订阅，
  // ChatView 不再随每批 token 重渲染。
  const error = useChatStore((s) => s.error)
  // 思考提示只需要「是否正在思考」这个布尔，布尔在整段思考期间稳定，
  // 不会随每个思考 token 重渲染 ChatView。
  const hasThinking = useChatStore(useShallow((s) => s.thinking.trim().length > 0))
  const clearError = useChatStore((s) => s.clearError)
  const setDraft = useChatStore((s) => s.setDraft)
  const setView = useUiStore((s) => s.setView)
  const focusComposer = useUiStore((s) => s.focusComposer)

  const engineState = useModelsStore((s) => s.engine.state)
  const services = useModelsStore((s) => s.services)
  const serviceBusy = useModelsStore((s) => s.serviceBusy)
  const startService = useModelsStore((s) => s.startService)
  const stopEngine = useModelsStore((s) => s.stopEngine)
  const engineBusy = useModelsStore((s) => s.engineBusy)

  // 稳定引用：Composer 用 React.memo 包住，父组件每次渲染都换引用会破掉 memo，
  // 让输入框在流式输出期间跟着每个 token 重渲染。
  const send = useCallback((text: string) => {
    const settings = useSettingsStore.getState().settings
    void useChatStore.getState().send(text, settings)
  }, [])

  // 稳定引用：MessageBubble 的 memo 才能生效。
  const regenerate = useCallback((messageId: string) => {
    const settings = useSettingsStore.getState().settings
    void useChatStore.getState().regenerate(messageId, settings)
  }, [])

  // 跳过思考：先停本轮，等 cancelled 事件把 streaming 复位，再用「关」重发同一条。
  // 后端目前没有「中途截断思考并继续」的原子能力，重发是最小且可解释的实现。
  const skipThinking = useCallback(async (messageId: string) => {
    await useChatStore.getState().stop()
    await new Promise<void>((resolve) => {
      if (!useChatStore.getState().streaming) { resolve(); return }
      const unsub = useChatStore.subscribe((state) => {
        if (!state.streaming) { unsub(); resolve() }
      })
      window.setTimeout(() => { unsub(); resolve() }, 3200)
    })
    // 超时仍未停下时 regenerate 会被 store 的 streaming 守卫静默丢弃，
    // 用户只会看到按钮没反应。这里明确提示，而不是假装成功。
    if (useChatStore.getState().streaming) {
      useUiStore.getState().toast('info', '本轮还没有完全停止，请稍后再点一次「跳过思考」')
      return
    }
    await useChatStore.getState().regenerate(
      messageId,
      useSettingsStore.getState().settings,
      'off',
    )
  }, [])

  const editMessage = useCallback((messageId: string, newContent: string, images?: string[]) => {
    const settings = useSettingsStore.getState().settings
    return useChatStore.getState().editMessage(messageId, newContent, settings, images)
  }, [])

  const resendMessage = useCallback((messageId: string) => {
    const settings = useSettingsStore.getState().settings
    void useChatStore.getState().resendMessage(messageId, settings)
  }, [])

  const forkFrom = useCallback((messageId: string) => {
    const currentId = useChatStore.getState().currentId
    if (currentId) void useChatStore.getState().forkSession(currentId, messageId)
  }, [])

  // 删除单条消息：先确认再执行，避免误触。
  const [pendingDeleteId, setPendingDeleteId] = useState<string | null>(null)
  const deleteMessage = useCallback((messageId: string) => setPendingDeleteId(messageId), [])
  const confirmDelete = async () => {
    if (!pendingDeleteId) return
    // 返回 Promise 让 ConfirmDialog 等待完成、失败时保持弹窗。
    await useChatStore.getState().deleteMessage(pendingDeleteId)
    setPendingDeleteId(null)
  }

  const errorContext = error ? isServiceMissingError(error) : null
  const missingKind = errorContext?.missing ? errorContext.kind : null
  const missingService = missingKind ? services[missingKind] : null
  // 只有引擎确实在运行/加载中，"停止引擎"才是有意义的操作。
  const canStopEngine = engineState === 'ready' || engineState === 'loading'
  // 视觉能力不匹配时引擎本身是健康的，显示「停止引擎」会误导用户。
  const visionMismatch = /不支持图片输入|only ['"]text['"] content type is supported/i.test(error ?? '')
  const engineRelatedError = !visionMismatch && /引擎|模型|推理|加载|engine|model/i.test(error ?? '')
  const oomError = /内存|memory|out of memory|oom/i.test(error ?? '')
  // 等待提示必须反映真实阶段，而不是一律说「正在连接本地服务」（那会让人误以为
  // 卡在连接阶段，实际服务早已就绪、模型只是在 prefill / 深度思考）。
  const waitingLabel = engineState === 'loading'
    ? '正在把模型加载到内存…'
    : hasThinking
      ? '模型正在思考，随后生成回答…'
      : engineState === 'ready'
        ? '正在准备首个字（模型已完成加载）…'
        : engineState === 'error'
          ? '引擎异常，请先处理上方错误'
          : engineState === 'idle'
            ? '正在连接本地服务…'
            : '正在等待模型响应…'

  return (
    <div className="chat-view">
      <ThroughputTicker />
      <StreamAnnouncer />
      <LoadingProgress />
      <MessageList
        waitingLabel={waitingLabel}
        onPick={(text) => { setDraft(text); focusComposer() }}
        onRegenerate={regenerate}
        onSkipThinking={skipThinking}
        onEdit={editMessage}
        onResend={resendMessage}
        onFork={forkFrom}
        onDelete={deleteMessage}
      />

      {error ? (
        <div className="chat-error" role="alert">
          <AlertIcon size={14} />
          <span style={{ flex: 1 }}>{friendlyError(error)}</span>
          {missingKind && missingService ? (
            <BaseButton
              type="button"
              className="btn btn--primary btn--sm"
              disabled={serviceBusy !== null}
              onClick={() => {
                clearError()
                void startService(missingKind)
              }}
            >
              {serviceBusy === missingKind ? '启动中…' : `启动 ${missingKind === 'ollama' ? 'Ollama' : 'LM Studio'}`}
            </BaseButton>
          ) : (
            <BaseButton
              type="button"
              className={`btn btn--${oomError ? 'ghost' : 'primary'} btn--sm`}
              onClick={() => {
                clearError()
                setView(engineRelatedError || oomError ? 'models' : 'diagnostics')
              }}
            >
              {oomError ? '调小上下文 / 更换模型' : engineRelatedError ? '前往模型库' : '前往诊断中心'}
            </BaseButton>
          )}
          {oomError ? (
            <BaseButton
              type="button"
              className="btn btn--primary btn--sm"
              title="把上下文窗口减半并减少历史条数，然后重新发送"
              onClick={() => {
                const current = useSettingsStore.getState().settings
                const nextCtx = Math.max(2048, Math.floor((current.numCtx || 8192) / 2))
                clearError()
                void useSettingsStore.getState().save({
                  numCtx: nextCtx,
                  contextMessages: Math.min(10, current.contextMessages),
                }).then((ok) => {
                  if (ok) {
                    useUiStore.getState().toast('info', `已把窗口降到 ${nextCtx.toLocaleString()}，请重新发送或重新生成`)
                  }
                })
              }}
            >
              降低上下文
            </BaseButton>
          ) : null}
          {canStopEngine && engineRelatedError ? (
            <BaseButton
              type="button"
              className="btn btn--ghost btn--sm"
              disabled={engineBusy}
              onClick={() => void stopEngine()}
            >
              停止内置引擎
            </BaseButton>
          ) : null}
          <BaseButton type="button" className="btn btn--ghost btn--sm" onClick={clearError}>
            关闭
          </BaseButton>
          <details className="chat-error__details">
            <summary>技术详情</summary>
            <code>{error}</code>
          </details>
        </div>
      ) : null}

      <ApprovalPrompt />
      <MessageSearchPanel />
      <Composer onSend={send} />
      <div className="chat-perf-slot">
        <ChatPerfBar />
      </div>

      <ConfirmDialog
        open={pendingDeleteId !== null}
        onOpenChange={(open) => { if (!open) setPendingDeleteId(null) }}
        title="删除消息"
        description="这条消息将从本机数据库中移除，该操作不可撤销。"
        confirmText="删除"
        onConfirm={confirmDelete}
      />
    </div>
  )
}
