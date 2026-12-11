/**
 * 检查器「本会话独立系统提示词」交互回归测试。
 *
 * 复现并守护的问题（用户报告「有 bug」）：
 *   1. 关闭「跟随全局」后，行为模式下拉仍显示「跟随全局」，两个开关互相矛盾；
 *   2. 角色选择器嵌在 <label> 里，点击遮罩关闭菜单会被 label 转发点击、
 *      重新激活触发按钮 → 菜单关不掉；
 *   3. 系统提示词被采样参数「自定义参数」模式绑架，原生模式下无法设置。
 *
 * 运行：npx vite --port 5301 --host 127.0.0.1 &
 *       node scripts/inspector-role-check.mjs
 */
import { chromium } from '@playwright/test'
import { setTimeout as sleep } from 'node:timers/promises'
import { buildMock, ENGINE, SESSIONS } from './lib/mock-ipc.mjs'

const PORT = Number(process.env.FORU_UI_PORT || 5301)
const APP_URL = `http://127.0.0.1:${PORT}/`

const browser = await chromium.launch({
  executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
})
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } })
const pg = await ctx.newPage()
const pageErrors = []
pg.on('pageerror', (e) => pageErrors.push(String(e)))

await pg.addInitScript(buildMock(ENGINE, { messages: [] }))
await pg.goto(APP_URL, { waitUntil: 'networkidle' })
await sleep(800)

// 打开检查器
await pg.evaluate(() => {
  const btn = [...document.querySelectorAll('button')].find((b) =>
    /检查器|inspector/i.test(b.getAttribute('aria-label') || b.title || ''))
  if (btn) btn.click()
})
await sleep(600)

const results = []
const check = (name, pass, detail) => {
  results.push({ name, pass, detail })
  console.log(`${pass ? '✓' : '✗'} ${name}${detail ? ` — ${detail}` : ''}`)
}

/* ---------- 1. 切到「本会话独立」后，行为模式选择器的取值 ---------- */
const toggle = pg.locator('.panel-section--config .mini-toggle')
await toggle.click()
await sleep(400)

const afterToggle = await pg.evaluate(() => {
  const sel = document.querySelector('.session-behavior-field select')
  const toggleText = document.querySelector('.panel-section--config .mini-toggle')?.textContent?.trim()
  return { toggleText, behaviorValue: sel?.value, behaviorDisabled: sel?.disabled, selectedLabel: sel?.selectedOptions?.[0]?.textContent }
})
check(
  '关闭「跟随全局」后行为模式不再自相矛盾地显示「跟随全局」',
  !(afterToggle.toggleText === '本会话独立' && afterToggle.selectedLabel === '跟随全局'),
  `toggle=${afterToggle.toggleText} / select=${afterToggle.selectedLabel} (value=${afterToggle.behaviorValue})`,
)

/* ---------- 2. 系统提示词在「非自定义参数」下是否可设置 ---------- */
const promptVisibleNative = await pg.evaluate(() => {
  const label = [...document.querySelectorAll('.panel-field__label')].find((n) => n.textContent?.includes('系统提示词'))
  return !!label && label.offsetParent !== null
})
check(
  '本会话独立时系统提示词可设置（不被「自定义参数」模式绑架）',
  promptVisibleNative,
  promptVisibleNative ? '已显示' : '未显示，必须先切到自定义参数',
)

/* ---------- 3. 角色选择器：点遮罩能否关闭菜单 ---------- */
// 先让系统提示词区块可见（若被模式挡住则切到自定义参数）
if (!promptVisibleNative) {
  await pg.selectOption('.session-behavior-field select', 'custom')
  await sleep(400)
}
const trigger = pg.locator('.role-selector__trigger').first()
const triggerVisible = await trigger.isVisible().catch(() => false)
if (!triggerVisible) {
  check('角色选择器可打开', false, '触发按钮不可见')
} else {
  await trigger.click()
  await sleep(300)
  const opened = await pg.evaluate(() => !!document.querySelector('.role-selector__menu'))
  check('角色选择器可打开', opened)

  // 点击遮罩（菜单外区域）应关闭菜单
  const scrim = pg.locator('.role-selector__scrim').first()
  if (await scrim.count()) {
    await scrim.click({ position: { x: 5, y: 5 }, force: true })
    await sleep(350)
    const stillOpen = await pg.evaluate(() => !!document.querySelector('.role-selector__menu'))
    check('点击遮罩能关闭角色菜单', !stillOpen, stillOpen ? '菜单仍然打开（被 label 转发点击重新激活）' : '已关闭')
  }

  // 选中一个角色后应写入会话配置
  if (await pg.evaluate(() => !!document.querySelector('.role-selector__menu'))) {
    await pg.evaluate(() => document.querySelector('.role-selector__scrim')?.remove())
  }
  const menuOpen = await pg.evaluate(() => !!document.querySelector('.role-selector__menu'))
  if (!menuOpen) { await trigger.click(); await sleep(300) }
  const firstItem = pg.locator('.role-selector__item').first()
  if (await firstItem.count()) {
    const label = await firstItem.locator('.role-selector__item-label').textContent()
    await firstItem.click()
    await sleep(500)
    const state = await pg.evaluate(() => {
      const ta = document.querySelector('.panel-field textarea')
      const trig = document.querySelector('.role-selector__label')
      return { textarea: ta?.value ?? null, triggerLabel: trig?.textContent?.trim() ?? null }
    })
    check(
      '选中角色后写入会话系统提示词并回显',
      !!state.textarea && state.textarea.length > 0 && state.triggerLabel === label,
      `trigger=${state.triggerLabel} / textarea长度=${state.textarea?.length ?? 0}`,
    )
  }
}

/* ---------- 4. 页面无异常 ---------- */
check('全程无页面报错', pageErrors.length === 0, pageErrors.slice(0, 3).join(' | '))

// 留一张截图，便于人工确认「本会话独立」下的检查器排版
await pg.screenshot({ path: 'test-reports/visual/inspector-session-independent.png' })

await browser.close()

const failed = results.filter((r) => !r.pass)
console.log(`\n${results.length - failed.length}/${results.length} 通过`)
if (failed.length) {
  console.log('失败项：')
  for (const f of failed) console.log(`  - ${f.name}${f.detail ? `：${f.detail}` : ''}`)
  process.exitCode = 1
}
