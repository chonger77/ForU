import { describe, expect, it } from 'vitest'
import { baseModelName, basenameOf, canonicalRepoUrl, displayModelName, downloadOriginUrl, formatBytes, formatGb, modelDisplayName, modelOriginUrl, previewText, quantLabel, shortModelName } from './utils'

describe('shortModelName', () => {
  it('keeps Ollama namespace:tag fully visible', () => {
    // 回归：旧实现用 /^[^:]+:/ 把 gemma4: 误当成外部服务前缀剥掉，只剩 e4b-mlx。
    expect(shortModelName('gemma4:e4b-mlx')).toBe('gemma4:e4b-mlx')
    expect(shortModelName('qwen2.5:7b-instruct')).toBe('qwen2.5:7b-instruct')
    expect(shortModelName('library/llama3.2:1b')).toBe('library/llama3.2:1b')
  })

  it('strips only known source markers and gguf suffix', () => {
    expect(shortModelName('ollama:gemma4:e4b-mlx')).toBe('gemma4:e4b-mlx')
    expect(shortModelName('lmstudio:model.gguf')).toBe('model')
    expect(shortModelName('qwen2.5-7b.Q4_K_M.gguf')).toBe('qwen2.5-7b.Q4_K_M')
  })

  it('collapses duplicated local dir/filename without hurting distinct paths', () => {
    // 实测顶栏冗余：local:MiniCPM5-2B-Q4_K_M/MiniCPM5-2B-Q4_K_M.gguf
    expect(shortModelName('local:MiniCPM5-2B-Q4_K_M/MiniCPM5-2B-Q4_K_M.gguf'))
      .toBe('MiniCPM5-2B-Q4_K_M')
    expect(shortModelName('local:gemma-4-12b-it-Q4_K_M/gemma-4-12b-it-Q4_K_M.gguf'))
      .toBe('gemma-4-12b-it-Q4_K_M')
    // 目录名与文件名不同（如 HF 缓存）时必须保留路径以便区分。
    expect(shortModelName('local:hf:org/some-repo.gguf')).toBe('hf:org/some-repo')
    expect(shortModelName('local:models/Qwen3-8B.gguf')).toBe('models/Qwen3-8B')
    // 无路径的正常名字不受影响。
    expect(shortModelName('local:Qwen3-8B.gguf')).toBe('Qwen3-8B')
  })

  it('handles empty input', () => {
    expect(shortModelName(null)).toBe('未选择模型')
    expect(shortModelName('')).toBe('未选择模型')
    expect(shortModelName(undefined)).toBe('未选择模型')
  })

  it('removes GGUF shard suffixes everywhere, including chat headers', () => {
    // 聊天消息头部直接调 shortModelName；只改模型卡片兜不住这些入口。
    expect(shortModelName('Qwen4-35B-A3B-UD-IQ2_XXS-00001-of-00002.gguf'))
      .toBe('Qwen4-35B-A3B-UD-IQ2_XXS')
    expect(shortModelName('local:Qwen4-35B-A3B-UD-IQ2_XXS-00002-of-00002.gguf'))
      .toBe('Qwen4-35B-A3B-UD-IQ2_XXS')
    // 非分片的名字（含 ollama tag）不能被误伤。
    expect(shortModelName('Qwen4-35B-A3B-of-00002')).toBe('Qwen4-35B-A3B-of-00002')
  })
})

describe('displayModelName', () => {
  it('strips shard and quant for dense chat headers', () => {
    expect(displayModelName('Qwen4-35B-A3B-UD-IQ2_XXS-00001-of-00002.gguf'))
      .toBe('Qwen4-35B-A3B-UD')
    expect(displayModelName('Spark-X2.6-4B-Q4_K_M/Spark-X2.6-4B-Q4_K_M-00001-of-00002.gguf'))
      .toBe('Spark-X2.6-4B')
    expect(displayModelName('Spark-X2.6-4B-Q4_K_M-00001-of-00002.gguf'))
      .toBe('Spark-X2.6-4B')
    expect(displayModelName('qwen2.5:7b-instruct')).toBe('qwen2.5:7b-instruct')
  })
})

