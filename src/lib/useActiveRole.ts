import { useMemo } from 'react'
import { getActiveRoleId, getRolePreset, type RolePreset } from './roles'

/** 角色选择回显：会话配置、全局设置、「+」菜单共用同一套匹配口径。 */
export function useActiveRole(systemPrompt: string | null | undefined): {
  roleId: string | null
  role: RolePreset | undefined
} {
  return useMemo(() => {
    const roleId = getActiveRoleId(systemPrompt)
    return { roleId, role: roleId ? getRolePreset(roleId) : undefined }
  }, [systemPrompt])
}
