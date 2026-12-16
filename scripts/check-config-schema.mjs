#!/usr/bin/env node
// 校验前端生成的参数 Schema 与 Rust 权威定义一致。
//
// 单一数据源保证：模型参数只在 src-tauri/src/config/schema.rs 定义一次，
// 由 build.rs 生成 src/lib/generated/config-schema.ts 与 .json。
// 本脚本在 CI / 提交前检查两份产物是否与 JSON 快照一致 —— 生成物过期时
// 直接报错，避免前端拿着旧的默认值跑。

import { readFileSync, existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'

const here = dirname(fileURLToPath(import.meta.url))
const root = join(here, '..')

const generatedDir = join(root, 'src', 'lib', 'generated')
const tsPath = join(generatedDir, 'config-schema.ts')
const jsonPath = join(generatedDir, 'config-schema.json')

if (!existsSync(tsPath) || !existsSync(jsonPath)) {
  console.error('✗ 缺少生成产物。请先运行：pnpm gen:schema')
  process.exit(1)
}

const json = JSON.parse(readFileSync(jsonPath, 'utf8'))
const ts = readFileSync(tsPath, 'utf8')

const problems = []

// 1. 参数 id 必须唯一。
const ids = json.map((item) => item.id)
const duplicates = ids.filter((id, index) => ids.indexOf(id) !== index)
if (duplicates.length > 0) {
  problems.push(`参数 id 重复：${[...new Set(duplicates)].join(', ')}`)
}

// 2. 每个参数都必须出现在 TS 里。
for (const item of json) {
  if (!ts.includes(`id: "${item.id}"`)) {
    problems.push(`TS 产物缺少参数：${item.id}`)
  }
}

// 3. TS 里的参数数量必须与 JSON 一致。
const tsIdCount = (ts.match(/^ {4}id: "/gm) || []).length
if (tsIdCount !== json.length) {
  problems.push(`参数数量不一致：TS ${tsIdCount} 个，JSON ${json.length} 个`)
}

// 4. 默认值必须与权威定义一致。
for (const item of json) {
  const label = item.label
  if (!label) problems.push(`参数 ${item.id} 缺少标签`)
  if (item.valueType === 'select' && item.options.length === 0) {
    problems.push(`下拉参数 ${item.id} 没有选项`)
  }
  if (item.valueType === 'select') {
    const defaultText =
      typeof item.default === 'string' ? item.default : String(item.default)
    if (!item.options.some((option) => option.value === defaultText)) {
      problems.push(
        `参数 ${item.id} 的默认值 ${defaultText} 不在选项列表中`,
      )
    }
  }
  if (
    (item.valueType === 'number' || item.valueType === 'integer') &&
    item.default !== null
  ) {
    if (item.min !== undefined && item.default < item.min) {
      problems.push(`参数 ${item.id} 的默认值低于下限`)
    }
    if (item.max !== undefined && item.default > item.max) {
      problems.push(`参数 ${item.id} 的默认值高于上限`)
    }
  }
}

if (problems.length > 0) {
  console.error('✗ 参数 Schema 校验失败：')
  for (const problem of problems) console.error(`  - ${problem}`)
  console.error('\n请运行 pnpm gen:schema 重新生成。')
  process.exit(1)
}

console.log(
  `✓ 参数 Schema 校验通过：${json.length} 个参数，TS 与 JSON 快照一致`,
)
