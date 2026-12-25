import { isValidElement, memo, useEffect, useMemo, useRef, useState, type ComponentProps } from 'react'
import type { ReactNode } from 'react'
import * as RadixDialog from '@radix-ui/react-dialog'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { CheckIcon, ChevronDownIcon, CodeIcon, CopyIcon, EyeIcon, FileTextIcon, XIcon } from '../ui/icons'
import { accelerateGithubUrl } from '../../lib/githubUrl'
import { errorMessage, ipc } from '../../lib/ipc'
import { toastError } from '../../lib/toast'
import { useChatStore } from '../../stores/chat'
import { useUiStore } from '../../stores/ui'
import { ConfirmDialog } from '../ui/Dialog'
import { getHighlightRehypePlugins, needsHighlight, prefetchMarkdownHighlight, useHighlightPlugin } from '../../lib/markdownHighlight'
import { splitMarkdownBlocks } from '../../lib/markdownBlocks'
import { tableToTsv } from '../../lib/tableToTsv'
import { useGithubAccelStore } from '../../stores/githubAccel'
import { BaseButton } from "../ui/BaseButton"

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
  const [pendingApply, setPendingApply] = useState<string | null>(null)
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
  /**
   * 行号：并排 gutter，与 <pre> 同 line-height 对齐，不进入复制内容。
   * 超过阈值直接关闭行号——超长生成的日志/数据块动辄几千行，逐行渲染
   * DOM 反而拖慢滚动，得不偿失（复制按钮已能取到完整原文）。
   */
  const lineNumbers = useMemo(() => {
    // 去掉结尾单个换行：<pre> 不会为尾部换行渲染可见空行，若计入会让
    // 最后一个行号悬空、与代码行错位。
    const text = textOf(children).replace(/\n$/, '')
    const count = text.split('\n').length
    if (count > 300) return []
    return Array.from({ length: count }, (_, index) => index + 1)
  }, [children])
  const flashCopied = () => {
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1500)
  }
  const copyPlain = async () => {
    try {
      await navigator.clipboard.writeText(codeText())
      flashCopied()
    } catch (error) {
      setCopied(false)
      toastError('复制代码失败', error)
    }
  }
  const copyMarkdown = async () => {
    const fence = '`'.repeat(3)
    try {
      await navigator.clipboard.writeText(`${fence}${language}\n${codeText()}\n${fence}`)
      flashCopied()
    } catch (error) {
      setCopied(false)
      toastError('复制 Markdown 代码块失败', error)
    }
  }
  /** 先校验路径，再展示覆盖确认，避免代码块写入直接覆盖用户已有文件。 */
  const requestApply = () => {
    const path = applyPath.trim()
    if (!path) {
      useUiStore.getState().toast('info', '先填写目标文件路径（相对工作区根目录）')
      return
    }
    if (!sessionId) {
      useUiStore.getState().toast('error', '当前会话还没有工作区，请先在右栏选择项目文件夹')
      return
    }
    setPendingApply(path)
  }

  /** 用户显式把代码块写入工作区：路径受工作区沙箱约束，原文件会先备份。 */
  const applyCode = async (path: string) => {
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
        <BaseButton
          type="button"
          className="code-block__lang"
          onClick={() => setCollapsed((v) => !v)}
          aria-expanded={!collapsed}
          title={collapsed ? '展开代码' : '折叠代码'}
        >
          <span>{language}</span>
          <ChevronDownIcon
            size={12}
            className={`code-block__chevron${collapsed ? ' is-collapsed' : ''}`}
          />
        </BaseButton>
        <div className="code-block__tools">
          {/* 没有会话就没有工作区可写，隐藏这个入口，避免点了必然报错 */}
          {sessionId ? (
            <BaseButton
              type="button"
              className="code-block__tool"
              onClick={() => setApplyOpen((value) => !value)}
              aria-label="写入工作区文件"
              title="写入工作区文件（原文件会自动备份）"
            >
              <FileTextIcon size={14} />
            </BaseButton>
          ) : null}
          <BaseButton
            type="button"
            className="code-block__tool"
            onClick={() => setPreview(true)}
            aria-label="放大查看代码"
            title="放大查看代码"
          >
            <EyeIcon size={14} />
          </BaseButton>
          <BaseButton
            type="button"
            className="code-block__tool"
            onClick={copyMarkdown}
            aria-label="复制为 Markdown 代码块"
            title="复制为 Markdown 代码块"
          >
            <CodeIcon size={14} />
          </BaseButton>
          <BaseButton
            type="button"
            className={`code-block__tool${copied ? ' is-copied' : ''}`}
            onClick={copyPlain}
            aria-label={copied ? '已复制' : '复制代码'}
            title={copied ? '已复制' : '复制代码'}
          >
            {copied ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
          </BaseButton>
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
              if (event.key === 'Enter' && !applying) requestApply()
              if (event.key === 'Escape') setApplyOpen(false)
            }}
          />
          <BaseButton
            type="button"
            className="code-block__apply-btn"
            disabled={applying}
            onClick={requestApply}
          >
            {applying ? '写入中…' : '写入'}
          </BaseButton>
          <BaseButton
            type="button"
            className="code-block__apply-btn code-block__apply-btn--ghost"
            onClick={() => setApplyOpen(false)}
          >
            取消
          </BaseButton>
        </div>
      ) : null}
      {!collapsed && (
        lineNumbers.length > 0 ? (
          <div className="code-block__scroll">
            <div className="code-block__gutter" aria-hidden="true">
              {lineNumbers.map((n) => <span key={n}>{n}</span>)}
            </div>
            <pre>{children}</pre>
          </div>
        ) : (
          <pre>{children}</pre>
        )
      )}

      <RadixDialog.Root open={preview} onOpenChange={setPreview}>
        <RadixDialog.Portal>
          <RadixDialog.Overlay className="code-preview" />
          <RadixDialog.Content className="code-preview__panel" aria-label="代码展示">
            <div className="code-preview__head">
              <div className="code-preview__title">
                <RadixDialog.Title className="code-preview__name">代码展示</RadixDialog.Title>
                <span className="code-preview__desc">AI 主题内容可能存在误读，请核验</span>
              </div>
              <RadixDialog.Close asChild>
                <BaseButton type="button" className="code-preview__close" aria-label="关闭">
                  <XIcon size={16} />
                </BaseButton>
              </RadixDialog.Close>
            </div>
            <div className="code-preview__body">
              <div className="code-preview__bar">
                <span className="code-preview__lang"><i className="code-block__dot" />{language}</span>
                <BaseButton
                  type="button"
                  className={`code-preview__copy${copied ? ' is-copied' : ''}`}
                  onClick={copyPlain}
                >
                  {copied ? <CheckIcon size={12} /> : <CopyIcon size={12} />}
                  <span>{copied ? '已复制' : '复制'}</span>
                </BaseButton>
              </div>
              <pre>{codeText()}</pre>
            </div>
          </RadixDialog.Content>
        </RadixDialog.Portal>
      </RadixDialog.Root>

      <ConfirmDialog
        open={pendingApply !== null}
        onOpenChange={(next) => { if (!next) setPendingApply(null) }}
        title="确认写入工作区文件？"
        description={pendingApply
          ? `将把这段 ${language} 代码（${codeText().split('\n').length} 行）写入 ${pendingApply}。若目标文件已存在会被覆盖，原文件会自动备份；请确认路径与内容可信。`
          : ''}
        confirmText="确认写入"
        destructive={false}
        tone="warning"
        onConfirm={() => {
          if (pendingApply) void applyCode(pendingApply)
          setPendingApply(null)
        }}
      />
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
 *
 * 右上角的复制按钮把表格还原成 TSV：表格文字虽可手动选中，但多列选中
 * 极易漏列或带进多余空白，一键复制成制表符分隔更可靠。
 */
