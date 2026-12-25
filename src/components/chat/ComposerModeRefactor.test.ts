import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const read = (...parts: string[]) => readFileSync(resolve(__dirname, ...parts), 'utf8')

describe('对话 / Agent 模式重构结构断言', () => {
  it('普通态单卡、分组态二层框，上行是分组选择器', () => {
    const composer = read('Composer.tsx')
    expect(composer).toContain('className={`composer__deck${showGroupPicker ?')
    expect(composer).toContain('composer__inner')
    expect(composer).toContain('showGroupPicker ? <ComposerGroupPicker /> : null')
    expect(composer).toContain('<ComposerSeasonalDecor />')
    expect(composer).not.toContain('<ComposerFrostDecor />')
    expect(composer).not.toContain('<ComposerCompanion />')
    expect(composer).toContain('<ComposerThinking compact />')
    expect(composer).toContain('<ComposerAddMenu')
    expect(composer).not.toContain('<ComposerModeSwitch')
    expect(composer).not.toContain('<ComposerWorkspace')
    expect(composer).not.toContain('<ComposerAgentMode')
    expect(composer).not.toContain('<AgentContextBar')
    expect(composer).not.toContain('mode-dropdown')
  })

  it('四处主动新建入口改调辅助函数，store 内自动建会话路径不动', () => {
    for (const file of [
      '../../components/layout/Sidebar.tsx',
      '../../components/chat/ChatHeader.tsx',
      '../../App.tsx',
    ]) {
      expect(read(file)).toContain('createNewSession')
    }
    const sidebar = read('../../components/layout/Sidebar.tsx')
    expect(sidebar).toContain('createNewSession({ groupName: name })')
    // 新建会话一律不弹系统目录框：辅助函数里不得再引入 Tauri dialog。
    expect(read('../../lib/newSession.ts')).not.toContain('@tauri-apps/plugin-dialog')
  })

  it('右栏工作区 Tab 保留「重新启用 Agent」入口', () => {
    expect(read('../../components/layout/RightPanel.tsx')).toContain('重新启用 Agent')
  })
})