describe('baseModelName / modelDisplayName', () => {
  it('strips the quant suffix only when it matches the record quant', () => {
    expect(baseModelName('Spark-X2.6-4B-Q4_K_M', 'Q4_K_M')).toBe('Spark-X2.6-4B')
    expect(baseModelName('Qwen3-4B-Instruct.Q6_K.gguf', 'Q6_K')).toBe('Qwen3-4B-Instruct')
    // 量化与名称后缀不一致时保持原样，避免误伤正常名字。
    expect(baseModelName('Qwen2.5-7B-Instruct', 'Q4_K_M')).toBe('Qwen2.5-7B-Instruct')
    expect(baseModelName('Spark-X2.6-4B', null)).toBe('Spark-X2.6-4B')
  })

  it('strips split suffix and quant so the card title shows only the model body', () => {
    // 截图场景：本地卡片曾用完整文件名当标题，量化已在徽标展示、分片纯属存储细节。
    expect(baseModelName('Qwen4-35B-A3B-UD-IQ2_XXS-00001-of-00002.gguf', 'IQ2_XXS'))
      .toBe('Qwen4-35B-A3B-UD')
    // 无分片、量化带点分隔时同样只去末尾一致的那段。
    expect(baseModelName('Spark-X2.6-4B-Q4_K_M-00002-of-00003.gguf', 'Q4_K_M'))
      .toBe('Spark-X2.6-4B')
    // 量化与末尾标记不一致时不能误伤分片之外的内容。
    expect(baseModelName('Model-35B-IQ2_XXS-00001-of-00002.gguf', 'Q4_K_M'))
      .toBe('Model-35B-IQ2_XXS')
    expect(baseModelName('Model-35B-IQ2_XXS-00001-of-00002.gguf', null))
      .toBe('Model-35B-IQ2_XXS')
  })

  it('prefers the local file name so same-repo quants stay distinguishable', () => {
    expect(modelDisplayName({
      name: 'unsloth/Spark-GGUF',
      path: '/models/Spark-X2.6-4B-Q4_K_M/Spark-X2.6-4B-Q4_K_M.gguf',
      quant: 'Q4_K_M',
    })).toBe('Spark-X2.6-4B')
    // HF 缓存快照目录是 commit sha，不能当名字；回退到仓库名。
    expect(modelDisplayName({
      name: 'mlx-community/Qwen3-4B-MLX-4bit',
      path: '/cache/models--mlx-community--Qwen3-4B/snapshots/0123456789abcdef0123456789abcdef01234567',
      quant: null,
    })).toBe('mlx-community/Qwen3-4B-MLX-4bit')
  })
})

describe('previewText', () => {
  it('strips markdown and flattens whitespace', () => {
    expect(previewText('这是一个 **粗体** 的\n长文本')).toBe('这是一个 粗体 的 长文本')
  })

  it('limits length with ellipsis', () => {
    const long = '一'.repeat(100)
    const out = previewText(long)
    expect(out.length).toBe(61)
    expect(out.endsWith('…')).toBe(true)
  })

  it('handles empty input', () => {
    expect(previewText(null)).toBe('暂无消息')
    expect(previewText('  ')).toBe('暂无消息')
  })
})

describe('source links', () => {
  it('prefers the exact pasted URL over a canonical repo URL', () => {
    expect(downloadOriginUrl({
      repo: 'mlx-community/Inkling-2-Mini-MLX-Affine',
      source: 'hf',
      originUrl: 'https://hf-mirror.com/mlx-community/Inkling-2-Mini-MLX-Affine/tree/main',
    })).toBe('https://hf-mirror.com/mlx-community/Inkling-2-Mini-MLX-Affine/tree/main')
  })

  it('falls back to a canonical repo URL for catalog downloads', () => {
    expect(canonicalRepoUrl('mlx-community/Inkling-2-Mini-MLX-Affine', 'hf'))
      .toBe('https://huggingface.co/mlx-community/Inkling-2-Mini-MLX-Affine')
    expect(canonicalRepoUrl('Qwen/Qwen3-4B-MLX', 'modelscope'))
      .toBe('https://www.modelscope.cn/models/Qwen/Qwen3-4B-MLX')
  })

  it('does not invent links for manually imported local models', () => {
    expect(modelOriginUrl({
      id: 'local:model.gguf',
      source: 'local',
      path: '/models/model.gguf',
      quant: null,
      paramsB: null,
      format: 'gguf',
      sizeBytes: null,
      sha256: null,
      addedAt: 1,
      name: 'model.gguf',
    })).toBeNull()
  })
})

