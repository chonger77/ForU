/**
 * CSS 版本修饰类治理断言（样式收敛后改为零容忍）。
 *
 * 历史背景：fu-shell--v10..v54 是过去 50 多轮视觉迭代逐层叠加的版本类，
 * App.tsx 同时挂了 22 个，workspace.css 里 1385 条规则挂在这些版本类下。
 * 同一套界面有 22 层样式同时生效、互相覆盖 —— 这是「改任何细节都莫名出 bug」
 * 与「界面局部都调过、整体却不协调」的根因。
 *
 * 2026-12-08 已完成收敛：所有 `.fu-shell--vN` / `.sidebar--vN` / `.appbar--vN`
 * 前缀统一替换为 `.fu-shell` / `.sidebar` / `.appbar`。因为所有版本类都挂在
 * 同一个根元素上、特异性相同、层叠由源码顺序决定，替换前后计算样式完全一致
 * （已用 14 个关键选择器的 getComputedStyle + 布局盒比对验证，0 差异）。
 *
 * 从此本脚本改为硬断言：源码里不允许再出现任何 `--vN` 版本修饰类。
 *
 * 用法：node scripts/check-css-versions.mjs
 */
import { readFileSync, readdirSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = dirname(dirname(fileURLToPath(import.meta.url)))
const stylesDir = join(root, 'src/styles')
const cssFiles = readdirSync(stylesDir).filter((f) => f.endsWith('.css'))
const cssSource = cssFiles.map((f) => readFileSync(join(stylesDir, f), 'utf8')).join('\n')

// 扫描范围：CSS + 全部 TS/TSX（版本类只可能出现在 className 里）
const tsFiles = []
const walk = (dir) => {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name.startsWith('.')) continue
    const p = join(dir, entry.name)
    if (entry.isDirectory()) walk(p)
    else if (/\.(tsx?|css)$/.test(entry.name)) tsFiles.push(p)
  }
}
walk(join(root, 'src'))

const VERSION_CLASS = /[a-z][a-z0-9-]*--v\d+/gi
const hits = []
for (const file of tsFiles) {
  const text = readFileSync(file, 'utf8')
  for (const m of text.matchAll(VERSION_CLASS)) {
    const line = text.slice(0, m.index).split('\n').length
    hits.push({ file: file.replace(root + '/', ''), line, cls: m[0] })
  }
}

if (hits.length > 0) {
  const byClass = new Map()
  for (const h of hits) byClass.set(h.cls, (byClass.get(h.cls) || 0) + 1)
  console.error('[css-versions] 发现版本修饰类，样式层禁止再叠加版本：')
  for (const [cls, n] of [...byClass.entries()].sort((a, b) => b[1] - a[1])) {
    console.error(`  ${cls}  × ${n}`)
  }
  console.error('\n出现位置（最多列 10 条）：')
  for (const h of hits.slice(0, 10)) console.error(`  ${h.file}:${h.line}  ${h.cls}`)
  console.error(
    '\n正确做法：直接在语义类（.fu-shell / .sidebar / .right-panel …）上改样式，\n' +
    '或新增语义明确的修饰类（如 .fu-shell--inspector-open）。不要再造 --vN。',
  )
  process.exit(1)
}

console.log(`[css-versions] OK: 已扫描 ${tsFiles.length} 个文件，无版本修饰类残留。`)
