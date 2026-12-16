// 配置中心前端客户端。
//
// 职责：
// - 统一封装配置中心的 IPC 调用（不散落在页面组件里）。
// - 提供按分层优先级解析参数的便捷方法。
// - 参数的 id / 类型 / 默认值 / 范围 / 下拉选项来自自动生成的
//   `generated/config-schema.ts`（Rust 侧权威定义），前端不硬编码任何默认值。

import { invoke } from '@tauri-apps/api/core'
import {
  BUILTIN_PARAM_SCHEMAS,
  PARAM_SCHEMA_BY_ID,
  type ConfigScope,
  type ParamSchema,
} from './generated/config-schema'

export type { ConfigScope, ParamSchema }
export { BUILTIN_PARAM_SCHEMAS, PARAM_SCHEMA_BY_ID }

/** 一条配置项。 */
export interface ConfigEntry {
  scope: string
  key: string
  value: unknown
  schemaId: string
  updatedAt: number
}

/** 一条变更历史。 */
export interface ConfigHistoryEntry {
  id: number
  scope: string
  key: string
  oldValue: unknown
  newValue: unknown
  changedAt: number
  reason: string
}

/** 配置包（导入导出用）。 */
export interface ConfigBundle {
  formatVersion: number
  exportedAt: number
  entries: ConfigEntry[]
  /** 敏感配置的「已设置」标记，不含明文。 */
  secretsPresent: string[]
}

/** 字段级校验错误。 */
export interface ConfigValidationError {
  key: string
  message: string
}

/** 凭据存储后端（P1.1-B：系统钥匙串为唯一后端，无本地加密降级）。 */
export type SecretBackend = 'keychain' | 'unavailable'

/**
 * 单个凭据的状态（不返回明文）。
 * - configured：已设置且可读取
 * - not_configured：从未设置
 * - missing_credential：引用存在但钥匙串条目丢失
 * - corrupted：凭据损坏
 * - backend_unavailable：系统凭据服务不可用
 */
export type SecretStatus =
  | 'configured'
  | 'not_configured'
  | 'missing_credential'
  | 'corrupted'
  | 'backend_unavailable'

/** 构造带实例的作用域，如 `model:abc`。 */
export function scopeKey(scope: ConfigScope, instance?: string): string {
  return instance ? `${scope}:${instance}` : scope
}

/**
 * 分层优先级链（低 → 高）。
 *
 * 解析参数时从高到低回退：工作区 > 模型 > 用户 > 模块 > 系统 > Schema 默认值。
 */
export function scopeChain(options?: {
  module?: string
  modelId?: string
  workspaceId?: string
}): string[] {
  const chain: string[] = ['system']
  if (options?.module) chain.push(scopeKey('module', options.module))
  chain.push('user')
  if (options?.modelId) chain.push(scopeKey('model', options.modelId))
  if (options?.workspaceId) chain.push(scopeKey('workspace', options.workspaceId))
  return chain
}

