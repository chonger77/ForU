/**
 * CSS 纪律综合断言（版本修饰类 + 设计系统 Scale 收敛）。
 *
 * 历史背景：fu-shell--v10..v54 是过去 50 多轮视觉迭代逐层叠加的版本类，
 * App.tsx 同时挂了 22 个，workspace.css 里 1385 条规则挂在这些版本类下。
 * 2026-12-08 已完成收敛；2026-12-25 进一步合并 refine.css、收敛核心原语到
 * app.css、机械迁移间距/字号/圆角/断点/动效到 tokens.css。
 *
 * 现在硬断言以下不变量，防止多层样式再次漂移：
 *   1. 源码不出现任何 `--vN` 版本修饰类；
 *   2. 核心原语（.btn/.chip/.dialog/.popover/.toast/.switch/.input/.tabs/.badge/.progress）
 *      只在 app.css 定义一次；
 *   3. font-size / border-radius / 断点只允许 Scale 上的值；
 *   4. 不出现旧动效令牌 `--motion-*` 与 `v10-fly-*` 命名残留；
 *   5. 选择器列表完整：无悬空逗号、列表内空行、常规类与伪元素异常拼接
 *      （防止批量清理死类时误删跨行逗号列表中的整行规则）。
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

// ---- 设计系统 Scale 断言 ----
const scaleViolations = []
const cssEntries = cssFiles.map((f) => ({ file: f, source: readFileSync(join(stylesDir, f), 'utf8') }))
const nonTokenCss = cssEntries.filter((e) => e.file !== 'tokens.css')
const combined = nonTokenCss.map((e) => e.source).join('\n')

const corePrimitives = [
  '.btn', '.btn--primary', '.btn--outline', '.btn--danger', '.btn--subtle', '.btn--ghost',
  '.btn--sm', '.btn--md', '.btn--icon', '.btn--active', '.chip', '.chip--on',
  '.dialog', '.popover', '.toast', '.switch', '.switch__thumb', '.input',
  '.tabs', '.tab--active', '.badge', '.progress',
]
for (const sel of corePrimitives) {
  const owners = []
  for (const { file, source } of nonTokenCss) {
    if (source.split('\n').some((l) => l.trim().startsWith(`${sel} {`) || l.trim().startsWith(`${sel},`))) {
      owners.push(file)
    }
  }
  if (owners.length > 1 || (owners.length === 1 && owners[0] !== 'app.css')) {
    scaleViolations.push(`核心原语 ${sel} 应只在 app.css 定义一次，实际在 ${owners.join(', ')}`)
  }
}

const allowedBreakpoints = new Set([640, 900, 1179, 1180, 1279])
const allowedRadiusPx = new Set([0, 2, 3, 4])
for (const { file, source } of nonTokenCss) {
  const lines = source.split('\n')
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    const at = `${file}:${i + 1}`
    for (const m of line.matchAll(/font-size:\s*(\d+(?:\.\d+)?)px/g)) {
      scaleViolations.push(`${at} 裸字号 ${m[1]}px，应改用 var(--text-*)`)
    }
    for (const m of line.matchAll(/border-radius\s*:\s*([^;}]+)/g)) {
      for (const px of m[1].matchAll(/(\d+(?:\.\d+)?)px/g)) {
        if (!allowedRadiusPx.has(Number(px[1]))) {
          scaleViolations.push(`${at} 偏离圆角 Scale 的 ${px[1]}px，应改用 var(--radius-*)`)
        }
      }
    }
    for (const m of line.matchAll(/@media[^{]*?(?:max-width|min-width):\s*(\d+)px/g)) {
      if (!allowedBreakpoints.has(Number(m[1]))) {
        scaleViolations.push(`${at} 断点 ${m[1]}px 不在 640/900/1180/1280 Scale 内`)
      }
    }
    if (/--motion-/.test(line)) scaleViolations.push(`${at} 旧动效令牌 --motion-*，应改用 --duration-*/--ease-*`)
    if (/v10-fly-/.test(line)) scaleViolations.push(`${at} 旧 keyframes 命名 v10-fly-*`)
  }
}

// 花括号平衡：防止批量清理死规则时误删 @media 闭合括号。
for (const { file, source } of cssEntries) {
  let depth = 0
  let line = 1
  for (const ch of source) {
    if (ch === '\n') line++
    else if (ch === '{') depth++
    else if (ch === '}') {
      depth--
      if (depth < 0) {
        scaleViolations.push(`${file}:${line} 出现多余的 }`)
        break
      }
    }
  }
  if (depth !== 0) scaleViolations.push(`${file} 花括号未闭合（剩余 ${depth} 层）`)
}

// 选择器列表完整性：批量清理死类时若误删跨行逗号列表的末行（含声明），
// 会留下悬空逗号并把前后两条不相关规则拼在一起，CSS 语法仍合法但视觉崩溃。
const PSEUDO = /::(before|after|placeholder|selection)\b/
for (const { file, source } of cssEntries) {
  const stripped = source.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
  let i = 0
  let selStart = 0
  while (i < stripped.length) {
    const ch = stripped[i]
    if (ch === '{' || ch === ';') {
      const head = stripped.slice(selStart, i).trim()
      if (ch === '{' && head && head.startsWith('@')) {
        // 整块跳过 @keyframes / @media 容器，避免其内部选择器污染下一条规则
        let atDepth = 1
        let k = i + 1
        for (; k < stripped.length && atDepth > 0; k++) {
          if (stripped[k] === '{') atDepth++
          else if (stripped[k] === '}') atDepth--
        }
        i = k
        selStart = i
        continue
      }
      if (ch === '{' && head && !head.startsWith('@')) {
        let depth = 1
        let j = i + 1
        for (; j < stripped.length && depth > 0; j++) {
          if (stripped[j] === '{') depth++
          else if (stripped[j] === '}') depth--
        }
        const body = stripped.slice(i + 1, j - 1).trim()
        const line = stripped.slice(0, selStart).split('\n').length
        const at = `${file}:${line}`
        if (body && !body.includes('{')) {
          const sel = head.replace(/^(?:\/\*[\s\S]*?\*\/\s*)+/, '')
          if (/,\s*$/.test(sel)) scaleViolations.push(`${at} 选择器列表末尾悬空逗号：${sel.replace(/\s+/g, ' ').slice(0, 90)}`)
          if (/\n\s*\n/.test(sel) && !sel.includes(':where(')) {
            scaleViolations.push(`${at} 选择器列表中间出现空行，疑似规则被误拼：${sel.replace(/\s+/g, ' ').slice(0, 90)}`)
          }
          const parts = sel.split(',').map((s) => s.trim())
          if (
            parts.some((p) => PSEUDO.test(p)) &&
            parts.some((p) => !PSEUDO.test(p)) &&
            !parts.some((p) => /(^|\s)\*(\s|$)|\[data-fx/.test(p))
          ) {
            scaleViolations.push(`${at} 伪元素与常规选择器异常合并：${sel.replace(/\s+/g, ' ').slice(0, 90)}`)
          }
        }
        i = j
        selStart = i
        continue
      }
      if (ch === ';') selStart = i + 1
    }
    i++
  }
}

if (scaleViolations.length > 0) {
  console.error(`[css-versions] 发现 ${scaleViolations.length} 处设计系统 Scale 违规：`)
  for (const v of scaleViolations.slice(0, 40)) console.error(`  ${v}`)
  if (scaleViolations.length > 40) console.error(`  ... 其余 ${scaleViolations.length - 40} 条省略`)
  process.exit(1)
}

console.log(`[css-versions] OK: 已扫描 ${tsFiles.length} 个文件，无版本修饰类、无原语重复、Scale 收敛达标。`)
