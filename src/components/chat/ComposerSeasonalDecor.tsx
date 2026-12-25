import { memo, useEffect, useId, useMemo, useRef, useState, type CSSProperties } from 'react'
import { resolveSeason, type Season } from '../../lib/seasonalTheme'
import { useUiStore } from '../../stores/ui'

/* ============================================================
   四季对话框氛围层：「帽子式实色材质顶盖」+ 干净季节粒子。

   顶缘原则（像雪自然落在地面 / 一顶帽子，不包裹圆角外框）：
   · 只覆盖顶边直段：左右端点收在圆角肩部附近（内缩约 0.48r ≈ 12px），两端向水平弦收尖，
     不再沿圆角与侧壁法线包裹，下方圆角弧线自然露出，呈现「要包又没包」的帽子檐；
   · 底边精确落在外框内边缘（卡片 y=1.0 的水平直线，完整盖住直段 1px 灰框线、不向框内溢色）；
   · 顶面是参差不齐的自然雪壳（总厚约 3.5~5.1px，长短小台阶 + 细雪粒凸点，不鼓大波浪山丘）；
   · 两端为半椭圆弧圆鼻头（约 1.5px 厚、轻微下垂贴向肩部弧线），不做刀切尖角斜楔；
   · 纯矢量实色纵向渐变（stop-opacity 恒为 1），不发光：无 aura/haze、无 feGaussianBlur、
     无 CSS mask、无呼吸/闪烁动画，整层静态零重绘；
   · 四季各自有细腻的顶面肌理与专属材质色：冬薄雪、春花粉、夏金砂、秋暖叶。

   粒子丝滑原则：
   · 下落与摇摆拆成内外两层：外层只跑 linear 匀速下落（纯 translate3d + 端点淡入淡出），
     内层只跑 ease-in-out 对称周期摆荡/翻转（0% 与 100% 状态一致、端点速度为 0，循环无跳变）；
   · 粒子只用实色/不透明渐变 + 圆角造型表达质感，禁止 blur 滤镜与光晕渐变；
   · 全程 pointer-events: none / aria-hidden；data-fx='lite' 停粒子保留材质厚沿，'off' 隐藏全部，
     prefers-reduced-motion 隐藏粒子。
   ============================================================ */

/** 供 Composer 给 .composer__deck 标记季节，驱动内部框四季肌理。 */
// eslint-disable-next-line react-refresh/only-export-components -- 季节判定必须与装饰层同源，Composer 直接复用
export function useResolvedSeason(): Season | 'off' {
  const fxLevel = useUiStore((s) => s.fxLevel)
  const seasonalDecor = useUiStore((s) => s.seasonalDecor)
  if (fxLevel === 'off') return 'off'
  return resolveSeason(new Date().getMonth() + 1, seasonalDecor)
}

const round = (value: number) => Math.round(value * 100) / 100
const smoothstep = (t: number) => t * t * (3 - 2 * t)
const clamp01 = (t: number) => Math.max(0, Math.min(1, t))

/** 确定性伪随机：同一个 seed 永远长出同一片季节装饰，渲染时才不会抖动。 */
function mulberry32(seed: number): () => number {
  let a = seed >>> 0
  return () => {
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

/* ---------- 帽子式积雪顶盖几何（只盖顶边直段，两端圆润雪鼻头落在圆角肩部，不绕侧壁） ----------
   SVG 盒子顶边位于外框上方 84px（CSS top: -84px，高 96px），
   外框 1px 上边框中心线落在卡片坐标 y=0.5（SVG y=84.5），内边缘在卡片 y=1.0（SVG y=85.0）。
   顶盖底边中段固定在 SVG y=85.0 水平弦，两端约 10px 内轻微下垂 0.85px 贴向圆角肩部；
   两端用半椭圆弧闭合成圆润雪鼻头（非尖锐楔形刀片），顶面为长短不一的台阶与细雪粒构成的参差雪壳。 */
const EDGE_HEIGHT = 96
const EDGE_BASE = 84
/** 端点内缩半径系数：0.48r ≈ 12.5px（r=26 时），落在圆角弧肩上方 */
const CAP_INSET_RATIO = 0.48
const CAP_MAX_TAPER = 13
const CAP_TIP_THICKNESS = 1.45
const CAP_END_DROOP = 0.85
const CRUST_LOOKUP_SIZE = 2400

interface CapSample {
  x: number
  topY: number
  bottomY: number
}

const clampRise = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value))