describe('quantLabel', () => {
  it('extracts the last quant token from a gguf filename', () => {
    expect(quantLabel('Qwen3.5-9B-Uncensored-HauHauCS-Aggressive-Q4_K_M.gguf')).toBe('Q4_K_M')
    expect(quantLabel('Qwen3.5-9B-Uncensored-HauHauCS-Aggressive-Q8_0.gguf')).toBe('Q8_0')
    expect(quantLabel('model-Q5_K_S.gguf')).toBe('Q5_K_S')
    expect(quantLabel('model-IQ2_XXS.gguf')).toBe('IQ2_XXS')
    expect(quantLabel('model-bf16.gguf')).toBe('BF16')
  })

  it('uses the last token when a filename contains several number-like segments', () => {
    // 分片名里的 00001-of-00002 不应被当成量化；末尾 Q6_K 才是。
    expect(quantLabel('Qwen3-8B-Q6_K-00001-of-00002.gguf')).toBe('Q6_K')
  })

  it('returns null for files without a recognizable quant', () => {
    expect(quantLabel('config.json')).toBeNull()
    expect(quantLabel('model.safetensors')).toBeNull()
  })
})

describe('basenameOf', () => {
  it('returns the last path segment', () => {
    expect(basenameOf('sub/dir/Q4_K_M.gguf')).toBe('Q4_K_M.gguf')
    expect(basenameOf('Q4_K_M.gguf')).toBe('Q4_K_M.gguf')
  })
})

describe('formatBytes', () => {
  it('与 macOS Finder 同口径：十进制 + 与 ByteCountFormatter 相同的小数位', () => {
    // 真机核对过 macOS ByteCountFormatter(.file) 的输出：
    // 8,071,295,264 → 8.07 GB、3,543,441,312 → 3.54 GB、22,689,394,176 → 22.69 GB。
    // 旧实现除 1024 却标 GB，显示 7.5 GB / 3.3 GB，比 Finder 少 7%。
    expect(formatBytes(8_071_295_264)).toBe('8.07 GB')
    expect(formatBytes(3_543_441_312)).toBe('3.54 GB')
    expect(formatBytes(22_689_394_176)).toBe('22.69 GB')
    expect(formatBytes(123_456_789_012)).toBe('123.46 GB')
    expect(formatBytes(1_234_567_890_123)).toBe('1.23 TB')
  })

  it('末尾多余的 0 要去掉，和 macOS 一致', () => {
    expect(formatBytes(2_400_000_000)).toBe('2.4 GB')
    expect(formatBytes(10_500_000_000)).toBe('10.5 GB')
    expect(formatBytes(1_000_000_000)).toBe('1 GB')
    expect(formatBytes(1_500_000)).toBe('1.5 MB')
    expect(formatBytes(1_234_567)).toBe('1.2 MB')
    expect(formatBytes(12_345_678)).toBe('12.3 MB')
    expect(formatBytes(123_456_789)).toBe('123.5 MB')
  })

  it('字节以下不换算，并保留整数', () => {
    expect(formatBytes(500)).toBe('500 B')
    expect(formatBytes(0)).toBe('0 B')
    expect(formatBytes(1024)).toBe('1 KB')
    expect(formatBytes(12_345)).toBe('12 KB')
  })

  it('缺值与非法值返回占位符', () => {
    expect(formatBytes(null)).toBe('—')
    expect(formatBytes(undefined)).toBe('—')
    expect(formatBytes(Number.NaN)).toBe('—')
  })
})

describe('formatGb', () => {
  it('内存容量按 1024 进制，才能和 macOS 标称内存对上', () => {
    // 16 GB 内存机器的实际字节数是 17179869184（= 16 GiB），标称就是 16 GB。
    expect(formatGb(17_179_869_184)).toBe('16.0 GB')
    expect(formatGb(8_589_934_592)).toBe('8.0 GB')
    expect(formatGb(null)).toBe('—')
  })
})
