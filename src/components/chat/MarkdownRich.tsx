import { isValidElement, memo, useEffect, useRef, useState, type ComponentProps } from 'react'
import type { ReactNode } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { CheckIcon, ChevronDownIcon, CodeIcon, CopyIcon, EyeIcon, FileTextIcon, XIcon } from '../ui/icons'
import { accelerateGithubUrl } from '../../lib/githubUrl'
import { errorMessage, ipc } from '../../lib/ipc'
import { useChatStore } from '../../stores/chat'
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

/** 从 react-markdown 传入的 <code> 节点里递归取出纯文本，折叠/预览时不依赖 DOM。 */
function textOf(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(textOf).join('')
  if (isValidElement(node)) return textOf((node.props as { children?: ReactNode }).children)
  return ''
}

function Pre({ children }: { children?: ReactNode }) {
  const [copied, setCopied] = useState(false)
  const [collapsed, setCollapsed] = useState(false)
  const [preview, setPreview] = useState(false)
  /** 头部是否正贴着对话区顶部（吸顶中）。吸顶时圆角会在两端露出缺口，需要临时置平。 */
  const [pinned, setPinned] = useState(false)
  /** 「写入工作区」内联输入：把这段代码直接落到工作区文件，原文件自动备份。 */
  const [applyOpen, setApplyOpen] = useState(false)
  const [applyPath, setApplyPath] = useState('')
  const [applying, setApplying] = useState(false)
  const sessionId = useChatStore((state) => state.currentId)
  const blockRef = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    const block = blockRef.current
    // 只有对话区的滚动容器里才会吸顶；其它容器（代码预览等）无需监听。
    const list = block?.closest('.message-list')
    const sentinel = block?.querySelector('.code-block__sentinel')
    if (!block || !list || !sentinel) return
    const observer = new IntersectionObserver(([entry]) => {
      // 哨兵在顶部之外且已经滚到容器上方，才算真正吸顶（避免从下方进入时误判）。
      const aboveTop = (entry.rootBounds?.top ?? 0) >= entry.boundingClientRect.top
      setPinned(!entry.isIntersecting && aboveTop)
    }, { root: list, threshold: 0 })
    observer.observe(sentinel)
    return () => observer.disconnect()
  }, [])

  const language = languageOf(children)
  const codeText = () => textOf(children)
  const flashCopied = () => {
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1500)
  }
  const copyPlain = async () => {
    try {
      await navigator.clipboard.writeText(codeText())
      flashCopied()
    } catch {
      setCopied(false)
    }
  }
  const copyMarkdown = async () => {
    const fence = '`'.repeat(3)
    try {
      await navigator.clipboard.writeText(`${fence}${language}\n${codeText()}\n${fence}`)
      flashCopied()
    } catch {
      setCopied(false)
    }
  }
  /** 用户显式把代码块写入工作区：路径受工作区沙箱约束，原文件会先备份。 */
  const applyCode = async () => {
    const path = applyPath.trim()
    if (!path) {
      useUiStore.getState().toast('info', '先填写目标文件路径（相对工作区根目录）')
      return
    }
    if (!sessionId) {
      useUiStore.getState().toast('error', '当前会话还没有工作区，请先在右栏选择项目文件夹')
      return
    }
    setApplying(true)
    try {
      const result = await ipc.workspaceWriteFile(sessionId, path, codeText())
      useUiStore.getState().toast(
        'success',
        `已${result.action === 'created' ? '创建' : '更新'} ${result.path}${result.backup ? '（原文件已备份）' : ''}`,
      )
      setApplyOpen(false)
      setApplyPath('')
    } catch (error) {
      useUiStore.getState().toast('error', `写入失败：${errorMessage(error)}`)
    } finally {
      setApplying(false)
    }
  }

  return (
    <div className={`code-block${pinned ? ' code-block--pinned' : ''}`} ref={blockRef}>
      {/* 吸顶哨兵：贴在代码块最顶部，用来判断头部是否已经顶到对话区上沿 */}
      <span className="code-block__sentinel" aria-hidden="true" />
      {/* 头部 sticky 相对对话滚动区吸顶：只要还有一部分在视口里，
          头部就粘在对话区顶部，工具按钮始终可达。
          关键：代码块本身不能设 overflow，否则 sticky 会相对它而不是对话区。 */}
      <div className="code-block__head">
        <button
          type="button"
          className="code-block__lang"
          onClick={() => setCollapsed((v) => !v)}
          aria-expanded={!collapsed}
          title={collapsed ? '展开代码' : '折叠代码'}
        >
          <span>{language}</span>
          <ChevronDownIcon
            size={13}
            className={`code-block__chevron${collapsed ? ' is-collapsed' : ''}`}
          />
        </button>
        <div className="code-block__tools">
          {/* 没有会话就没有工作区可写，隐藏这个入口，避免点了必然报错 */}
          {sessionId ? (
            <button
              type="button"
              className="code-block__tool"
              onClick={() => setApplyOpen((value) => !value)}
              aria-label="写入工作区文件"
              title="写入工作区文件（原文件会自动备份）"
            >
              <FileTextIcon size={14} />
            </button>
          ) : null}
          <button
            type="button"
            className="code-block__tool"
            onClick={() => setPreview(true)}
            aria-label="放大查看代码"
            title="放大查看代码"
          >
            <EyeIcon size={14} />
          </button>
          <button
            type="button"
            className="code-block__tool"
            onClick={copyMarkdown}
            aria-label="复制为 Markdown 代码块"
            title="复制为 Markdown 代码块"
          >
            <CodeIcon size={14} />
          </button>
          <button
            type="button"
            className={`code-block__tool${copied ? ' is-copied' : ''}`}
            onClick={copyPlain}
            aria-label={copied ? '已复制' : '复制代码'}
            title={copied ? '已复制' : '复制代码'}
          >
            {copied ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
          </button>
        </div>
      </div>
      {applyOpen ? (
        <div className="code-block__apply">
          <input
            className="code-block__apply-input"
            autoFocus
            value={applyPath}
            placeholder="相对工作区路径，例如 src/utils.ts"
            spellCheck={false}
            disabled={applying}
            onChange={(event) => setApplyPath(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !applying) void applyCode()
              if (event.key === 'Escape') setApplyOpen(false)
            }}
          />
          <button
            type="button"
            className="code-block__apply-btn"
            disabled={applying}
            onClick={() => void applyCode()}
          >
            {applying ? '写入中…' : '写入'}
          </button>
          <button
            type="button"
            className="code-block__apply-btn code-block__apply-btn--ghost"
            onClick={() => setApplyOpen(false)}
          >
            取消
          </button>
        </div>
      ) : null}
      {!collapsed && <pre>{children}</pre>}

      {preview ? (
        <div className="code-preview" role="dialog" aria-modal="true" aria-label="代码展示" onClick={() => setPreview(false)}>
          <div className="code-preview__panel" onClick={(event) => event.stopPropagation()}>
            <div className="code-preview__head">
              <div className="code-preview__title">
                <span className="code-preview__name">代码展示</span>
                <span className="code-preview__desc">AI 主题内容可能存在误读，请核验</span>
              </div>
              <button type="button" className="code-preview__close" onClick={() => setPreview(false)} aria-label="关闭">
                <XIcon size={16} />
              </button>
            </div>
            <div className="code-preview__body">
              <div className="code-preview__bar">
                <span className="code-preview__lang"><i className="code-block__dot" />{language}</span>
                <button
                  type="button"
                  className={`code-preview__copy${copied ? ' is-copied' : ''}`}
                  onClick={copyPlain}
                >
                  {copied ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
                  <span>{copied ? '已复制' : '复制'}</span>
                </button>
              </div>
              <pre>{codeText()}</pre>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  )
}

type LinkProps = ComponentProps<'a'> & { node?: unknown }

/**
 * 对话里的所有 http(s) 链接统一交给系统浏览器打开（Tauri webview 默认拦截外部导航）。
 * GitHub 链接在「网络与换源」开启自动加速时，自动加上当前网关前缀。
 *
 * 非 http(s) 链接（file://、相对路径等）：本地小模型经常幻觉出
 * 「点击预览 xxx.html」这类假链接——文件根本不存在，直接渲染成可点的 <a>
 * 还会让 webview 跳到 404。统一渲染为不可点击的弱化样式并说明原因。
 */
function MarkdownLink(props: LinkProps) {
  const enabled = useGithubAccelStore((s) => s.enabled)
  const prefix = useGithubAccelStore((s) => s.prefix)
  const { href, children, ...rest } = props
  const domProps = { ...rest }
  delete (domProps as Record<string, unknown>).node
  const raw = (href ?? '').trim()
  if (!/^https?:\/\//i.test(raw)) {
    return (
      <a
        className="markdown-link--local"
        title="模型生成的本地链接，不代表文件真实存在或可预览"
        onClick={(event) => event.preventDefault()}
      >
        {children}
      </a>
    )
  }
  const accelerated = enabled ? accelerateGithubUrl(raw, prefix) : null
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