/**
 * 参差雪壳查找表（t ∈ [0,1] 映射到约 780px 名义跨度，0.32px 级采样分辨率）：
 * · 长短不一的台阶段：窄缺口 2.5~8px、普通段 8~32px、长雪台 35~85px，形成真实的不规则断续雪层；
 * · 两点轻核平滑 2 次：台阶棱边保留 1~2px 柔和过渡，不是硬锯齿也不是平滑正弦波；
 * · 叠 22 颗稀疏细雪粒小凸点（直径 2~5px、高 0.3~0.65px），增加结霜颗粒感。
 */
function buildCrustLookup(seed: number, base: number, spread: number): number[] {
  const rand = mulberry32(seed)
  const n = CRUST_LOOKUP_SIZE
  const cur = new Array<number>(n + 1).fill(base)
  let cursor = 0
  while (cursor <= n) {
    const r = rand()
    const widthPx = r < 0.2 ? 2.5 + rand() * 5.5 : r < 0.8 ? 8 + rand() * 24 : 35 + rand() * 50
    const len = Math.max(2, Math.round((widthPx / 780) * n))
    const level = base + (rand() * 2 - 1) * spread
    for (let k = 0; k < len && cursor <= n; k++, cursor++) cur[cursor] = level
  }
  for (let pass = 0; pass < 2; pass++) {
    const prev = cur.slice()
    for (let j = 1; j < n; j++) cur[j] = prev[j - 1] * 0.25 + prev[j] * 0.5 + prev[j + 1] * 0.25
  }
  const randGrain = mulberry32(Math.round(seed * 100) + 17)
  for (let g = 0; g < 22; g++) {
    const cx = (0.03 + randGrain() * 0.94) * n
    const rx = ((1.2 + randGrain() * 1.6) / 780) * n
    const amp = 0.28 + randGrain() * 0.38
    const from = Math.max(1, Math.floor(cx - rx * 2))
    const to = Math.min(n - 1, Math.ceil(cx + rx * 2))
    for (let j = from; j <= to; j++) {
      const u = (j - cx) / rx
      cur[j] += amp * Math.exp(-2.2 * u * u)
    }
  }
  return cur
}

const CRUST_BY_SEASON: Record<Season, { data: number[]; min: number; max: number }> = {
  winter: { data: buildCrustLookup(7.31, 4.25, 0.62), min: 3.45, max: 5.15 },
  spring: { data: buildCrustLookup(4.13, 4.2, 0.58), min: 3.4, max: 5.1 },
  summer: { data: buildCrustLookup(8.41, 4.15, 0.5), min: 3.5, max: 5.0 },
  autumn: { data: buildCrustLookup(6.05, 4.2, 0.62), min: 3.4, max: 5.15 },
}

/**
 * 顶盖顶面相对底边的基准厚度（px，t ∈ [0,1]，端头圆润鼻头在 buildCapSamples 中处理）：
 * 整体约 4px 含框线，顶面有长短不一的约 0.6~1px 小台阶与细雪粒凸起（参差但不鼓大波浪）。
 */
// eslint-disable-next-line react-refresh/only-export-components -- 纯几何函数，单测直接验证四季参差雪壳厚度范围
export function seasonRise(season: Season, t: number): number {
  const crust = CRUST_BY_SEASON[season]
  const pos = clamp01(t) * CRUST_LOOKUP_SIZE
  const i = Math.min(CRUST_LOOKUP_SIZE - 1, Math.floor(pos))
  const f = pos - i
  return clampRise(crust.data[i] * (1 - f) + crust.data[i + 1] * f, crust.min, crust.max)
}

function capInset(radius: number): number {
  return clampRise(radius * CAP_INSET_RATIO, 7, 18)
}

