import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  readSeasonalPreference,
  resolveSeason,
  seasonalEnabled,
  SEASONAL_PREF_KEY,
  writeSeasonalPreference,
} from './seasonalTheme'

const store = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (key: string) => store.get(key) ?? null,
  setItem: (key: string, value: string) => { store.set(key, value) },
  removeItem: (key: string) => { store.delete(key) },
})

describe('季节性主题判定', () => {
  beforeEach(() => store.clear())

  it('跟随日期：12–2 月冬季，3–5 月春季，6–8 月夏季，9–11 月秋季', () => {
    expect(resolveSeason(12)).toBe('winter')
    expect(resolveSeason(1)).toBe('winter')
    expect(resolveSeason(2)).toBe('winter')
    expect(resolveSeason(3)).toBe('spring')
    expect(resolveSeason(5)).toBe('spring')
    expect(resolveSeason(6)).toBe('summer')
    expect(resolveSeason(8)).toBe('summer')
    expect(resolveSeason(9)).toBe('autumn')
    expect(resolveSeason(11)).toBe('autumn')
  })

  it('用户偏好覆盖日期判定', () => {
    expect(resolveSeason(7, 'winter')).toBe('winter')
    expect(resolveSeason(7, 'spring')).toBe('spring')
    expect(resolveSeason(7, 'summer')).toBe('summer')
    expect(resolveSeason(12, 'autumn')).toBe('autumn')
    expect(resolveSeason(12, 'off')).toBe('off')
  })

  it('关闭态时季节装饰整体隐藏，其余偏好均视为启用', () => {
    expect(seasonalEnabled('off')).toBe(false)
    expect(seasonalEnabled('auto')).toBe(true)
    expect(seasonalEnabled('winter')).toBe(true)
  })

  it('偏好读写使用单一 localStorage key', () => {
    writeSeasonalPreference('winter')
    expect(localStorage.getItem(SEASONAL_PREF_KEY)).toBe('winter')
    expect(readSeasonalPreference()).toBe('winter')
    writeSeasonalPreference('summer')
    expect(readSeasonalPreference()).toBe('summer')
    writeSeasonalPreference('off')
    expect(readSeasonalPreference()).toBe('off')
    localStorage.removeItem(SEASONAL_PREF_KEY)
    expect(readSeasonalPreference()).toBe('auto')
  })
})
