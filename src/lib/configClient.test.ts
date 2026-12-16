// 配置中心前端逻辑测试。
//
// 验证「单一数据源」带来的收益：参数定义来自自动生成的 Schema，
// 前端不再硬编码默认值与下拉选项，校验规则与后端一致。

import { describe, expect, it } from 'vitest'
import {
  BUILTIN_PARAM_SCHEMAS,
  PARAM_SCHEMA_BY_ID,
  configClient,
  scopeChain,
  scopeKey,
  validateParam,
} from '../lib/configClient'

describe('参数 Schema（自动生成）', () => {
  it('参数 id 唯一', () => {
    const ids = BUILTIN_PARAM_SCHEMAS.map((schema) => schema.id)
    expect(new Set(ids).size).toBe(ids.length)
  })

  it('每个参数都有标签与类型', () => {
    for (const schema of BUILTIN_PARAM_SCHEMAS) {
      expect(schema.label.length, `${schema.id} 缺少标签`).toBeGreaterThan(0)
      expect(schema.valueType.length).toBeGreaterThan(0)
    }
  })

  it('下拉参数的默认值必定在选项列表中', () => {
    for (const schema of BUILTIN_PARAM_SCHEMAS) {
      if (schema.valueType !== 'select') continue
      const text =
        typeof schema.default === 'string' ? schema.default : String(schema.default)
      expect(
        schema.options.some((option) => option.value === text),
        `${schema.id} 的默认值 ${text} 不在选项中`,
      ).toBe(true)
    }
  })

  it('数值参数的默认值满足自身范围', () => {
    for (const schema of BUILTIN_PARAM_SCHEMAS) {
      if (schema.valueType !== 'number' && schema.valueType !== 'integer') continue
      if (schema.default === null) continue
      const value = schema.default as number
      if (schema.min !== undefined) expect(value).toBeGreaterThanOrEqual(schema.min)
      if (schema.max !== undefined) expect(value).toBeLessThanOrEqual(schema.max)
    }
  })

  it('敏感参数被标记且不进普通配置', () => {
    const sensitive = BUILTIN_PARAM_SCHEMAS.filter((schema) => schema.sensitive)
    expect(sensitive.length).toBeGreaterThan(0)
    for (const schema of sensitive) {
      expect(schema.id).toMatch(/key/i)
    }
  })

  it('按 id 可直接查到 Schema', () => {
    expect(PARAM_SCHEMA_BY_ID.temperature?.valueType).toBe('number')
    expect(PARAM_SCHEMA_BY_ID.temperature?.min).toBe(0)
    expect(PARAM_SCHEMA_BY_ID.temperature?.max).toBe(2)
    expect(PARAM_SCHEMA_BY_ID.reasoningEffort?.valueType).toBe('select')
  })
})

describe('作用域链', () => {
  it('默认链为 system → user', () => {
    expect(scopeChain()).toEqual(['system', 'user'])
  })

  it('含模型与工作区时按优先级排列', () => {
    const chain = scopeChain({
      module: 'model-library',
      modelId: 'm1',
      workspaceId: 'w1',
    })
    expect(chain).toEqual([
      'system',
      'module:model-library',
      'user',
      'model:m1',
      'workspace:w1',
    ])
  })

  it('构造带实例的作用域', () => {
    expect(scopeKey('model', 'abc')).toBe('model:abc')
    expect(scopeKey('user')).toBe('user')
  })
})

describe('参数校验（与后端规则一致）', () => {
  const temperature = PARAM_SCHEMA_BY_ID.temperature
  const effort = PARAM_SCHEMA_BY_ID.reasoningEffort

  it('合法值通过校验', () => {
    expect(validateParam(temperature, 0.7)).toEqual([])
    expect(validateParam(effort, 'auto')).toEqual([])
  })

  it('越界值被拒绝', () => {
    expect(validateParam(temperature, 5).length).toBeGreaterThan(0)
    expect(validateParam(temperature, -1).length).toBeGreaterThan(0)
  })

  it('null 视为不覆盖，永远合法', () => {
    expect(validateParam(temperature, null)).toEqual([])
    expect(validateParam(temperature, undefined)).toEqual([])
  })

  it('类型错误被拒绝', () => {
    expect(validateParam(temperature, 'hot').length).toBeGreaterThan(0)
    expect(validateParam(temperature, true).length).toBeGreaterThan(0)
  })

  it('非法下拉值被拒绝', () => {
    expect(validateParam(effort, 'turbo').length).toBeGreaterThan(0)
  })

  it('整数类型拒绝小数', () => {
    const maxTokens = PARAM_SCHEMA_BY_ID.maxTokens
    expect(validateParam(maxTokens, 4096)).toEqual([])
    expect(validateParam(maxTokens, 4096.5).length).toBeGreaterThan(0)
  })
})

describe('配置客户端', () => {
  it('导出了完整的 IPC 接口', () => {
    for (const method of [
      'schemas',
      'list',
      'listAll',
      'get',
      'resolve',
      'set',
      'setMany',
      'remove',
      'history',
      'export',
      'import',
      'secretGet',
      'secretSet',
      'secretDelete',
      'secretExists',
      'secretBackend',
      'secretStatus',
    ]) {
      expect(typeof (configClient as Record<string, unknown>)[method]).toBe('function')
    }
  })

  it('P1.1-C：导出了迁移诊断与恢复包接口', () => {
    for (const method of [
      'secretMigrationList',
      'secretMigrationStatus',
      'secretMigrationMarkRecovered',
      'secretMigrationReconcile',
      'secretIntegrityCheck',
      'secretIntegrityRepair',
      'secretRecoveryList',
      'secretRecoveryExport',
      'secretRecoveryImport',
    ]) {
      expect(typeof (configClient as Record<string, unknown>)[method]).toBe('function')
    }
  })
})
