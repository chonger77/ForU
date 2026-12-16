import { describe, expect, it } from 'vitest'
import {
  allRepoFiles,
  filesOfGroup,
  groupDisplayName,
  modelDirName,
  normalizeFileGroups,
  representativeOfFile,
} from './ggufShards'

const groups = normalizeFileGroups(
  [
    'UD-IQ2_XXS/model-A3B-IQ2_XXS-00001-of-00002.gguf',
    'UD-IQ3_S/model-A3B-IQ3_S-00001-of-00002.gguf',
  ],
  [
    [
      'UD-IQ2_XXS/model-A3B-IQ2_XXS-00001-of-00002.gguf',
      'UD-IQ2_XXS/model-A3B-IQ2_XXS-00002-of-00002.gguf',
    ],
    ['UD-IQ3_S/model-A3B-IQ3_S-00001-of-00002.gguf'],
  ],
)

describe('GGUF 分片展示辅助', () => {
  it('缺 fileGroups 时退化为单文件组', () => {
    expect(normalizeFileGroups(['a.gguf', 'b.gguf'])).toEqual([['a.gguf'], ['b.gguf']])
  })

  it('按代表文件取回整组，按任一文件找回代表', () => {
    expect(filesOfGroup(groups, groups[0][0])).toHaveLength(2)
    expect(representativeOfFile(groups, groups[0][1])).toBe(groups[0][0])
    expect(representativeOfFile(groups, groups[1][0])).toBe(groups[1][0])
  })

  it('汇总全部实际文件', () => {
    expect(allRepoFiles(groups)).toHaveLength(3)
  })

  it('目录名去掉分片后缀，同组分片落到同一目录', () => {
    expect(modelDirName('UD-IQ2_XXS/model-A3B-IQ2_XXS-00001-of-00002.gguf'))
      .toBe('model-A3B-IQ2_XXS')
    expect(modelDirName('model-Q4_K_M.gguf')).toBe('model-Q4_K_M')
    expect(groupDisplayName(groups[0])).toBe('model-A3B-IQ2_XXS.gguf')
    expect(groupDisplayName(groups[1])).toBeUndefined()
  })
})
