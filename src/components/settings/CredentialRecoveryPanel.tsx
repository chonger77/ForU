// P1.1-C.7：凭据状态、一致性诊断与加密恢复包面板。
//
// 安全约束：
// - 普通渲染只使用 secretStatus / secretMigrationList / integrityCheck，
//   都不返回明文；只有用户主动点击"复制"时才调用 secretGet。
// - 本组件不持久化任何真实凭据到 localStorage 或普通 store。
// - 恢复包密码只保存在组件内的瞬时 state，操作完成即清空，不写日志。

import { useEffect, useState } from 'react'
import { open as openDialog, save as saveDialog } from '@tauri-apps/plugin-dialog'
import {
  configClient,
  type IntegrityReport,
  type MigrationRecord,
  type RecoveryRestoreItem,
  type SecretStatus,
} from '../../lib/configClient'
import { useUiStore } from '../../stores/ui'
import { Badge, Button } from '../ui/primitives'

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

/** 单个凭据的状态行。 */
function CredentialRow({ secretRef, label }: { secretRef: string; label: string }) {
  const [status, setStatus] = useState<SecretStatus | null>(null)
  const [migration, setMigration] = useState<MigrationRecord | null>(null)
  const [loading, setLoading] = useState(true)
  const toast = useUiStore((s) => s.toast)

  const refresh = () => {
    const [scope, key] = secretRef.split('/')
    setLoading(true)
    void Promise.all([
      configClient.secretStatus(scope, key).catch(() => null),
      configClient.secretMigrationStatus(scope, key).catch(() => null),
    ]).then(([st, mig]) => {
      setStatus(st)
      setMigration(mig)
      setLoading(false)
    })
  }

  useEffect(refresh, [secretRef])

  const info = status ? credentialStatusLabel(status) : null
  const needsRecovery = needsCredentialRecovery(status)

  return (
    <div className="cred-row">
      <div className="cred-row__head">
        <strong>{label}</strong>
        <span className="cred-row__ref mono">{secretRef}</span>
        {loading ? <Badge tone="neutral">检测中</Badge>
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
          系统凭据服务不可用，无法读取或保存密钥。请确认系统钥匙串已解锁、且 ForU 有访问权限后重试。
        </div>
      ) : null}
      {needsRecovery ? (
        <div className="cred-row__hint">
          该凭据曾配置过但当前不可读。系统不会自动生成新 Key；请在设置中重新填写并保存。
          {status === 'missing_credential' ? (
            <button
              className="cred-link"
              onClick={() => {
                const [scope, key] = secretRef.split('/')
                void configClient.secretMigrationMarkRecovered(scope, key).then((ok) => {
                  toast(ok ? 'success' : 'error', ok ? '已确认恢复' : '凭据仍不可读，无法确认')
                  refresh()
                })
              }}
            >
              已重新配置，确认恢复
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

/** 主面板。 */
export function CredentialRecoveryPanel() {
  const toast = useUiStore((s) => s.toast)
  const [report, setReport] = useState<IntegrityReport | null>(null)
  const [migrations, setMigrations] = useState<MigrationRecord[]>([])
  const [exportable, setExportable] = useState<{ secretRef: string }[]>([])
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [lastRestore, setLastRestore] = useState<RecoveryRestoreItem[] | null>(null)

  const refresh = () => {
    void Promise.all([
      configClient.secretIntegrityCheck().catch(() => null),
      configClient.secretMigrationList().catch(() => []),
      configClient.secretRecoveryList().catch(() => []),
    ]).then(([rep, migs, exp]) => {
      setReport(rep)
      setMigrations(migs)
      setExportable(exp)
    })
  }

  useEffect(refresh, [])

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
      toast('error', `导出失败：${String(error)}`)
    } finally {
      setBusy(false)
    }
  }

  const handleImport = async () => {
    if (password.trim().length < 8) {
      toast('error', '恢复密码至少 8 个字符')
      return
    }
    const picked = await openDialog({
      title: '选择凭据恢复包',
      filters: [{ name: '恢复包', extensions: ['json'] }],
      multiple: false,
    })
    if (!picked) return
    setBusy(true)
    setLastRestore(null)
    try {
      const results = await configClient.secretRecoveryImport(password, String(picked))
      setLastRestore(results)
      const ok = results.filter((r) => r.restored).length
      toast('success', `恢复完成：${ok} 条已写入，${results.length - ok} 条跳过`)
      setPassword('')
      refresh()
    } catch (error) {
      toast('error', `恢复失败：${String(error)}`)
    } finally {
      setBusy(false)
    }
  }

  const repairable = report?.issues.filter((i) => i.autoRepairable) ?? []

  return (
    <div className="cred-panel">
      <div className="cred-panel__intro">
        凭据统一存放在系统钥匙串，应用数据库只保存引用。以下只显示状态，不会在普通页面读取或保存真实密钥。
      </div>

      <div className="cred-panel__section">
        <h3>凭据状态</h3>
        <CredentialRow secretRef="user/apiKey" label="API Key" />
        <CredentialRow secretRef="user/cliApiKey" label="CLI 专用 Key" />
      </div>

      <div className="cred-panel__section">
        <h3>一致性诊断</h3>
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
                  try {
                    const results = await configClient.secretIntegrityRepair(repairable.map((i) => i.id))
                    toast('success', `已修复 ${results.filter((r) => r.repaired).length} 项`)
                    refresh()
                  } catch (error) {
                    toast('error', `修复失败：${String(error)}`)
                  } finally { setBusy(false) }
                })()}>
                安全修复（{repairable.length}）
              </Button>
            ) : null}
          </>
        ) : <div className="cred-row__meta">诊断加载中…</div>}
      </div>

      <div className="cred-panel__section">
        <h3>加密恢复包</h3>
        <div className="cred-row__desc">
          可主动导出当前凭据为加密文件，用于迁移到另一台设备或新版实例。
          恢复包用你设置的密码派生密钥（PBKDF2）并以 AES-256-GCM 加密；
          密码不会保存在文件里，请单独妥善保管。旧版 ForU 无法读取本恢复包。
        </div>
        <div className="cred-row__meta">可导出：{exportable.length} 条凭据</div>
        <input
          className="input"
          type="password"
          aria-label="恢复包密码"
          placeholder="恢复包密码（至少 8 位）"
          value={password}
          onChange={(event) => setPassword(event.target.value)}
        />
        <div className="cred-panel__actions">
          <Button variant="outline" loading={busy} disabled={exportable.length === 0}
            onClick={() => void handleExport()}>创建恢复包</Button>
          <Button variant="outline" loading={busy} onClick={() => void handleImport()}>从恢复包恢复</Button>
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

      {migrations.length > 0 ? (
        <div className="cred-panel__section">
          <h3>迁移记录</h3>
          {migrations.map((m) => (
            <div className="cred-row__meta" key={m.secretRef}>
              <span className="mono">{m.secretRef}</span>：{credentialMigrationLabel(m.state)}
            </div>
          ))}
        </div>
      ) : null}
    </div>
  )
}
