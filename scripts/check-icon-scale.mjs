#!/usr/bin/env node
// 校验图标尺寸只取 12 / 14 / 16 / 20 / 24 五档（与 icons.tsx 的 ICON_SIZES 一致）。

import { readdirSync, readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join, extname } from 'node:path'

const here = dirname(fileURLToPath(import.meta.url))
const root = join(here, '..')
const srcDir = join(root, 'src')
const allowed = new Set([12, 14, 16, 20, 24])

function walk(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = join(dir, entry.name)
    return entry.isDirectory() ? walk(full) : [full]
  })
}

const problems = []
for (const file of walk(srcDir).filter((f) => ['.ts', '.tsx'].includes(extname(f)))) {
  const lines = readFileSync(file, 'utf8').split('\n')
  lines.forEach((line, index) => {
    for (const match of line.matchAll(/<[A-Z]\w*Icon\b[^>]*?\bsize=\{(\d+)\}/g)) {
      if (!allowed.has(Number(match[1]))) {
        problems.push(`${file.replace(`${root}/`, '')}:${index + 1}  size={${match[1]}} 不在 Scale 内\n    ${line.trim()}`)
      }
    }
    for (const match of line.matchAll(/\bsize:\s*(\d+)\b/g)) {
      if (!allowed.has(Number(match[1])) && /Icon|icon/i.test(line)) {
        problems.push(`${file.replace(`${root}/`, '')}:${index + 1}  size: ${match[1]} 不在 Scale 内\n    ${line.trim()}`)
      }
    }
  })
}

if (problems.length > 0) {
  console.error(`✗ 发现 ${problems.length} 处图标尺寸偏离 Scale：\n${problems.join('\n')}`)
  process.exit(1)
}

console.log('[check-icon-scale] OK: 图标尺寸统一为 12 / 14 / 16 / 20 / 24。')
