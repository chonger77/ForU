// 对话框视觉契约：把「普通态单卡 / 二层框紧凑 / 底栏左右分布 / 四季光带与粒子」
// 这些无法靠静态渲染单独验证的视觉不变量钉在样式表上，防止后续迭代悄悄改坏。

import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const read = (...parts: string[]) => readFileSync(resolve(__dirname, ...parts), 'utf8')

const rebuild = read('../../styles/rebuild.css')
const tokens = read('../../styles/tokens.css')
const seasonal = read('ComposerSeasonalDecor.tsx')
const composer = read('Composer.tsx')
const ui = read('../../stores/ui.ts')

/** 取出某个顶层选择器最后一段声明块（同选择器在前文分组声明时取最终生效的一段）。 */
function rule(source: string, selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  const matches = [...source.matchAll(new RegExp(`(?:^|\\n)${escaped} \\{`, 'g'))]
  expect(matches.length, `找不到规则 ${selector}`).toBeGreaterThan(0)
  const start = source.indexOf('{', matches[matches.length - 1].index)
  const end = source.indexOf('}', start)
  return source.slice(start + 1, end)
}

/** 取出某个季节的裸 [data-season] 令牌块（不含浅色主题覆盖块）。 */
function seasonBlock(season: string, theme: 'dark' | 'light' = 'dark'): string {
  const head = theme === 'dark' ? `\n[data-season='${season}'] {` : `\n:root[data-theme='light'] [data-season='${season}'] {`
  const start = tokens.indexOf(head)
  expect(start, `找不到 ${theme} ${season} 令牌块`).toBeGreaterThan(-1)
  const end = tokens.indexOf('\n}', start)
  return tokens.slice(start, end)
}

