/**
 * IPC mock 模块：视觉基准截图与交互回归测试共用同一份假后端。
 *
 * 契约（踩过的坑，改动时注意）：
 *   - `model_external` 必须含 ollama / lmstudio 数组，否则模型选择器崩溃；
 *   - 消息走 `session_detail`（返回 { session, messages }），且 boot_state.openSessionId 需指向存在的会话；
 *   - invoke 回调签名是 `v(args?.id, args)`，服务身份要从 `args.config.id` 取。
 */
/* ------------------------------------------------------------------ mock 数据 */
const ENGINE = {
  state: 'ready', backend: 'ollama', modelId: 'qwen3.5:4b-mlx', modelName: 'qwen3.5:4b-mlx',
  message: null,
  capabilities: { tools: true, modelTools: true, vision: true, abort: true, streaming: true, reasoning: false, toolsExec: true },
  retries: 0,
  phase: 'ready', phaseLabel: '运行中', activeCtx: 32768, loadingStage: null, loadingTotal: null,
}
const ENGINE_LOADING = {
  ...ENGINE, state: 'loading', phase: 'loading', phaseLabel: '加载中',
  message: '正在加载权重到内存', loadingStage: 3, loadingTotal: 4, loadingSinceMs: Date.now() - 8000,
}
const PHASES = {
  ready: { phase: 'ready', label: '运行中', detail: '服务与模型就绪' },
  notStarted: { phase: 'notStarted', label: '服务未启动', detail: '端口 11434 无响应' },
  stopped: { phase: 'stopped', label: '已停止', detail: '引擎已停止' },
}
const SETTINGS = {
  behaviorMode: 'native', numCtx: 0, temperature: 0.7, topP: 0.95, maxTokens: 4096,
  reasoningEffort: 'high', thinkingEnabled: true, systemPrompt: '', quickPrompts: [], language: 'zh', theme: 'dark',
  autoStart: false, offlineTimeoutMin: 30, autoRecommend: true,
}
const SESSIONS = [
  { id: 's1', title: '帮我梳理本地模型的选型思路', createdAt: 1764000000000, updatedAt: 1764100000000, modelId: 'qwen3.5:4b-mlx' },
  { id: 's2', title: 'Rust 里 Arc 与 Rc 的区别', createdAt: 1763900000000, updatedAt: 1763950000000, modelId: 'qwen3.5:4b-mlx' },
  { id: 's3', title: '把这段错误处理重构一下', createdAt: 1763800000000, updatedAt: 1763850000000, modelId: 'qwen3.5:4b-mlx' },
]
/** Agent 任务列表：用于任务页列表态与侧栏 Dock 角标的视觉回归。 */
const TASKS = [
  { id: 't1', title: '为登录模块补充单元测试', createdAt: 1764100000000, updatedAt: 1764190000000,
    modelId: 'qwen3.5:4b-mlx', goal: '为登录模块补充单元测试并全部通过', status: 'waiting_approval',
    statusReason: 'approval_pending', statusUpdatedAt: 1764190000000, activeTurnId: 'turn-1',
    messageCount: 12, lastMessage: '准备写入 tests/login.test.ts，请确认授权' },
  { id: 't2', title: '审查 src/ 并发问题', createdAt: 1764080000000, updatedAt: 1764180000000,
    modelId: 'qwen3.5:4b-mlx', goal: '审查 src/ 下的并发问题并给出修复建议', status: 'running',
    statusReason: null, statusUpdatedAt: 1764180000000, activeTurnId: 'turn-2',
    messageCount: 8, lastMessage: '正在检查 shared state 的读写路径' },
  { id: 't3', title: '整理发布说明', createdAt: 1764000000000, updatedAt: 1764100000000,
    modelId: null, goal: '把最近 20 条提交整理成发布说明', status: 'completed',
    statusReason: null, statusUpdatedAt: 1764100000000, activeTurnId: null,
    messageCount: 5, lastMessage: 'CHANGELOG.md 已更新' },
  { id: 't4', title: '升级依赖', createdAt: 1763900000000, updatedAt: 1764000000000,
    modelId: 'qwen3.5:4b-mlx', goal: '升级前端依赖并修复 breaking changes', status: 'failed',
    statusReason: 'process_interrupted', statusUpdatedAt: 1764000000000, activeTurnId: null,
    messageCount: 21, lastMessage: '构建失败：类型不兼容' },
]
const MODELS = [
  { id: 'local:qwen3.5-4b-mlx', name: 'Qwen3.5-4B-MLX', path: '/Users/x/.foru/models/qwen3.5-4b-mlx', sizeBytes: 2_400_000_000, format: 'mlx', paramsB: 4, quant: '4bit', source: 'local', installed: true, addedAt: 1764100000000, hasProjector: true },
  { id: 'local:qwen3-8b-gguf', name: 'Qwen3-8B-GGUF', path: '/Users/x/.foru/models/qwen3-8b-q4.gguf', sizeBytes: 5_100_000_000, format: 'gguf', paramsB: 8, quant: 'Q4_K_M', source: 'local', installed: true, addedAt: 1764000000000, repo: 'Qwen/Qwen3-8B' },
  { id: 'local:llama3.1-8b', name: 'Llama-3.1-8B-Instruct', path: '/Users/x/.foru/models/llama31-8b.gguf', sizeBytes: 4_900_000_000, format: 'gguf', paramsB: 8, quant: 'Q4_K_M', source: 'local', installed: true, addedAt: 1763900000000 },
  { id: 'local:qwen2.5-7b-st', name: 'Qwen2.5-7B-Instruct', path: '/Users/x/.foru/models/qwen2.5-7b', sizeBytes: 15_200_000_000, format: 'safetensors', paramsB: 7, quant: 'BF16', source: 'local', installed: true, addedAt: 1763800000000 },
  { id: 'local:phi3-mini-onnx', name: 'Phi-3-mini-ONNX', path: '/Users/x/.foru/models/phi3-mini-onnx', sizeBytes: 2_300_000_000, format: 'onnx', paramsB: 3.8, quant: 'INT4', source: 'local', installed: true, addedAt: 1763700000000 },
]
const CATALOG = [
  { id: 'cat-qwen3-8b', name: 'Qwen3-8B', repo: 'Qwen/Qwen3-8B-GGUF', file: 'qwen3-8b-q4_k_m.gguf', sizeGb: 5.1, quant: 'Q4_K_M', paramsB: 8, description: '通用对话与推理均衡，中文表现优秀', tierGb: 8, expectedSha256: null },
  { id: 'cat-qwen3coder', name: 'Qwen3-Coder-30B', repo: 'Qwen/Qwen3-Coder-GGUF', file: 'qwen3-coder-30b-q4.gguf', sizeGb: 18.4, quant: 'Q4_K_M', paramsB: 30, description: '代码生成与仓库级补全，适合编程任务', tierGb: 24, expectedSha256: null },
  { id: 'cat-gemma3-4b', name: 'Gemma-3-4B', repo: 'google/gemma-3-4b-it', file: 'gemma-3-4b-it-q4.gguf', sizeGb: 2.6, quant: 'Q4_K_M', paramsB: 4, description: '轻量多模态，支持图文输入', tierGb: 8, expectedSha256: null },
  { id: 'cat-deepseek-r1', name: 'DeepSeek-R1-Distill-7B', repo: 'deepseek-ai/DeepSeek-R1-Distill-Qwen-7B', file: 'deepseek-r1-7b-q4.gguf', sizeGb: 4.7, quant: 'Q4_K_M', paramsB: 7, description: '强推理蒸馏模型，数学与逻辑见长', tierGb: 8, expectedSha256: null },
  { id: 'cat-qwen3-0.6b', name: 'Qwen3-0.6B', repo: 'Qwen/Qwen3-0.6B-GGUF', file: 'qwen3-0.6b-q8.gguf', sizeGb: 0.6, quant: 'Q8_0', paramsB: 0.6, description: '极小体积，低配机器与快速草稿', tierGb: 4, expectedSha256: null },
]
const ONLINE = [
  { id: 'on-1', name: 'Qwen2.5-Coder-7B-Instruct', repo: 'Qwen/Qwen2.5-Coder-7B-Instruct-GGUF', source: 'hf', paramsB: 7, file: 'qwen2.5-coder-7b-q4_k_m.gguf', downloads: 128000, likes: 920, updatedAt: '2026-10-12', tags: ['code', 'conversational', 'gguf'] },
  { id: 'on-2', name: 'Llama-3.2-3B-Instruct', repo: 'meta-llama/Llama-3.2-3B-Instruct', source: 'modelscope', paramsB: 3, file: 'llama-3.2-3b-q4.gguf', downloads: 86000, likes: 640, updatedAt: '2026-09-28', tags: ['conversational', 'light', 'gguf'] },
  { id: 'on-3', name: 'Qwen2.5-VL-7B-Instruct', repo: 'Qwen/Qwen2.5-VL-7B-Instruct-GGUF', source: 'hf', paramsB: 7, file: 'qwen2.5-vl-7b-q4.gguf', downloads: 45000, likes: 510, updatedAt: '2026-10-02', tags: ['vision', 'multimodal', 'gguf'] },
  { id: 'on-4', name: 'DeepSeek-R1-Distill-Qwen-14B', repo: 'deepseek-ai/DeepSeek-R1-Distill-Qwen-14B', source: 'modelscope', paramsB: 14, file: 'deepseek-r1-14b-q4.gguf', downloads: 72000, likes: 880, updatedAt: '2026-08-19', tags: ['conversational', 'gguf'] },
  { id: 'on-5', name: 'Gemma-3-27B-it', repo: 'google/gemma-3-27b-it', source: 'hf', paramsB: 27, file: 'gemma-3-27b-q4.gguf', downloads: 33000, likes: 470, updatedAt: '2026-09-05', tags: ['vision', 'conversational', 'gguf'] },
  { id: 'on-6', name: 'Phi-3.5-mini-instruct', repo: 'microsoft/Phi-3.5-mini-instruct', source: 'hf', paramsB: 3.8, file: 'phi-3.5-mini-q4.gguf', downloads: 29000, likes: 320, updatedAt: '2026-07-22', tags: ['light', 'conversational', 'gguf'] },
]
const TRACES = [
  { id: 'req-001', sessionId: 's1', modelId: 'qwen3.5:4b-mlx', backend: 'ollama', behaviorMode: 'native',
    optionsSummary: '未覆盖（沿用模型默认）', hasSystem: false, hasTools: false, messageCount: 1,
    startedAtMs: 1764000000000, ttftMs: 820, durationMs: 53480, promptTokens: 23,
    completionTokens: 1782, thinkingChars: 0, finished: 'done', error: null },
  { id: 'req-002', sessionId: 's1', modelId: 'qwen3.5:4b-mlx', backend: 'ollama', behaviorMode: 'native',
    optionsSummary: 'temperature=0.7', hasSystem: true, hasTools: true, messageCount: 4,
    startedAtMs: 1764000600000, ttftMs: 1240, durationMs: 22100, promptTokens: 1820,
    completionTokens: 640, thinkingChars: 512, finished: 'done', error: null },
  { id: 'req-003', sessionId: 's2', modelId: 'qwen3.5:4b-mlx', backend: 'ollama', behaviorMode: 'native',
    optionsSummary: '未覆盖', hasSystem: false, hasTools: false, messageCount: 2,
    startedAtMs: 1764001200000, ttftMs: 0, durationMs: 3100, promptTokens: 96,
    completionTokens: 0, thinkingChars: 0, finished: 'error', error: '连接被拒绝：引擎已停止' },
]
const RUNTIMES = [
  { id: 'llamacpp', name: 'llama.cpp', kind: 'bundled', installed: true, version: 'b8100', latest: 'b8100',
    path: '/Applications/ForU.app/llama-server', sizeBytes: 18400000, note: '内置运行时', canInstall: false, installMethod: '' },
  { id: 'mlx', name: 'MLX', kind: 'python', installed: true, version: '0.32.5', latest: '0.32.5',
    path: '~/.foru/runtime/mlx-venv', sizeBytes: 1_200_000_000, note: 'Apple Silicon 专用', canInstall: true, installMethod: '' },
  { id: 'mlx-vlm', name: 'MLX-VLM', kind: 'python', installed: true, version: '0.8.4', latest: '0.8.4',
    path: '~/.foru/runtime/mlx-venv/bin/mlx_vlm.server', sizeBytes: 186000000, note: '视觉与新架构后端', canInstall: true, installMethod: '' },
  { id: 'onnx', name: 'ONNX Runtime', kind: 'python', installed: false, version: '', latest: '0.20.0',
    path: '', sizeBytes: 0, note: '通用 CPU 推理', canInstall: true, installMethod: '' },
  { id: 'ollama', name: 'Ollama 外部服务', kind: 'external', installed: false, version: '', latest: '',
    path: '', sizeBytes: 0, note: 'Connection refused: tcp connect 127.0.0.1:11434: connection refused (os error 61)', canInstall: false, installMethod: '' },
]
/** 架构支持清单（mock）：覆盖「两者都有」「仅 mlx-vlm 有」两种形态。 */
const ARCHS = [
  { modelType: 'minicpm5_moe', mlxLm: false, mlxVlm: true, backend: 'mlx-vlm', vlmOnly: true },
  { modelType: 'qwen3_vl', mlxLm: false, mlxVlm: true, backend: 'mlx-vlm', vlmOnly: true },
  { modelType: 'qwen3', mlxLm: true, mlxVlm: false, backend: 'mlx-lm', vlmOnly: false },
  { modelType: 'llama', mlxLm: true, mlxVlm: false, backend: 'mlx-lm', vlmOnly: false },
  { modelType: 'gemma4', mlxLm: true, mlxVlm: true, backend: 'mlx-lm', vlmOnly: false },
]
const RUNTIME_VERSIONS = Array.from({ length: 10 }, (_, i) => {
  const build = 13418 - i
  return { version: `b${build}`, build, releasedAt: '2026-12-17' }
})
const RUNTIME_CONFIG = {
  pipIndex: 'auto', pipCustom: '', githubProxy: '', hfPreferMirror: false,
  mistralrsVersion: 'v0.9.5', mlxVersion: '', mlxVlmVersion: '0.8.4', onnxVersion: '0.20.0', autoCheck: false, lastCheckAt: '',
}
const SERVICES = {
  ollama: { running: true, url: 'http://127.0.0.1:11434', version: '0.40.17', models: ['qwen3.5:4b-mlx', 'llama3.1:8b'] },
  lmstudio: { running: false, url: 'http://127.0.0.1:1234/v1', version: '', models: [] },
}
const BOOT = { onboardingDone: true, crashRecovered: false, openSessionId: 's1', recoveredDraft: null, activeModelId: 'qwen3.5:4b-mlx' }