/** 配置中心 IPC 封装。 */
export const configClient = {
  /** 全部参数 Schema。 */
  schemas: (): Promise<ParamSchema[]> => invoke<ParamSchema[]>('config_schemas'),

  /** 某作用域下的全部配置。 */
  list: (scope: string): Promise<ConfigEntry[]> =>
    invoke<ConfigEntry[]>('config_list', { scope }),

  /** 全部作用域的全部配置。 */
  listAll: (): Promise<ConfigEntry[]> => invoke<ConfigEntry[]>('config_list_all'),

  /** 读取单个值（不分层回退）。 */
  get: (scope: string, key: string): Promise<unknown | null> =>
    invoke<unknown | null>('config_get', { scope, key }),

  /** 按优先级链解析最终值。 */
  resolve: (scopes: string[], key: string): Promise<unknown> =>
    invoke<unknown>('config_resolve', { scopes, key }),

  /** 写入单个值（后端会按 Schema 校验）。 */
  set: (scope: string, key: string, value: unknown): Promise<unknown> =>
    invoke<unknown>('config_set', { scope, key, value }),

  /** 批量写入（后端先整体校验，任一非法则整批拒绝）。 */
  setMany: (scope: string, values: Array<[string, unknown]>): Promise<void> =>
    invoke<void>('config_set_many', { scope, values }),

  /** 删除（回落到 Schema 默认值）。 */
  remove: (scope: string, key: string): Promise<void> =>
    invoke<void>('config_delete', { scope, key }),

  /** 变更历史。 */
  history: (
    scope?: string,
    key?: string,
    limit?: number,
  ): Promise<ConfigHistoryEntry[]> =>
    invoke<ConfigHistoryEntry[]>('config_history', { scope, key, limit }),

  /** 导出配置包。 */
  export: (): Promise<ConfigBundle> => invoke<ConfigBundle>('config_export'),

  /** 导入配置包。 */
  import: (bundle: ConfigBundle): Promise<number> =>
    invoke<number>('config_import', { bundle }),

  /**
   * 读取敏感凭据明文。
   *
   * ⚠️ 仅供用户**主动**点击「查看/复制」时调用；普通页面初始化、列表渲染
   * 不得调用任何 secret 读取接口（包括 secretStatus），也不得把返回值存入
   * localStorage 或普通 store 持久化。
   */
  secretGet: (scope: string, key: string): Promise<string> =>
    invoke<string>('secret_get', { scope, key }),

  /** 写入敏感凭据（存系统钥匙串）。 */
  secretSet: (scope: string, key: string, value: string): Promise<void> =>
    invoke<void>('secret_set', { scope, key, value }),

  /** 删除敏感凭据。 */
  secretDelete: (scope: string, key: string): Promise<void> =>
    invoke<void>('secret_delete', { scope, key }),

  /** 敏感凭据是否已设置。 */
  secretExists: (scope: string, key: string): Promise<boolean> =>
    invoke<boolean>('secret_exists', { scope, key }),

  /**
   * P1.1-D（F-3）：显式首次生成 API Key。
   * 后端会在系统原生对话框中请求用户授权，且只在「从未配置过」时生成；
   * 已有 Key / 孤儿引用 / 曾配置 / 损坏 / 后端不可用一律拒绝。
   * 返回生成的新 Key 明文，仅在本次内存中用于展示/复制，不得持久化。
   */
  apiKeyGenerate: (): Promise<string> => invoke<string>('api_key_generate'),

  /** 当前凭据存储后端。 */
  secretBackend: (): Promise<SecretBackend> =>
    invoke<SecretBackend>('secret_backend'),

  /**
   * 凭据状态（只返回状态，不返回明文）。
   * ⚠️ 会访问系统钥匙串：仅在用户主动点击「检测凭据状态」等凭据管理操作时调用，
   * 不得放入普通页面的挂载/轮询/渲染流程。
   */
  secretStatus: (scope: string, key: string): Promise<SecretStatus> =>
    invoke<SecretStatus>('secret_status', { scope, key }),

  // ===== P1.1-C：迁移状态、一致性诊断与恢复包 =====

  /** 全部凭据迁移记录（不含明文）。 */
  secretMigrationList: (): Promise<MigrationRecord[]> =>
    invoke<MigrationRecord[]>('secret_migration_list'),

  /** 单条凭据的迁移状态。 */
  secretMigrationStatus: (scope: string, key: string): Promise<MigrationRecord | null> =>
    invoke<MigrationRecord | null>('secret_migration_status', { scope, key }),

  /** 用户重新配置后确认恢复完成。 */
  secretMigrationMarkRecovered: (scope: string, key: string): Promise<boolean> =>
    invoke<boolean>('secret_migration_mark_recovered', { scope, key }),

  /** 重新协调迁移状态（只读推断）。 */
  secretMigrationReconcile: (): Promise<number> =>
    invoke<number>('secret_migration_reconcile'),

  /** 凭据一致性诊断（只读，不返回明文）。 */
  secretIntegrityCheck: (): Promise<IntegrityReport> =>
    invoke<IntegrityReport>('secret_integrity_check'),

  /** 凭据一致性修复（仅明确授权且可证明安全的问题）。 */
  secretIntegrityRepair: (issueIds: string[]): Promise<RepairResult[]> =>
    invoke<RepairResult[]>('secret_integrity_repair', { issueIds }),

  /** 列出可导出的凭据（只含引用，不含明文）。 */
  secretRecoveryList: (): Promise<RecoveryCredentialInfo[]> =>
    invoke<RecoveryCredentialInfo[]>('secret_recovery_list'),

  /** 创建加密恢复包并返回导出的凭据数量。 */
  secretRecoveryExport: (password: string, path: string): Promise<number> =>
    invoke<number>('secret_recovery_export', { password, path }),

  /** 从恢复包导入凭据，返回逐条结果。 */
  secretRecoveryImport: (password: string, path: string): Promise<RecoveryRestoreItem[]> =>
    invoke<RecoveryRestoreItem[]>('secret_recovery_import', { password, path }),
}

