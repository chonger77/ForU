import { isValidElement, memo, useEffect, useRef, useState, type ComponentProps } from 'react'
import type { ReactNode } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { accelerateGithubUrl } from '../../lib/githubUrl'
import { errorMessage, ipc } from '../../lib/ipc'
import { useUiStore } from '../../stores/ui'
import { getHighlightRehypePlugins, needsHighlight, prefetchMarkdownHighlight, useHighlightPlugin } from '../../lib/markdownHighlight'
import { useGithubAccelStore } from '../../stores/githubAccel'

function languageOf(children: ReactNode): string {
  if (isValidElement(children)) {
    const className = (children.props as { className?: string }).className ?? ''
    const match = /language-([\w+-]+)/.exec(className)
    if (match) return match[1]
  }
  return 'text'
}

function Pre({ children }: { children?: ReactNode }) {
  const ref = useRef<HTMLPreElement>(null)
  const [copied, setCopied] = useState(false)

  const copy = async () => {
    const text = ref.current?.querySelector('code')?.textContent ?? ''
    try {
      await navigator.clipboard.writeText(text)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    } catch {
      setCopied(false)
    }
  }

  return (
    <div className="code-block">
      <div className="code-block__head">
        <span>{languageOf(children)}</span>
        <button type="button" className="code-block__copy" onClick={copy}>
          {copied ? '已复制' : '复制'}
        </button>
      </div>
      <pre ref={ref}>{children}</pre>
    </div>
  )
}

type LinkProps = ComponentProps<'a'> & { node?: unknown }

/**
 * 对话里的所有 http(s) 链接统一交给系统浏览器打开（Tauri webview 默认拦截外部导航）。
 * GitHub 链接在「网络与换源」开启自动加速时，自动加上当前网关前缀。
 */
function MarkdownLink(props: LinkProps) {
  const enabled = useGithubAccelStore((s) => s.enabled)
  const prefix = useGithubAccelStore((s) => s.prefix)
  const { href, children, ...rest } = props
  const domProps = { ...rest }
  delete (domProps as Record<string, unknown>).node
  const raw = href ?? ''
  const accelerated = enabled && /^https?:\/\//i.test(raw) ? accelerateGithubUrl(raw, prefix) : null
  const target = accelerated ?? raw
  return (
    <a
      {...domProps}
      href={target || raw}
      title={accelerated ? `${raw}（已通过 ForU 加速）` : domProps.title}
      onClick={(event) => {
        if (!/^https?:\/\//i.test(target)) return
        event.preventDefault()
        void ipc.openExternal(target).catch((error) => {
          useUiStore.getState().toast('error', `打开链接失败：${errorMessage(error)}`)
        })
      }}
    >
      {children}
    </a>
  )
}

type TableProps = ComponentProps<'table'> & { node?: unknown }

/**
 * 表格套一层横向滚动容器：列多时让表格按内容自然宽度排布，
 * 避免短文本列被父级的 overflow-wrap: anywhere 压成「一字一行」。
 */
function MarkdownTable({ children, ...rest }: TableProps) {
  const domProps = { ...rest }
  delete (domProps as Record<string, unknown>).node
  return (
    <div className="markdown-table-scroll">
      <table {...domProps}>{children}</table>
    </div>
  )
}

/** 插件数组与 components 提到模块级：引用稳定，react-markdown 不必重建处理器。 */
const REMARK_PLUGINS = [remarkGfm]
const COMPONENTS = { pre: Pre, a: MarkdownLink, table: MarkdownTable }

/**
 * Markdown 渲染。
 * 用 React.memo 包住：内容不变就不必重新解析整篇 Markdown 与重新高亮代码。
 *
 * streaming=true 时跳过代码语法高亮：流式期间每个 token 都重渲染整篇，
 * 若同时跑 highlight.js 的 37 种语言会明显掉帧。正文仍在实时格式化
 * （标题/加粗/列表/代码块框即时可见），生成结束自动补上高亮。
 */
export const Markdown = memo(function Markdown({ content, streaming = false }: { content: string; streaming?: boolean }) {
  const hasCode = needsHighlight(content)
  const plugin = useHighlightPlugin(hasCode && !streaming)

  useEffect(() => {
    // 出现代码块时立刻按需加载高亮插件；加载完成后本组件会自动重渲染补上高亮。
    // 流式期间不预取，避免与高频重渲染争抢主线程。
    if (hasCode && !streaming && !plugin) prefetchMarkdownHighlight()
  }, [hasCode, streaming, plugin])

  return (
    <div className="markdown">
      <ReactMarkdown
        remarkPlugins={REMARK_PLUGINS}
        rehypePlugins={streaming ? [] : getHighlightRehypePlugins()}
        components={COMPONENTS}
      >
        {content}
      </ReactMarkdown>
    </div>
  )
})
