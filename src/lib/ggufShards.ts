/**
 * GGUF 分片集的展示辅助逻辑。
 *
 * 仓库里同一份量化常被拆成 `xxx-00001-of-00002.gguf` / `xxx-00002-of-00002.gguf`。
 * 后端解析时把它们归为一个可选变体（files[i] 是首片，fileGroups[i] 是全部分片），
 * 前端据此做到「一行一个模型、勾选整组、下载到同一目录」。
 */

const SHARD_SUFFIX = /-\d{1,5}-of-\d{1,5}$/i

/** 解析结果缺省 fileGroups 时退化为「每个文件一组」，兼容旧版后端。 */
export function normalizeFileGroups(files: string[], groups?: string[][]): string[][] {
  if (groups && groups.length === files.length) {
    return groups.map((group, index) => (group.length > 0 ? group : [files[index]]))
  }
  return files.map((file) => [file])
}

/** 可选变体（首片）→ 它实际包含的全部仓库文件。 */
export function filesOfGroup(groups: string[][], representative: string): string[] {
  return groups.find((group) => group[0] === representative) ?? [representative]
}

/** 实际仓库文件 → 它所属的可选变体（首片）。 */
export function representativeOfFile(groups: string[][], file: string): string {
  return groups.find((group) => group.includes(file))?.[0] ?? file
}

/** 所有实际仓库文件（用于本地命中检查、合计体积与文件明细）。 */
export function allRepoFiles(groups: string[][]): string[] {
  return groups.flat()
}

/** 模型目录名：去掉扩展名与分片后缀，保证同组分片落进同一个目录。 */
export function modelDirName(file: string): string {
  const base = file.split('/').pop() ?? file
  return base.replace(/\.gguf$/i, '').replace(SHARD_SUFFIX, '')
}

/** 分片组在 UI 上展示的规范文件名；单文件变体返回 undefined。 */
export function groupDisplayName(files: string[]): string | undefined {
  return files.length > 1 ? `${modelDirName(files[0])}.gguf` : undefined
}
