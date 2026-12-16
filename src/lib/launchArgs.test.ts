import { describe, expect, it } from 'vitest'
import {
  findLaunchArg,
  formatLaunchArgs,
  parseLaunchArgs,
  removeLaunchArg,
  setLaunchArg,
} from './launchArgs'

describe('llama-server 附加参数编辑', () => {
  it('按空格切分，并保留引号内的空白与转义字符', () => {
    expect(parseLaunchArgs('--temp 1.0 --stop "你好 世界" --grammar C\\:\\:\\=file')).toEqual([
      '--temp', '1.0', '--stop', '你好 世界', '--grammar', 'C::=file',
    ])
    expect(parseLaunchArgs("  --top-p  0.95  'a b c'  ")).toEqual(['--top-p', '0.95', 'a b c'])
  })

  it('负数取值不会被误判成下一个开关', () => {
    const tokens = parseLaunchArgs('--seed -1 --temp 1.0')
    expect(findLaunchArg(tokens, '--seed')).toBe('-1')
    expect(findLaunchArg(tokens, '--temp')).toBe('1.0')
    expect(findLaunchArg(tokens, '--min-p')).toBeUndefined()
  })

  it('设置参数会替换旧值，删除会连同取值一起移除', () => {
    const original = parseLaunchArgs('--temp 0.7 --top-p 0.9 --seed -1')
    expect(formatLaunchArgs(setLaunchArg(original, '--temp', '1.0')))
      .toBe('--top-p 0.9 --seed -1 --temp 1.0')
    expect(formatLaunchArgs(removeLaunchArg(original, '--seed')))
      .toBe('--temp 0.7 --top-p 0.9')
  })

  it('格式化后可再次解析，空取值只保留开关本身', () => {
    const tokens = setLaunchArg([], '--stop', 'end of text')
    expect(formatLaunchArgs(tokens)).toBe('--stop "end of text"')
    expect(parseLaunchArgs(formatLaunchArgs(tokens))).toEqual(tokens)
    expect(formatLaunchArgs(setLaunchArg(tokens, '--stop', ''))).toBe('--stop')
  })
})
