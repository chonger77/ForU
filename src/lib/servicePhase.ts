import type { ServicePhase } from './types'

/** 细分状态的用户可读文案。保持简短，便于放进顶栏/右栏的小徽标。 */
export function phaseLabel(phase: ServicePhase | undefined, state?: string): string {
  switch (phase) {
    case 'ready':
      return '运行中'
    case 'loading':
      return '加载中'
    case 'notInstalled':
      return '服务未安装'
    case 'notStarted':
      return '服务未启动'
    case 'connectionFailed':
      return '连接失败'
    case 'modelNotInstalled':
      return '模型未安装'
    case 'modelNotLoaded':
      return '模型未加载'
    case 'requestFailed':
      return '请求失败'
    case 'stopped':
      return '已停止'
    default:
      // 兼容尚未写入 phase 字段的旧状态。
      if (state === 'ready') return '运行中'
      if (state === 'loading') return '加载中'
      if (state === 'error') return '异常'
      return '未启动'
  }
}

/** 状态色调：ok 正常、warn 需要用户处理、muted 未就绪、accent 进行中。 */
export function phaseTone(phase: ServicePhase | undefined): 'ok' | 'warn' | 'muted' | 'accent' {
  switch (phase) {
    case 'ready':
      return 'ok'
    case 'loading':
      return 'accent'
    case 'notStarted':
    case 'stopped':
    case 'modelNotLoaded':
      return 'muted'
    default:
      return 'warn'
  }
}

/** 细分状态是否处于可用/进行中——用于保留原有按钮启用逻辑。 */
export function phaseIsActive(phase: ServicePhase | undefined, state?: string): boolean {
  return phase === 'ready' || phase === 'loading' || (!phase && state === 'ready')
}
