/**
 * 流式增量提交缓冲（纯前端，无副作用，可单测）。
 *
 * 背景：本地模型按 token 推送 delta。若每个 delta 都 set() 一次，
 * 每个 token 都要复制一遍整条消息数组并触发整棵消息树重渲染，
 * 而这段时间里右栏、时间线、输入框等与流式无关的 UI 也被牵连。
 * 这里把高频增量攒成「待提交值」，按固定间隔合并提交一次，
 * 把提交频率从「每 token」压到「每帧最多一次」。
 *
 * 关键约束：流结束（done / cancelled / error）前必须调用 flush()，
 * 否则缓冲区里最后几个 token 会随流一起丢掉。
 */
export interface CommitBufferOptions<T> {
  /** 合并提交间隔（毫秒）。默认 32ms，约两帧。 */
  delayMs?: number
  /** 提交回调：收到合并后的最新值（同一窗口内的多次 commit 只提交最后一次）。 */
  emit: (value: T) => void
  /** 将窗口内的多个增量合并为一个待提交值；默认用新值覆盖旧值。 */
  merge?: (current: T, next: T) => T
}

export class CommitBuffer<T> {
  private pending: { value: T } | null = null
  private timer: ReturnType<typeof setTimeout> | null = null
  private readonly delayMs: number
  private readonly emit: (value: T) => void
  private readonly merge: (current: T, next: T) => T

  constructor(options: CommitBufferOptions<T>) {
    this.delayMs = options.delayMs ?? 32
    this.emit = options.emit
    this.merge = options.merge ?? ((_current, next) => next)
  }

  /**
   * 合并一个新增量，并安排一次合并提交。
   *
   * `immediate` 为 true 时立刻提交，不等合并窗口：用于「第一个增量」——
   * 首字是用户最敏感的一帧，让它再等一个合并窗口（默认 32ms）纯属浪费。
   */
  commit(value: T, options?: { immediate?: boolean }): void {
    this.pending = this.pending
      ? { value: this.merge(this.pending.value, value) }
      : { value }
    if (options?.immediate) {
      this.flush()
      return
    }
    if (this.timer !== null) return
    this.timer = setTimeout(() => {
      this.timer = null
      this.flush()
    }, this.delayMs)
  }

  /**
   * 立即提交缓冲区里的值。
   * 流结束前必须调用：否则最后几个 token 会随缓冲区一起被丢弃。
   */
  flush(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
    const pending = this.pending
    if (!pending) return
    this.pending = null
    this.emit(pending.value)
  }

  /** 丢弃未提交的值并停止定时器（会话切换/组件卸载时调用）。 */
  dispose(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
    this.pending = null
  }

  /** 是否还有尚未提交的值（测试与调试用）。 */
  get hasPending(): boolean {
    return this.pending !== null
  }
}
