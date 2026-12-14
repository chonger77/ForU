import { lazy, Suspense, memo } from 'react'

/**
 * Markdown 渲染入口（轻量外壳）。
 *
 * 完整的 react-markdown + remark-gfm 生态链约 130 KB gzip，占首屏主包一半以上，
 * 但只有「已有消息 / 文件预览」时才真正需要：欢迎页、模型库、设置等视图用不到。
 * 拆成动态 chunk 后首屏只下载本外壳；外壳模块一被求值时就预取 Rich chunk，
 * 本地磁盘加载极快，历史消息首屏几乎感知不到切换。复杂排版（代码块 / 表格 /
 * 链接）完整交给 MarkdownRich，外壳只用纯文本兜住极短的加载窗口。
 */
const MarkdownRich = lazy(async () => {
  const mod = await import('./MarkdownRich')
  return { default: mod.Markdown }
})

// 外壳被任意消息气泡 import 时即开始下载 Rich chunk，拉大预取窗口。
void import('./MarkdownRich')

export interface MarkdownProps {
  content: string
  streaming?: boolean
}

/** 极简 fallback：保留换行，避免加载窗口里文字挤成一团。 */
function MarkdownFallback({ content }: MarkdownProps) {
  return (
    <div className="markdown markdown--loading">
      {content.split('\n').map((line, i) =>
        line.trim() ? <p key={i}>{line}</p> : <div key={i} className="markdown__gap" />,
      )}
    </div>
  )
}

export const Markdown = memo(function Markdown(props: MarkdownProps) {
  return (
    <Suspense fallback={<MarkdownFallback content={props.content} />}>
      <MarkdownRich {...props} />
    </Suspense>
  )
})
