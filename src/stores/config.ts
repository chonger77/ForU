// 配置中心状态。
//
// 统一持有「当前生效值」与「各作用域覆盖值」，页面组件只读这里，
// 不再各自读 localStorage、各自调 IPC、各自维护兜底默认值。

import { create } from 'zustand'
import {
  BUILTIN_PARAM_SCHEMAS,
  PARAM_SCHEMA_BY_ID,
  configClient,
  scopeChain,
  type ParamSchema,
} from '../lib/configClient'

/** 配置作用域（低 → 高优先级）。 */
export type Scope = 'system' | 'module' | 'user' | 'model' | 'workspace'

interface ConfigState {
  /** 全部参数 Schema。 */
  schemas: ParamSchema[]
  /** 各作用域的覆盖值：scope → (key → value)。 */
  overrides: Record<string, Record<string, unknown>>
  /** 当前生效值（按优先级链解析后的结果）：key → value。 */
  effective: Record<string, unknown>
  /** 当前上下文（决定优先级链）。 */
  context: { module?: string; modelId?: string; workspaceId?: string }
  loading: boolean
  error: string

  /** 加载全部配置。 */
  load: () => Promise<void>
  /** 设置上下文并重新解析。 */
  setContext: (context: ConfigState['context']) => Promise<void>
  /** 读取某参数的生效值。 */
  value: (key: string) => unknown
  /** 读取某参数的 Schema。 */
  schema: (key: string) => ParamSchema | undefined
  /** 写入配置（默认写 user 作用域）。 */
  set: (key: string, value: unknown, scope?: Scope, instance?: string) => Promise<void>
  /** 删除覆盖（回落到上一层）。 */
  reset: (key: string, scope?: Scope, instance?: string) => Promise<void>
}

function scopeLabel(scope: Scope, instance?: string): string {
  return instance ? `${scope}:${instance}` : scope
}

export const useConfigStore = create<ConfigState>((set, get) => ({
  schemas: BUILTIN_PARAM_SCHEMAS,
  overrides: {},
  effective: {},
  context: {},
  loading: false,
  error: '',

  load: async () => {
    set({ loading: true, error: '' })
    try {
      const entries = await configClient.listAll()
      const overrides: Record<string, Record<string, unknown>> = {}
      for (const entry of entries) {
        overrides[entry.scope] = overrides[entry.scope] ?? {}
        overrides[entry.scope][entry.key] = entry.value
      }
      set({ overrides })
      await resolveEffective(set, get)
    } catch (error) {
      set({ error: error instanceof Error ? error.message : String(error) })
    } finally {
      set({ loading: false })
    }
  },

  setContext: async (context) => {
    set({ context })
    await resolveEffective(set, get)
  },

  value: (key) => get().effective[key],

  schema: (key) => PARAM_SCHEMA_BY_ID[key],

  set: async (key, value, scope = 'user', instance) => {
    const target = scopeLabel(scope, instance)
    await configClient.set(target, key, value)
    await get().load()
  },

  reset: async (key, scope = 'user', instance) => {
    const target = scopeLabel(scope, instance)
    await configClient.remove(target, key)
    await get().load()
  },
}))

/** 按当前优先级链重新解析所有参数的生效值。 */
async function resolveEffective(
  set: (partial: Partial<ConfigState>) => void,
  get: () => ConfigState,
): Promise<void> {
  const chain = scopeChain(get().context)
  const overrides = get().overrides
  const effective: Record<string, unknown> = {}
  // 从高到低：先命中高优先级作用域的值，低优先级不覆盖。
  for (let index = chain.length - 1; index >= 0; index -= 1) {
    const scopeValues = overrides[chain[index]]
    if (!scopeValues) continue
    for (const [key, value] of Object.entries(scopeValues)) {
      if (!(key in effective)) effective[key] = value
    }
  }
  // 未被任何作用域覆盖的参数回落到 Schema 默认值。
  for (const schema of BUILTIN_PARAM_SCHEMAS) {
    if (!(schema.id in effective)) effective[schema.id] = schema.default
  }
  set({ effective })
}
