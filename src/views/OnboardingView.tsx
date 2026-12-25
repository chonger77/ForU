import { useEffect, useMemo, useState } from 'react'
import { errorMessage, ipc, startTopBarDrag } from '../lib/ipc'
import type { CatalogModel, HwInfo, ModelRecord } from '../lib/types'
import { formatBytes, formatGb, speedText } from '../lib/utils'
import { useModelsStore } from '../stores/models'
import { useRuntimeStore } from '../stores/runtime'
import { useUiStore } from '../stores/ui'
import {
  ArrowRightIcon,
  CheckIcon,
  CpuIcon,
  DownloadIcon,
  SparklesIcon,
} from '../components/ui/icons'
import { Badge, Button, ProgressBar } from '../components/ui/primitives'
import { BaseButton } from "../components/ui/BaseButton"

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
  const storeStartDownload = useModelsStore((s) => s.startDownload)
  const storeCancelDownload = useModelsStore((s) => s.cancelDownload)
  const downloads = useModelsStore((s) => s.downloads)
  const hfPreferMirror = useRuntimeStore((s) => s.config.hfPreferMirror)

  const [step, setStep] = useState(0)
  const [hw, setHw] = useState<HwInfo | null>(null)
  const [hwFailed, setHwFailed] = useState(false)
  const [choice, setChoice] = useState<Choice | null>(null)
  const [finishing, setFinishing] = useState(false)
  /** 刚发起、store 尚未收到 starting 事件的文件名。 */
  const [startingFileName, setStartingFileName] = useState<string | null>(null)

  // 下载状态直接来自全局 store：关闭引导页不会丢失进度，
  // 回到模型库「解析下载」仍可继续查看 / 暂停 / 重试。
  const download = useMemo(() => {
    const fileName = choice?.kind === 'catalog' ? choice.model.file : ''
    if (!fileName) return null
    const item = Object.values(downloads).find((d) => d.fileName === fileName)
    if (item) {
      return {
        taskId: item.taskId,
        fileName: item.fileName,
        percent: item.percent,
        status: item.status === 'done'
          ? 'done' as const
          : item.status === 'error' || item.status === 'cancelled'
            ? 'error' as const
            : 'running' as const,
        message: item.message,
        speedBps: item.speedBps,
        etaSecs: item.etaSecs,
      }
    }
    if (startingFileName === fileName) {
      return {
        taskId: null,
        fileName,
        percent: 0,
        status: 'running' as const,
        message: '正在准备下载…',
      }
    }
    return null
  }, [downloads, choice, startingFileName])

  useEffect(() => {
    void ipc.hwProbe().then((info) => { setHw(info); setHwFailed(false) }).catch(() => setHwFailed(true))
    void refreshLocal()
    void refreshExternal()
    void loadCatalog()
  }, [refreshLocal, refreshExternal, loadCatalog])

  // 全局下载队列出现对应条目后，撤掉「正在准备下载」的本地占位。
  useEffect(() => {
    if (!startingFileName) return
    if (Object.values(downloads).some((d) => d.fileName === startingFileName)) {
      setStartingFileName(null)
    }
  }, [downloads, startingFileName])

  const recommended = catalog.find((model) => model.id === recommendedId)

  const downloadModel = async (model: CatalogModel) => {
    if (download && download.status === 'running') return
    setChoice({ kind: 'catalog', model })
    setStartingFileName(model.file)
    await storeStartDownload({
      repo: model.repo,
      file: model.file,
      expectedSha256: model.expectedSha256,
      preferMirror: hfPreferMirror,
    })
  }

  const cancelDownload = () => {
    if (!download?.taskId) return
    void storeCancelDownload(download.taskId)
  }

  const finish = async () => {
    setFinishing(true)
    try {
      if (choice && choice.kind !== 'catalog') {
        await switchTo(choice.model)
      } else if (choice?.kind === 'catalog' && download?.status === 'done') {
        // 名称匹配失败时按文件名前缀兜底找一次；找不到也不阻塞进入应用，
        // 用户在模型库里再点加载即可。
        const stem = choice.model.file.replace(/\.gguf$/i, '')
        const found = useModelsStore.getState().local.find((item) => item.name.startsWith(stem))
        if (found) await switchTo(found)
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
    if (download && download.status === 'running') {
      toast('info', '下载已在模型库后台继续，可在「解析下载」查看进度')
    }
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
    <div className="onboarding" data-tauri-drag-region onMouseDown={startTopBarDrag}>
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
              <span className="step__num">{index < step ? <CheckIcon size={12} /> : index + 1}</span>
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
              {hwFailed ? (
                <div className="onboarding-note" style={{ marginTop: 'var(--space-3)' }} role="alert">
                  硬件信息读取失败，可继续下一步（模型加载前会再次校验内存）。
                  <Button size="sm" variant="ghost" onClick={() => void ipc.hwProbe().then((info) => { setHw(info); setHwFailed(false) }).catch(() => setHwFailed(true))}>
                    重新读取
                  </Button>
                </div>
              ) : (
                <div className="onboarding-note" style={{ marginTop: 'var(--space-3)' }}>
                  预算 = 物理内存 − 系统预留 4 GB − 界面预算 {hw ? `${hw.memBudgetMib} MiB` : '220 MiB'} −
                  其他应用占用。模型加载前会再次校验，内存不足会给出可执行建议。
                </div>
              )}
              <div className="capability-row" style={{ marginTop: 'var(--space-3)' }}>
                <span className="chip">
                  <CpuIcon size={12} />
                  {hw?.arch ?? '检测中'}
                </span>
                <span className="chip">
                  <SparklesIcon size={12} />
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
                                : `${download.percent.toFixed(0)}%${download.speedBps ? ` · ${speedText(download.speedBps)}` : ''}${download.etaSecs ? ` · 剩余约 ${Math.ceil(download.etaSecs)} 秒` : ''}`}
                          </span>
                        </div>
                      </div>
                    ) : null}
                  </div>
                  {download?.status === 'running' && choice?.kind === 'catalog' ? (
                    <Button size="sm" variant="outline" onClick={cancelDownload}>
                      取消下载
                    </Button>
                  ) : (
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={download?.status === 'running'}
                      onClick={() => void downloadModel(recommended)}
                    >
                      <DownloadIcon size={12} />
                      下载
                    </Button>
                  )}
                </div>
              ) : null}

              {local.map((model) => (
                <BaseButton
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
                    <CheckIcon size={14} />
                  ) : null}
                </BaseButton>
              ))}

              {(external?.ollama ?? []).map((model) => (
                <BaseButton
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
                    <CheckIcon size={14} />
                  ) : null}
                </BaseButton>
              ))}

              {(external?.lmstudio ?? []).map((model) => (
                <BaseButton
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
                    <CheckIcon size={14} />
                  ) : null}
                </BaseButton>
              ))}

              {!recommended && local.length === 0 && (external?.ollama ?? []).length === 0 && (external?.lmstudio ?? []).length === 0 ? (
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
                <div className="onboarding-note">
                  点击「开始使用」后会启动内置引擎（首次加载可能需要一些时间）。可以随时在右上角切换模型或停止内置引擎。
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
