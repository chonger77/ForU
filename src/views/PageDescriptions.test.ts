import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const read = (name: string) => readFileSync(resolve(__dirname, name), 'utf8')

/**
 * 页签说明是页面结构的一部分，切换页签时必须保持可见：
 *   - 运行时中心：每个页签在切换器下方显示各自的说明；
 *   - 模型库：页面说明常驻在四个页签上方，不随页签隐藏。
 * 这里锁定文案与渲染条件，防止再次出现「切到某页签后说明消失」的回归。
 */
describe('页签说明常驻', () => {
  it('运行时中心三个页签各有自己的说明且在切换器下方渲染', () => {
    const src = read('RuntimesView.tsx')
    expect(src).toContain("label: '运行时状态', desc: '版本与一键安装'")
    expect(src).toContain("label: '镜像与版本', desc: '国内外网络适配'")
    expect(src).toContain("label: '外部服务', desc: '已配置服务的健康总览'")
    expect(src).toContain('{TABS.find((item) => item.id === tab)?.desc}')
  })

  it('模型库页面说明在所有页签常驻，不因本地文件页签而隐藏', () => {
    const src = read('ModelsView.tsx')
    expect(src).toContain('desc="连接外部服务、管理本地模型文件，或从仓库解析下载。所有模型都留在本机。"')
    expect(src).not.toMatch(/desc=\{tab === 'local' \? undefined/)
  })
})
