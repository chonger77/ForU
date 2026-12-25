import { lazy, Suspense, memo } from 'react'

/**
 * Markdown 渲染入口（轻量外壳）。
 *
 * 完整的 react-markdown + remark-gfm 生态链约 130 KB gzip，占首屏主包一半以上，
 * 但只有「已有消息 / 文件预览」时才真正需要：欢迎页、模型库、设置等视图用不到。
 * 拆成动态 chunk 后首屏只下载本外壳；Rich chunk 在首次真正渲染 Markdown 时
 * 按需加载，不拖慢欢迎页与设置/模型库视图。复杂排版（代码块 / 表格 /
 * 链接）完整交给 MarkdownRich，外壳只用纯文本兜住极短的加载窗口。
 */
const MarkdownRich = lazy(async () => {
  const mod = await import('./MarkdownRich')
  return { default: mod.Markdown }
})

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
