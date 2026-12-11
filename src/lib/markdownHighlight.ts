/**
 * Markdown 代码高亮插件的按需加载。
 *
 * rehype-highlight 会把 highlight.js 的 37 种语言一并打进产物
 * （约 173 KB / gzip 52 KB），而代码高亮只有在对话里真的出现代码块时才用得上。
 * 改成动态 import 后：
 * - 产物拆成独立 chunk，首屏 index.html 不再写 modulepreload；
 * - 没有代码块时这段代码完全不会被下载。
 *
 * 插件到位后，已渲染的代码块会再渲染一次补上高亮（本地磁盘读取，通常一帧内完成）。
 */
import { useCallback, useSyncExternalStore } from 'react'

type RehypePlugin = typeof import('rehype-highlight').default
type RehypePluginEntry = RehypePlugin | [RehypePlugin, { aliases: Record<string, string[]> }]

/**
 * lowlight 的 common 词法集里没有 `vue` 这个别名，vue 单文件组件的语法本质是
 * XML/HTML（<template> 标签 + <script> 内嵌 JS），所以把 vue 注册成 xml 的别名。
 * 这样 ```vue 代码块就能拿到 hljs 高亮，而不是一片纯色。
 */
const HIGHLIGHT_OPTIONS = { aliases: { xml: ['vue'] } }

/** 已加载的高亮插件；null 表示尚未加载完成。 */
let highlightPlugin: RehypePlugin | null = null
/**
 * 高亮插件数组：模块级常量身份。
 * react-markdown 每次渲染都会重建处理器，插件数组换引用会让它白白重跑一遍。
 */
let highlightRehypePlugins: RehypePluginEntry[] = []
let highlightLoading: Promise<void> | null = null
const highlightListeners = new Set<() => void>()

function subscribeHighlight(listener: () => void): () => void {
  highlightListeners.add(listener)
  return () => {
    highlightListeners.delete(listener)
  }
}

function getHighlightPlugin(): RehypePlugin | null {
  return highlightPlugin
}

function loadHighlight(): Promise<void> {
  if (highlightPlugin) return Promise.resolve()
  if (!highlightLoading) {
    highlightLoading = import('rehype-highlight')
      .then((mod) => {
        highlightPlugin = mod.default
        highlightRehypePlugins = [[mod.default, HIGHLIGHT_OPTIONS]]
        highlightListeners.forEach((listener) => listener())
      })
      .catch(() => {
        // 加载失败：保持无高亮，代码块仍以纯文本展示，不影响其它功能。
        highlightLoading = null
      })
  }
  return highlightLoading
}

/**
 * 预取高亮插件：应用空闲时提前加载，等真出现代码块时通常已经就绪，
 * 从而既把这段体积移出首屏，又不会看到「先无高亮再补高亮」的闪烁。
 */
export function prefetchMarkdownHighlight(): void {
  void loadHighlight()
}

/**
 * 订阅高亮插件是否就绪。
 * 只有真正含代码块的消息才订阅：插件到位时只需让这些消息重渲染一次，
 * 其余消息完全不受影响。
 */
export function useHighlightPlugin(enabled: boolean): RehypePlugin | null {
  const subscribe = useCallback(
    (onStoreChange: () => void) => (enabled ? subscribeHighlight(onStoreChange) : () => {}),
    [enabled],
  )
  return useSyncExternalStore(subscribe, getHighlightPlugin, getHighlightPlugin)
}

/** 当前生效的高亮插件数组（未加载时为空数组）。 */
export function getHighlightRehypePlugins(): RehypePluginEntry[] {
  return highlightRehypePlugins
}

/** 内容里出现代码块时才需要高亮。 */
export function needsHighlight(content: string): boolean {
  return content.includes('```')
}