/** 凭据迁移状态（与 Rust MigrationState 对齐）。 */
export type MigrationState =
  | 'pending'
  | 'in_progress'
  | 'secret_written'
  | 'verified'
  | 'reference_committed'
  | 'completed'
  | 'failed'
  | 'recovery_required'
  | 'legacy_incompatible'

export interface MigrationRecord {
  secretRef: string
  kind: 'user_api_key' | 'cli_api_key' | 'provider'
  state: MigrationState
  attempt: number
  lastError: string
  sourceKind: string
  hint: string
  createdAt: number
  updatedAt: number
  verifiedAt: number | null
  committedAt: number | null
}

export interface IntegrityIssue {
  id: string
  kind: string
  secretRef: string
  detail: string
  autoRepairable: boolean
}

export interface IntegrityReport {
  checkedAt: number
  backend: string
  referenceCount: number
  issues: IntegrityIssue[]
  healthy: boolean
}

export interface RepairResult {
  issueId: string
  repaired: boolean
  message: string
}

export interface RecoveryCredentialInfo {
  secretRef: string
  kind: string
}

export interface RecoveryRestoreItem {
  secretRef: string
  restored: boolean
  detail: string
}

/**
 * 按 Schema 校验一个值。返回错误消息数组，空数组表示通过。
 *
 * 与后端 `validate_value` 保持同一套规则，前端先拦一道、后端再兜一道。
 */
export function validateParam(schema: ParamSchema, value: unknown): string[] {
  const errors: string[] = []
  // null 视为「不覆盖」，永远合法。
  if (value === null || value === undefined) return errors

  switch (schema.valueType) {
    case 'boolean':
      if (typeof value !== 'boolean') errors.push('应为开关值')
      break
    case 'number':
    case 'integer': {
      if (typeof value !== 'number' || Number.isNaN(value)) {
        errors.push('应为数值')
        break
      }
      if (schema.valueType === 'integer' && !Number.isInteger(value)) {
        errors.push('应为整数')
      }
      if (schema.min !== undefined && value < schema.min) {
        errors.push(`不能小于 ${schema.min}`)
      }
      if (schema.max !== undefined && value > schema.max) {
        errors.push(`不能大于 ${schema.max}`)
      }
      break
    }
    case 'string':
    case 'textArea':
      if (typeof value !== 'string') errors.push('应为文本')
      break
    case 'stringArray':
      if (!Array.isArray(value) || value.some((item) => typeof item !== 'string')) {
        errors.push('应为字符串列表')
      }
      break
    case 'select': {
      const text = typeof value === 'string' ? value : String(value)
      if (schema.options.length > 0 && !schema.options.some((o) => o.value === text)) {
        errors.push(`「${text}」不是可选项`)
      }
      break
    }
  }
  return errors
}

/** 取某参数的权威默认值（来自 Rust 侧 Schema）。 */
export function defaultFor(key: string): unknown {
  return PARAM_SCHEMA_BY_ID[key]?.default
}
