/**
 * 样式收敛视觉回归：同一份 HTML 分别用「基线 CSS」与「收敛后 CSS」渲染，
 * 逐像素比对，证明版本类合并是零视觉变化的安全操作。
 *
 * 做法：不依赖 Tauri，直接用 dist 产物 + 基线/当前两套 CSS 构建两个静态页，
 * 通过 file:// 加载并截图，再用 Chrome 计算差异。
 */
import { chromium } from '@playwright/test'
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = dirname(dirname(fileURLToPath(import.meta.url)))
const outDir = join(root, 'test-reports/converge')
mkdirSync(outDir, { recursive: true })

const baseCss = readFileSync('/tmp/foru-baseline/workspace.css', 'utf8')
const baseAppCss = readFileSync('/tmp/foru-baseline/app.css', 'utf8')
const newCss = readFileSync(join(root, 'src/styles/workspace.css'), 'utf8')
const newAppCss = readFileSync(join(root, 'src/styles/app.css'), 'utf8')
const tokens = readFileSync(join(root, 'src/styles/tokens.css'), 'utf8')

// 用真实 App.tsx 的根节点类名构造两种外壳
const shellBase =
  'fu-shell fu-shell--v10 fu-shell--v11 fu-shell--v12 fu-shell--v13 fu-shell--v14 fu-shell--v15 fu-shell--v16 fu-shell--v17 fu-shell--v18 fu-shell--v20 fu-shell--v21 fu-shell--v22 fu-shell--v23 fu-shell--v24 fu-shell--v25 fu-shell--v26 fu-shell--v27 fu-shell--v28 fu-shell--v29 fu-shell--v52 fu-shell--v53 fu-shell--v54 fu-shell--sessions-docked fu-shell--inspector-open'
const shellNew = 'fu-shell fu-shell--sessions-docked fu-shell--inspector-open'

// 覆盖主要视觉构件：侧栏、顶栏、对话区、消息、检查器、按钮、空状态
const body = `
<div class="sb-dock sb-dock--docked">
  <aside class="sidebar sidebar--v5 sidebar--v6 sidebar--flyout-safe">
    <div class="sb-chrome"><div class="sb-chrome__drag"></div><div class="sb-chrome__tools"></div></div>
    <div class="sb-brand">ForU <span>0.1.0</span></div>
    <nav class="sb-nav">
      <a class="sb-nav__item is-active"><span>模型库</span></a>
      <a class="sb-nav__item"><span>诊断中心</span></a>
      <a class="sb-nav__item"><span>偏好设置</span></a>
    </nav>
    <div class="sb-section">
      <div class="session-item is-active"><span class="session-item__title">对话的标题</span><span class="session-item__time">刚刚</span></div>
      <div class="session-item"><span class="session-item__title">帮我梳理本地模型的选型思路</span><span class="session-item__time">1天前</span></div>
    </div>
    <div class="sb-footer"><div class="avatar">F</div><div class="sb-footer__text"><b>本地工作区</b><span>数据保存在本机</span></div></div>
  </aside>
</div>
<main class="fu-main">
  <header class="chat-header">
    <div class="chat-header__title">对话的标题</div>
    <div class="chat-header__tools">
      <button class="btn btn--icon"></button><button class="btn btn--icon"></button>
    </div>
  </header>
  <div class="fu-content">
    <div class="welcome">
      <div class="welcome__icon"></div>
      <h1 class="welcome__title">今天想让 ForU 帮你做什么？</h1>
      <p class="welcome__desc">一个纯粹运行在本地的 AI 助手，对话与数据只留在这台设备上。</p>
      <div class="welcome__cards">
        <div class="card"><div class="card__icon"></div><div class="card__title">写代码</div><div class="card__desc">解释、重构或调试一段代码</div></div>
        <div class="card"><div class="card__icon"></div><div class="card__title">润色写作</div><div class="card__desc">让文字更准确、更自然</div></div>
        <div class="card"><div class="card__icon"></div><div class="card__title">头脑风暴</div><div class="card__desc">围绕一个主题发散想法</div></div>
      </div>
      <div class="welcome__status"><span class="status-dot"></span>当前模型 qwen3.5:4b-mlx · 运行中</div>
    </div>
    <div class="msg">
      <div class="msg__role">ForU 22:29</div>
      <div class="thinking"><div class="thinking__head">思考过程</div></div>
      <div class="msg__body"><p>先明确显存和速度的权衡。</p><pre><code>const a = 1</code></pre></div>
    </div>
  </div>
</main>
<aside class="right-panel right-panel--rail">
  <div class="right-panel__head"><span>检查器</span></div>
  <div class="right-panel__scroll">
    <div class="panel-section">
      <div class="panel-section__title">运行时状态</div>
      <div class="kv"><span>qwen3.5:4b-mlx</span><span class="badge badge--success">运行中</span></div>
    </div>
    <div class="panel-section">
      <div class="panel-section__title">本次会话配置</div>
      <div class="field"><label>当前模型</label><div class="select">qwen3.5:4b-mlx</div></div>
      <div class="field"><label>行为模式</label><div class="select">跟随全局</div></div>
    </div>
  </div>
</aside>
`

