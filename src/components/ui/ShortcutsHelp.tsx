import { KeyboardIcon } from './icons'
import { Dialog } from './Dialog'

const GROUPS: Array<{ title: string; items: Array<{ keys: string[]; desc: string }> }> = [
  {
    title: '全局',
    items: [
      { keys: ['⌘', 'N'], desc: '新建对话（Windows / Linux：Ctrl+N）' },
      { keys: ['⌘', 'K'], desc: '搜索历史会话' },
      { keys: ['⌘', 'B'], desc: '收起 / 展开侧栏' },
      { keys: ['⌘', 'F'], desc: '在当前对话中查找消息' },
      { keys: ['⌘', ','], desc: '打开设置' },
      { keys: ['⌘', '?'], desc: '打开这份快捷键说明' },
      { keys: ['Esc'], desc: '关闭弹窗 / 浮层；无浮层时停止当前生成' },
    ],
  },
  {
    title: '输入与对话',
    items: [
      { keys: ['Enter'], desc: '发送（生成中则加入队列）' },
      { keys: ['Shift', 'Enter'], desc: '换行' },
      { keys: ['⌘', 'V'], desc: '粘贴文字或截图提问' },
      { keys: ['↑', '↓'], desc: '在弹出的菜单 / 列表中移动选择' },
      { keys: ['Tab'], desc: '在按钮与控件间移动焦点' },
    ],
  },
]

/** 快捷键总览：⌘? 打开，也可从设置页进入，避免快捷键只散落在少数 tooltip 里。 */
export function ShortcutsHelp({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="快捷键一览"
      icon={<KeyboardIcon size={20} />}
      width={520}
    >
      <div className="shortcuts-dialog__body">
        {GROUPS.map((group) => (
          <section key={group.title}>
            <h3>{group.title}</h3>
            <ul>
              {group.items.map((item) => (
                <li key={item.desc}>
                  <span>{item.desc}</span>
                  <span className="shortcuts-dialog__keys">
                    {item.keys.map((key) => <kbd key={key}>{key}</kbd>)}
                  </span>
                </li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    </Dialog>
  )
}