function buildCapSamples(season: Season, width: number, radius: number): CapSample[] {
  const inset = capInset(radius)
  const startX = inset
  const endX = Math.max(startX + 1, width - inset)
  const span = endX - startX
  const taperPx = Math.min(CAP_MAX_TAPER, span * 0.05)
  const count = Math.max(360, Math.min(1200, Math.round(span / 0.85)))
  const baseBottomY = EDGE_BASE + 1
  const result: CapSample[] = []
  for (let i = 0; i <= count; i++) {
    const t = i / count
    const x = startX + t * span
    const distFromEnd = Math.min(x - startX, endX - x)
    // 端头圆润堆叠：非零鼻尖厚度 + 非线性快速起坡 + 细小堆雪鼓包，避免直斜边刀片感
    const u = clamp01(distFromEnd / taperPx)
    const endRamp = 1 - Math.pow(1 - u, 2.1)
    const endLump = Math.sin(Math.PI * u) * 0.34 * Math.sin(u * 13.5 + (x < width / 2 ? 0.8 : 2.9))
    const thickness = CAP_TIP_THICKNESS + (seasonRise(season, t) - CAP_TIP_THICKNESS) * endRamp + endLump
    // 底边中段水平贴 y=1.0 内缘，仅最端头约 10px 轻微下垂贴向肩部弧线
    const droop = CAP_END_DROOP * (1 - smoothstep(clamp01(distFromEnd / 10)))
    const bottomY = baseBottomY + droop
    result.push({ x: round(x), topY: round(bottomY - Math.max(0.6, thickness)), bottomY: round(bottomY) })
  }
  return result
}

/** 闭合顶盖路径：上沿为参差雪壳折线，下沿为贴内缘水平弦（端头微垂），两端半椭圆弧圆鼻头。 */
function capPath(samples: CapSample[]): string {
  const first = samples[0]
  const last = samples[samples.length - 1]
  const top = samples.map((p) => `${p.x},${p.topY}`)
  const bottom = samples
    .slice()
    .reverse()
    .map((p) => `${p.x},${p.bottomY}`)
  const lry = round(Math.max(0.3, (first.bottomY - first.topY) / 2))
  const lrx = round(lry * 1.15)
  const rry = round(Math.max(0.3, (last.bottomY - last.topY) / 2))
  const rrx = round(rry * 1.15)
  return `M${top.join(' L')} A${rrx} ${rry} 0 0 1 ${last.x},${last.bottomY} L${bottom.slice(1).join(' L')} A${lrx} ${lry} 0 0 1 ${first.x},${first.topY} Z`
}

interface RimGeometry {
  width: number
  radius: number
  offsetX: number
  offsetY: number
}

function useDeckRimGeometry(enabled: boolean) {
  const ref = useRef<HTMLDivElement>(null)
  const [geometry, setGeometry] = useState<RimGeometry>({ width: 960, radius: 26, offsetX: 0, offsetY: 0 })

  useEffect(() => {
    const edge = ref.current
    if (!enabled || !edge || typeof ResizeObserver === 'undefined') return
    const deck = edge.closest('.composer__deck')
    const host = edge.parentElement
    if (!(deck instanceof HTMLElement) || !host) return

    const observer = new ResizeObserver(() => {
      const deckRect = deck.getBoundingClientRect()
      const hostRect = host.getBoundingClientRect()
      const width = Math.round(deckRect.width * 2) / 2
      if (width <= 0) return
      const offsetX = Math.round((deckRect.left - hostRect.left) * 100) / 100
      const offsetY = Math.round((deckRect.top - hostRect.top) * 100) / 100
      const deckRadius = Number.parseFloat(getComputedStyle(deck).borderTopLeftRadius)
      const inner = deck.querySelector('.composer__inner')
      const innerRadius = inner ? Number.parseFloat(getComputedStyle(inner).borderTopLeftRadius) : 26
      const radius = deckRadius >= 4 ? deckRadius : innerRadius || 26
      setGeometry((prev) =>
        Math.abs(prev.width - width) < 0.4 &&
        Math.abs(prev.radius - radius) < 0.1 &&
        Math.abs(prev.offsetX - offsetX) < 0.05 &&
        Math.abs(prev.offsetY - offsetY) < 0.05
          ? prev
          : { width, radius, offsetX, offsetY },
      )
    })
    observer.observe(deck)
    return () => observer.disconnect()
  }, [enabled])

  return { ref, geometry }
}

