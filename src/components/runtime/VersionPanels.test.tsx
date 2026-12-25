import { describe, expect, it } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import type { RuntimeInfo } from '../../lib/types'
import { VersionPanel } from './VersionPanel'
import { ExternalVersionPanel } from './ExternalVersionPanel'

const llamacpp: RuntimeInfo = {
  id: 'llamacpp',
  name: 'llama.cpp / llama-server',
  kind: 'bundled',
  installed: true,
  version: 'b13710 (1.2.0-dev)',
  latest: 'b13710',
  path: '/Users/xiaochonger/.foru/runtime/llama/llama-server',
  sizeBytes: 50 * 1024,
  note: '',
  canInstall: true,
  installMethod: '',
}

const ollama: RuntimeInfo = {
  id: 'ollama',
  name: 'Ollama 外部服务',
  kind: 'external',
  installed: true,
  version: '0.12.6',
  latest: 'v0.13.0',
  path: '/usr/local/bin/ollama',
  sizeBytes: 0,
  note: '',
  canInstall: false,
  installMethod: '',
}

const noop = () => {}

describe('VersionPanel', () => {
  it('does not repeat the engine identity, version or path shown in the main row', () => {
    const html = renderToStaticMarkup(
      <VersionPanel
        info={llamacpp}
        versions={[]}
        versionsLoading={false}
        versionError=""
        busyKey=""
        installProgress={null}
        versionDraft=""
        defaultVersion=""
        onDraftChange={noop}
        onInstall={noop}
        onReloadVersions={noop}
      />,
    )
    expect(html).not.toContain('rt-vsummary')
    expect(html).not.toContain('rt-vsummary__head')
    expect(html).not.toContain(`<strong>${llamacpp.name}</strong>`)
    expect(html).not.toContain(llamacpp.path)
    expect(html).not.toContain(llamacpp.version)
  })

  it('shows the progress card only while an install is running', () => {
    const html = renderToStaticMarkup(
      <VersionPanel
        info={llamacpp}
        versions={[]}
        versionsLoading={false}
        versionError=""
        busyKey="llamacpp:b13710"
        installProgress={{
          phase: 'prepare',
          percent: 0,
          received: 0,
          total: 0,
          speedBps: 0,
          message: '准备中',
        }}
        versionDraft=""
        defaultVersion=""
        onDraftChange={noop}
        onInstall={noop}
        onReloadVersions={noop}
      />,
    )
    expect(html).toContain('rt-vsummary')
    expect(html).toContain('准备中')
    expect(html).not.toContain('rt-vsummary__head')
    expect(html).not.toContain(`<strong>${llamacpp.name}</strong>`)
  })
})

describe('ExternalVersionPanel', () => {
  it('shows current version, upstream latest and update actions', () => {
    const html = renderToStaticMarkup(
      <ExternalVersionPanel
        info={ollama}
        currentVersion="0.12.6"
        reachable
        latestChecking={false}
        updating={false}
        restarting={false}
        installProgress={null}
        onDismissProgress={noop}
        onCheckLatest={noop}
        onProbe={noop}
        onUpdate={noop}
        onRestartService={noop}
        onOpenDownload={noop}
      />,
    )
    expect(html).toContain('0.12.6')
    expect(html).toContain('v0.13.0')
    expect(html).toContain('可更新')
    expect(html).toContain('更新到最新版')
    expect(html).toContain('检查最新版本')
    expect(html).toContain('打开官网下载')
    expect(html).not.toContain(ollama.name)
  })

  it('marks up-to-date and unknown versions honestly', () => {
    const upToDate = renderToStaticMarkup(
      <ExternalVersionPanel
        info={{ ...ollama, latest: 'v0.12.6' }}
        currentVersion="0.12.6"
        reachable
        latestChecking={false}
        updating={false}
        restarting={false}
        installProgress={null}
        onDismissProgress={noop}
        onCheckLatest={noop}
        onProbe={noop}
        onUpdate={noop}
        onRestartService={noop}
        onOpenDownload={noop}
      />,
    )
    expect(upToDate).toContain('已是最新')

    const unknown = renderToStaticMarkup(
      <ExternalVersionPanel
        info={{ ...ollama, version: '', installed: false }}
        currentVersion=""
        reachable={false}
        latestChecking={false}
        updating={false}
        restarting={false}
        installProgress={null}
        onDismissProgress={noop}
        onCheckLatest={noop}
        onProbe={noop}
        onUpdate={noop}
        onRestartService={noop}
        onOpenDownload={noop}
      />,
    )
    expect(unknown).toContain('未检测到')
    expect(unknown).toContain('版本未知')
  })

  it('shows Homebrew install method and brew upgrade guidance', () => {
    const html = renderToStaticMarkup(
      <ExternalVersionPanel
        info={{ ...ollama, version: '0.40.19', latest: '0.40.25', installMethod: 'homebrew' }}
        currentVersion="0.40.19"
        reachable
        latestChecking={false}
        updating={false}
        restarting={false}
        installProgress={null}
        onDismissProgress={noop}
        onCheckLatest={noop}
        onProbe={noop}
        onUpdate={noop}
        onRestartService={noop}
        onOpenDownload={noop}
      />,
    )
    expect(html).toContain('Homebrew')
    expect(html).toContain('通过 Homebrew 更新')
    expect(html).toContain('brew update &amp;&amp; brew upgrade ollama')
    expect(html).toContain('可更新 0.40.25')
    expect(html).not.toContain('ollama update</code> 执行')
    expect(html).toContain('无需手动重启')
  })

  it('offers one-click service restart when CLI is newer than the running service', () => {
    const html = renderToStaticMarkup(
      <ExternalVersionPanel
        info={{ ...ollama, version: '0.40.25', latest: '0.40.25', installMethod: 'homebrew' }}
        currentVersion="0.40.19"
        reachable
        latestChecking={false}
        updating={false}
        restarting={false}
        installProgress={null}
        onDismissProgress={noop}
        onCheckLatest={noop}
        onProbe={noop}
        onUpdate={noop}
        onRestartService={noop}
        onOpenDownload={noop}
      />,
    )
    expect(html).toContain('服务运行旧版')
    expect(html).toContain('本机 CLI 0.40.25')
    expect(html).toContain('重启服务生效')
    expect(html).not.toContain('通过 Homebrew 更新')
  })
})
