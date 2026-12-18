// P5.5-A：表格复制 → TSV 纯逻辑测试（只依赖 React 元素结构，无 DOM）。

import { createElement, isValidElement, type ReactNode } from 'react'
import { describe, expect, it } from 'vitest'
import { tableToTsv } from './tableToTsv'

/** 复刻 react-markdown 的 table 输出结构：table > thead/tbody > tr > th/td。 */
function tableTree(rows: string[][], header: string[]): ReactNode {
  return createElement('table', null,
    createElement('thead', null,
      createElement('tr', null, ...header.map((h) => createElement('th', { key: h }, h))),
    ),
    createElement('tbody', null,
      ...rows.map((row, i) =>
        createElement('tr', { key: i }, ...row.map((cell, j) => createElement('td', { key: j }, cell))),
      ),
    ),
  )
}

describe('tableToTsv', () => {
  it('保留表头与全部数据行，列以制表符分隔，行以换行分隔', () => {
    const tsv = tableToTsv(tableTree([
      ['Spark-4B', 'llama.cpp'],
      ['Qwen-9B', 'MLX-VLM'],
    ], ['模型', '运行时']))
    expect(tsv).toBe('模型\t运行时\nSpark-4B\tllama.cpp\nQwen-9B\tMLX-VLM')
  })

  it('单元格内的行内代码 / 链接结构被取成纯文本，不破坏 TSV 列', () => {
    const tree = createElement('table', null,
      createElement('tbody', null,
        createElement('tr', null,
          createElement('td', null, '值 ', createElement('code', null, 'x = 1'), ' 说明'),
          createElement('td', null, createElement('a', { href: 'https://x.com' }, '链接')),
        ),
      ),
    )
    expect(tableToTsv(tree)).toBe('值 x = 1 说明\t链接')
  })

  it('单元格内连续空白折成单空格', () => {
    const tree = createElement('table', null,
      createElement('tbody', null,
        createElement('tr', null, createElement('td', null, '多  行\n内容')),
      ),
    )
    expect(tableToTsv(tree)).toBe('多 行 内容')
  })

  it('空表格返回空串，复制按钮不会写入空白内容', () => {
    expect(tableToTsv(createElement('table', null))).toBe('')
  })

  it('非表格节点安全降级为空串', () => {
    expect(tableToTsv('纯文本')).toBe('')
    expect(tableToTsv(null)).toBe('')
    expect(isValidElement(tableTree([['a']], ['h']))).toBe(true)
  })
})