const page = (css, appCss, shellClass) => `<!DOCTYPE html>
<html lang="zh-CN"><head><meta charset="utf-8">
<style>${tokens}</style>
<style>${appCss}</style>
<style>${css}</style>
<style>
  html,body{margin:0;padding:0;height:100%}
  body{background:var(--color-bg-base);color:var(--color-text-primary);font-family:var(--font-sans)}
  /* 补齐仅用于比对的最小骨架，避免缺元素导致整块不渲染 */
  .sb-brand{font-weight:600;padding:16px}
  .sb-nav__item{display:block;padding:8px 12px;border-radius:8px}
  .sb-nav__item.is-active{background:var(--color-bg-active)}
  .session-item{display:flex;justify-content:space-between;padding:8px 12px;border-radius:8px}
  .session-item.is-active{background:var(--color-bg-active)}
  .sb-footer{display:flex;gap:10px;align-items:center;padding:12px}
  .avatar{width:28px;height:28px;border-radius:999px;background:var(--brand-gradient)}
  .card{padding:16px;border-radius:var(--radius-md);background:var(--material-panel);border:1px solid var(--color-border-subtle)}
  .welcome{text-align:center;padding:60px 20px}
  .welcome__cards{display:flex;gap:12px;justify-content:center}
  .msg{max-width:760px;margin:0 auto;padding:16px}
  .badge{padding:2px 8px;border-radius:999px;font-size:12px}
  .badge--success{background:var(--color-success-soft);color:var(--color-success)}
  .panel-section{padding:14px;border:1px solid var(--color-border-subtle);border-radius:var(--radius-md);margin-bottom:12px}
  .field{margin-top:10px}
  .select{padding:8px;border-radius:8px;background:var(--material-input);border:1px solid var(--color-border-default)}
  .right-panel__head{padding:14px;font-weight:600}
  .chat-header{display:flex;justify-content:space-between;align-items:center;padding:14px 20px}
  .thinking{border:1px solid var(--color-border-subtle);border-radius:8px;padding:8px 12px;margin:8px 0}
  pre{background:var(--code-bg);padding:12px;border-radius:8px}
</style>
</head><body>
<div class="${shellClass}" style="--content-shift:36px">${body}</div>
</body></html>`

const write = (name, html) => {
  const p = join(outDir, name)
  writeFileSync(p, html, 'utf8')
  return p
}

const basePath = write('base.html', page(baseCss, baseAppCss, shellBase))
const newPath = write('new.html', page(newCss, newAppCss, shellNew))

const browser = await chromium.launch({
  executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
})
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 })

const shots = {}
for (const [key, file] of [['base', basePath], ['new', newPath]]) {
  const pg = await ctx.newPage()
  await pg.goto('file://' + file)
  await pg.waitForTimeout(400)
  const path = join(outDir, `${key}.png`)
  await pg.screenshot({ path })
  shots[key] = path
  await pg.close()
}

// 逐像素比对
const diff = await ctx.newPage()
await diff.setContent(`<canvas id="c"></canvas>`)
const result = await diff.evaluate(async ([a, b]) => {
  const load = (src) => new Promise((res, rej) => {
    const img = new Image(); img.onload = () => res(img); img.onerror = rej; img.src = src
  })
  const [ia, ib] = await Promise.all([load(a), load(b)])
  const w = ia.width, h = ia.height
  if (w !== ib.width || h !== ib.height) return { error: `尺寸不同 ${w}x${h} vs ${ib.width}x${ib.height}` }
  const c = document.getElementById('c'); c.width = w; c.height = h
  const g = c.getContext('2d')
  g.drawImage(ia, 0, 0); const da = g.getImageData(0, 0, w, h).data
  g.clearRect(0, 0, w, h); g.drawImage(ib, 0, 0); const db = g.getImageData(0, 0, w, h).data
  let diffPx = 0, maxDelta = 0
  for (let i = 0; i < da.length; i += 4) {
    const d = Math.abs(da[i] - db[i]) + Math.abs(da[i+1] - db[i+1]) + Math.abs(da[i+2] - db[i+2])
    if (d > 0) { diffPx++; if (d > maxDelta) maxDelta = d }
  }
  return { w, h, total: w * h, diffPx, maxDelta, pct: (diffPx / (w * h) * 100).toFixed(4) }
}, [shots.base, shots.new])

console.log(JSON.stringify(result, null, 2))
await browser.close()