const MIRROR_CATEGORIES = [
  { id: 'homebrew', label: 'Homebrew', desc: 'brew 安装包与更新源', recommended: 'ustc', official: 'official' },
  { id: 'github', label: 'GitHub', desc: '仓库 / Release / Raw 加速网关', recommended: 'gh-proxy-com', official: 'official' },
  { id: 'python', label: 'Python / uv', desc: 'pip 与 uv 包索引', recommended: 'tsinghua', official: 'official' },
  { id: 'node', label: 'Node.js', desc: 'npm / pnpm 注册表', recommended: 'npmmirror', official: 'official' },
  { id: 'rust', label: 'Rust', desc: 'crates.io 索引与下载', recommended: 'rsproxy', official: 'official' },
  { id: 'go', label: 'Go', desc: 'GOPROXY 模块代理', recommended: 'goproxy-cn', official: 'official' },
  { id: 'huggingface', label: 'Hugging Face', desc: '模型与数据集下载', recommended: 'hf-mirror', official: 'official' },
]
const MIRROR_PRESETS = [
  { id: 'official', category: 'homebrew', label: '官方源', note: '官方', home: 'https://formulae.brew.sh', probe: 'https://formulae.brew.sh', values: {} },
  { id: 'ustc', category: 'homebrew', label: '中科大 USTC', note: '教育网', home: 'https://mirrors.ustc.edu.cn', probe: 'https://mirrors.ustc.edu.cn/brew.git', values: {} },
  { id: 'official', category: 'github', label: '官方源', note: '直连', home: 'https://github.com', probe: 'https://github.com', values: {} },
  { id: 'gh-proxy-com', category: 'github', label: 'gh-proxy.com', note: '公益加速', home: 'https://gh-proxy.com', probe: 'https://gh-proxy.com', values: { GIT_GITHUB_PROXY: 'https://gh-proxy.com' } },
  { id: 'official', category: 'python', label: '官方源', note: 'PyPI', home: 'https://pypi.org', probe: 'https://pypi.org', values: {} },
  { id: 'tsinghua', category: 'python', label: '清华大学', note: '教育网', home: 'https://pypi.tuna.tsinghua.edu.cn', probe: 'https://pypi.tuna.tsinghua.edu.cn/simple', values: {} },
  { id: 'official', category: 'node', label: '官方源', note: 'npmjs', home: 'https://registry.npmjs.org', probe: 'https://registry.npmjs.org', values: {} },
  { id: 'npmmirror', category: 'node', label: 'npmmirror', note: '国内', home: 'https://registry.npmmirror.com', probe: 'https://registry.npmmirror.com', values: {} },
  { id: 'official', category: 'rust', label: '官方源', note: 'crates.io', home: 'https://crates.io', probe: 'https://crates.io', values: {} },
  { id: 'rsproxy', category: 'rust', label: 'rsproxy.cn', note: '国内', home: 'https://rsproxy.cn', probe: 'https://rsproxy.cn', values: {} },
  { id: 'official', category: 'go', label: '官方源', note: 'proxy.golang.org', home: 'https://proxy.golang.org', probe: 'https://proxy.golang.org', values: {} },
  { id: 'goproxy-cn', category: 'go', label: 'goproxy.cn', note: '国内', home: 'https://goproxy.cn', probe: 'https://goproxy.cn', values: {} },
  { id: 'official', category: 'huggingface', label: '官方源', note: 'huggingface.co', home: 'https://huggingface.co', probe: 'https://huggingface.co', values: {} },
  { id: 'hf-mirror', category: 'huggingface', label: 'hf-mirror.com', note: '国内', home: 'https://hf-mirror.com', probe: 'https://hf-mirror.com', values: {} },
]
const MIRROR_CONFIG = {
  homebrew: 'ustc', github: 'gh-proxy-com', python: 'tsinghua', node: 'npmmirror',
  rust: 'rsproxy', go: 'goproxy-cn', huggingface: 'hf-mirror', custom: {}, shellPath: '',
  manageShell: true, manageGit: true, manageBrewRemote: true, syncRuntime: true,
  noAutoUpdate: true, noEnvHints: true, gitSshRewrite: false, autoAccelerateLinks: true,
}
const MIRROR_STATUS = {
  shellPath: '/Users/developer/.zshrc', shellExists: true, managedBlock: true, gitManaged: true,
  brewInstalled: true, brewPrefix: '/opt/homebrew', brewRemotes: {}, effectiveEnv: {},
  config: MIRROR_CONFIG, appliedAt: '', backupCount: 0, restoredAt: '',
}
const MIRROR_PREVIEW = '# 托管区块（示例）\nexport HTTPS_PROXY=https://gh-proxy.com'
const MIRROR_BOOTSTRAP = {
  catalog: { categories: MIRROR_CATEGORIES, presets: MIRROR_PRESETS, links: [] },
  status: MIRROR_STATUS,
  cache: { path: '/Users/developer/Library/Caches/Homebrew', exists: true, bytes: 2147483648, fileCount: 128, note: '' },
  cacheError: '',
}

