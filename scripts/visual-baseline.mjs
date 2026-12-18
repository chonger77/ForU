/**
 * 视觉基准截图工具：用 IPC mock 渲染真实应用界面，覆盖全部主要页面与状态。
 *
 * 用途：
 *   1. 视觉改造前建立基准，改造后逐页面对比；
 *   2. 排查「空旷 / 拥挤 / 层级混乱」等观感问题的客观依据；
 *   3. 回归防线：任何 UI 改动都能立刻看到全页影响。
 *
 * 运行：
 *   npx vite --port 5301 --host 127.0.0.1 &
 *   node scripts/visual-baseline.mjs [--tag 名称] [--only chat,models]
 *
 * 产物：test-reports/visual/<tag>/<页面>.png
 */
import { chromium } from '@playwright/test'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as sleep } from 'node:timers/promises'

const root = dirname(dirname(fileURLToPath(import.meta.url)))
const PORT = Number(process.env.FORU_UI_PORT || 5301)
const APP_URL = `http://127.0.0.1:${PORT}/`

const args = process.argv.slice(2)
const tag = args.includes('--tag') ? args[args.indexOf('--tag') + 1] : 'baseline'
const only = args.includes('--only') ? args[args.indexOf('--only') + 1].split(',') : null
const outDir = join(root, 'test-reports/visual', tag)
mkdirSync(outDir, { recursive: true })

import {
  ENGINE, ENGINE_LOADING, SESSIONS, TASKS, buildMock,
} from './lib/mock-ipc.mjs'


