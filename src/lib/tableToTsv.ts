import { isValidElement, type ReactNode } from 'react'

/**
 * 把 react-markdown 生成的 <table> React 树还原成 TSV 纯文本。
 *
 * 不依赖 DOM（SSR 测试同样能跑）：只认 tr / th / td 三种标签，
 * 单元格内递归取纯文本并把连续空白折成单个空格，避免单元格里
 * 的行内代码 / 链接结构把 TSV 列切乱。复制结果可直接粘进表格软件。
 *
 * 抽成独立模块（而非放在组件文件里导出）以满足 react-refresh 的
 * 「文件只导出组件」约束。
 */
export function tableToTsv(node: ReactNode): string {
  const rows: string[][] = []
  const textOf = (value: ReactNode): string => {
    if (typeof value === 'string' || typeof value === 'number') return String(value)
    if (Array.isArray(value)) return value.map(textOf).join('')
    if (isValidElement(value)) {
      return textOf((value.props as { children?: ReactNode }).children)
    }
    return ''
  }
  const walk = (value: ReactNode, cells: string[] | null) => {
    if (Array.isArray(value)) {
      value.forEach((child) => walk(child, cells))
      return
    }
    if (!isValidElement(value)) return
    const tag = typeof value.type === 'string' ? value.type : ''
    const children = (value.props as { children?: ReactNode }).children
    if (tag === 'tr') {
      const row: string[] = []
      walk(children, row)
      if (row.length > 0) rows.push(row)
      return
    }
    if (tag === 'th' || tag === 'td') {
      if (cells) cells.push(textOf(children).replace(/\s+/g, ' ').trim())
      return
    }
    walk(children, cells)
  }
  walk(node, null)
  return rows.map((row) => row.join('\t')).join('\n')
}
