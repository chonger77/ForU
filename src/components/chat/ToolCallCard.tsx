import type { ToolCallEntry } from '../../lib/types'
import { errorMessage, ipc } from '../../lib/ipc'
import { useUiStore } from '../../stores/ui'
import { SearchIcon, WrenchIcon } from '../ui/icons'

interface SearchHit {
  title: string
  url: string
  snippet: string
}

function searchHits(value: unknown): { query: string; results: SearchHit[] } | null {
  if (!value || typeof value !== 'object' || !Array.isArray((value as { results?: unknown }).results)) {
    return null
  }
  const data = value as { query?: unknown; results: unknown[] }
  return {
    query: typeof data.query === 'string' ? data.query : '',
    results: data.results.filter((item): item is SearchHit =>
      !!item && typeof item === 'object' &&
      typeof (item as SearchHit).title === 'string' &&
      typeof (item as SearchHit).url === 'string',
    ),
  }
}

function pretty(value: unknown): string {
  if (value === null || value === undefined) return '—'
  if (typeof value === 'string') return value
  try {
    return JSON.stringify(value, null, 2)
  } catch {
    return String(value)
  }
}

function openLink(url: string) {
  void ipc.openExternal(url).catch((error) => {
    useUiStore.getState().toast('error', `打开链接失败：${errorMessage(error)}`)
  })
}

export function ToolCallCard({ call }: { call: ToolCallEntry }) {
  // 后端在工具未实现或参数错误时返回 { error: string }，必须让用户一眼看到失败。
  const failed =
    !!call.result &&
    typeof call.result === 'object' &&
    typeof (call.result as { error?: unknown }).error === 'string'
  const hits = call.name === 'web_search' ? searchHits(call.result) : null
  return (
    <div className={`tool-card${failed ? ' tool-card--error' : ''}`}>
      <div className="tool-card__head">
        {hits ? <SearchIcon size={13} /> : <WrenchIcon size={13} />}
        <span>{hits ? '联网搜索' : '工具调用'}</span>
        <span className="tool-card__name">{call.name}</span>
        <span className="tool-card__status">{failed ? '失败' : '完成'}</span>
      </div>
      {hits ? (
        <div className="tool-card__search">
          {hits.query ? <div className="tool-card__query">搜索词：{hits.query}</div> : null}
          {hits.results.map((hit, index) => (
            <div className="tool-card__hit" key={`${hit.url}-${index}`}>
              <a
                href={hit.url}
                onClick={(event) => {
                  event.preventDefault()
                  openLink(hit.url)
                }}
              >
                <span className="tool-card__hit-index">[{index + 1}]</span> {hit.title}
              </a>
              {hit.snippet ? <small>{hit.snippet}</small> : null}
            </div>
          ))}
        </div>
      ) : (
        <pre className="tool-card__body">
          {`参数\n${pretty(call.arguments)}\n\n结果\n${call.result === undefined ? '（历史记录未保存工具结果，请重新提问查看）' : pretty(call.result)}`}
        </pre>
      )}
    </div>
  )
}