/* ------------------------------------------------------------------ 截图场景 */
const SCENES = [
  { name: '01-chat-welcome', view: null, desc: '对话首屏（欢迎页）' },
  { name: '02-chat-conversation', view: null, desc: '对话进行中（多轮 + 思考 + 代码）', chat: true },
  { name: '03-chat-loading', view: null, desc: '模型加载中（进度卡片）', loading: true },
  { name: '04-chat-inspector', view: null, desc: '检查器 · 生成 Tab', inspector: true },
  { name: '04a-inspector-workspace', view: null, desc: '检查器 · 工作区 Tab', inspector: true, rpTab: '工作区' },
  { name: '04e-inspector-workspace-detail', view: null, desc: '检查器 · 工作区详情页（返回入口）', inspector: true, rpTab: '工作区', workspacePath: '/Users/developer/Desktop/flower-shop' },
  { name: '04f-inspector-workspace-back', view: null, desc: '检查器 · 从工作区详情返回列表', inspector: true, rpTab: '工作区', workspacePath: '/Users/developer/Desktop/flower-shop', wsBack: true },
  { name: '04c-inspector-files', view: null, desc: '检查器 · 文件与状态 Tab', inspector: true, rpTab: '文件与状态' },
  { name: '04d-inspector-light', view: null, desc: '检查器 · 浅色主题', inspector: true, light: true },
  { name: '20-chat-rail-collapsed', view: null, desc: '侧栏收起态 · 顶栏红绿灯对齐与标题重命名', collapseRail: true },
  { name: '21-chat-title-editing', view: null, desc: '侧栏收起态 · 编辑标题输入框', collapseRail: true, editTitle: true },
  { name: '22-chat-select-mode', view: null, desc: '侧栏多选态 · 精简批量条（无全选/移入分组）', selectMode: true },
  { name: '04b-chat-streaming', view: null, desc: '生成中（停止按钮 + 流式消息）', chat: true, streaming: true },
  { name: '05-models', view: 'models', desc: '模型库（服务未连接）' },
  { name: '05b-models-connected', view: 'models', desc: '模型库（Ollama 已连接 + 已拉取模型）', connected: true },
  { name: '05c-models-local', view: 'models', desc: '模型库 · 本地文件 Tab（格式筛选 + 汇总）', connected: true, modelTab: '本地文件' },
  { name: '05d-models-local-open', view: 'models', desc: '模型库 · 本地文件详情展开', connected: true, modelTab: '本地文件', modelRowOpen: true },
  { name: '05e-models-discover', view: 'models', desc: '模型库 · 发现 Tab（多列卡片 + 用途/规模筛选）', connected: true, modelTab: '发现', onlineSearch: 'Qwen' },
  { name: '05f-models-resolve', view: 'models', desc: '模型库 · 解析下载 Tab（输入 + 下载队列）', connected: true, modelTab: '解析下载' },
  { name: '06-runtimes', view: 'runtimes', desc: '运行时中心 · 引擎列表 + 架构支持' },
  { name: '06c-runtimes-split', view: 'runtimes', desc: '运行时 · 版本管理展开态', runtimeExpand: true },
  { name: '06i-runtimes-versions-all', view: 'runtimes', desc: '运行时 · 展开全部版本', runtimeExpand: true, runtimeShowAll: true },
  { name: '06j-runtimes-service', view: 'runtimes', desc: '运行时 · 服务连接 Tab', runtimeTab: '服务连接' },
  { name: '06b-tasks-empty', view: 'tasks', desc: 'Agent 任务 · 空状态 + 工作目录胶囊', tasksWorkspace: '/Users/developer/Desktop/flower-shop' },
  { name: '06e-tasks-list', view: 'tasks', desc: 'Agent 任务 · 列表态 + 审批角标', tasks: true, tasksWorkspace: '/Users/developer/Desktop/flower-shop' },
  { name: '06f-tasks-prefill', view: 'tasks', desc: 'Agent 任务 · 点选示例后预填目标', tasksWorkspace: '/Users/developer/Desktop/flower-shop', taskPrefill: true },
  { name: '06g-tasks-workspace-menu', view: 'tasks', desc: 'Agent 任务 · 工作目录切换菜单', tasksWorkspace: '/Users/developer/Desktop/flower-shop', workspaceMenu: true },
  { name: '06h-tasks-detail', view: 'tasks', desc: 'Agent 任务 · 列表项详情衔接', tasks: true, tasksWorkspace: '/Users/developer/Desktop/flower-shop', taskDetail: true },
  { name: '06d-mirrors', view: 'mirrors', desc: '网络与换源 · 重设计前' },
  { name: '07-settings', view: 'settings', desc: '偏好设置' },
  { name: '08-diagnostics', view: 'diagnostics', desc: '诊断中心' },
  { name: '09-chat-light', view: null, desc: '对话（浅色主题）', light: true, chat: true },
  { name: '10-chat-dark', view: null, desc: '对话（深色主题）', dark: true, chat: true },
  { name: '11-models-dark', view: 'models', desc: '模型库（深色）', dark: true, connected: true },
  { name: '12-chat-add-menu', view: null, desc: '输入框「+」菜单（添加文件/引用/模式/专家/技能）', chat: true, addMenu: true },
  { name: '13-chat-library-menu', view: null, desc: '「+」→ 添加文件 → 资料库（跨会话复用）', chat: true, libraryMenu: true },
  { name: '14-chat-context-meter', view: null, desc: '上下文占用胶囊（工具栏右侧圆环）', chat: true, meter: true },
  { name: '15-chat-session-menu', view: null, desc: '会话右键菜单（替代行内图标）', sessionMenu: true },
  { name: '16-chat-attachments', view: null, desc: '输入框内的附件卡片（缩略图 + 文件名 + 类型体积）', chat: true, attachments: true },
  { name: '17-chat-attachment-preview', view: null, desc: '点开附件卡片的应用内预览面板', chat: true, attachments: true, preview: true },
  { name: '18-models-download-redownload', view: 'models', desc: '下载任务「重新下载」在原行重跑（不新增行）', connected: true, download: true },
  { name: '19-chat-queue', view: null, desc: '对话排队面板（生成中排队 + 插队 / 编辑 / 删除）', chat: true, streaming: true, queue: true },
]

