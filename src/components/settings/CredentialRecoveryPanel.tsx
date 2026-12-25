// P1.1-C.7：凭据状态、一致性诊断与加密恢复包面板。
//
// 安全与 Keychain 治理约束：
// - 挂载/重渲染/切换设置标签页**不发起任何 IPC**，尤其不访问 Keychain；
//   所有凭据检测都必须由用户主动点击按钮触发。
// - 普通展示只使用不返回明文的接口；只有用户主动点击"复制"时才调用 secretGet。
// - 本组件不持久化任何真实凭据到 localStorage 或普通 store。
// - 恢复包密码只保存在组件内的瞬时 state，操作完成即清空，不写日志。
// - 用户拒绝授权/系统凭据服务不可用后立即终止当前操作，不自动重试；
//   再次点击按钮属于用户主动重试。

import { useState } from 'react'
import { open as openDialog, save as saveDialog } from '@tauri-apps/plugin-dialog'
import {
  configClient,
  type IntegrityReport,
  type MigrationRecord,
  type RecoveryCredentialInfo,
  type RecoveryRestoreItem,
  type SecretStatus,
} from '../../lib/configClient'
import { friendlyErrorMessage } from '../../lib/ipc'
import { useUiStore } from '../../stores/ui'
import { Badge, Button } from '../ui/primitives'
import { ConfirmDialog } from '../ui/Dialog'
import { BaseButton } from "../ui/BaseButton"

const STATUS_LABEL: Record<SecretStatus, { text: string; tone: 'success' | 'neutral' | 'warning' | 'danger' }> = {
  configured: { text: '已配置', tone: 'success' },
  not_configured: { text: '未配置', tone: 'neutral' },
  missing_credential: { text: '凭据丢失，需重新配置', tone: 'danger' },
  corrupted: { text: '凭据损坏，需重新配置', tone: 'danger' },
  backend_unavailable: { text: '系统凭据服务不可用', tone: 'warning' },
}

const MIGRATION_LABEL: Record<string, string> = {
  pending: '待迁移',
  in_progress: '迁移中',
  secret_written: '凭据已写入',
  verified: '已校验',
  reference_committed: '引用已登记',
  completed: '已完成',
  failed: '失败',
  recovery_required: '需恢复',
  legacy_incompatible: '旧数据不兼容',
}

const CREDENTIAL_ROWS = [
  { secretRef: 'user/apiKey', label: 'API Key' },
  { secretRef: 'user/cliApiKey', label: 'CLI 专用 Key' },
] as const

/** 状态到用户可见文案的纯映射（导出供测试直接验证，不依赖 DOM）。 */
export function credentialStatusLabel(status: SecretStatus) {
  return STATUS_LABEL[status]
}

/** 只有"凭据丢失"与"凭据损坏"才提示用户重新配置，绝不自动恢复。 */
export function needsCredentialRecovery(status: SecretStatus | null) {
  return status === 'missing_credential' || status === 'corrupted'
}

/** 未知状态原样显示，避免把迁移状态吞掉。 */
export function credentialMigrationLabel(state: string) {
  return MIGRATION_LABEL[state] ?? state
}

/**
 * 一次多条目凭据操作遇到该状态/结果时必须立即中止：
 * 用户拒绝授权或系统凭据服务不可用后不再探测后续条目，避免反复弹窗。
 */
export function shouldAbortCredentialOperation(status: SecretStatus | null | undefined) {
  return status === 'backend_unavailable'
}

