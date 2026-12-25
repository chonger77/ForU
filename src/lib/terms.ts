/**
 * 全站术语表（单一来源）：三件事必须用三个名字，不再混用「服务 / 引擎 / 服务商」。
 *
 * - 内置引擎：ForU 自带的本地推理进程，负责加载 GGUF / MLX 等本地模型；
 * - 外部服务：Ollama / LM Studio / 自定义 OpenAI 兼容端点等独立进程；
 * - 运行时：可安装、可切换版本的底层依赖包（llama.cpp / MLX / ONNX 等）。
 *
 * 面向用户的文案、错误提示、Tooltip 与无障碍标签均以此为准。
 */
export const TERM = {
  builtinEngine: '内置引擎',
  externalService: '外部服务',
  runtime: '运行时',
} as const