const MESSAGES = [
  { id: 'm1', sessionId: 's1', role: 'user', content: '帮我对比一下 4B 和 8B 模型在 16G 内存机器上的取舍', createdAt: 1764000000000 },
  { id: 'm2', sessionId: 's1', role: 'assistant', content: '先明确显存和速度的权衡。\n\n## 核心差异\n\n| 维度 | 4B | 8B |\n| --- | --- | --- |\n| 内存占用 | 约 2.5GB | 约 5GB |\n| 生成速度 | 更快 | 较慢 |\n\n如果你主要做对话和轻量代码，**4B 足够**。\n\n```rust\nlet ctx = 32768;\n```', thinking: '用户是 16G 内存，需要考虑内存预算。4B 量化后约 2.5GB，8B 约 5GB。\n同时要考虑上下文窗口占用的额外内存。', thinkingDurationMs: 2400, createdAt: 1764000010000, modelId: 'qwen3.5:4b-mlx', tokensPerSec: 42.3 },
  { id: 'm3', sessionId: 's1', role: 'user', content: '那 8B 什么时候值得？', createdAt: 1764000060000 },
  { id: 'm4', sessionId: 's1', role: 'assistant', content: '当你需要更强的**推理深度**或处理复杂代码重构时，8B 的质量优势才明显。日常问答 4B 的性价比更高。', createdAt: 1764000070000, modelId: 'qwen3.5:4b-mlx', tokensPerSec: 51.8 },
]

const browser = await chromium.launch({
  executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
})
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 })
const errors = []
const report = []