/**
 * 实色哑光材质薄雪檐（静态、不发光、零滤镜）：
 * 底边固定在内边缘水平弦（SVG y=85.0 = 卡片 y=1.0），顶面为约 4px 平直薄雪带细微肌理，
 * 两端在圆角肩部上方收尖，绝不绕圆角或侧壁；顶部极窄一线浅色提亮（实色渐变、非发光）。
 */
const SeasonalRim = memo(function SeasonalRim({ season, width, radius }: { season: Season; width: number; radius: number }) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, '')
  const samples = useMemo(() => buildCapSamples(season, width, radius), [season, width, radius])
  const bodyId = `${uid}-season-rim-${season}`
  const bandArea = useMemo(() => capPath(samples), [samples])

  return (
    <svg
      className={`composer-season__svg composer-season__svg--${season}`}
      viewBox={`0 0 ${width} ${EDGE_HEIGHT}`}
      preserveAspectRatio="none"
      focusable="false"
    >
      <defs>
        <linearGradient id={bodyId} gradientUnits="userSpaceOnUse" x1="0" y1={EDGE_BASE - 5} x2="0" y2={EDGE_BASE + 1}>
          <stop offset="0" className="season-stop-rim-top" />
          <stop offset="0.32" className="season-stop-rim-body" />
          <stop offset="1" className="season-stop-rim-body" />
        </linearGradient>
      </defs>
      <path className="composer-season__rim-body" d={bandArea} fill={`url(#${bodyId})`} />
    </svg>
  )
})

/* ---------- 飘落粒子：干净实色造型 + 双层解耦运动（匀速下落 × 正弦摆荡） ---------- */
type FlakeKind = 'far' | 'mid' | 'near'
type ParticleShape = 'snow' | 'petal' | 'mote' | 'leaf'

interface Particle {
  left: string
  width: number
  height: number
  dur: string
  delay: string
  swayDur: string
  swayDelay: string
  sway: string
  driftEnd: string
  op: number
  kind: FlakeKind
  shape: ParticleShape
  highlight: boolean
}

function makeParticles(seed: number, count: number, shape: ParticleShape): Particle[] {
  const rand = mulberry32(seed)
  const list: Particle[] = []
  for (let i = 0; i < count; i++) {
    const kind: FlakeKind = i % 5 === 0 ? 'near' : i % 2 === 0 ? 'far' : 'mid'
    let size: number
    let aspect = 1
    let op: number
    let dur: number
    let swayDur: number
    let swayAmp: number
    let driftAmp: number
    if (shape === 'snow') {
      // 参考图里的干净小雪点：1.4~2.8px 圆点，无柔焦光晕
      size = kind === 'far' ? 1.4 + rand() * 0.4 : kind === 'mid' ? 1.8 + rand() * 0.5 : 2.3 + rand() * 0.5
      op = kind === 'far' ? 0.28 + rand() * 0.16 : kind === 'mid' ? 0.46 + rand() * 0.2 : 0.68 + rand() * 0.2
      dur = kind === 'far' ? 19 + rand() * 7 : kind === 'mid' ? 15 + rand() * 5 : 12 + rand() * 4
      swayDur = 4.4 + rand() * 2.8
      swayAmp = 10 + rand() * 12
      driftAmp = 22
    } else if (shape === 'petal') {
      size = kind === 'far' ? 3.8 + rand() * 0.9 : kind === 'mid' ? 4.6 + rand() * 1.1 : 5.6 + rand() * 1.3
      aspect = 0.74
      op = kind === 'far' ? 0.48 + rand() * 0.14 : kind === 'mid' ? 0.6 + rand() * 0.16 : 0.74 + rand() * 0.14
      dur = kind === 'far' ? 16 + rand() * 6 : kind === 'mid' ? 13 + rand() * 5 : 10.5 + rand() * 4
      swayDur = 3.8 + rand() * 2.2
      swayAmp = 18 + rand() * 14
      driftAmp = 30
    } else if (shape === 'leaf') {
      size = kind === 'far' ? 4.2 + rand() * 1 : kind === 'mid' ? 5.0 + rand() * 1.2 : 6.0 + rand() * 1.4
      aspect = 0.76
      op = kind === 'far' ? 0.46 + rand() * 0.14 : kind === 'mid' ? 0.58 + rand() * 0.16 : 0.72 + rand() * 0.14
      dur = kind === 'far' ? 16 + rand() * 6 : kind === 'mid' ? 13 + rand() * 5 : 11 + rand() * 4
      swayDur = 4.0 + rand() * 2.4
      swayAmp = 20 + rand() * 16
      driftAmp = 34
    } else {
      // 夏：哑光金砂小粒（不发光、不闪烁，轻盈飘沉）
      size = kind === 'far' ? 1.6 + rand() * 0.6 : kind === 'mid' ? 2.1 + rand() * 0.6 : 2.6 + rand() * 0.7
      aspect = 0.92
      op = kind === 'far' ? 0.3 + rand() * 0.16 : kind === 'mid' ? 0.48 + rand() * 0.18 : 0.66 + rand() * 0.2
      dur = kind === 'far' ? 18 + rand() * 7 : kind === 'mid' ? 14 + rand() * 5 : 11.5 + rand() * 4
      swayDur = 4.6 + rand() * 3
      swayAmp = 12 + rand() * 12
      driftAmp = 24
    }
    const signedDrift = round((rand() * 2 - 1) * driftAmp)
    list.push({
      left: `${round(1 + rand() * 98)}%`,
      width: round(size),
      height: round(size * aspect),
      dur: `${round(dur)}s`,
      delay: `${round(-rand() * dur)}s`,
      swayDur: `${round(swayDur)}s`,
      swayDelay: `${round(-rand() * swayDur)}s`,
      sway: `${round(swayAmp)}px`,
      driftEnd: `${signedDrift}px`,
      op: round(op),
      kind,
      shape,
      highlight: rand() < 0.38,
    })
  }
  return list
}

