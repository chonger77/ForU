import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { TooltipProvider } from '../ui/Tooltip'
import type { ModelRecord } from '../../lib/types'
import { estimateLocalMemoryFit } from '../../lib/localModelFit'
import { LocalModelList, displayLocalModelName, formatBadge, middleEllipsis } from './LocalModelList'

const GB = 1_000_000_000
const noop = () => {}

function makeModel(overrides: Partial<ModelRecord> = {}): ModelRecord {
  return {
    id: 'm1',
    source: 'local',
    path: '/Users/demo/.foru/models/MiniCPM5-15B-A2.5B-Q4_K_M.gguf',
    quant: 'Q4_K_M',
    paramsB: 15,
    format: 'gguf',
    sizeBytes: 9.12 * GB,
    sha256: null,
    addedAt: 0,
    name: 'MiniCPM5-15B-A2.5B-Q4_K_M.gguf',
    repo: 'mlx-community/MiniCPM5-15B-A2.5B',
    originUrl: 'https://huggingface.co/mlx-community/MiniCPM5-15B-A2.5B',
    ...overrides,
  }
}

function renderList(models: ModelRecord[], opts: Partial<Parameters<typeof LocalModelList>[0]> = {}) {
  return renderToStaticMarkup(
    <TooltipProvider>
    <LocalModelList
      models={models}
      profiles={{}}
      activeId={null}
      busyId={null}
      usableGb={11.4}
      onLoad={noop}
      onReveal={noop}
      onCopyPath={noop}
      onCopyLink={noop}
      onDelete={noop}
      {...opts}
    />
    </TooltipProvider>,
  )
}

describe('estimateLocalMemoryFit', () => {
  it('进度条、百分比、适配文案与 Tooltip 明细共用同一口径', () => {
    const fit = estimateLocalMemoryFit({ sizeBytes: 9.12 * GB }, 11.4)
    expect(fit.fileBytes).toBe(9.12 * GB)
    expect(fit.overheadBytes).toBe(0.912 * GB)
    expect(fit.percent).toBe(88)
    expect(fit.label).toBe('88%')
    expect(fit.tone).toBe('danger')
    expect(fit.advice).toBe('超限')
    expect(fit.detail).toContain('文件 9.12 GB')
    expect(fit.detail).toContain('预估运行时 912 MB')
    expect(fit.detail).toContain('本机可用 11.4 GB（88%）')
  })

  it('按 65 / 85 划分绿 / 琥珀 / 红三档', () => {
    expect(estimateLocalMemoryFit({ sizeBytes: 4.68 * GB }, 11.4).tone).toBe('ok')
    expect(estimateLocalMemoryFit({ sizeBytes: 6.98 * GB }, 11.4).tone).toBe('warn')
    expect(estimateLocalMemoryFit({ sizeBytes: 10.5 * GB }, 11.4).tone).toBe('danger')
  })

  it('可用内存未探测时不伪造百分比', () => {
    const fit = estimateLocalMemoryFit({ sizeBytes: 9.12 * GB }, 0)
    expect(fit.usableUnknown).toBe(true)
    expect(fit.label).toBe('—')
    expect(fit.detail).toContain('尚未探测')
  })
})

describe('LocalModelList 全 1 级清单', () => {
  it('无表头，行内只显示纯值规格，不再重复「参数 / 量化 / 体积」标签', () => {
    const html = renderList([makeModel()])
    expect(html).not.toContain('local-table__head')
    expect(html).not.toContain('模型 / 路径')
    expect(html).not.toContain('role="columnheader"')
    expect(html).toContain('Q4_K_M')
    expect(html).toContain('15B')
    expect(html).toContain('9.12 GB')
    const specs = html.split('local-table__specs')[1].split('local-table__fit')[0]
    expect(specs).not.toContain('>参数<')
    expect(specs).not.toContain('>量化<')
    expect(specs).not.toContain('>体积<')
    expect(specs).not.toContain('<small')
  })

  it('四种格式徽记各有独立色类，参数/量化/体积分层呈现', () => {
    const html = renderList([
      makeModel({ id: 'm1', format: 'gguf' }),
      makeModel({ id: 'm2', format: 'mlx', quant: null }),
      makeModel({ id: 'm3', format: 'safetensors' }),
      makeModel({ id: 'm4', format: 'onnx' }),
    ])
    expect(html).toContain('local-table__badge--gguf')
    expect(html).toContain('local-table__badge--mlx')
    expect(html).toContain('local-table__badge--safetensors')
    expect(html).toContain('local-table__badge--onnx')
    expect(html).toContain('local-table__cell--params')
    expect(html).toContain('local-table__cell--quant')
    expect(html).toContain('local-table__cell--size')
  })

  it('零抽屉、零遮罩、零 ⋯ 菜单，4 个操作全部 1 级常驻', () => {
    const html = renderList([makeModel(), makeModel({ id: 'm2', name: 'Qwen3.5-9B-MLX-4bit', format: 'mlx', quant: null, paramsB: 9, sizeBytes: 5.98 * GB })])
    expect(html).not.toContain('local-drawer')
    expect(html).not.toContain('local-row__menu')
    expect(html).not.toContain('查看详情')
    expect(html).not.toContain('更多操作')
    expect((html.match(/class="local-table__icon-btn/g) ?? []).length).toBe(6)
    expect(html).toContain('复制 MiniCPM5-15B-A2.5B 来源链接')
    expect(html).toContain('在 Finder 中显示 MiniCPM5-15B-A2.5B')
    expect(html).toContain('删除 MiniCPM5-15B-A2.5B')
  })

  it('行内百分比与悬停明细完全一致', () => {
    const html = renderList([makeModel()])
    expect(html).toContain('aria-valuenow="88"')
    expect(html).toContain('本机可用 11.4 GB（88%）')
    expect(html).toContain('>88%<')
  })

  it('纯本地未关联仓库的模型不渲染无效的「复制来源链接」', () => {
    const html = renderList([makeModel({ repo: null, originUrl: null })])
    expect(html).not.toContain('复制来源链接')
    expect(html).toContain('复制 MiniCPM5-15B-A2.5B 本地路径')
  })

  it('运行中模型显示状态条；加载其他模型时只锁加载，定位与复制仍可用', () => {
    const html = renderList(
      [makeModel(), makeModel({ id: 'm2', name: 'Qwen2.5-Coder-7B' })],
      { activeId: 'm1', busyId: 'm2' },
    )
    expect(html).toContain('local-table__row--active')
    expect(html).toContain('aria-label="当前使用中，点击重新加载"')
    expect(html).toContain('aria-busy="true"')
    // 定位与复制按钮没有任何 disabled 标记
    expect(html).not.toMatch(/class="local-table__icon-btn"[^>]*disabled/)
  })
})

describe('本地模型展示工具', () => {
  it('剥离组织前缀与量化后缀，保留核心名称', () => {
    expect(displayLocalModelName('mlx-community/Qwen3.5-9B-MLX-4bit.gguf', 'mlx-community/Qwen3.5-9B', 'Q4_K_M'))
      .toContain('Qwen3.5-9B')
    expect(formatBadge('safetensors')).toBe('ST')
    expect(formatBadge('gguf')).toBe('GGUF')
  })

  it('中间省略长路径时保留文件名末段', () => {
    const path = '/Users/demo/.foru/models/MiniCPM5-15B-A2.5B-Q4_K_M.gguf'
    const short = middleEllipsis(path, 42)
    expect(short.length).toBeLessThanOrEqual(42)
    expect(short.startsWith('/Users/demo')).toBe(true)
    expect(short.endsWith('Q4_K_M.gguf')).toBe(true)
  })
})
