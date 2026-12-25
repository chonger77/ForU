// 季节氛围层：贴圆角外框的实色哑光材质厚沿（纯矢量、无发光、无滤镜）+ 四季干净粒子

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'

const mocks = vi.hoisted(() => ({
  fxLevel: 'full' as 'full' | 'lite' | 'off',
  seasonalDecor: 'auto' as 'auto' | 'winter' | 'spring' | 'summer' | 'autumn' | 'off',
}))

vi.mock('../../stores/ui', () => ({
  useUiStore: (selector: (state: typeof mocks) => unknown) => selector(mocks),
}))

import { ComposerSeasonalDecor, seasonRise } from './ComposerSeasonalDecor'

beforeEach(() => {
  mocks.fxLevel = 'full'
  mocks.seasonalDecor = 'auto'
})

describe('ComposerSeasonalDecor', () => {
  it('渲染实色材质厚沿与粒子层，不渲染光晕、壳线或融边带', () => {
    const html = renderToStaticMarkup(<ComposerSeasonalDecor />)
    expect(html).toContain('composer-season__edge')
    expect(html).toContain('composer-season__rim-body')
    expect(html).not.toContain('composer-season__rim-crust')
    expect(html).not.toContain('composer-season__rim-aura')
    expect(html).not.toContain('composer-season__rim-melt')
    expect(html).toContain('composer-season__flakes')
    expect(html).toMatch(/data-season="(winter|spring|summer|autumn)"/)
  })

  it('顶缘是完全不透明的纯矢量材质带：零发光、零模糊滤镜、零透明渐隐叠边', () => {
    for (const season of ['winter', 'spring', 'summer', 'autumn'] as const) {
      mocks.seasonalDecor = season
      const html = renderToStaticMarkup(<ComposerSeasonalDecor />)
      expect(html).toContain(`season-rim-${season}`)
      expect(html).toContain('season-stop-rim-top')
      expect(html).toContain('season-stop-rim-body')
      expect(html).not.toContain('season-stop-glow')
      expect(html).not.toContain('--season-edge-')
      expect(html).not.toContain('<filter')
      expect(html).not.toContain('feGaussianBlur')
      expect(html).not.toContain('filter=')
      expect(html).not.toMatch(/<line[\s>]/)
      expect(html).not.toContain('<ellipse')
      expect(html).not.toContain('stop-opacity')
      const bodyTag = html.match(/<path class="composer-season__rim-body"[^>]*>/)?.[0] ?? ''
      expect(bodyTag).not.toBe('')
      expect(bodyTag).toContain(`fill="url(#`)
      expect(bodyTag).not.toContain('opacity=')
    }
  })

  it('冬季雪点是正方形圆点；其余季节的瓣 / 叶横向略宽，粒子统一走外层 fall + 内层 flake 双层结构', () => {
    const winter = renderToStaticMarkup(<ComposerSeasonalDecor />)
    const sizes = [...winter.matchAll(/width:([\d.]+)px;height:([\d.]+)px/g)]
    expect(sizes.length).toBeGreaterThan(10)
    for (const [, w, h] of sizes) expect(w).toBe(h)

    mocks.seasonalDecor = 'spring'
    const spring = renderToStaticMarkup(<ComposerSeasonalDecor />)
    expect(spring).toContain('composer-season__fall')
    const outer = spring.match(/class="composer-season__fall" style="([^"]+)"/)?.[1] ?? ''
    expect(outer).toContain('--sway-dur:')
    expect(outer).toContain('--sway:')
    expect(outer).toContain('--drift-end:')
    const petalSizes = [...spring.matchAll(/class="composer-season__fall" style="[^"]*width:([\d.]+)px;height:([\d.]+)px/g)]
    expect(petalSizes.length).toBeGreaterThan(10)
    for (const [, w, h] of petalSizes) expect(Number(w)).toBeGreaterThan(Number(h))
  })

  it('装饰层不参与无障碍树，也没有任何可点元素', () => {
    const html = renderToStaticMarkup(<ComposerSeasonalDecor />)
    expect(html).toContain('aria-hidden="true"')
    expect(html).not.toContain('<button')
  })

  it('精简特效停粒子但保留静态材质厚沿', () => {
    mocks.fxLevel = 'lite'
    const html = renderToStaticMarkup(<ComposerSeasonalDecor />)
    expect(html).toContain('composer-season__edge')
    expect(html).toContain('composer-season__rim-body')
    expect(html).not.toContain('composer-season__flakes')
  })

  it('四季拥有各自独立的厚沿轮廓与粒子形状，而非只换色', () => {
    const edgePaths = new Set<string>()
    const shapes = new Set<string>()
    for (const season of ['winter', 'spring', 'summer', 'autumn'] as const) {
      mocks.seasonalDecor = season
      const html = renderToStaticMarkup(<ComposerSeasonalDecor />)
      expect(html).toContain(`data-season="${season}"`)
      const d = html.match(/<path class="composer-season__rim-body" d="([^"]+)"/)?.[1]
      expect(d).toBeTruthy()
      edgePaths.add(d!)
      const shape = html.match(/composer-season__flake--(petal|mote|leaf|snow)/)?.[1] ?? ''
      shapes.add(shape)
    }
    expect(edgePaths.size).toBe(4)
    expect(shapes).toEqual(new Set(['snow', 'petal', 'mote', 'leaf']))
  })

  it('顶缘完全静态无发光动效，只有下落与摆荡动画类，没有跑马灯与呼吸闪烁', () => {
    for (const season of ['spring', 'summer', 'autumn', 'winter'] as const) {
      mocks.seasonalDecor = season
      const html = renderToStaticMarkup(<ComposerSeasonalDecor />)
      expect(html).toContain('composer-season__fall')
      expect(html).not.toContain('season-breathe')
      expect(html).not.toContain('season-twinkle')
      expect(html).not.toContain('season-sweep')
      expect(html).not.toContain('season-rim-pulse')
      expect(html).not.toContain('season-caustic')
      expect(html).not.toContain('season-ember')
    }
  })

  it('粒子克制干净：数量充足、尺寸小巧，不产生大块遮挡', () => {
    const stats = (season: 'winter' | 'spring' | 'summer' | 'autumn') => {
      mocks.seasonalDecor = season
      const html = renderToStaticMarkup(<ComposerSeasonalDecor />)
      const widths = [...html.matchAll(/composer-season__fall" style="[^"]*width:([\d.]+)px/g)].map((m) => Number(m[1]))
      return { count: widths.length, max: Math.max(...widths) }
    }
    const winter = stats('winter')
    expect(winter.count).toBeGreaterThanOrEqual(24)
    expect(winter.max).toBeLessThan(3.2)
    for (const season of ['spring', 'summer', 'autumn'] as const) {
      const s = stats(season)
      expect(s.count).toBeGreaterThanOrEqual(18)
      expect(s.max).toBeLessThan(8)
    }
  })

  it('顶盖是参差自然雪壳而非平直薄线或大山丘：约 3.5~5.2px 厚、长短台阶错落', () => {
    const profiles = new Set<string>()
    for (const season of ['winter', 'spring', 'summer', 'autumn'] as const) {
      const rises = Array.from({ length: 400 }, (_, i) => seasonRise(season, i / 400))
      expect(Math.min(...rises)).toBeGreaterThanOrEqual(3.3)
      expect(Math.max(...rises)).toBeLessThanOrEqual(5.3)
      const variation = Math.max(...rises) - Math.min(...rises)
      expect(variation).toBeGreaterThanOrEqual(1.0)
      expect(variation).toBeLessThan(1.8)
      profiles.add(rises.map((v) => v.toFixed(2)).join(','))
    }
    expect(profiles.size).toBe(4)
  })

  it('帽子式顶盖：缩短左右覆盖、两端圆鼻头闭合非尖刀片、端头微垂贴肩、中段底边平直不溢框内、不包侧壁', () => {
    mocks.seasonalDecor = 'winter'
    const html = renderToStaticMarkup(<ComposerSeasonalDecor />)
    const d = html.match(/<path class="composer-season__rim-body" d="([^"]+)"/)?.[1] ?? ''
    expect(d).toBeTruthy()
    const coords = [...d.matchAll(/(-?[\d.]+),(-?[\d.]+)/g)].map((m) => [Number(m[1]), Number(m[2])])
    const xs = coords.map((c) => c[0])
    const ys = coords.map((c) => c[1])
    // 默认宽 960、圆角 r=26：内缩约 0.48r ≈ 12.5px，绝不触及 x=0.5 / x=959.5 侧壁
    expect(Math.min(...xs)).toBeGreaterThan(10)
    expect(Math.min(...xs)).toBeLessThan(15)
    expect(Math.max(...xs)).toBeLessThan(950)
    expect(Math.max(...xs)).toBeGreaterThan(945)
    // 两处半椭圆弧圆鼻头闭合（无尖锐楔形顶点）
    expect((d.match(/A[\d.]+ [\d.]+ 0 0 1/g) ?? []).length).toBe(2)
    expect(d.endsWith(' Z')).toBe(true)
    // 所有点 y 不超过端头微垂下沿 y=85.85，且绝大部分下沿紧贴 y=85 内边缘（中段平直、不向框内溢色）
    expect(Math.max(...ys)).toBeLessThanOrEqual(85.85)
    const bottomPts = coords.filter(([, y]) => y >= 84.9)
    const flatBottoms = bottomPts.filter(([, y]) => y === 85).length
    expect(flatBottoms).toBeGreaterThan(bottomPts.length * 0.94)
    // 顶面中段为约 3.5~5.2px 参差厚度，起伏明显但不鼓大山丘
    const innerTopYs = coords.filter(([x, y]) => x > 40 && x < 920 && y < 84).map(([, y]) => y)
    expect(85 - Math.min(...innerTopYs)).toBeLessThanOrEqual(5.3)
    expect(85 - Math.max(...innerTopYs)).toBeGreaterThanOrEqual(3.3)
  })

  it('关闭季节装饰时整层不渲染', () => {
    mocks.seasonalDecor = 'off'
    expect(renderToStaticMarkup(<ComposerSeasonalDecor />)).toBe('')
  })

  it('特效全关时整层不渲染', () => {
    mocks.fxLevel = 'off'
    expect(renderToStaticMarkup(<ComposerSeasonalDecor />)).toBe('')
  })
})