function MarkdownTable({ children, ...rest }: TableProps) {
  const [copied, setCopied] = useState(false)
  const domProps = { ...rest }
  delete (domProps as Record<string, unknown>).node
  const copyTable = async () => {
    const tsv = tableToTsv(children)
    if (!tsv) return
    try {
      await navigator.clipboard.writeText(tsv)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    } catch (error) {
      setCopied(false)
      toastError('复制表格失败', error)
    }
  }
  return (
    <div className="markdown-table-wrap">
      <BaseButton
        type="button"
        className={`markdown-table__copy${copied ? ' is-copied' : ''}`}
        onClick={() => void copyTable()}
        aria-label={copied ? '已复制表格' : '复制表格为制表符文本'}
        title={copied ? '已复制' : '复制表格（可直接粘贴到表格软件）'}
      >
        {copied ? <CheckIcon size={12} /> : <CopyIcon size={12} />}
        <span>{copied ? '已复制' : '复制表格'}</span>
      </BaseButton>
      <div className="markdown-table-scroll">
        <table {...domProps}>{children}</table>
      </div>
    </div>
  )
}

/** 插件数组与 components 提到模块级：引用稳定，react-markdown 不必重建处理器。 */
const REMARK_PLUGINS = [remarkGfm]
const COMPONENTS = { pre: Pre, a: MarkdownLink, table: MarkdownTable }

