/**
 * 把 Markdown 正文切成顶层块（空行分隔）。
 *
 * 背景：react-markdown v10 没有任何内部记忆化——每次 render 都会重建 unified
 * 管线、把整篇正文重新 parse 成 AST、再重建整棵 React 树。流式期间正文每提交
 * 一次（默认 32ms 一次）就重解析一次，一篇 L 字的回答被反复解析 O(L) 次，
 * 整体 O(L²)，是流式掉帧的主要来源之一。
 *
 * 做法：按顶层块切开，每块单独 memo。已写完的块内容不再变化 → 永远不会重解析；
 * 只有正在增长的那一块会随 token 重新解析，成本与「该块大小」成正比，
 * 而不是与「整篇长度」成正比。
 *
 * 切分必须避开三类会「跨块」的构造，否则渲染会被破坏：
 * - 围栏代码块（``` / ~~~）内部允许出现空行，不能切；
 * - 松散列表：空行后若接列表标记或缩进续行，仍属于同一个列表，不能切；
 * - 引用块里的围栏与列表（`> ``` / > - `）同样不能切。
 *
 * 围栏还有一个容易踩的规则：**闭合围栏必须与开启围栏处于同一引用层级**。
 * 围栏里的内容是字面量——一行 `> ``` ` 只是代码内容，不能把外层的围栏提前关掉，
 * 否则代码块被拦腰截断，后半段退化成普通段落（渲染直接变样）。
 *
 * 切分按**字符偏移**进行（不是按行数组再 join），保证所有块原样拼回就是原文：
 * 丢一个换行就会让「块边界」凭空变成「段落边界」，渲染结果会变。
 */

/** 围栏代码块起始行：最多 3 个前导空格 + 3 个以上反引号/波浪号。 */
const FENCE_RE = /^ {0,3}(`{3,}|~{3,})/
/** 列表项起始行：`-` `*` `+` 或 `1.` `1)`。 */
const LIST_RE = /^ {0,3}(?:[-*+]|\d{1,9}[.)])(?:\s|$)/
/** 列表/引用块的缩进续行（2 个以上空格）。 */
const CONTINUATION_RE = /^ {2,}\S/
/**
 * 一层引用标记：`>` 加**至多一个空格**（如 `> `、`> > `）。
 *
 * CommonMark 里 tab 会被展开成 4 列，属于缩进而非引用标记的一部分，
 * 所以 `>\t``` ` 其实是缩进代码块，不是围栏——这里不能吞掉 tab。
 */