describe('对话框卡片结构', () => {
  it('普通态 .composer__deck 只是透明壳，不再多一层黑色外框', () => {
    const deck = rule(rebuild, '.composer__deck')
    expect(deck).not.toContain('background:')
    expect(deck).not.toContain('border:')
    expect(deck).not.toContain('box-shadow:')
    expect(rule(rebuild, '.composer__deck--bare')).toContain('padding: 0')
  })

  it('输入卡是唯一可见卡片：四层背景叠出深空玻璃质感，无外投影、聚焦亮环', () => {
    const inner = rule(rebuild, '.composer__inner')
    expect(inner).toContain('border: 1px solid transparent')
    expect(inner).toContain('border-radius: var(--radius-deck)')
    expect(inner).toContain('var(--composer-card-corner-light) padding-box')
    expect(inner).toContain('var(--composer-card-tint) padding-box')
    expect(inner).toContain('var(--composer-card-ring) border-box')
    expect(inner).toContain('var(--composer-card-arc) border-box')
    expect(inner).toContain('10px var(--space-3) 6px')
    // 卡片不再向下投外阴影，避免对话框下方出现黑色阴影带
    expect(inner).not.toContain('var(--composer-card-shadow-deep)')
    expect(inner).not.toContain('var(--composer-card-shadow-soft)')
    expect(rebuild).not.toContain('--composer-card-shadow-deep')
    expect(rebuild).not.toContain('--composer-card-shadow-soft')
    expect(inner).toContain('inset 0 1px 0 var(--composer-inner-rim)')
    expect(inner).toContain('inset 0 -14px 22px -20px var(--composer-inner-foot)')
    expect(rebuild).not.toContain('--composer-depth-top')
    expect(tokens).not.toContain('--composer-depth-top:')
    expect(tokens).not.toContain('--composer-inner-edge:')
  })

  it('分组 / Agent 态是统一托盘：工作区行与输入卡包在同一张圆角面上，顶缘光带落在托盘上沿', () => {
    const frame = rule(rebuild, '.composer__deck:not(.composer__deck--bare)')
    expect(frame).toContain('padding: 0 4px 4px')
    expect(frame).toContain('border: 1px solid transparent')
    expect(frame).toContain('border-radius: calc(var(--radius-deck) + var(--space-1))')
    expect(frame).toContain('var(--composer-shell-fill) padding-box')
    expect(frame).toContain('var(--composer-shell-ring) border-box')
    expect(frame).toContain('inset 0 1px 0 var(--composer-inner-rim)')
    // 托盘不再是透明渐隐：它必须是看得见的实体，光带才有沿可坐
    expect(frame).not.toContain('transparent 0%')
    const nested = rule(rebuild, '.composer__deck:not(.composer__deck--bare) .composer__inner')
    expect(nested).toContain('border-radius: var(--radius-deck)')
    const inner = rule(rebuild, '.composer__deck:not(.composer__deck--bare) .composer__inner:not(:focus-within):not(.composer__inner--dragging)')
    expect(inner).toContain('inset 0 1px 0 var(--composer-inner-rim)')
    expect(rule(rebuild, '.composer-deck-row')).toContain('padding: 4px 8px 2px')
    expect(rule(rebuild, '.composer-deck-row')).toContain('min-height: 34px')
    const picker = rule(rebuild, '.composer-picker')
    expect(picker).toContain('font-size: var(--text-sm)')
    expect(picker).toContain('height: 28px')
    // 外壳不再铺整条横向底色，否则页面背景会把对话框切成上下两截
    expect(rule(rebuild, '.composer')).toContain('background: transparent')
    expect(rule(rebuild, '.chat-perf-slot')).toContain('background: transparent')
    for (const season of ['winter', 'spring', 'summer', 'autumn']) {
      for (const theme of ['dark', 'light'] as const) {
        const body = seasonBlock(season, theme)
        expect(body).toContain('--composer-shell-fill:')
        expect(body).toContain('--composer-shell-ring:')
      }
    }
    expect(tokens.match(/--composer-shell-fill:/g)?.length).toBe(10)
    expect(tokens.match(/--composer-shell-ring:/g)?.length).toBe(10)
  })

  it('内部框肌理由四季令牌驱动，颗粒 + 光泽分层，聚焦时亮起外环柔光', () => {
    const before = rule(rebuild, '.composer__inner::before')
    const after = rule(rebuild, '.composer__inner::after')
    expect(before).toContain('var(--season-surface-texture)')
    expect(before).toContain('var(--season-surface-size)')
    expect(before).toContain('var(--season-surface-position)')
    expect(before).toContain('var(--season-surface-mask)')
    expect(before).toContain('var(--season-surface-opacity)')
    expect(after).toContain('var(--composer-card-grain)')
    expect(after).toContain('var(--season-surface-sheen)')
    const focus = rule(rebuild, '.composer__inner:focus-within')
    expect(focus).toContain('0 0 0 1px var(--composer-card-border-focus)')
    expect(focus).toContain('var(--composer-card-glow)')
    expect(rule(rebuild, '.composer__inner--dragging')).toContain('var(--color-accent-border)')
  })

  it('四季内部纹理各有独立材质造型，且位置分布对齐冬季角落布局、中心纯净无颗粒', () => {
    const textures = new Set<string>()
    const rings = new Set<string>()
    for (const season of ['winter', 'spring', 'summer', 'autumn']) {
      for (const theme of ['dark', 'light'] as const) {
        const body = seasonBlock(season, theme)
        // 四季统一关掉全局颗粒噪点、不使用外层 CSS mask（避免离屏栅格化与灰雾感）
        expect(body).toContain('--composer-card-grain: none;')
        expect(body).toContain('--season-surface-mask: none;')
        expect(body).toContain('--season-surface-size: 100% 100%;')
        expect(body).toContain('--season-surface-position: 0 0;')
        expect(body).toContain('--season-surface-texture: url("data:image/svg+xml;base64,')
      }
      const body = seasonBlock(season)
      expect(body).toContain('--season-surface-sheen:')
      expect(body).toContain('--composer-card-tint:')
      expect(body).toContain('--composer-card-ring:')
      expect(body).toContain('--composer-card-arc:')
      textures.add(body.match(/--season-surface-texture:\s*(.+);/)?.[1] ?? '')
      rings.add(body.match(/--composer-card-ring:\s*(.+);/)?.[1] ?? '')
    }
    expect(textures.size).toBe(4)
    expect(rings.size).toBe(4)

    const decodeTexture = (season: string) => {
      const b64 = seasonBlock(season).match(/--season-surface-texture: url\("data:image\/svg\+xml;base64,([^"]+)"\);/)?.[1] ?? ''
      return Buffer.from(b64, 'base64').toString('utf8')
    }
    // 冬：深空星尘（内部径向密度遮罩 + 三层尺度星点）
    const winterSvg = decodeTexture('winter')
    expect(winterSvg).toContain("<mask id='field'")
    expect(winterSvg).toContain("id='dust'")
    expect(winterSvg).toContain("id='stars'")
    expect(winterSvg).toContain("id='bright'")
    // 春 / 夏 / 秋：纯矢量哑光造型（花瓣 / 水波气泡 / 叶片），不带湍流噪点、不带模糊滤镜、无发光
    const springSvg = decodeTexture('spring')
    const summerSvg = decodeTexture('summer')
    const autumnSvg = decodeTexture('summer') // placeholder replaced below
    const autumnReal = decodeTexture('autumn')
    expect(springSvg).not.toContain('feTurbulence')
    expect(summerSvg).not.toContain('feTurbulence')
    expect(autumnReal).not.toContain('feTurbulence')
    for (const svg of [springSvg, summerSvg, autumnReal]) {
      expect(svg).not.toContain('<filter')
      expect(svg).toContain("clipPath id='c'")
      expect(svg).toContain('cx=\'8\' cy=\'140\'')
      expect(svg).toContain('cx=\'994\' cy=\'10\'')
    }
    expect(springSvg).toContain('M0,-5.5 C4.2')
    expect(summerSvg).toContain('stroke=')
    expect(autumnReal).toContain('M0,-7 C4.5')
    expect(autumnSvg).not.toBe('')
  })

  it('季节肌理只落在文字与按钮下方，不干扰底栏按钮的清晰度与点击', () => {
    expect(rule(rebuild, '.composer__inner::before')).toContain('z-index: 0')
    expect(rule(rebuild, '.composer__context,\n.composer__textarea,\n.composer__bar')).toContain('z-index: 1')
    expect(rule(rebuild, '.composer__send')).toContain('background: var(--color-surface-raised)')
  })
})

