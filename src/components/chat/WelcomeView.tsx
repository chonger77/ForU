import {
  BranchIcon,
  CodeIcon,
  PencilIcon,
  SparklesIcon,
} from '../ui/icons'
import { useModelsStore } from '../../stores/models'
import { useChatStore } from '../../stores/chat'
import { phaseLabel } from '../../lib/servicePhase'
import { shortModelName } from '../../lib/utils'
import { QuickPromptStrip } from './QuickPromptStrip'
import { BaseButton } from "../ui/BaseButton"

/**
 * 对话欢迎首页：品牌、简介、可点击的建议提问卡片、当前模型状态。
 * 只在当前会话没有消息时显示，替代原来大片留白的空态。
 */
const SUGGESTIONS = [
  { icon: CodeIcon, title: '写代码', desc: '解释、重构或调试一段代码', prompt: '帮我解释下面这段代码的作用，并指出可以改进的地方：\n' },
  { icon: PencilIcon, title: '润色写作', desc: '让文字更清晰、更自然', prompt: '帮我润色下面这段文字，让它更清晰流畅，但保留原意：\n' },
  { icon: SparklesIcon, title: '头脑风暴', desc: '围绕一个主题发散想法', prompt: '我想探讨一个想法，请先帮我从三个不同角度分析它的可行性：\n' },
  { icon: BranchIcon, title: '理清思路', desc: '拆解复杂问题，逐步分析', prompt: '我有一个比较复杂的问题，请帮我拆解成几个步骤，我们一步步来分析：\n' },
]

export function WelcomeView({ onPick }: { onPick: (text: string) => void }) {
  const engine = useModelsStore((s) => s.engine)
  const draft = useChatStore((s) => s.draft)
  const engineLabel = engine.state === 'ready' && (engine.modelName || engine.modelId)
    ? shortModelName(engine.modelName ?? engine.modelId ?? '')
    : null
  const ready = engine.state === 'ready'

  return (
    <div className="welcome">
      <div className="welcome__inner">
        <div className="welcome__brand">
          <span className="welcome__mark"><img src="/foru-avatar.png" alt="ForU" /></span>
        </div>
        <h1 className="welcome__title">今天想让 ForU 帮你做什么？</h1>
        <p className="welcome__desc">
          一个纯粹运行在本地的 AI 助手。对话与数据只留在这台设备上，随时开始，不必设置。
        </p>

        <div className="welcome__cards">
          {SUGGESTIONS.map((item) => {
            const Icon = item.icon
            return (
              <BaseButton key={item.title} type="button" className="welcome__card" onClick={() => onPick(item.prompt)}>
                <span className="welcome__card-icon"><Icon size={20} /></span>
                <span className="welcome__card-title">{item.title}</span>
                <span className="welcome__card-desc">{item.desc}</span>
              </BaseButton>
            )
          })}
        </div>

        <div className="welcome__quick">
          <span className="welcome__quick-label">快捷提示词</span>
          <QuickPromptStrip onPick={onPick} selectedPrompt={draft} />
        </div>

        {ready || engine.state === 'error' ? (
          <div className={`welcome__status${ready ? ' welcome__status--ready' : ''}`}>
            <span className={`status-dot status-dot--${ready ? 'ready' : 'error'}`} />
            <span>
              {engineLabel
                ? <>当前模型 <strong>{engineLabel}</strong> · {phaseLabel(engine.phase, engine.state)}</>
                : '模型加载失败，请重新选择'}
            </span>
          </div>
        ) : null}
      </div>
    </div>
  )
}