const PARTICLES_BY_SEASON: Record<Season, Particle[]> = {
  winter: makeParticles(3.77, 32, 'snow'),
  spring: makeParticles(5.13, 22, 'petal'),
  summer: makeParticles(8.41, 22, 'mote'),
  autumn: makeParticles(12.69, 22, 'leaf'),
}

/** 对话框外框顶沿的季节材质厚沿 + 季节粒子。 */
export const ComposerSeasonalDecor = memo(function ComposerSeasonalDecor() {
  const fxLevel = useUiStore((s) => s.fxLevel)
  const seasonalDecor = useUiStore((s) => s.seasonalDecor)
  const season = resolveSeason(new Date().getMonth() + 1, seasonalDecor)
  const enabled = season !== 'off' && fxLevel !== 'off'
  const { ref, geometry } = useDeckRimGeometry(enabled)
  if (season === 'off' || fxLevel === 'off') return null

  const particles = PARTICLES_BY_SEASON[season]

  return (
    <div className="composer-season" data-season={season} aria-hidden="true">
      <div
        ref={ref}
        className="composer-season__edge"
        style={{
          left: geometry.offsetX,
          right: 'auto',
          top: geometry.offsetY - EDGE_BASE,
          width: geometry.width,
        }}
      >
        <SeasonalRim season={season} width={geometry.width} radius={geometry.radius} />
      </div>

      {fxLevel === 'full' ? (
        <div className="composer-season__flakes">
          {particles.map((flake, index) => (
            <span
              key={index}
              className="composer-season__fall"
              style={
                {
                  left: flake.left,
                  width: `${flake.width}px`,
                  height: `${flake.height}px`,
                  '--dur': flake.dur,
                  '--delay': flake.delay,
                  '--sway-dur': flake.swayDur,
                  '--sway-delay': flake.swayDelay,
                  '--sway': flake.sway,
                  '--drift-end': flake.driftEnd,
                  '--op': flake.op,
                } as CSSProperties
              }
            >
              <span
                className={`composer-season__flake composer-season__flake--${flake.kind} composer-season__flake--${flake.shape}`}
                style={
                  flake.shape === 'petal' || flake.shape === 'leaf'
                    ? {
                        background: `linear-gradient(140deg, ${flake.highlight ? 'var(--season-flake-near)' : 'var(--season-flake)'} 0%, var(--season-flake) 100%)`,
                      }
                    : { background: flake.highlight ? 'var(--season-flake-near)' : 'var(--season-flake)' }
                }
              />
            </span>
          ))}
        </div>
      ) : null}
    </div>
  )
})