describe('底栏左右分布', () => {
  it('底栏用 flex space-between，左工具段伸缩、右操作段固定', () => {
    expect(rule(rebuild, '.composer__bar')).toContain('justify-content: space-between')
    expect(rule(rebuild, '.composer__tools')).toContain('flex: 1 1 auto')
    expect(rule(rebuild, '.composer__actions')).toContain('flex: 0 0 auto')
  })

  it('左段为 + 与紧凑思考档位，右段只有圆形箭头发送键', () => {
    expect(composer).toContain('<ComposerAddMenu')
    expect(composer).toContain('<ComposerThinking compact />')
    expect(composer).toContain('<ArrowRightIcon size={14} />')
    expect(composer).not.toContain('ComposerSpeedChip')
    expect(composer).not.toContain('composer__model-capsule')
    expect(rebuild).not.toContain('.composer__speed')
    expect(rule(rebuild, '.composer__send')).toContain('border-radius: 50%')
    expect(rule(rebuild, '.composer__add')).toContain('border-radius: 50%')
  })

  it('停止生成按钮为高对比实心危险色圆形 + 实心方块，不淹没在霜纹里', () => {
    expect(composer).toContain('composer__send--stop')
    expect(composer).toContain('composer__stop-glyph')
    expect(composer).toContain('aria-label="停止生成"')
    const stop = rule(rebuild, '.composer__send--stop')
    expect(stop).toContain('background: var(--color-danger)')
    expect(stop).toContain('color: var(--color-on-brand)')
    expect(rule(rebuild, '.composer__stop-glyph')).toContain('background: currentColor')
  })

  it('占位文案对齐参考稿', () => {
    expect(composer).toContain('随时提问，@ 可提及，/ 可执行操作')
  })
})

