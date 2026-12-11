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
}))

vi.mock('./ui', () => ({
  useUiStore: { getState: () => ({ toast: toastMock }) },
}))

const { useSettingsStore } = await import('./settings')

describe('settings store 保存反馈', () => {
  beforeEach(() => {
    saveSettingsMock.mockReset()
    toastMock.mockReset()
    useSettingsStore.setState({ dirty: false })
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
