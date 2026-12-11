import { beforeEach, describe, expect, it, vi } from 'vitest'

const { startDownloadMock, toastMock } = vi.hoisted(() => ({
  startDownloadMock: vi.fn(),
  toastMock: vi.fn(),
}))

vi.mock('../lib/ipc', () => ({
  ipc: {
    activeDownloads: async () => [],
    modelList: async () => [],
    modelScan: async () => [],
    modelCatalog: async () => [],
    modelRecommend: async () => ({ recommended: null, usableGb: 0, recommendedTierGb: 0 }),
    modelExternal: async () => ({ ollama: [], lmstudio: [] }),
    providerList: async () => [],
    providerStatus: async () => ({}),
    engineStatus: async () => ({ state: 'idle' }),
  },
  errorMessage: (error: unknown) => String(error),
  startDownload: (...args: unknown[]) => startDownloadMock(...args),
}))

vi.mock('./ui', () => ({
  useUiStore: { getState: () => ({ toast: toastMock }) },
}))

vi.mock('./chat', () => ({
  useChatStore: { getState: () => ({}) },
}))

vi.mock('./settings', () => ({
  useSettingsStore: { getState: () => ({ settings: {} }) },
}))

const { useModelsStore } = await import('./models')

/** 造一个终态（已下载）的任务行。 */
function doneRow(taskId: string, fileName: string) {
  return {
    taskId,
    fileName,
    percent: 100,
    received: 1024,
    total: 1024,
    speedBps: 0,
    etaSecs: null,
    status: 'done' as const,
    req: { url: `https://example.com/${fileName}`, fileName },
    modelId: `local:${fileName}`,
  }
}

describe('下载任务列表：重新下载就地重跑', () => {
  beforeEach(() => {
    startDownloadMock.mockReset()
    toastMock.mockReset()
    useModelsStore.setState({ downloads: {} } as never)
  })

  it('同一文件重新下载时复用原行，进度归零且不新增行', async () => {
    useModelsStore.setState({ downloads: { old: doneRow('old', 'model.gguf') } } as never)

    // 新任务用新的 taskId 到达（后端每次下载都会生成新 id）
    startDownloadMock.mockImplementation(async (_req: unknown, onEvent: (e: unknown) => void) => {
      onEvent({
        event: 'starting',
        data: { taskId: 'new', fileName: 'model.gguf' },
      })
    })

    await useModelsStore.getState().startDownload({
      url: 'https://example.com/model.gguf',
      fileName: 'model.gguf',
    } as never)

    const downloads = useModelsStore.getState().downloads
    const rows = Object.values(downloads)
    expect(rows).toHaveLength(1)
    expect(rows[0].taskId).toBe('old')
    expect(rows[0].status).toBe('starting')
    expect(rows[0].percent).toBe(0)
    expect(rows[0].received).toBe(0)
    // 重新下载期间不应再挂着「已下载」标记
    expect(rows[0].modelId).toBeUndefined()
  })
})