describe('四季厚沿与粒子', () => {
  it('顶缘厚沿与真实外框 border-box 像素对齐，实色覆盖 1px 框线、内沿落在 y=1.0', () => {
    const edge = rule(rebuild, '.composer-season__edge')
    expect(edge).toContain('top: -84px')
    expect(edge).not.toContain('bottom: calc(100%')
    expect(edge).toContain('height: 96px')
    expect(edge).not.toContain('mask-image')
    const edgeSvg = rule(rebuild, '.composer-season__edge svg')
    expect(edgeSvg).toContain('top: 0')
    expect(edgeSvg).toContain('height: 96px')
    expect(seasonal).toContain('const EDGE_BASE = 84')
    expect(seasonal).toContain('deckRect.left - hostRect.left')
    expect(seasonal).toContain('deckRect.top - hostRect.top')
    expect(seasonal).toContain('geometry.offsetY - EDGE_BASE')
    // 帽子式顶盖：底边中段固定在卡片 y=1.0 的水平内弦（端头微垂贴肩），左右内缩约 0.48r 圆鼻头闭合，不绕侧壁
    expect(seasonal).toContain('const baseBottomY = EDGE_BASE + 1')
    expect(seasonal).toContain('const CAP_INSET_RATIO = 0.48')
    expect(seasonal).not.toContain('contourSamples')
    expect(seasonal).not.toContain('SIDE_DROP')
    expect(tokens).not.toContain('--season-edge-')
    expect(rule(rebuild, '.composer-season')).toContain('z-index: 3')
    expect(rule(rebuild, '.composer-season')).toContain('pointer-events: none')
    expect(tokens).not.toContain('--season-rim-fill')
  })

  it('顶缘为纯矢量实色渐变材质厚带，彻底禁止发光光晕、模糊滤镜与壳线', () => {
    expect(seasonal).toContain('seasonRise')
    expect(seasonal).toContain('buildCapSamples')
    expect(seasonal).toContain('capPath')
    expect(seasonal).toContain('season-stop-rim-top')
    expect(seasonal).toContain('season-stop-rim-body')
    const seasonalCode = seasonal.replace(/\/\*[\s\S]*?\*\//g, '')
    expect(seasonalCode).not.toContain('feGaussianBlur')
    expect(seasonalCode).not.toContain('<filter')
    expect(seasonal).not.toContain('rim-aura')
    expect(seasonal).not.toContain('rim-crust')
    expect(seasonal).not.toContain('rim-melt')
    expect(seasonal).not.toMatch(/#[0-9a-fA-F]{3,8}/)
    expect(seasonal).not.toMatch(/rgba?\(/)
    expect(rebuild).toContain('.season-stop-rim-top { stop-color: var(--season-rim-top); }')
    expect(rebuild).toContain('.season-stop-rim-body { stop-color: var(--season-rim-body); }')
    expect(rebuild).not.toContain('season-stop-glow')
  })

  it('无跑马灯、无呼吸闪烁、顶缘 SVG 零动画，材质令牌照搬 10 个主题季节块', () => {
    for (const dead of ['season-sweep', 'season-rim-pulse', 'season-caustic', 'season-ember', 'season-breathe', 'season-twinkle']) {
      expect(seasonal, `组件不应再包含 ${dead}`).not.toContain(dead)
      expect(rebuild, `样式不应再包含 ${dead}`).not.toContain(dead)
    }
    for (const season of ['winter', 'spring', 'summer', 'autumn']) {
      const body = seasonBlock(season)
      expect(body).toContain('--season-rim-top:')
      expect(body).toContain('--season-rim-body:')
      expect(body).not.toContain('--season-edge-glow')
    }
    expect(rebuild).toContain('prefers-reduced-motion: reduce')
  })

  it('粒子区在框上方 190px 内落下：四季四形，干净实色造型，禁止 blur 滤镜与径向光晕', () => {
    const flakes = rule(rebuild, '.composer-season__flakes')
    expect(flakes).toContain('bottom: 100%')
    expect(flakes).toContain('height: 190px')
    expect(flakes).toContain('contain: layout paint')
    expect(rule(rebuild, '.composer-season__flake--snow')).not.toContain('radial-gradient')
    expect(rule(rebuild, '.composer-season__flake--mote')).not.toContain('radial-gradient')
    expect(rule(rebuild, '.composer-season__flake--snow')).toContain('border-radius: 50%')
    for (const kind of ['far', 'mid', 'near']) {
      expect(rebuild).not.toContain(`.composer-season__flake--${kind} { filter:`)
    }
    expect(rebuild).not.toContain('filter: blur(')
    expect(rebuild).not.toContain('drop-shadow(')
  })

  it('下落与摆荡双层解耦：外层 linear 匀速下落（中间关键帧不插值 transform），内层对称 ease-in-out 摆荡', () => {
    const fall = rule(rebuild, '.composer-season__fall')
    expect(fall).toContain('season-flake-fall')
    expect(fall).toContain('linear')
    expect(fall).toContain('will-change: transform, opacity')
    expect(fall).not.toContain('left:')
    expect(fall).not.toContain('margin')

    const keyframesOf = (name: string) => {
      const start = rebuild.indexOf(`@keyframes ${name}`)
      expect(start, `缺少 keyframes ${name}`).toBeGreaterThan(-1)
      return rebuild.slice(start, rebuild.indexOf('\n}', start))
    }
    const fallKf = keyframesOf('season-flake-fall')
    // 整段只有 0% 与 100% 两个 transform，保证速度从头到尾恒定
    expect(fallKf.match(/transform:/g)?.length).toBe(2)
    expect(fallKf).toContain('translate3d(var(--drift-end, 0px), 198px, 0)')

    for (const sway of ['season-snow-sway', 'season-petal-sway', 'season-mote-sway', 'season-leaf-sway']) {
      const kf = keyframesOf(sway)
      const m0 = kf.match(/0%, 100% \{ transform: ([^}]+) \}/)
      const m50 = kf.match(/50% \{ transform: ([^}]+) \}/)
      expect(m0, `${sway} 需要首尾同态关键帧`).not.toBeNull()
      expect(m50).not.toBeNull()
      expect(kf).not.toContain('opacity:')
      expect(kf).not.toMatch(/\bleft\s*:|\btop\s*:/)
    }
    const inner = rule(rebuild, '.composer-season__flake')
    expect(inner).toContain('ease-in-out')
    expect(inner).toContain('infinite')
  })

  it('特效档位与动效偏好联动：lite 停粒子保留静态厚沿、off 隐藏装饰、减少动态效果停粒子', () => {
    expect(rebuild).toContain("[data-fx='lite'] .composer-season__flakes { display: none; }")
    expect(rebuild).toContain("[data-fx='off'] .composer-season")
    expect(rebuild).toContain('prefers-reduced-motion: reduce')
  })

  it('季节厚沿 / 粒子色相在深浅双主题下都有定义', () => {
    for (const season of ['winter', 'spring', 'summer', 'autumn']) {
      expect(tokens).toContain(`[data-season='${season}'] {`)
      expect(tokens).toContain(`:root[data-theme='light'] [data-season='${season}'] {`)
      const light = seasonBlock(season, 'light')
      expect(light).toContain('--season-rim-top:')
      expect(light).toContain('--season-rim-body:')
      expect(light).toContain('--season-flake:')
      expect(light).toContain('--composer-card-ring:')
    }
    expect(tokens.match(/--season-rim-top:/g)?.length).toBe(10)
    expect(tokens.match(/--season-rim-body:/g)?.length).toBe(10)
    expect(tokens.match(/--season-flake:/g)?.length).toBe(10)
  })

  it('像素小精灵已彻底移除，不留状态与样式', () => {
    expect(ui).not.toContain('companionSprite')
    expect(ui).not.toContain('foru-companion-sprite')
    expect(composer).not.toContain('ComposerCompanion')
    expect(rebuild).not.toContain('composer-companion')
    expect(rebuild).not.toContain('companion-parachute-in')
  })
})
