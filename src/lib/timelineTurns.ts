import type { MessageRecord } from './types'

/**
 * 判断一条用户提问是否已经拿到回复。
 *
 * send() 会把 user 消息与一条空的 assistant 占位消息一起写入数组；生成被
 * 取消 / 失败时，这条占位会一直保持空正文，提问也就永远没有回复。右侧的
 * 对话时间线只收录真正问过且有回应的问题，否则会像截图里那样堆满一串
 * 点过去却什么都没有的悬空刻度。
 */
function hasReply(m: MessageRecord): boolean {
  if ((m.content ?? '').trim()) return true
  if ((m.thinking ?? '').trim()) return true
  // 工具轮次可能没有正文，但确实产生了回应。空 JSON 数组不算。
  const tools = (m.toolCallsJson ?? '').trim()
  return tools.length > 0 && tools !== '[]'
}

export function isAnswered(messages: MessageRecord[], index: number): boolean {
  for (let i = index + 1; i < messages.length; i++) {
    const next = messages[i]
    // 下一条用户消息出现之前没有 assistant 回应 → 这条提问没有回复。
    if (next.role === 'user') return false
    if (next.role !== 'assistant') continue
    if (hasReply(next)) return true
  }
  return false
}

/**
 * 从消息序列里筛出「有回复」的用户提问，保持原始顺序与对象引用不变，
 * 便于组件用 useShallow 做引用级比较，流式 token 不触发无谓重渲染。
 */
export function answeredUserMessages(messages: MessageRecord[]): MessageRecord[] {
  const answered: MessageRecord[] = []
  for (let i = 0; i < messages.length; i++) {
    if (messages[i].role !== 'user') continue
    if (isAnswered(messages, i)) answered.push(messages[i])
  }
  return answered
}