/** 单个凭据的状态行（纯展示，不自行发起请求）。 */
function CredentialRow({
  secretRef,
  label,
  status,
  migration,
  checked,
  busy,
  onMarkRecovered,
}: {
  secretRef: string
  label: string
  status: SecretStatus | null
  migration: MigrationRecord | null
  checked: boolean
  busy: boolean
  onMarkRecovered: (secretRef: string) => void
}) {
  const info = status ? credentialStatusLabel(status) : null
  const needsRecovery = needsCredentialRecovery(status)

  return (
    <div className="cred-row">
      <div className="cred-row__head">
        <strong>{label}</strong>
        <span className="cred-row__ref mono">{secretRef}</span>
        {busy ? <Badge tone="neutral">检测中</Badge>
          : !checked ? <Badge tone="neutral">未检测</Badge>
          : info ? <Badge tone={info.tone}>{info.text}</Badge>
          : <Badge tone="warning">状态未知</Badge>}
      </div>
      {migration ? (
        <div className="cred-row__meta">
          迁移状态：{credentialMigrationLabel(migration.state)}
          {migration.lastError ? ` · ${migration.lastError}` : ''}
        </div>
      ) : null}
      {status === 'backend_unavailable' ? (
        <div className="cred-row__hint">
          系统凭据服务不可用或授权被拒绝，无法读取或保存密钥。请确认系统钥匙串已解锁、且 ForU 有访问权限后，主动点击上方按钮重试。
        </div>
      ) : null}
      {needsRecovery ? (
        <div className="cred-row__hint">
          该凭据曾配置过但当前不可读。系统不会自动生成新 Key；请在设置中重新填写并保存。
          {status === 'missing_credential' ? (
            <BaseButton
              className="cred-link"
              disabled={busy}
              onClick={() => onMarkRecovered(secretRef)}
            >
              已重新配置，确认恢复
            </BaseButton>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

/** 主面板：初始不发起任何 Keychain/IPC 访问，全部操作由用户主动触发。 */
export function CredentialRecoveryPanel() {
  const toast = useUiStore((s) => s.toast)
  const [statuses, setStatuses] = useState<Record<string, SecretStatus | null>>({})
  const [statusChecked, setStatusChecked] = useState(false)
  const [statusBusy, setStatusBusy] = useState(false)
  const [statusNotice, setStatusNotice] = useState<string | null>(null)

  const [report, setReport] = useState<IntegrityReport | null>(null)
  const [reportBusy, setReportBusy] = useState(false)
  const [reportNotice, setReportNotice] = useState<string | null>(null)

  const [migrations, setMigrations] = useState<MigrationRecord[]>([])
  const [reconcileBusy, setReconcileBusy] = useState(false)
  const [reconcileNotice, setReconcileNotice] = useState<string | null>(null)

  const [exportable, setExportable] = useState<RecoveryCredentialInfo[]>([])
  const [exportableBusy, setExportableBusy] = useState(false)
  const [exportableChecked, setExportableChecked] = useState(false)
  const [exportableNotice, setExportableNotice] = useState<string | null>(null)
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [pendingImport, setPendingImport] = useState<string | null>(null)
  const [lastRestore, setLastRestore] = useState<RecoveryRestoreItem[] | null>(null)

  const reloadMigrations = async () => {
    // 仅读取 SQLite 迁移记录表，不访问 Keychain。
    try {
      const migs = await configClient.secretMigrationList()
      setMigrations(migs)
    } catch {
      // 记录读取失败不影响当前状态展示。
    }
  }

  /** 用户主动检测凭据状态：逐条访问，遇到拒绝/不可用立即中止。 */
  const detectStatuses = async () => {
    setStatusBusy(true)
    setStatusNotice(null)
    const next: Record<string, SecretStatus | null> = {}
    try {
      for (const row of CREDENTIAL_ROWS) {
        const [scope, key] = row.secretRef.split('/')
        const status = await configClient.secretStatus(scope, key)
        next[row.secretRef] = status
        setStatuses({ ...next })
        if (shouldAbortCredentialOperation(status)) {
          setStatusNotice('检测已中止：系统凭据服务不可用或授权被拒绝，未继续探测后续条目。请主动重新检测。')
          setStatusChecked(true)
          return
        }
      }
      setStatusChecked(true)
      await reloadMigrations()
    } catch (error) {
      setStatusNotice(friendlyErrorMessage(error, '凭据状态检测失败：'))
    } finally {
      setStatusBusy(false)
    }
  }

  /** 用户主动确认恢复：不再自动追加 Keychain 读取。 */
  const handleMarkRecovered = async (secretRef: string) => {
    const [scope, key] = secretRef.split('/')
    setStatusBusy(true)
    setStatusNotice(null)
    try {
      const ok = await configClient.secretMigrationMarkRecovered(scope, key)
      if (ok) {
        toast('success', '已确认恢复')
        // 后端确认可读，直接本地更新为已配置，避免再读一次 Keychain。
        setStatuses((prev) => ({ ...prev, [secretRef]: 'configured' }))
        await reloadMigrations()
      } else {
        toast('error', '凭据仍不可读，无法确认')
      }
    } catch (error) {
      setStatusNotice(friendlyErrorMessage(error, '确认恢复失败：'))
    } finally {
      setStatusBusy(false)
    }
  }

  /** 用户主动发起一致性诊断；拒绝授权后后端会中止后续条目探测。 */
  const runIntegrityCheck = async () => {
    setReportBusy(true)
    setReportNotice(null)
    try {
      const rep = await configClient.secretIntegrityCheck()
      setReport(rep)
      if (rep.backend === 'unavailable') {
        setReportNotice('诊断已中止：系统凭据服务不可用或授权被拒绝，未继续探测后续条目。请主动重新诊断。')
      }
    } catch (error) {
      setReportNotice(friendlyErrorMessage(error, '一致性诊断失败：'))
    } finally {
      setReportBusy(false)
    }
  }

  /** 用户主动检查可导出凭据（会访问 Keychain，不自动触发）。 */
  const refreshExportable = async () => {
    setExportableBusy(true)
    setExportableNotice(null)
    try {
      setExportable(await configClient.secretRecoveryList())
      setExportableChecked(true)
    } catch (error) {
      setExportableNotice(friendlyErrorMessage(error, '读取可导出凭据失败：'))
    } finally {
      setExportableBusy(false)
    }
  }

  /** 用户主动重新协调迁移状态（读取凭据现状，失败不重试）。 */
  const handleReconcile = async () => {
    setReconcileBusy(true)
    setReconcileNotice(null)
    try {
      const updated = await configClient.secretMigrationReconcile()
      toast('success', `迁移状态协调完成：更新 ${updated} 条记录`)
      await reloadMigrations()
    } catch (error) {
      setReconcileNotice(friendlyErrorMessage(error, '协调迁移状态失败：'))
    } finally {
      setReconcileBusy(false)
    }
  }

  const handleExport = async () => {
    if (password.trim().length < 8) {
      toast('error', '恢复密码至少 8 个字符')
      return
    }
    const target = await saveDialog({
      title: '保存凭据恢复包',
      defaultPath: 'foru-recovery.json',
      filters: [{ name: '恢复包', extensions: ['json'] }],
    })
    if (!target) return
    setBusy(true)
    try {
      const count = await configClient.secretRecoveryExport(password, String(target))
      toast('success', `已导出 ${count} 条凭据（已加密）`)
      setPassword('')
    } catch (error) {
      setExportableNotice(friendlyErrorMessage(error, '导出失败：'))
    } finally {
      setBusy(false)
    }
  }

  /** 先选文件并确认将影响的条目，再执行导入；不会在用户确认前写入钥匙串。 */
  const chooseImport = async () => {
    if (password.trim().length < 8) {
      toast('error', '恢复密码至少 8 个字符')
      return
    }
    const picked = await openDialog({
      title: '选择凭据恢复包',
      filters: [{ name: '恢复包', extensions: ['json'] }],
      multiple: false,
    })
    if (typeof picked !== 'string') return
    setPendingImport(picked)
  }

  const handleImport = async () => {
    if (!pendingImport) return
    setBusy(true)
    setLastRestore(null)
    try {
      const results = await configClient.secretRecoveryImport(password, pendingImport)
      setLastRestore(results)
      const ok = results.filter((r) => r.restored).length
      toast('success', `恢复完成：${ok} 条已写入，${results.length - ok} 条跳过`)
      setPassword('')
      // 恢复后不自动探测凭据状态，避免连续触发授权弹窗；用户可主动重新检测。
    } catch (error) {
      setExportableNotice(friendlyErrorMessage(error, '恢复失败：'))
    } finally {
      setPendingImport(null)
      setBusy(false)
    }
  }

  const repairable = report?.issues.filter((i) => i.autoRepairable) ?? []

  return (
    <div className="cred-panel">
      <div className="cred-panel__intro">
        凭据统一存放在系统钥匙串，应用数据库只保存引用。打开设置页不会访问钥匙串；
        请在下方主动点击检测按钮，系统才会读取凭据状态。
      </div>

      <div className="cred-panel__section">
        <h3>凭据状态</h3>
        <div className="cred-panel__actions">
          <Button variant="outline" loading={statusBusy} onClick={() => void detectStatuses()}>
            {statusChecked ? '重新检测凭据状态' : '检测凭据状态'}
          </Button>
        </div>
        {statusNotice ? <div className="cred-row__hint">{statusNotice}</div> : null}
        {CREDENTIAL_ROWS.map((row) => (
          <CredentialRow
            key={row.secretRef}
            secretRef={row.secretRef}
            label={row.label}
            status={statuses[row.secretRef] ?? null}
            migration={migrations.find((m) => m.secretRef === row.secretRef) ?? null}
            checked={statusChecked}
            busy={statusBusy}
            onMarkRecovered={(ref) => void handleMarkRecovered(ref)}
          />
        ))}
      </div>

      <div className="cred-panel__section">
        <h3>一致性诊断</h3>
        <div className="cred-panel__actions">
          <Button variant="outline" loading={reportBusy} onClick={() => void runIntegrityCheck()}>
            {report ? '重新诊断' : '开始一致性诊断'}
          </Button>
        </div>
        {reportNotice ? <div className="cred-row__hint">{reportNotice}</div> : null}
        {report ? (
          <>
            <div className="cred-row__meta">
              后端：{report.backend} · 引用数：{report.referenceCount} ·
              <Badge tone={report.healthy ? 'success' : 'warning'}>
                {report.healthy ? '未发现问题' : `${report.issues.length} 项需关注`}
              </Badge>
            </div>
            {report.issues.map((issue) => (
              <div className="cred-issue" key={issue.id}>
                <div><Badge tone="warning">{issue.kind}</Badge> <span className="mono">{issue.secretRef}</span></div>
                <div className="cred-row__desc">{issue.detail}</div>
              </div>
            ))}
            {repairable.length > 0 ? (
              <Button variant="outline" loading={busy}
                onClick={() => void (async () => {
                  setBusy(true)
                  setReportNotice(null)
                  try {
                    const results = await configClient.secretIntegrityRepair(repairable.map((i) => i.id))
                    toast('success', `已修复 ${results.filter((r) => r.repaired).length} 项，请主动重新诊断确认`)
                  } catch (error) {
                    setReportNotice(friendlyErrorMessage(error, '修复失败：'))
                  } finally { setBusy(false) }
                })()}>
                安全修复（{repairable.length}）
              </Button>
            ) : null}
          </>
        ) : <div className="cred-row__meta">尚未诊断，点击上方按钮开始（会访问系统钥匙串）。</div>}
      </div>

      <div className="cred-panel__section">
        <h3>加密恢复包</h3>
        <div className="cred-row__desc">
          可主动导出当前凭据为加密文件，用于迁移到另一台设备或新版实例。
          恢复包用你设置的密码派生密钥（PBKDF2）并以 AES-256-GCM 加密；
          密码不会保存在文件里，请单独妥善保管。旧版 ForU 无法读取本恢复包。
        </div>
        <div className="cred-panel__actions">
          <Button variant="outline" loading={exportableBusy} onClick={() => void refreshExportable()}>
            检查可导出凭据
          </Button>
        </div>
        {exportableChecked ? (
          <div className="cred-row__meta">
            可导出：{exportable.length} 条凭据
            {exportable.length > 0 ? `（${exportable.map((item) => item.secretRef).join('、')}）` : ''}
          </div>
        ) : (
          <div className="cred-row__meta">创建恢复包前可先检查可导出凭据；从恢复包恢复无需先检查。</div>
        )}
        {exportableNotice ? <div className="cred-row__hint">{exportableNotice}</div> : null}
        <input
          className="input"
          type="password"
          aria-label="恢复包密码"
          placeholder="恢复包密码（至少 8 位）"
          value={password}
          onChange={(event) => setPassword(event.target.value)}
        />
        <div className="cred-panel__actions">
          <Button variant="outline" loading={busy} disabled={!exportableChecked || exportable.length === 0}
            onClick={() => void handleExport()}>创建恢复包</Button>
          <Button variant="outline" loading={busy} onClick={() => void chooseImport()}>从恢复包恢复</Button>
        </div>
        {lastRestore ? (
          <div className="cred-restore-results">
            {lastRestore.map((item) => (
              <div className="cred-row__meta" key={item.secretRef}>
                <span className="mono">{item.secretRef}</span>：{item.restored ? '已恢复' : '跳过'} · {item.detail}
              </div>
            ))}
          </div>
        ) : null}
      </div>

      <div className="cred-panel__section">
        <h3>迁移记录</h3>
        <div className="cred-row__desc">
          仅在主动点击时读取系统钥匙串，重新核对凭据现状并补齐迁移状态记录。
        </div>
        <div className="cred-panel__actions">
          <Button variant="outline" loading={reconcileBusy} onClick={() => void handleReconcile()}>
            重新协调迁移状态
          </Button>
        </div>
        {reconcileNotice ? <div className="cred-row__hint">{reconcileNotice}</div> : null}
        {migrations.length > 0 ? migrations.map((m) => (
          <div className="cred-row__meta" key={m.secretRef}>
            <span className="mono">{m.secretRef}</span>：{credentialMigrationLabel(m.state)}
          </div>
        )) : <div className="cred-row__meta">暂无迁移记录（点击检测或重新协调后加载）。</div>}
      </div>

      <ConfirmDialog
        open={pendingImport !== null}
        onOpenChange={(open) => { if (!open) setPendingImport(null) }}
        title="确认导入凭据恢复包"
        description={`将读取恢复包并写入本机钥匙串中缺失的凭据。当前本机已配置的凭据：${exportable.length > 0 ? exportable.map((item) => item.secretRef).join('、') : '无'}；与现有凭据不一致的条目会被跳过，不会覆盖。`}
        confirmText="开始恢复"
        destructive={false}
        tone="info"
        onConfirm={handleImport}
      />
    </div>
  )
}