const QUOTE_MARKER_RE = /^[ \t]*>[ ]?/
/** 任意一行出现围栏标记（多行模式，引用块内的也算）。 */
const FENCE_LINE_RE = /^(?:[ \t]*>[ ]?)* {0,3}(`{3,}|~{3,})/m
/** 任意一行是列表项（多行模式，引用块内的也算）。 */
const LIST_LINE_RE = /^(?:[ \t]*>[ ]?)* {0,3}(?:[-*+]|\d{1,9}[.)])(?:\s|$)/m

/** 去掉行首的若干层引用标记，返回块内真实内容。 */
function stripQuoteLevels(line: string, levels: number): string {
  let rest = line
  for (let i = 0; i < levels; i++) {
    const match = QUOTE_MARKER_RE.exec(rest)
    if (!match) break
    rest = rest.slice(match[0].length)
  }
  return rest
}

/** 行首的引用层级数（0 = 不在引用块里）。 */
function quoteDepth(line: string): number {
  let rest = line
  let depth = 0
  while (true) {
    const match = QUOTE_MARKER_RE.exec(rest)
    if (!match) break
    rest = rest.slice(match[0].length)
    depth += 1
  }
  return depth
}

/** 去掉行首全部引用标记，返回块内真实内容。 */
function stripQuotePrefix(line: string): string {
  return stripQuoteLevels(line, quoteDepth(line))
}

/**
 * 单块最大字符数。
 *
 * 兜底「一整段没有空行」的长文本：否则那一块会一直增长，退化成整篇重解析。
 * 切点落在换行处，且阈值足够大，正常回答几乎不会触发。
 */
const MAX_BLOCK_CHARS = 4000

/** 超长块按换行再切几刀，保证单块解析成本有上界。
 *
 * 只切「普通段落」：
 * - 围栏代码块不能切。切成两半后，前半段是没有闭合标记的围栏，CommonMark
 *   把它当普通段落渲染（代码框与语法高亮全丢），后半段还会多出一个空的
 *   代码块。比「单块解析贵一点」严重得多。
 * - 列表不能切。切开后会变成两个独立的 <ul>，视觉上多一道间距。
 *
 * 这两类块宁可保留超长，也不破坏渲染：它们要么本来就短，要么用户更需要
 * 它被正确显示。
 */
function splitOversized(block: string): string[] {
  if (block.length <= MAX_BLOCK_CHARS) return [block]
  if (FENCE_LINE_RE.test(block) || LIST_LINE_RE.test(block)) return [block]
  const out: string[] = []
  let rest = block
  while (rest.length > MAX_BLOCK_CHARS) {
    let cut = rest.lastIndexOf('\n', MAX_BLOCK_CHARS)
    if (cut <= 0) cut = MAX_BLOCK_CHARS
    out.push(rest.slice(0, cut))
    rest = rest.slice(cut)
  }
  if (rest) out.push(rest)
  return out
}

/**
 * 切分 Markdown 正文为顶层块。
 *
 * 每块都是自成一体的 Markdown 文档：单独解析后拼在一起，与整篇解析的渲染
 * 结果一致（列表、表格、围栏代码块都不会被跨块截断）。
 *
 * 不变量：`splitMarkdownBlocks(content).join('') === content`。
 */
export function splitMarkdownBlocks(content: string): string[] {
  if (!content) return []
  const lines = content.split('\n')
  // 每行在原文中的起始偏移。
  const starts: number[] = new Array(lines.length)
  let offset = 0
  for (let i = 0; i < lines.length; i++) {
    starts[i] = offset
    offset += lines[i].length + 1
  }

  const blocks: string[] = []
  /** 当前块的起始偏移。 */
  let blockStart = 0
  /** 当前围栏的标记（``` 或 ~~~）；null 表示不在围栏内。 */
  let fence: string | null = null
  /** 当前围栏开启时的引用层级。闭合围栏必须与它同级。 */
  let fenceDepth = 0
  /** 下一个非空行的行号（单调递增，避免重复向后扫描）。 */
  let nextMeaningful = 0

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    // 先按原始行判断围栏：绝大多数行不是围栏，这样每行只花一次正则。
    let fenceMatch = FENCE_RE.exec(line)
    let depth = 0
    let probe = line
    if (!fenceMatch) {
      // 原始行不是围栏，才去剥引用前缀再判一次（引用块里的 ``` 也算围栏）。
      const quoted = quoteDepth(line)
      if (quoted > 0) {
        depth = quoted
        probe = stripQuoteLevels(line, quoted)
        fenceMatch = FENCE_RE.exec(probe)
      }
    }

    if (fence !== null) {
      // 围栏内部。只有三种情况能结束它：
      // 1) 闭合围栏：同层级、同种标记、不短于开启围栏、且整行只有围栏；
      // 2) **外层引用块结束**：引用层级比围栏浅、且该行非空。CommonMark 里
      //    引用块内的围栏随容器一起结束——一个不带 `>` 的非空行会终结引用块，
      //    围栏里的代码也就到此为止。这一行随后按它自己的层级重新处理；
      // 3) 其余情况都是围栏内容（含围栏里的空行）。
      if (depth < fenceDepth && line.trim() !== '') {
        fence = null
        fenceDepth = 0
        // 不 continue：这一行可能自己开启新的围栏，也可能触发切分。
      } else if (
        depth === fenceDepth &&
        fenceMatch &&
        fenceMatch[1][0] === fence[0] &&
        fenceMatch[1].length >= fence.length &&
        probe.trim() === fenceMatch[1]
      ) {
        fence = null
        fenceDepth = 0
        continue
      } else {
        continue
      }
    }

    if (fenceMatch) {
      fence = fenceMatch[1]
      fenceDepth = depth
      continue
    }

    if (line.trim() === '') {
      // 下一个非空行的行号。用单调递增的游标而不是每次重新向后扫描：
      // 连续 k 个空行时，后者是 O(k²)（5k 空行 → 30ms，20k → 440ms）。
      if (nextMeaningful <= i) nextMeaningful = i + 1
      while (nextMeaningful < lines.length && lines[nextMeaningful].trim() === '') {
        nextMeaningful += 1
      }
      const next = nextMeaningful < lines.length ? lines[nextMeaningful] : null
      if (next !== null) {
        // 空行后若接列表标记或缩进续行，说明仍属于同一个列表/引用块，不能切。
        if (LIST_RE.test(stripQuotePrefix(next)) || CONTINUATION_RE.test(next)) {
          continue
        }
        // 空行后若接引用行（`> `），说明这个空行在**引用块内部**：引用块跨空行
        // 延续，切在这里会把一个引用块拆成两个（渲染多一道分隔），嵌套引用
        // 还会被拆散成不同的结构。
        if (quoteDepth(next) > 0) {
          continue
        }
      }
      // 切点落在「空行的下一行开始」处：这样空行及其换行符都归前一块，
      // 所有块原样拼回正好是原文。
      const blockEnd = i + 1 < lines.length ? starts[i + 1] : content.length
      const block = content.slice(blockStart, blockEnd)
      if (block) blocks.push(block)
      blockStart = blockEnd
    }
  }

  if (blockStart < content.length) {
    blocks.push(content.slice(blockStart))
  }

  return blocks.flatMap(splitOversized)
}