for (const scene of SCENES) {
  if (only && !only.some((o) => scene.name.includes(o))) continue
  const pg = await ctx.newPage()
  pg.on('pageerror', (e) => errors.push(`${scene.name}: ${e}`))
  pg.on('console', (m) => { if (m.type() === 'error') errors.push(`${scene.name}: ${m.text()}`) })

  const engine = scene.loading ? ENGINE_LOADING : ENGINE
  await pg.addInitScript(buildMock(engine, { messages: scene.chat ? MESSAGES : [], connected: !!scene.connected, workspacePath: scene.workspacePath, tasks: scene.tasks ? TASKS : [], tasksWorkspace: scene.tasksWorkspace }))
  // 主题必须显式指定：headless Chrome 的 prefers-color-scheme 是 light，
  // 应用默认「跟随系统」会解析成浅色 —— 曾导致所有场景都是浅色、深色主题从未被验证。
  const theme = scene.light ? 'light' : 'dark'
  await pg.addInitScript((t) => { try { localStorage.setItem('foru-theme', t) } catch {} }, theme)
  await pg.goto(APP_URL, { waitUntil: 'networkidle' })
  await sleep(700)

  if (scene.view) {
    // 重构后：六个一级页面全部在侧栏底部 Dock，一键直达（不再从设置里钻取）。
    const nav = {
      models: '模型库',
      settings: '偏好设置',
      tasks: 'Agent 任务',
      runtimes: '运行时中心',
      mirrors: '网络与换源',
      diagnostics: '诊断中心',
    }
    const clicked = await pg.evaluate(({ v, nav }) => {
      const items = [...document.querySelectorAll('.rail-dock__btn')]
      const label = nav[v] ?? v
      const target = items.find((b) => (b.getAttribute('aria-label') ?? '').includes(label))
      if (!target) return '未找到'
      target.click()
      return 'clicked'
    }, { v: scene.view, nav })
    if (clicked !== 'clicked') console.log(`  ⚠ ${scene.name} 未能切换到 ${scene.view}（${clicked}）`)
    await sleep(1000)
  }
  if (scene.taskPrefill || scene.workspaceMenu || scene.taskDetail) {
    const selector = scene.taskPrefill ? '.tasks-empty__example'
      : scene.workspaceMenu ? '.tasks-ws__switch' : '.task-card'
    const clicked = await pg.evaluate((sel) => {
      const btn = document.querySelector(sel)
      if (!btn) return '未找到'
      btn.click()
      return 'clicked'
    }, selector)
    if (clicked !== 'clicked') console.log(`  ⚠ ${scene.name} 未找到交互入口 ${selector}（${clicked}）`)
    await sleep(600)
  }
  if (scene.inspector) {
    await pg.evaluate(() => {
      const btn = [...document.querySelectorAll('button')].find((b) =>
        /检查器|inspector/i.test(b.getAttribute('aria-label') || b.title || ''))
      if (btn) btn.click()
    })
    await sleep(600)
    if (scene.rpTab) {
      const clicked = await pg.evaluate((label) => {
        const tab = [...document.querySelectorAll('.rp-tab')].find((b) => b.textContent?.trim() === label)
        if (!tab) return '未找到'
        tab.click()
        return 'clicked'
      }, scene.rpTab)
      if (clicked !== 'clicked') console.log(`  ⚠ ${scene.name} 未能切到检查器 Tab「${scene.rpTab}」（${clicked}）`)
      await sleep(500)
    }
    if (scene.wsBack) {
      const clicked = await pg.evaluate(() => {
        const btn = document.querySelector('.rp-ws-back')
        if (!btn) return '未找到'
        btn.click()
        return 'clicked'
      })
      if (clicked !== 'clicked') console.log(`  ⚠ ${scene.name} 未找到工作区返回按钮（${clicked}）`)
      await sleep(500)
    }
  }
  if (scene.modelTab) {
    const clicked = await pg.evaluate((label) => {
      const tab = [...document.querySelectorAll('.seg-tabs__item')].find((b) => b.textContent?.trim().includes(label))
      if (!tab) return '未找到'
      tab.click()
      return 'clicked'
    }, scene.modelTab)
    if (clicked !== 'clicked') console.log(`  ⚠ ${scene.name} 未能切到模型 Tab「${scene.modelTab}」（${clicked}）`)
    await sleep(700)
    if (scene.modelRowOpen) {
      await pg.evaluate(() => {
        const btn = document.querySelector('.model-card__more')
        if (btn) btn.click()
      })
      await sleep(400)
    }
    if (scene.onlineSearch) {
      // 通过顶部统一搜索框输入并回车，触发真实 searchOnline store 动作。
      await pg.evaluate((keyword) => {
        const input = document.querySelector('.models-toolbar .search-field input')
        if (!input) return
        const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set
        setter?.call(input, keyword)
        input.dispatchEvent(new Event('input', { bubbles: true }))
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
      }, scene.onlineSearch)
      await sleep(900)
    }
  }
  if (scene.runtimeExpand) {
    const clicked = await pg.evaluate(() => {
      const btn = document.querySelector('.rt-engine__toggle')
      if (!btn) return '未找到'
      btn.click()
      return 'clicked'
    })
    if (clicked !== 'clicked') console.log(`  ⚠ ${scene.name} 未能展开引擎版本面板（${clicked}）`)
    await sleep(800)
    if (scene.runtimeShowAll) {
      await pg.evaluate(() => {
        const btn = document.querySelector('.rt-vlist__more')
        if (btn) btn.click()
      })
      await sleep(400)
    }
  }
  if (scene.runtimeTab) {
    await pg.evaluate((label) => {
      const tab = [...document.querySelectorAll('.seg-tabs__item')].find((b) => b.textContent?.includes(label))
      if (tab) tab.click()
    }, scene.runtimeTab)
    await sleep(500)
  }
  if (scene.collapseRail) {
    await pg.evaluate(() => {
      const btn = [...document.querySelectorAll('button')].find((b) =>
        /收起侧栏/.test(b.getAttribute('aria-label') || ''))
      if (btn) btn.click()
    })
    await sleep(500)
  }
  if (scene.editTitle) {
    await pg.evaluate(() => {
      const btn = [...document.querySelectorAll('button')].find((b) =>
        /重命名对话/.test(b.getAttribute('aria-label') || ''))
      if (btn) btn.click()
    })
    await sleep(300)
  }
  if (scene.selectMode) {
    await pg.evaluate(() => {
      const btn = [...document.querySelectorAll('button')].find((b) =>
        /多选会话/.test(b.getAttribute('aria-label') || ''))
      if (btn) btn.click()
    })
    await sleep(350)
  }
  if (scene.streaming) {
    // 真实走一遍发送：输入 → 回车 → 推几帧 delta，让界面进入「生成中」状态。
    const box = pg.locator('.composer textarea').first()
    await box.click()
    await box.fill('再给我一个 8B 值得用的具体场景')
    await box.press('Enter')
    await sleep(500)
    await pg.evaluate(() => {
      window.__emitChatEvent('thinking', { text: '用户想要具体场景，需要给出可验证的例子。' })
      window.__emitChatEvent('delta', { text: '当你需要处理**跨文件重构**或长链条推理时，8B 的优势会体现出来。' })
    })
    await sleep(600)
  }
  if (scene.addMenu || scene.libraryMenu) {
    await pg.evaluate(() => {
      const btn = document.querySelector('.composer__add')
      if (btn) btn.click()
    })
    await sleep(400)
  }
  if (scene.libraryMenu) {
    await pg.evaluate(() => {
      const target = [...document.querySelectorAll('.popover__item')]
        .find((b) => b.textContent?.includes('添加文件'))
      if (target) target.click()
    })
    await sleep(350)
    await pg.evaluate(() => {
      const target = [...document.querySelectorAll('.popover__item')]
        .find((b) => b.textContent?.includes('资料库'))
      if (target) target.click()
    })
    await sleep(600)
  }
  if (scene.meter) {
    // 真发一轮并回 token 用量：上下文占用胶囊只在有 promptTokens 时出现，
    // 不走一遍发送就永远看不到它。
    const box = pg.locator('.composer textarea').first()
    await box.click()
    await box.fill('算一下这轮上下文占了多少')
    await box.press('Enter')
    await sleep(400)
    await pg.evaluate(() => {
      window.__emitChatEvent('delta', { text: '当前轮约 9.2k tokens，占 32k 窗口的 29%。' })
      window.__emitChatEvent('done', {
        message: { id: 'm-meter', role: 'assistant', content: '当前轮约 9.2k tokens，占 32k 窗口的 29%。', createdAt: 1764100000000 },
        promptTokens: 9216,
        completionTokens: 128,
      })
    })
    await sleep(700)
  }
  if (scene.sessionMenu) {
    // 右击会话行：动作都在菜单里，行内不再挂四个图标。
    const at = await pg.evaluate(() => {
      const el = document.querySelectorAll('.rail-item')[1]
      if (!el) return null
      const r = el.getBoundingClientRect()
      return { x: Math.round(r.x + 120), y: Math.round(r.y + r.height / 2) }
    })
    if (at) {
      await pg.mouse.click(at.x, at.y, { button: 'right' })
      await sleep(500)
    }
  }
  if (scene.attachments) {
    // 直接驱动真实 store：把会话附件全部勾选为「待发送」，再塞一张待发送图片。
    // 注意：必须用「应用自己加载过的那个模块 URL」（带 HMR 时间戳），
    // 否则 import 的是另一个模块实例，改动不会反映到界面上。
    await pg.evaluate(async (thumb) => {
      const url = performance.getEntriesByType('resource').map((e) => e.name).find((n) => n.includes('/stores/chat'))
      const mod = await import(url)
      const chat = mod.useChatStore
      chat.getState().stageAllAttachments()
      chat.getState().addPendingImage('Snipaste_20261208.png', thumb)
    }, 'data:image/svg+xml;utf8,' + encodeURIComponent(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 100">'
      + '<rect width="160" height="100" fill="#ffb36b"/>'
      + '<circle cx="80" cy="50" r="28" fill="rgba(255,255,255,.7)"/></svg>',
    ))
    await sleep(800)
  }
  if (scene.queue) {
    // 生成中按 Enter 发送的消息会进队列：这里直接驱动 store 入队两条，
    // 再展开面板，检查排队项与「插队 / 编辑 / 删除」是否都在。
    await pg.evaluate(async () => {
      const url = performance.getEntriesByType('resource').map((e) => e.name).find((n) => n.includes('/stores/chat'))
      const mod = await import(url)
      await mod.useChatStore.getState().enqueueSend('再帮我把这个方案整理成一页 PPT 大纲')
      await mod.useChatStore.getState().enqueueSend('顺便对比一下 4B 与 8B 的显存占用')
    })
    await sleep(500)
    await pg.evaluate(() => {
      const btn = document.querySelector('.cqueue__toggle')
      if (btn) btn.click()
    })
    await sleep(500)
    const rows = await pg.evaluate(() => document.querySelectorAll('.cqueue__item').length)
    if (rows !== 2) errors.push(`${scene.name}: 队列面板应显示 2 条，实际 ${rows} 条`)
    // 等提示气泡消失，否则会盖住排队项右侧的操作按钮。
    await sleep(4200)
  }
  if (scene.preview) {
    // 点开第一张卡片（markdown）→ 应用内预览面板
    await pg.evaluate(() => {
      const card = document.querySelector('.ctx-card__main')
      if (card) card.click()
    })
    await sleep(700)
  }
  if (scene.download) {
    // 切到「发现 / 下载」标签页（下载任务列表在这里）
    await pg.evaluate(() => {
      const tab = [...document.querySelectorAll('.seg-tabs__item')].find((t) => t.textContent?.includes('下载'))
      if (tab) tab.click()
    })
    await sleep(500)
    // 走一次真实下载：mock 后端发事件 → 列表出现「已下载」终态行。
    await pg.evaluate(async () => {
      const url = performance.getEntriesByType('resource').map((e) => e.name).find((n) => n.includes('/stores/models'))
      const mod = await import(url)
      await mod.useModelsStore.getState().startDownload({
        url: 'https://example.com/qwen3-8b-q4.gguf',
        fileName: 'qwen3-8b-q4.gguf',
        downloadOnly: true,
      })
    })
    await sleep(1000)
    await pg.screenshot({ path: join(outDir, `${scene.name}-a-done.png`) })
    const before = await pg.evaluate(() => document.querySelectorAll('.download-row').length)
    // 点「重新下载」：后端会给出新的 taskId，前端必须在原来那一行里重跑。
    await pg.evaluate(() => {
      const btn = [...document.querySelectorAll('button')].find((b) => b.textContent?.includes('重新下载'))
      if (btn) btn.click()
    })
    await sleep(1000)
    const after = await pg.evaluate(() => document.querySelectorAll('.download-row').length)
    const status = await pg.evaluate(() => {
      const rows = [...document.querySelectorAll('.download-row')]
      return rows.map((r) => r.textContent?.replace(/\s+/g, ' ').trim().slice(0, 60))
    })
    console.log(`  ↻ 重新下载前 ${before} 行 / 后 ${after} 行 → ${JSON.stringify(status)}`)
    if (after !== before) errors.push(`${scene.name}: 重新下载新增了行（${before} → ${after}）`)
  }
  if (scene.light || scene.dark) {
    // 兜底：即使应用启动时没读到偏好，也强制落到目标主题。
    await pg.evaluate((t) => document.documentElement.setAttribute('data-theme', t), theme)
    await sleep(400)
  }

  const path = join(outDir, `${scene.name}.png`)
  await pg.screenshot({ path })

  // 采集客观指标：内容占视口比例、最大空白区、文本密度
  const metrics = await pg.evaluate(() => {
    const vw = innerWidth, vh = innerHeight
    const leaves = [...document.querySelectorAll('body *')].filter((el) => {
      if (!el.offsetParent && el.tagName !== 'BODY') return false
      const r = el.getBoundingClientRect()
      if (r.width < 2 || r.height < 2) return false
      const cs = getComputedStyle(el)
      if (cs.visibility === 'hidden' || cs.opacity === '0') return false
      const hasText = [...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim())
      const hasBg = cs.backgroundColor !== 'rgba(0, 0, 0, 0)' || cs.backgroundImage !== 'none'
      const hasBorder = parseFloat(cs.borderTopWidth) > 0 || parseFloat(cs.borderBottomWidth) > 0
      return hasText || hasBg || hasBorder
    })
    let covered = 0
    for (const el of leaves) {
      const r = el.getBoundingClientRect()
      const x0 = Math.max(0, r.x), y0 = Math.max(0, r.y)
      const x1 = Math.min(vw, r.right), y1 = Math.min(vh, r.bottom)
      if (x1 > x0 && y1 > y0) covered += (x1 - x0) * (y1 - y0)
    }
    const visibleText = document.body.innerText.trim()
    return {
      coverage: Math.min(100, (covered / (vw * vh)) * 100).toFixed(1),
      textChars: visibleText.length,
      leafCount: leaves.length,
      scrollH: document.documentElement.scrollHeight,
    }
  })
  report.push({ scene: scene.name, desc: scene.desc, ...metrics })
  await pg.close()
  console.log(`✓ ${scene.name}  覆盖 ${metrics.coverage}%  文本 ${metrics.textChars} 字  元素 ${metrics.leafCount}`)
}

writeFileSync(join(outDir, 'metrics.json'), JSON.stringify({ tag, errors, report }, null, 2))
if (errors.length) {
  console.log(`\n⚠ 页面报错 ${errors.length} 条：`)
  for (const e of [...new Set(errors)].slice(0, 12)) console.log('  ' + e)
} else {
  console.log('\n✓ 全部页面无报错')
}
await browser.close()