/** 预览用的示例缩略图（内联 SVG，避免依赖外部资源）。 */
const THUMB_SVG = `data:image/svg+xml;utf8,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 100">'
  + '<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1">'
  + '<stop offset="0" stop-color="#6d8cff"/><stop offset="1" stop-color="#31c8a8"/></linearGradient></defs>'
  + '<rect width="160" height="100" fill="url(#g)"/>'
  + '<rect x="16" y="18" width="128" height="10" rx="5" fill="rgba(255,255,255,.85)"/>'
  + '<rect x="16" y="40" width="96" height="8" rx="4" fill="rgba(255,255,255,.6)"/>'
  + '<rect x="16" y="58" width="112" height="8" rx="4" fill="rgba(255,255,255,.45)"/>'
  + '</svg>',
)}`

/** 附件预览时按文件名返回的示例文本。 */
const ATTACHMENT_TEXTS = {
  '设计稿说明.md': '# 设计稿说明\n\n## 交互要点\n\n1. 输入框支持拖入文件，单文件一张卡片\n2. 卡片展示缩略图、文件名与体积\n3. 点击卡片在应用内预览内容\n\n```ts\nconst card = <FileCard name={name} />\n```\n',
  'main.rs': 'fn main() {\n    let total = 4_200_000_000usize;\n    println!("download {total} bytes");\n}\n',
  '数据集.csv': 'model,size_gb,quant\nqwen3-8b,5.1,Q4_K_M\nqwen3.5-4b,2.4,4bit\nllama3.1-8b,4.9,Q4_K_M\n',
}

