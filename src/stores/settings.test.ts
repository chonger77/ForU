import { beforeEach, describe, expect, it, vi } from 'vitest'

const { saveSettingsMock, loadSettingsMock, toastMock } = vi.hoisted(() => ({
  saveSettingsMock: vi.fn(),
  loadSettingsMock: vi.fn(),
  toastMock: vi.fn(),
}))

vi.mock('../lib/ipc', () => ({
  ipc: {
    saveSettings: (...args: unknown[]) => saveSettingsMock(...args),
    settings: (...args: unknown[]) => loadSettingsMock(...args),
  },
  errorMessage: (error: unknown) => String(error),
  errorCode: (error: unknown) =>
    error && typeof error === 'object' && 'code' in error
      ? String((error as { code: unknown }).code)
      : undefined,
  friendlyErrorMessage: (error: unknown, prefix = '') =>
    `${error && typeof error === 'object' && 'code' in error ? `[${String((error as { code: unknown }).code)}] ` : ''}${prefix}${String(error)}`,
}))

vi.mock('./ui', () => ({
  useUiStore: { getState: () => ({ toast: toastMock }) },
}))

const { useSettingsStore } = await import('./settings')

describe('settings store 保存反馈', () => {
  beforeEach(() => {
    saveSettingsMock.mockReset()
    toastMock.mockReset()
    useSettingsStore.setState({ dirty: false, credentialBlocked: false })
  })

  it('保存失败时返回 false 并保留未保存状态', async () => {
    saveSettingsMock.mockRejectedValue(new Error('disk is read-only'))

    const saved = await useSettingsStore.getState().save({ temperature: 0.42 })

    expect(saved).toBe(false)
    expect(useSettingsStore.getState().settings.temperature).toBe(0.42)
    expect(useSettingsStore.getState().dirty).toBe(true)
    expect(toastMock).toHaveBeenCalledWith('error', expect.stringContaining('disk is read-only'))
  })

  it('保存成功时采用后端返回值并清除未保存状态', async () => {
    useSettingsStore.getState().update({ temperature: 0.42 })
    saveSettingsMock.mockResolvedValue({ ...useSettingsStore.getState().settings, temperature: 0.5 })

    const saved = await useSettingsStore.getState().save()

    expect(saved).toBe(true)
    expect(useSettingsStore.getState().settings.temperature).toBe(0.5)
    expect(useSettingsStore.getState().dirty).toBe(false)
  })

  it('用户拒绝授权后封锁自动保存重试，仅主动保存可重新请求', async () => {
    saveSettingsMock.mockRejectedValue({ code: 'permission_denied', message: 'denied' })
    useSettingsStore.getState().update({ temperature: 0.42 })

    const first = await useSettingsStore.getState().save()
    expect(first).toBe(false)
    expect(useSettingsStore.getState().credentialBlocked).toBe(true)
    expect(saveSettingsMock).toHaveBeenCalledTimes(1)

    // 模拟设置页卸载时的自动保存（非用户主动）：必须直接跳过，不得重试。
    const autoRetry = await useSettingsStore.getState().save()
    expect(autoRetry).toBe(false)
    expect(saveSettingsMock).toHaveBeenCalledTimes(1)

    // 用户再次主动点击保存：允许重新请求授权一次。
    saveSettingsMock.mockResolvedValue({ ...useSettingsStore.getState().settings })
    const retry = await useSettingsStore.getState().save(undefined, { userInitiated: true })
    expect(retry).toBe(true)
    expect(saveSettingsMock).toHaveBeenCalledTimes(2)
    expect(useSettingsStore.getState().credentialBlocked).toBe(false)
  })

  it('加载旧配置时为新增的可拓展参数补齐默认值', async () => {
    // 模拟后端返回一份缺少新字段的历史配置。
    loadSettingsMock.mockResolvedValue({ temperature: 0.7, topP: 0.95, maxTokens: 4096 })

    await useSettingsStore.getState().load()

    const s = useSettingsStore.getState().settings
    expect(s.topK).toBe(0)
    expect(s.presencePenalty).toBeNull()
    expect(s.frequencyPenalty).toBeNull()
    expect(s.repeatPenalty).toBeNull()
    expect(s.seed).toBe(0)
    expect(s.stop).toEqual([])
    expect(s.extraBodyJson).toBe('')
  })
})
