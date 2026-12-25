import { useMemo, useState } from 'react'
import type { ArchSupport } from '../../lib/types'
import { AnimatedBadge, AnimatedPresence } from '../../motion'
import { Badge, Button, EmptyState, LoadingState } from '../ui/primitives'
import { RefreshIcon, SearchIcon, XIcon } from '../ui/icons'
import { BaseButton } from "../ui/BaseButton"

/** 连字符与下划线等价，避免同一架构因写法不同而搜不到。 */
const normalizeArch = (value: string) => value.trim().toLowerCase().replace(/-/g, '_')

/**
 * 架构支持查询：独立容器，与「内置引擎」明确分区。
 * 留空时展示「仅 MLX-VLM 提供」的那批；输入 model_type 即时过滤。
 * 只做展示与查询状态，数据由父级传入。
 */
export function ArchSupportPanel({
  archs,
  loading = false,
  error = '',
  onRetry,
}: {
  archs: ArchSupport[]
  loading?: boolean
  error?: string
  onRetry?: () => void
}) {
  const [query, setQuery] = useState('')
  const [showAll, setShowAll] = useState(false)
  const keyword = normalizeArch(query)

  const matches = useMemo(() => {
    if (!keyword) return archs.filter((item) => item.vlmOnly)
    return archs.filter((item) => normalizeArch(item.modelType).includes(keyword))
  }, [archs, keyword])
  const visible = showAll ? matches : matches.slice(0, 40)

  const lmCount = useMemo(() => archs.filter((item) => item.mlxLm).length, [archs])
  const vlmCount = useMemo(() => archs.filter((item) => item.mlxVlm).length, [archs])

  return (
    <section className="rt-arch" aria-labelledby="rt-arch-title">
      <div className="rt-arch__head">
        <div className="rt-arch__title">
          <h2 id="rt-arch-title">架构支持</h2>
          <p>查询 model_type 由哪个 MLX 后端承载，避免选错运行时。</p>
        </div>
        <div className="rt-arch__stats">
          <span>mlx-lm <AnimatedBadge value={lmCount}>{lmCount}</AnimatedBadge></span>
          <span>mlx-vlm <AnimatedBadge value={vlmCount}>{vlmCount}</AnimatedBadge></span>
        </div>
      </div>

      <div className="rt-arch__panel">
        <label className="rt-arch__search">
          <SearchIcon size={14} />
          <input
            value={query}
            placeholder="输入 model_type，如 qwen3_vl；留空查看仅 MLX-VLM 支持的架构"
            aria-label="查询架构"
            onChange={(event) => setQuery(event.target.value)}
          />
          {query ? (
            <BaseButton type="button" className="rt-arch__clear" aria-label="清空查询" onClick={() => setQuery('')}>
              <XIcon size={12} />
            </BaseButton>
          ) : null}
        </label>

        {loading ? (
          <LoadingState label="正在读取架构支持列表…" compact />
        ) : error ? (
          <EmptyState
            compact
            icon={<RefreshIcon size={20} />}
            title="架构支持列表读取失败"
            description={error}
            action={onRetry ? <Button size="sm" variant="outline" onClick={onRetry}>重试</Button> : undefined}
          />
        ) : (
          <>
        <div className="rt-arch__listhead" aria-hidden="true">
          <span>架构 (model_type)</span><span>承载后端</span><span>说明</span>
        </div>
        <AnimatedPresence show={matches.length > 0} preset="fade">
          <div className="rt-arch__list">
            {visible.map((item) => (
              <div className="rt-arch__row" key={item.modelType}>
                <span className="mono rt-arch__name" title={item.modelType}>{item.modelType}</span>
                <span className="rt-arch__badges">
                  {item.vlmOnly ? <Badge tone="accent" title="只有 MLX-VLM 有实现">仅 VLM</Badge> : null}
                  {item.mlxLm ? <Badge tone="success">mlx-lm</Badge> : null}
                  {item.mlxVlm ? <Badge tone="success">mlx-vlm</Badge> : null}
                </span>
                <span className="rt-arch__note" title={
                  item.backend === 'mlx-lm'
                    ? '纯文本优先走 mlx-lm，更快更稳'
                    : item.backend === 'mlx-vlm'
                      ? '需 MLX-VLM ≥ 0.8.4'
                      : '本机未实现，建议改用 GGUF 版本'
                }>
                  {item.backend === 'mlx-lm'
                    ? '纯文本优先，更快更稳'
                    : item.backend === 'mlx-vlm'
                      ? '需 MLX-VLM ≥ 0.8.4'
                      : '本机未实现，建议改用 GGUF'}
                </span>
              </div>
            ))}
          </div>
        </AnimatedPresence>

        {matches.length > 40 ? (
          <div className="rt-arch__foot">
            <span>共 {matches.length} 条匹配{showAll ? '，已全部展开' : '，仅显示前 40 条'}。</span>
            <BaseButton type="button" className="rt-arch__more" onClick={() => setShowAll((v) => !v)}>
              {showAll ? '收起' : '展开全部'}
            </BaseButton>
          </div>
        ) : null}
        {matches.length === 0 ? (
          <div className="rt-arch__empty">
            <SearchIcon size={16} />
            <span>{keyword ? '没有匹配的架构；可尝试升级 MLX-VLM 或改用该模型的 GGUF 版本。' : '没有「仅 MLX-VLM 提供」的架构条目。'}</span>
          </div>
        ) : null}
          </>
        )}
      </div>
    </section>
  )
}