const buildMock = (engine, extra = {}) => `
(() => {
  const MOCK = ${JSON.stringify({ ENGINE: engine, PHASES, SETTINGS, SESSIONS, TASKS, MODELS, CATALOG, ONLINE, TRACES, RUNTIMES, RUNTIME_VERSIONS, ARCHS, RUNTIME_CONFIG, SERVICES, BOOT, MIRROR_BOOTSTRAP, MIRROR_STATUS, MIRROR_PREVIEW })};
  if (${JSON.stringify(extra.tasksWorkspace ?? '')}) localStorage.setItem('foru-tasks-workspace', ${JSON.stringify(extra.tasksWorkspace ?? '')});
  const TASK_ROWS = ${JSON.stringify(extra.tasks ?? [])};
  const defs = {
    boot_state: MOCK.BOOT, engine_status: MOCK.ENGINE,
    engine_diagnose_phase: MOCK.PHASES.ready,
    settings_get: MOCK.SETTINGS, settings_set: MOCK.SETTINGS,
    diagnostics_traces: MOCK.TRACES, diagnostics_logs: ['[mock] 应用启动完成'], engine_logs: ['[mock] 引擎就绪'],
    diagnostics_selfcheck: { generatedAt: '2026-12-08T08:00:00Z', appVersion: '0.1.0', arch: 'arm64',
      hw: { memoryGb: 16, cpuCores: 8, gpu: 'Apple M-series' }, dataDir: '~/.foru', dbOk: true,
      sessions: 3, messages: 24, models: 3, engine: MOCK.ENGINE, ollamaAvailable: true, lmstudioAvailable: false,
      logs: ['[mock] 应用启动完成'], checks: [{ ok: true, name: 'Ollama 服务', detail: '0.40.17 运行中' }] },
    diagnostics_export: { generatedAt: '2026-12-08T08:00:00Z', settings: MOCK.SETTINGS },
    task_list: (query, args) => {
      const q = String(args?.query ?? '').trim().toLowerCase();
      const status = args?.status ?? null;
      const rows = TASK_ROWS.filter((t) => (!status || t.status === status)
        && (!q || (t.goal + ' ' + t.title + ' ' + (t.lastMessage || '')).toLowerCase().includes(q)));
      return rows.slice(args?.offset ?? 0, (args?.offset ?? 0) + (args?.limit ?? 100));
    },
    task_detail: (id) => {
      const summary = TASK_ROWS.find((t) => t.id === id) || TASK_ROWS[0];
      return { summary, messages: [],
        config: { workspacePath: '/Users/developer/Desktop/flower-shop', agentMode: true,
          agentPermission: 'edit', agentAutoApprove: false, temperature: 0.7 } };
    },
    task_status: (id) => {
      const t = TASK_ROWS.find((row) => row.id === id) || TASK_ROWS[0];
      return { taskId: t.id, status: t.status, statusReason: t.statusReason,
        statusUpdatedAt: t.statusUpdatedAt, activeTurnId: t.activeTurnId };
    },
    task_approval_list: { items: [], hasMore: false, nextCursor: null },
    task_approval_has_pending: false,
    task_activity_list: { items: [], hasMore: false, nextCursor: null },
    task_file_change_list: { items: [], hasMore: false, nextCursor: null },
    task_restore_history: [],
    session_list: MOCK.SESSIONS, session_create: MOCK.SESSIONS[0],
    session_detail: { session: MOCK.SESSIONS[0], messages: ${JSON.stringify(extra.messages ?? [])} },
    set_open_session: null, session_fork: MOCK.SESSIONS[0], session_rename: MOCK.SESSIONS[0],
    session_delete: null, session_delete_many: 0, session_generate_title: '对话标题',
    chat_get_draft: '', chat_set_draft: null,
    attachment_list: [], attachment_add: null, attachment_remove: null, attachment_clear: null,
    // 真实命令名是 attachments_list（会话内已索引的附件）。
    attachments_list: () => window.__MOCK_ATTACHMENTS__,
    library_list: [
      { id: 'lib1', name: '产品需求文档.md', path: '/Users/x/.foru/library/a1.md', mime: 'text/markdown',
        sizeBytes: 24576, source: '/Users/x/Desktop/产品需求文档.md', createdAt: 1764100000000 },
      { id: 'lib2', name: '竞品调研.pdf', path: '/Users/x/.foru/library/a2.pdf', mime: 'application/pdf',
        sizeBytes: 1327104, source: '/Users/x/Desktop/竞品调研.pdf', createdAt: 1764050000000 },
    ],
    library_import: [], library_remove: null,
    library_use: { id: 'att-lib1', sessionId: 's1', name: '产品需求文档.md', path: '/Users/x/.foru/library/a1.md',
      mime: 'text/markdown', sizeBytes: 24576, createdAt: 1764100000000, chunkCount: 3 },
    github_accel_get: { enabled: false, gateway: null, gateways: [] },
    github_accel_set: null, github_accel_test: [],
    mirror_bootstrap: MOCK.MIRROR_BOOTSTRAP, mirror_status: MOCK.MIRROR_STATUS,
    mirror_plan: { shellPath: MOCK.MIRROR_STATUS.shellPath, shellName: '.zshrc', envLines: [], removals: [], shellSnippet: '', gitSnippet: '', gitFileSnippet: '', brewCommands: [], conflicts: [], preview: MOCK.MIRROR_PREVIEW, needsRestartShell: true },
    mirror_cache_scan: MOCK.MIRROR_BOOTSTRAP.cache,
    mirror_probe: (urls) => (Array.isArray(urls) ? urls : []).map((url) => ({ url, ok: true, latencyMs: 1978, status: 200, error: '' })),
    mirror_config_get: { autoAccelerateLinks: true, github: 'fast', custom: {} },
    mirror_catalog: { presets: [{ category: 'github', id: 'fast', values: { GIT_GITHUB_PROXY: 'https://gh-proxy.com' } }] },
    mirrors_get: { pip: 'auto', npm: 'auto', brew: 'auto', git: 'auto' }, mirrors_set: null, mirrors_test: [],
    model_list: MOCK.MODELS, model_scan: MOCK.MODELS, model_catalog: MOCK.CATALOG,
    catalog_search: (query) => MOCK.ONLINE.filter((m) => !query || (m.name + ' ' + m.repo + ' ' + m.tags.join(' ')).toLowerCase().includes(String(query).toLowerCase())),
    model_recommend: { recommended: MOCK.CATALOG[0], recommendedTierGb: 8, usableGb: 10.4 },
    model_external: { ollama: MOCK.SERVICES.ollama.models.map((n) => ({ id: n, name: n, source: 'ollama', sizeBytes: 0 })), lmstudio: [] },
    session_config_get: { temperature: 0.7, topP: 0.95, maxTokens: 4096, reasoningEffort: 'high',
      systemPrompt: '', numCtx: 0, behaviorMode: 'native',
      workspacePath: ${JSON.stringify(extra.workspacePath ?? '')},
      agentMode: ${extra.workspacePath ? 'true' : 'false'} },
    workspace_scan: (_id, args) => {
      const path = String(args?.path ?? '')
      return {
      path,
      name: path.split('/').filter(Boolean).pop() || 'workspace',
      fileCount: 53, totalBytes: 1780000, truncated: false,
      keyFiles: ['package.json', '.gitignore', 'index.html', 'package-lock.json', 'vite.config.js'],
      ruleFiles: [],
      }
    },
    workspace_create_rules: { created: true, message: '已生成 AGENTS.md' },
    workspace_memory_get: { path: '/Users/developer/Desktop/flower-shop/.foru/MEMORY.md', content: '# 项目记忆\\n', entries: [] },
    workspace_memory_set: { ok: true, path: '/Users/developer/Desktop/flower-shop/.foru/MEMORY.md', bytes: 12 },
    checkpoint_list: [], worktree_list: [],
    onboarding_state: { done: true },
    service_status: { running: true, url: 'http://127.0.0.1:11434' },
    provider_list: [{ id: 'ollama', name: 'Ollama', preset: 'ollama', protocol: 'ollama', baseUrl: 'http://127.0.0.1:11434', configured: true, builtin: true },
      { id: 'lmstudio', name: 'LM Studio', preset: 'lmstudio', protocol: 'openai', baseUrl: 'http://127.0.0.1:1234/v1', configured: true, builtin: true }],
    // connected=true 时模拟「Ollama 已运行且已拉取模型」——真实用户的主路径。
    // 注意：invoke 会把 (args?.id, args) 传给函数，服务身份要从 args.config.id 取。
    provider_service_status: (id, args) => ((args?.config?.id ?? id) === 'ollama'
      ? { id: 'ollama', running: ${extra.connected ? 'true' : 'false'}, canStart: true, owned: false, installed: true,
          modelsLoaded: ${extra.connected ? 'true' : 'false'},
          message: ${extra.connected ? "''" : "'未检测到 Ollama 服务，请确认已启动。'"} }
      : { id: 'lmstudio', running: false, canStart: false, owned: false, installed: false, modelsLoaded: false, message: '' }),
    provider_models: (id, args) => ((args?.config?.id ?? id) === 'ollama' && ${extra.connected ? 'true' : 'false'}
      ? ${JSON.stringify(MODELS.filter((m) => m.source === 'local').map((m) => ({
        id: `ollama:${m.name.toLowerCase()}`, name: m.name, source: 'ollama', format: m.format,
        quant: m.quant, sizeBytes: m.sizeBytes, installed: true,
      })))}
      : []),
    provider_service_start: { id: 'ollama', running: true, canStart: true, owned: true, installed: true, modelsLoaded: false, message: '' },
    provider_service_stop: { id: 'ollama', running: false, canStart: true, owned: true, installed: true, modelsLoaded: false, message: '' },
    hw_probe: { memoryGb: 16, arch: 'arm64', cpuCores: 8, gpu: 'Apple M-series' },
    runtime_config_get: MOCK.RUNTIME_CONFIG, runtime_config_set: MOCK.RUNTIME_CONFIG,
    runtime_list: MOCK.RUNTIMES, runtime_check_updates: MOCK.RUNTIMES,
    runtime_versions: (id) => MOCK.RUNTIME_VERSIONS,
    runtime_probe_service: (id) => ({ id, reachable: false, modelCount: 0, version: '', message: 'Connection refused: tcp connect 127.0.0.1:11434 (os error 61)' }),
    runtime_install: (id) => MOCK.RUNTIMES.find((item) => item.id === id) ?? MOCK.RUNTIMES[0],
    runtime_restart_service: (id) => ({ id, reachable: true, modelCount: 0, version: MOCK.RUNTIMES.find((r) => r.id === id)?.version || '', message: '服务已重启' }),
    runtime_arch_support: MOCK.ARCHS,
    chat_get_draft: '',
  };
  window.__MOCK_CALLS__ = [];
  window.__MOCK_ATTACHMENTS__ = [
    { id: 'att1', sessionId: 's1', name: '设计稿说明.md', path: '/Users/x/Desktop/设计稿说明.md',
      mime: 'text/markdown', sizeBytes: 8192, createdAt: 1764000000000, chunkCount: 4 },
    { id: 'att2', sessionId: 's1', name: '竞品调研.pdf', path: '/Users/x/Desktop/竞品调研.pdf',
      mime: 'application/pdf', sizeBytes: 1327104, createdAt: 1764000100000, chunkCount: 0 },
    { id: 'att3', sessionId: 's1', name: 'main.rs', path: '/Users/x/Desktop/main.rs',
      mime: 'text/x-rust', sizeBytes: 2048, createdAt: 1764000200000, chunkCount: 2 },
    { id: 'att4', sessionId: 's1', name: '界面截图.png', path: '/Users/x/Desktop/界面截图.png',
      mime: 'image/png', sizeBytes: 340000, createdAt: 1764000300000, chunkCount: 0 },
    { id: 'att5', sessionId: 's1', name: '数据集.csv', path: '/Users/x/Desktop/数据集.csv',
      mime: 'text/csv', sizeBytes: 51200, createdAt: 1764000400000, chunkCount: 3 },
  ];
  window.__TAURI_INTERNALS__ = window.__TAURI_INTERNALS__ || {};
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = window.__TAURI_EVENT_PLUGIN_INTERNALS__ || { unregisterListener: () => {} };
  window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
    window.__MOCK_CALLS__.push(cmd);
    if (cmd === 'chat_send') {
      window.__chatStream = { turnId: args.turnId, callback: args.onEvent.id, index: 0 }
      return await new Promise((resolve) => { window.__finishChatStream = resolve })
    }
    // 引用资料库条目后，该条目会进入当前会话的附件集合（与真实后端一致）。
    if (cmd === 'library_use') {
      window.__MOCK_ATTACHMENTS__ = [...window.__MOCK_ATTACHMENTS__, defs.library_use];
      return defs.library_use;
    }
    // 缩略图 / 预览：返回内联示例图与示例文本。
    if (cmd === 'image_data_url') return ${JSON.stringify(THUMB_SVG)};
    if (cmd === 'attachment_read_text') {
      const p = String(args?.path ?? '');
      const name = p.split('/').pop() ?? '';
      return ${JSON.stringify(ATTACHMENT_TEXTS)}[name] ?? ('# ' + name + '\\n\\n（示例文本内容）\\n');
    }
    if (cmd === 'open_local_file') return null;
    // 下载事件流：第一次走到「已下载」终态，第二次（重新下载）走到「下载中」，
    // 且后端给出的是新的 taskId —— 用来验证前端是否在同一行里重跑。
    if (cmd === 'download_start') {
      const ch = args.onEvent;
      const req = args.req || {};
      const fileName = req.fileName || (req.files && req.files[0]) || 'model.gguf';
      window.__DL_SEQ__ = (window.__DL_SEQ__ || 0) + 1;
      const taskId = 'mock-task-' + window.__DL_SEQ__;
      const total = 4200000000;
      let index = 0;
      const send = (event, data) => ch.id({ index: index++, message: { event, data } });
      send('starting', { taskId, fileName });
      send('started', { taskId, fileName, total });
      if (window.__DL_SEQ__ === 1) {
        send('progress', { taskId, fileName, percent: 46, received: 1932000000, total, speedBps: 12400000, etaSecs: 183 });
        send('done', { taskId, fileName, sizeBytes: total, modelId: 'mock:qwen3-8b' });
      } else {
        send('progress', { taskId, fileName, percent: 0, received: 0, total, speedBps: 0, etaSecs: null });
      }
      return taskId;
    }
    if (cmd in defs) { const v = defs[cmd]; return typeof v === 'function' ? v(args?.id, args) : v }
    return [];
  };
  window.__TAURI_INTERNALS__.transformCallback = (cb) => cb;
  window.__emitChatEvent = (event, data = {}) => {
    const s = window.__chatStream
    s.callback({ index: s.index++, message: { event, data: { ...data, meta: { turnId: s.turnId } } } })
  };
})();
`

export {
  ENGINE, ENGINE_LOADING, PHASES, SETTINGS, SESSIONS, TASKS, MODELS, TRACES,
  RUNTIMES, RUNTIME_CONFIG, SERVICES, BOOT, buildMock,
}
