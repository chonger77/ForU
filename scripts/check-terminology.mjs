#!/usr/bin/env node
// 校验全站术语统一：内置引擎 / 外部服务 / 运行时。
// 禁止再出现「服务商」「推理引擎」「(未限定的)启动/停止服务」等歧义表述。

import { readdirSync, readFileSync, existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join, extname } from 'node:path'

const here = dirname(fileURLToPath(import.meta.url))
const root = join(here, '..')
const srcDir = join(root, 'src')
const glossaryPath = join(srcDir, 'lib', 'terms.ts')

if (!existsSync(glossaryPath)) {
  console.error('✗ 缺少术语表 src/lib/terms.ts')
  process.exit(1)
}

/** 歧义正则：仅命中真正会误导用户的表述，不误伤「外部服务状态」等合规写法。 */
const BANNED = [
  { pattern: /服务商/g, label: '服务商 → 外部服务' },
  { pattern: /推理引擎/g, label: '推理引擎 → 内置引擎' },
  { pattern: /(?<!外部)(?<!内置引擎)启动服务/g, label: '启动服务 → 启动外部服务 / 启动内置引擎' },
  { pattern: /(?<!外部)(?<!内置引擎)停止服务/g, label: '停止服务 → 停止外部服务 / 停止内置引擎' },
]

function walk(dir) {
  const out = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name)
    if (entry.isDirectory()) out.push(...walk(full))
    else if (['.ts', '.tsx'].includes(extname(entry.name))) out.push(full)
  }
  return out
}

const problems = []
for (const file of walk(srcDir)) {
  // 术语表自身允许出现被禁词用于说明「不再混用…」。
  if (file === glossaryPath) continue
  const lines = readFileSync(file, 'utf8').split('\n')
  lines.forEach((line, index) => {
    for (const { pattern, label } of BANNED) {
      pattern.lastIndex = 0
      if (pattern.test(line)) {
        problems.push(`${file.replace(`${root}/`, '')}:${index + 1}  ${label}\n    ${line.trim()}`)
      }
    }
  })
}

if (problems.length > 0) {
  console.error(`✗ 发现 ${problems.length} 处术语不一致：\n${problems.join('\n')}`)
  process.exit(1)
}

console.log('[check-terminology] OK: 内置引擎 / 外部服务 / 运行时 术语统一。')
