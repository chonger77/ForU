import { useEffect, useState } from 'react'
import { errorMessage, ipc, startDownload } from '../lib/ipc'
import type { CatalogModel, HwInfo, ModelRecord } from '../lib/types'
import { formatBytes, formatGb } from '../lib/utils'
import { useModelsStore } from '../stores/models'
import { useUiStore } from '../stores/ui'
import {
  ArrowRightIcon,
  CheckIcon,
  CpuIcon,
  DownloadIcon,
  SparklesIcon,
} from '../components/ui/icons'
import { Badge, Button, ProgressBar, Spinner } from '../components/ui/primitives'

type Choice =
  | { kind: 'local'; model: ModelRecord }
  | { kind: 'ollama'; model: ModelRecord }
  | { kind: 'lmstudio'; model: ModelRecord }
  | { kind: 'catalog'; model: CatalogModel }

export function OnboardingView() {
  const close = useUiStore((s) => s.closeOnboarding)
  const toast = useUiStore((s) => s.toast)
  const local = useModelsStore((s) => s.local)
  const external = useModelsStore((s) => s.external)
  const catalog = useModelsStore((s) => s.catalog)
  const recommendedId = useModelsStore((s) => s.recommendedId)
  const usableGb = useModelsStore((s) => s.usableGb)
  const refreshLocal = useModelsStore((s) => s.refreshLocal)
  const refreshExternal = useModelsStore((s) => s.refreshExternal)
  const loadCatalog = useModelsStore((s) => s.loadCatalog)
  const switchTo = useModelsStore((s) => s.switchTo)

  const [step, setStep] = useState(0)
  const [hw, setHw] = useState<HwInfo | null>(null)
  const [choice, setChoice] = useState<Choice | null>(null)
  const [finishing, setFinishing] = useState(false)
  const [download, setDownload] = useState<{
    taskId: string | null
    fileName: string
    percent: number
    status: 'running' | 'done' | 'error'
    message?: string
  } | null>(null)

  useEffect(() => {
    void ipc.hwProbe().then(setHw).catch(() => setHw(null))
    void refreshLocal()
    void refreshExternal()
    void loadCatalog()
  }, [refreshLocal, refreshExternal, loadCatalog])

  const recommended = catalog.find((model) => model.id === recommendedId)

  const downloadModel = async (model: CatalogModel) => {
    if (download && download.status === 'running') return
    setChoice({ kind: 'catalog', model })
    setDownload({ taskId: null, fileName: model.file, percent: 0, status: 'running' })
    try {
      await startDownload(
        {
          repo: model.repo,
          file: model.file,
          expectedSha256: model.expectedSha256,
          preferMirror: true,
        },
        (event) => {
          if (event.event === 'started') {
            setDownload((prev) => prev && { ...prev, taskId: event.data.taskId })
          } else if (event.event === 'progress') {
            setDownload((prev) => prev && { ...prev, percent: event.data.percent })
          } else if (event.event === 'verifying') {
            setDownload((prev) => prev && { ...prev, percent: 100 })
          } else if (event.event === 'done') {
            setDownload((prev) => prev && { ...prev, percent: 100, status: 'done' })
            toast('success', '下载完成，已加入模型库')
            void refreshLocal().then(() => {
              const stem = model.file.replace(/\.gguf$/i, '')
              const found = useModelsStore
                .getState()
                .local.find(
                  (item) =>
                    item.id === event.data.modelId ||
                    item.name === stem ||
                    item.name.startsWith(stem),
                )
              if (found) setChoice({ kind: 'local', model: found })
            })
          } else if (event.event === 'error') {
            setDownload((prev) => prev && { ...prev, status: 'error', message: event.data.message })
          } else if (event.event === 'cancelled') {
            setDownload((prev) => prev && { ...prev, status: 'error', message: '已取消' })
          }
        },
      )
    } catch (error) {
      setDownload((prev) => prev && { ...prev, status: 'error', message: errorMessage(error) })
    }
  }

  const finish = async () => {
    setFinishing(true)
    try {
      if (choice && choice.kind !== 'catalog') {
        await switchTo(choice.model)
      }
      await ipc.completeOnboarding()
      close()
    } catch (error) {
      toast('error', errorMessage(error))
    } finally {
      setFinishing(false)
    }
  }

  const skip = async () => {
    try {
      await ipc.completeOnboarding()
    } catch {
      // 忽略：引导完成标记失败不阻断进入应用
    }
    close()
  }

  const selectedLocal =
    choice && choice.kind !== 'catalog'
      ? choice.model
      : download?.status === 'done' && choice?.kind === 'catalog'
        ? local.find((item) => item.name.startsWith(choice.model.file.replace(/\.gguf$/i, '')))
        : undefined

  return (
    <div className="onboarding">
      <div className="onboarding__panel">
        <div className="onboarding__header">
          <div className="onboarding__title">欢迎使用 ForU</div>
          <div className="onboarding__desc">
            推理完全在你这台 Mac 上运行，不会把对话发送到云端。先做一次快速检查，再挑选一个模型。
          </div>
        </div>

        <div className="steps">
          {['硬件检查', '选择模型', '开始使用'].map((label, index) => (
            <div
              key={label}
              className={`step${index === step ? ' step--active' : ''}${index < step ? ' step--done' : ''}`}
            >
              <span className="step__num">{index < step ? <CheckIcon size={10} /> : index + 1}</span>
              <span>{label}</span>
              {index < 2 ? <span className="step__line" /> : null}
            </div>
          ))}
        </div>

        <div className="onboarding__body">
          {step === 0 ? (
            <>
              <div className="hw-grid">
                <div className="hw-item">
                  <div className="hw-item__label">芯片</div>
                  <div className="hw-item__value">{hw ? hw.cpuBrand || hw.arch : '读取中…'}</div>
                </div>
                <div className="hw-item">
                  <div className="hw-item__label">物理内存</div>
                  <div className="hw-item__value">{hw ? formatGb(hw.totalMemoryBytes) : '—'}</div>
                </div>
                <div className="hw-item">
                  <div className="hw-item__label">可用模型预算</div>
                  <div className="hw-item__value">{hw ? formatGb(hw.usableMemoryBytes) : '—'}</div>
                </div>
                <div className="hw-item">
                  <div className="hw-item__label">推荐档位</div>
                  <div className="hw-item__value">{hw ? `${hw.recommendedTierGb} GB` : '—'}</div>
                </div>
              </div>
              <div className="panel-empty" style={{ marginTop: 'var(--space-3)' }}>
                预算 = 物理内存 − 系统预留 4 GB − 界面预算 {hw ? `${hw.memBudgetMib} MiB` : '220 MiB'} −
                其他应用占用。模型加载前会再次校验，内存不足会给出可执行建议。
              </div>
              <div className="capability-row" style={{ marginTop: 'var(--space-3)' }}>
                <span className="chip">
                  <CpuIcon size={11} />
                  {hw?.arch ?? '检测中'}
                </span>
                <span className="chip">
                  <SparklesIcon size={11} />
                  推理在独立子进程
                </span>
              </div>
            </>
          ) : null}

          {step === 1 ? (
            <div className="choice-list">
              {recommended ? (
                <div
                  className={`choice-card${choice?.kind === 'catalog' && choice.model.id === recommended.id ? ' choice-card--active' : ''}`}
                >
                  <SparklesIcon size={16} />
                  <div className="choice-card__main">
                    <div className="choice-card__title">
                      下载推荐模型：{recommended.name}
                      <Badge tone="accent">{recommended.quant}</Badge>
                    </div>
                    <div className="choice-card__desc">
                      {recommended.description} · 约 {recommended.sizeGb.toFixed(1)} GB · 适配{' '}
                      {recommended.tierGb} GB 档（本机可用约 {usableGb.toFixed(1)} GB）
                    </div>
                    {download && choice?.kind === 'catalog' && choice.model.id === recommended.id ? (
                      <div style={{ marginTop: 'var(--space-2)' }}>
                        <ProgressBar
                          value={download.percent}
                          tone={download.status === 'error' ? 'danger' : download.status === 'done' ? 'success' : 'accent'}
                        />
                        <div className="download-row__meta" style={{ marginTop: 'var(--space-1)' }}>
                          <span>{download.fileName}</span>
                          <span>
                            {download.status === 'done'
                              ? '下载完成'
                              : download.status === 'error'
                                ? download.message
                                : `${download.percent.toFixed(0)}%`}
                          </span>
                        </div>
                      </div>
                    ) : null}
                  </div>
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={download?.status === 'running'}
                    onClick={() => void downloadModel(recommended)}
                  >
                    {download?.status === 'running' && choice?.kind === 'catalog' ? (
                      <Spinner size={12} />
                    ) : (
                      <DownloadIcon size={12} />
                    )}
                    下载
                  </Button>
                </div>
              ) : null}

              {local.map((model) => (
                <button
                  key={model.id}
                  type="button"
                  className={`choice-card${choice?.kind === 'local' && choice.model.id === model.id ? ' choice-card--active' : ''}`}
                  onClick={() => setChoice({ kind: 'local', model })}
                >
                  <SparklesIcon size={16} />
                  <div className="choice-card__main">
                    <div className="choice-card__title">{model.name}</div>
                    <div className="choice-card__desc">
                      {model.format.toUpperCase()}
                      {model.quant ? ` · ${model.quant}` : ''}
                      {model.sizeBytes ? ` · ${formatBytes(model.sizeBytes)}` : ''}
                    </div>
                  </div>
                  {choice?.kind === 'local' && choice.model.id === model.id ? (
                    <CheckIcon size={15} />
                  ) : null}
                </button>
              ))}

              {(external?.ollama ?? []).map((model) => (
                <button
                  key={`ollama-${model.id}`}
                  type="button"
                  className={`choice-card${choice?.kind === 'ollama' && choice.model.id === model.id ? ' choice-card--active' : ''}`}
                  onClick={() => setChoice({ kind: 'ollama', model })}
                >
                  <SparklesIcon size={16} />
                  <div className="choice-card__main">
                    <div className="choice-card__title">{model.name}</div>
                    <div className="choice-card__desc">Ollama 本地服务</div>
                  </div>
                  {choice?.kind === 'ollama' && choice.model.id === model.id ? (
                    <CheckIcon size={15} />
                  ) : null}
                </button>
              ))}

              {(external?.lmstudio ?? []).map((model) => (
                <button
                  key={`lmstudio-${model.id}`}
                  type="button"
                  className={`choice-card${choice?.kind === 'lmstudio' && choice.model.id === model.id ? ' choice-card--active' : ''}`}
                  onClick={() => setChoice({ kind: 'lmstudio', model })}
                >
                  <SparklesIcon size={16} />
                  <div className="choice-card__main">
                    <div className="choice-card__title">{model.name}</div>
                    <div className="choice-card__desc">LM Studio 本地服务</div>
                  </div>
                  {choice?.kind === 'lmstudio' && choice.model.id === model.id ? (
                    <CheckIcon size={15} />
                  ) : null}
                </button>
              ))}

              {!recommended && local.length === 0 && (external?.ollama ?? []).length === 0 ? (
                <div className="panel-empty">暂无可用模型。可以稍后在「模型库」中下载或导入。</div>
              ) : null}
            </div>
          ) : null}

          {step === 2 ? (
            <>
              <div className="settings-card">
                <div className="settings-card__title">
                  <CheckIcon size={14} />
                  准备就绪
                </div>
                <div className="kv-row">
                  <span className="kv-row__k">已选择模型</span>
                  <span className="kv-row__v">
                    {choice?.kind === 'catalog'
                      ? download?.status === 'done'
                        ? selectedLocal?.name ?? choice.model.name
                        : `${choice.model.name}（待下载完成）`
                      : choice?.model.name ?? '稍后在模型库中选择'}
                  </span>
                </div>
                <div className="panel-empty">
                  点击「开始使用」后会启动推理引擎（首次加载可能需要一些时间）。可以随时在右上角切换模型或停止引擎。
                </div>
              </div>
              <div className="capability-row" style={{ marginTop: 'var(--space-3)' }}>
                <span className="chip chip--on">对话历史保存在本机 SQLite</span>
                <span className="chip chip--on">支持附件本地检索</span>
                <span className="chip chip--on">崩溃后可恢复会话</span>
              </div>
            </>
          ) : null}
        </div>

        <div className="onboarding__footer">
          <Button variant="ghost" onClick={() => void skip()}>
            稍后设置
          </Button>
          <div className="view__actions">
            {step > 0 ? (
              <Button variant="ghost" onClick={() => setStep((value) => value - 1)}>
                上一步
              </Button>
            ) : null}
            {step < 2 ? (
              <Button
                variant="primary"
                disabled={step === 1 && !choice}
                onClick={() => setStep((value) => value + 1)}
              >
                下一步
                <ArrowRightIcon size={14} />
              </Button>
            ) : (
              <Button
                variant="primary"
                loading={finishing}
                disabled={choice?.kind === 'catalog' && download?.status !== 'done'}
                onClick={() => void finish()}
              >
                <CheckIcon size={14} />
                开始使用
              </Button>
            )}
          </div>
        </div>
      </div>
    </div>
  )
}
