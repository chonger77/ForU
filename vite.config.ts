// vite.config.ts
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import path from 'node:path'

export default defineConfig({
  plugins: [react(), tailwindcss()],
  base: './',
  resolve: { alias: { '@': path.resolve(__dirname, 'src') } },
  server: { port: 1420, strictPort: true },   // ← 关键两行
  clearScreen: false,
  build: {
    rollupOptions: {
      output: {
        // 刻意不做 manualChunks 分包。
        // 首屏之外的重模块一律用动态 import 交给 Rollup 自动拆块：
        //   - 代码高亮（highlight.js / lowlight，约 178 KB / gzip 54 KB）：
        //     src/lib/markdownHighlight.ts 按需加载；
        //   - Markdown 渲染器（react-markdown + remark-gfm 生态，约 174 KB /
        //     gzip 54 KB）：src/components/chat/Markdown.tsx 是轻量外壳，
        //     模块求值时预取 MarkdownRich chunk，Suspense 期间用纯文本兜底。
        // 这两块都不该进首屏。切勿改用 manualChunks：具名分块会被入口静态
        // import，Vite 随即在 index.html 写 modulepreload —— 又拉回首屏下载。
        // 主包剩余体积主要是 React 19 本体（react-dom），属不可移除的核心。
      },
    },
  },
})