type RehypePlugins = NonNullable<ComponentProps<typeof ReactMarkdown>['rehypePlugins']>
/** 「不跑高亮」用的空插件数组：必须是模块级常量，每次 render 新建会废掉 memo。 */
const NO_REHYPE: RehypePlugins = []

/**
 * 单个顶层 Markdown 块。
 *
 * memo 之后，已经写完的块内容不再变化 → 永远不会重新解析。这是把流式期间的
 * Markdown 开销从「整篇 × 每次提交」压到「当前块 × 每次提交」的关键。
 */
const MarkdownBlock = memo(function MarkdownBlock({
  text,
  deferHighlight,
}: {
  text: string
  /** 正在流式增长的那一块：推迟到写完再上高亮。 */
  deferHighlight: boolean
}) {
  const wantsHighlight = needsHighlight(text)
  const plugin = useHighlightPlugin(wantsHighlight && !deferHighlight)
  // 正在增长的块每 token 都要重解析一次；带上 highlight.js（37 种语言）会把
  // 每帧成本抬高一个量级，所以流式期间这一块先不跑高亮。
  const rehypePlugins = !deferHighlight && plugin ? getHighlightRehypePlugins() : NO_REHYPE
  return (
    <ReactMarkdown
      remarkPlugins={REMARK_PLUGINS}
      rehypePlugins={rehypePlugins}
      components={COMPONENTS}
    >
      {text}
    </ReactMarkdown>
  )
})

/**
 * Markdown 渲染。
 *
 * 正文按顶层块切开（见 lib/markdownBlocks）：react-markdown v10 没有内部记忆化，
 * 每次 render 都会把整篇重新 parse 并重建 React 树。流式期间若整篇重解析，
 * 一篇 L 字的回答会被反复解析 O(L) 次（整体 O(L²)），是掉帧主因。
 * 按块渲染后，已完成的块永不重解析，只有正在增长的那一块随 token 重解析。
 *
 * 高亮策略：块写完即可上高亮（不再等整篇流完），这样生成结束时不需要把整篇
 * 再解析+高亮一遍，避免「回答刚结束就卡一下」。
 */
export const Markdown = memo(function Markdown({ content, streaming = false }: { content: string; streaming?: boolean }) {
  const blocks = useMemo(() => splitMarkdownBlocks(content), [content])
  const hasCode = useMemo(() => blocks.some((block) => needsHighlight(block)), [blocks])
  const plugin = useHighlightPlugin(hasCode)

  useEffect(() => {
    // 出现代码块时立刻按需加载高亮插件；加载完成后相关块会自动重渲染补上高亮。
    if (hasCode && !plugin) prefetchMarkdownHighlight()
  }, [hasCode, plugin])

  const lastIndex = blocks.length - 1
  return (
    <div className="markdown">
      {blocks.map((text, index) => (
        <MarkdownBlock
          key={index}
          text={text}
          deferHighlight={streaming && index === lastIndex}
        />
      ))}
    </div>
  )
})
