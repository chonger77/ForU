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
        // 代码高亮（highlight.js / lowlight，约 173 KB / gzip 52 KB）现在按需
        // 动态 import（见 src/lib/markdownHighlight.ts），本来就不该进首屏。
        // 但原先的 manualChunks 规则会把这些模块（以及 Rollup 生成的
        // commonjsHelpers）塞进一个具名分块，入口 chunk 随即静态 import 它，
        // Vite 就会在 index.html 写下 modulepreload —— 整块又回到首屏下载。
        // 交给 Rollup 自动分包：动态 import 的依赖会自然落进懒加载 chunk。
      },
    },
  },
})