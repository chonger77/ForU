/**
 * 对话框季节性氛围层：跟随日期在冬 / 春 / 夏 / 秋之间切换。
 *
 * 偏好（SeasonalPreference）语义：
 *   - auto              跟随月份自动判定（12–2 冬、3–5 春、6–8 夏、9–11 秋）
 *   - winter / spring / summer / autumn
 *                      手动锁定某个季节，随时可切回 auto
 *   - off               完全关闭季节装饰（输入框只剩纯净底色）
 *
 * 偏好写入 localStorage 单键，读取失败一律回落到 auto（跟随日期）。
 */
export type Season = 'winter' | 'spring' | 'summer' | 'autumn'
export type SeasonalPreference = 'auto' | Season | 'off'

export const SEASONAL_PREF_KEY = 'foru-seasonal-decor'

/** 设置页里的季节选项：id 与偏好值一一对应。 */
export const SEASON_OPTIONS: Array<{ id: Season; label: string; desc: string }> = [
  { id: 'winter', label: '冬季雪霜', desc: '厚雪压檐 · 星尘霜晶 · 净雪飘落' },
  { id: 'spring', label: '春日花瓣', desc: '樱粉花堤 · 角落落瓣 · 轻盈花瓣' },
  { id: 'summer', label: '盛夏光斑', desc: '暖阳金砂 · 角落水波 · 轻盈金屑' },
  { id: 'autumn', label: '深秋落叶', desc: '琥珀叶毯 · 角落秋叶 · 轻旋落叶' },
]

const SEASON_IDS = SEASON_OPTIONS.map((item) => item.id)

/** month 为 1–12 月；preference 允许用户覆盖自动判定。 */
export function resolveSeason(month: number, preference: 'auto'): Season
export function resolveSeason(month: number, preference: Season): Season
export function resolveSeason(month: number, preference: 'off'): 'off'
export function resolveSeason(month: number, preference?: SeasonalPreference): Season | 'off'
export function resolveSeason(month: number, preference: SeasonalPreference = 'auto'): Season | 'off' {
  if (preference === 'off') return 'off'
  if (preference !== 'auto') return preference
  if (month >= 12 || month <= 2) return 'winter'
  if (month >= 3 && month <= 5) return 'spring'
  if (month >= 6 && month <= 8) return 'summer'
  return 'autumn'
}

/**
 * 一定要拿到具体季节时使用：偏好为 off 时回落到按日期判定的季节。
 * 需要拿到具体季节色相、但不受装饰开关影响的场景走这里。
 */
export function resolveSeasonAlways(month: number, preference: SeasonalPreference): Season {
  if (preference === 'off' || preference === 'auto') return resolveSeason(month, 'auto')
  return resolveSeason(month, preference)
}

/** 季节装饰是否启用：只有 'off' 才彻底隐藏。 */
export function seasonalEnabled(preference: SeasonalPreference): boolean {
  return preference !== 'off'
}

export function readSeasonalPreference(): SeasonalPreference {
  try {
    const value = localStorage.getItem(SEASONAL_PREF_KEY)
    if (value === 'auto' || value === 'off') return value
    if (SEASON_IDS.includes(value as Season)) return value as Season
  } catch {
    /* 非浏览器环境忽略 */
  }
  return 'auto'
}

export function writeSeasonalPreference(preference: SeasonalPreference) {
  try {
    localStorage.setItem(SEASONAL_PREF_KEY, preference)
  } catch {
    /* 非浏览器环境忽略 */
  }
}
