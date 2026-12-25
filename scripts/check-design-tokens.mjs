/**
 * 设计令牌纪律检查（阶段 0）。
 *
 * 背景：tokens.css 是唯一定义设计令牌的地方，组件样式禁止硬编码颜色。
 * 历史上 syntax 高亮色曾以「双份硬编码 + :root[data-theme='light'] 选择器覆盖」的
 * 方式存在，导致深浅主题配色漂移。本脚本持续扫描 CSS 中的硬编码颜色，
 * 防止回退。
 *
 * 判定规则：
 *   - `var(--xxx, #fff)` 中的 #fff 是防御性 fallback，合法，不计入违规。
 *   - 独立出现的 hex / rgb()/rgba() 硬编码（如 `color: #c792ea`）记为违规。
 *   - tokens.css 自身是唯一定义处，跳过。
 *
 * 用法：node scripts/check-design-tokens.mjs
 */
import { readFileSync, readdirSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = dirname(dirname(fileURLToPath(import.meta.url)))
const stylesDir = join(root, 'src/styles')
const cssFiles = readdirSync(stylesDir).filter((f) => f.endsWith('.css') && f !== 'tokens.css')

const violations = []

// 功能性豁免：这些色值不是「界面配色」，而是预览示意、CSS mask、细阴影等，
// 强行 token 化会失去语义（如预览浅色主题不该与真实浅色主题耦合）。
const functionalAllowlist = [
  // 主题预览示意色（--preview-* / --pv-*）
  /--preview-/,
  /--pv-/,
  // CSS mask 里的纯黑/纯白
  /mask-image:.*#000\b/,
  // 精细阴影（1px 分隔线），语义上是 shadow 而非颜色
  /box-shadow: 0 1px 0 rgba\(0, 0, 0, 0\.2\)/,
]

for (const file of cssFiles) {
  const source = readFileSync(join(stylesDir, file), 'utf8')
  const lines = source.split('\n')
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    // 功能性豁免优先判定
    if (functionalAllowlist.some((re) => re.test(line))) continue
    // 去掉 var(--x, fallback) 里的 fallback 后再判断，避免误报防御性写法；
    // 允许 fallback 内含 rgba(...) 这类嵌套括号。
    const cleaned = line.replace(/var\((?:[^()]|\([^()]*\))*\)/g, 'var()')
    // 匹配独立出现的 hex 颜色（3/4/6/8 位）
    const hexMatches = cleaned.match(/#[0-9a-fA-F]{3,8}\b/g)
    if (hexMatches) {
      for (const hex of hexMatches) {
        violations.push({ file, line: i + 1, value: hex })
      }
    }
    // 匹配独立出现的 rgb()/rgba()（已在 cleaned 中剔除 var 内引用）
    const rgbMatches = cleaned.match(/rgba?\([^)]*\)/g)
    if (rgbMatches) {
      for (const rgb of rgbMatches) {
        violations.push({ file, line: i + 1, value: rgb })
      }
    }
  }
}

if (violations.length > 0) {
  console.error(`[design-tokens] 发现 ${violations.length} 处硬编码颜色，应改用 tokens.css 语义令牌：`)
  for (const v of violations) {
    console.error(`  ${v.file}:${v.line}  ${v.value}`)
  }
  process.exit(1)
}

console.log('[design-tokens] OK: 无硬编码颜色，全部走语义令牌。')
