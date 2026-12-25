//! 全局常量唯一定义处（§8）。禁止在其它模块散落魔法数。

/// 本 App 常驻内存预算（MiB）。
pub const MEM_BUDGET_MIB: u64 = 220;
/// 吞吐衰减上限对应的比例。
pub const THROUGHPUT_RATIO: f64 = 0.92;
/// 默认上下文长度。
pub const DEFAULT_CTX: u64 = 8192;
/// MLX 推理服务默认生成预算。
///
/// mlx_lm.server 自带默认值只有 512 token，思考型模型（Qwen3.5 / gemma4-it 等）
/// 会在这 512 token 里全部用于 thinking，正文尚未开始就被截断，前端只看到思考块，
/// 正文为空 → 显示「模型未返回内容」。显式给服务一个与设置页一致的默认预算，
/// 让 thinking 与正文都放得下；原生模式仍不发逐请求覆盖，保持与终端默认一致。
pub const MLX_DEFAULT_MAX_TOKENS: u32 = 4096;
/// 工具调用循环上限：联网搜索可能需要「检索 → 再检索 → 回答」多轮。
pub const MAX_TOOL_ROUNDS: usize = 4;
/// 原生模式开启联网搜索时注入的工具使用提示（用户显式开启，不属于隐藏提示词）。
pub const SEARCH_SYSTEM_HINT: &str = "你可以调用 web_search 工具联网查询。涉及最新消息、实时数据、新闻、天气、官网信息，或任何你不确定/超出知识截止日期的内容时，必须先调用 web_search 查询，并在回答中标注来源链接，不要编造。每次提问只需检索一次，拿到结果后直接回答，不要反复调用 web_search。";
/// IPC 节流窗口（毫秒）。
pub const IPC_THROTTLE_MS: u64 = 16;

/// 能力探测在引擎就绪后让路给用户消息的时间（毫秒）。
///
/// 引擎刚加载完时用户通常会立刻发第一条消息，而能力探测是一次真实推理
/// （最长 PROBE_TIMEOUT_SECS）。若探测先抢到单槽位，这段耗时会整段加到
/// 首字延迟上。先静默等待这段时间，让用户的消息优先进入推理队列。
pub const PROBE_YIELD_GRACE_MS: u64 = 2_500;

/// 能力探测等待推理槽位的总窗口（毫秒）。
///
/// 窗口内引擎一直被占用（用户在对话）就放弃本次探测：能力标签退回适配器声明值，
/// 用户可手动「重新探测」。这样探测永远不会挡住用户的消息。
pub const PROBE_YIELD_WINDOW_MS: u64 = 60_000;

/// 能力探测重试抢槽位的间隔（毫秒）。
pub const PROBE_YIELD_POLL_MS: u64 = 500;

/// 模型就绪等待的兜底轮询间隔（毫秒）。
///
/// 正常情况下靠引擎状态变更通知实时唤醒；这个间隔只是通知丢失时的保险，
/// 不参与正常路径的时延。
pub const ENGINE_READY_POLL_MS: u64 = 250;

/// 权重加载额外开销系数。
pub const WEIGHT_OVERHEAD: f64 = 1.3;
/// KV 缓存每元素字节数（f16）。
pub const KV_BYTES_PER_ELEM: u64 = 2;
/// 无元数据时的层数估计。
pub const EST_LAYERS: u64 = 36;
/// 无元数据时的头维估计。
pub const EST_HEAD_DIM: u64 = 128;

/// 推荐档位候选（GB）。
pub const RECOMMEND_TIERS_GB: [f64; 4] = [4.7, 8.5, 14.5, 30.0];

/// Ollama 默认端口。
pub const OLLAMA_PORT: u16 = 11434;
/// LM Studio 默认端口。
pub const LMSTUDIO_PORT: u16 = 1234;
/// 本地 sidecar 收紧后的绑定地址。
pub const BIND_HOST: &str = "127.0.0.1";

/// sidecar 退出等待上限（秒）。
pub const SIDECAR_SHUTDOWN_TIMEOUT_SECS: u64 = 5;
/// sidecar 启动等待端口上限（秒）。
pub const SIDECAR_START_TIMEOUT_SECS: u64 = 90;
/// 引擎崩溃自动重试次数。
pub const MAX_ENGINE_RETRIES: u32 = 2;
/// 引擎健康检查间隔（毫秒）。
pub const ENGINE_WATCH_INTERVAL_MS: u64 = 1500;

/// 推理请求级超时：仅施加在单次请求上（不碰共享 http client，避免打断大文件下载）。
/// 非流式请求（list_models / chat_once）从发送到读完响应体的总上限。
pub const INFER_REQUEST_TIMEOUT_SECS: u64 = 300;
/// 流式首 token 超时：连接建立后迟迟不吐第一个 token 时放弃，避免界面永久转圈。
/// 模型冷加载可能耗时较长，故给得比间隔超时宽松。
pub const STREAM_FIRST_TOKEN_TIMEOUT_SECS: u64 = 120;
/// 流式 token 间隔空闲超时：生成中途超过此时间没有新 token 视为引擎挂死。
pub const STREAM_IDLE_TIMEOUT_SECS: u64 = 60;
/// 流式推理在「尚未输出任何 token」时因瞬时故障（连接拒绝、5xx、超时）失败的
/// 自动重试次数。已输出过 token 后不再重试，避免重复正文与重复计费。
pub const STREAM_RETRY_MAX: u32 = 2;
/// 流式重试退避基数（毫秒）：第 1 次重试等 1s、第 2 次等 2s（指数退避）。
pub const STREAM_RETRY_BASE_MS: u64 = 1000;

/// 下载任务并发上限（同时进行的任务数）。
pub const DOWNLOAD_CONCURRENCY: usize = 2;
/// 单文件分段并发数（默认）：国内 CDN 常把单连接压到 ~2MB/s，
/// 实测 8 段聚合约 7MB/s；默认提到 12 段，兼顾提速与 CDN 连接数限制。
pub const DOWNLOAD_SEGMENTS: usize = 12;
/// 超大文件（≥4GB）提升到此段数，进一步摊薄单连接限速；再高易触发 CDN 限流/连接数封禁。
pub const DOWNLOAD_SEGMENTS_LARGE: usize = 16;
/// ≥此大小使用 LARGE 段数。
pub const DOWNLOAD_LARGE_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// 段文件清理上限：必须 ≥ 实际最大段数，避免残留 .seg 文件。
pub const DOWNLOAD_SEGMENTS_MAX: usize = DOWNLOAD_SEGMENTS_LARGE;
/// 小于此大小不分段（小文件分段反而更慢）。
/// 实测 8MB 起分段已有收益；旧值 32MB 会让常见 10~20MB 权重/投影文件走单连接。
pub const DOWNLOAD_SEGMENT_MIN_BYTES: u64 = 8 * 1024 * 1024;
/// 下载缓冲区大小（1MB：减少 syscall，提升吞吐）。
pub const DOWNLOAD_CHUNK_BYTES: usize = 1024 * 1024;
/// 下载进度推送最小间隔（毫秒）。
pub const DOWNLOAD_PROGRESS_MS: u64 = 200;
/// 源探测超时（秒）：HEAD 慢时尽快放弃，避免下载前干等。
pub const DOWNLOAD_PROBE_TIMEOUT_SECS: u64 = 6;

/// 主进程默认端口（仅用于探测，不预分配）。
pub const HF_ENDPOINT: &str = "https://huggingface.co";
/// 国内镜像兜底。
pub const HF_MIRROR_ENDPOINT: &str = "https://hf-mirror.com";

/// 应用显示名称（文档真相源，与 tauri.conf.json 保持一致；运行时不直接读取）。
#[allow(dead_code)]
pub const APP_NAME: &str = "ForU";
/// 应用 Bundle ID（文档真相源，与 tauri.conf.json 保持一致）。
#[allow(dead_code)]
pub const APP_IDENTIFIER: &str = "com.foru.desktop";
/// 旧版 Bundle ID：仅用于启动时识别并迁移历史数据，勿用于新路径。
pub const LEGACY_APP_IDENTIFIER: &str = "com.localllm.desktop";
/// 用户主目录下的应用数据目录名（对齐 ~/.ollama、~/.lmstudio 风格）。
/// 只放不可再生的用户数据：数据库、模型、附件、镜像配置、pid。
pub const APP_DIR_NAME: &str = ".foru";
/// 用户主目录下的缓存目录名（Linux/XDG 风格，跨平台统一，系统不会自动清理）。
/// 只放可再生内容：推理运行时、日志、诊断导出。
pub const CACHE_DIR_NAME: &str = ".cache/foru";

/// 数据库文件名。
pub const DB_FILE_NAME: &str = "local.db";
/// 模型目录名。
pub const MODELS_DIR_NAME: &str = "models";
/// 仅下载目录名：存放用户只想拿到文件、不打算在本软件运行的模型/数据集。
/// 放在 models 之外，避免被扫描器自动注册为可加载模型。
pub const DOWNLOADS_DIR_NAME: &str = "downloads";
/// 诊断目录名。
pub const DIAGNOSTICS_DIR_NAME: &str = "diagnostics";
/// 日志目录名。
pub const LOGS_DIR_NAME: &str = "logs";
/// sidecar pid 文件名。
pub const ENGINE_PID_FILE: &str = "engine.pid";

/// 应用 user-agent。
pub const USER_AGENT: &str = "ForU/1.0.0 (local desktop)";

/// RAG 分块字符数。
pub const RAG_CHUNK_CHARS: usize = 800;
/// RAG 分块重叠字符数。
pub const RAG_CHUNK_OVERLAP: usize = 120;
/// RAG 召回条数。
pub const RAG_TOP_K: usize = 4;

/// 单条消息最大字符数（防止 IPC 载荷异常）。
pub const MAX_MESSAGE_CHARS: usize = 200_000;
/// 单轮对话带入模型的历史消息条数上限。
///
/// 裁剪在 SQL 层完成（`store::list_messages_tail`），避免把整个会话的消息读进内存。
pub const HISTORY_MESSAGES_LIMIT: usize = 60;
/// 会话标题最大字符数。
pub const MAX_TITLE_CHARS: usize = 40;

/// 在线目录查询参数。
pub const ONLINE_CATALOG_LIMIT: usize = 24;
/// 在线目录请求超时（秒）。
pub const ONLINE_CATALOG_TIMEOUT_SECS: u64 = 12;
/// ModelScope API 根地址。
pub const MODELSCOPE_API: &str = "https://www.modelscope.cn/api/v1/models";
/// ModelScope 权重直链根地址（resolve 端点在这里，不在 API 路径下）。
pub const MODELSCOPE_WEB: &str = "https://www.modelscope.cn/models";
/// 空闲卸载检查间隔（秒）。
pub const IDLE_CHECK_INTERVAL_SECS: u64 = 30;
/// 外部服务启动后健康检查超时（秒）。
pub const SERVICE_START_TIMEOUT_SECS: u64 = 40;
/// 外部服务健康检查间隔（毫秒）。
pub const SERVICE_POLL_INTERVAL_MS: u64 = 500;

/// 运行时默认版本：固定在经过验证的版本，避免上游升级后 CLI 参数变化导致启动失败。
/// 用户可在「运行时中心」里检查新版本并手动升级。
pub const MISTRALRS_VERSION: &str = "v0.9.5";
pub const ONNX_GENAI_VERSION: &str = "0.20.0";
/// mlx-vlm 运行时版本，同时也是「必须支持的最低版本」。
///
/// mlx-vlm 承担两类模型：
/// ① 视觉模型（Qwen3-VL 等）—— mlx-lm 0.32 的 processors 只注册了 muse_spark，
///    其它视觉模型的 image_url 会被直接拒绝；
/// ② mlx-lm 尚未实现的新架构—— MiniCPM5 MoE（model_type=minicpm5_moe）的实现
///    只存在于 mlx-vlm，从 0.8.4 起才有 models/minicpm5_moe。
/// 因此这里是硬性下限：低于该版本直接升级，不接受「已安装就不动」。
pub const MLX_VLM_VERSION: &str = "0.8.4";
/// mlx-vlm 异步加载权重的等待上限（秒）。端口先于权重就绪，需等 /v1/models 非空。
pub const MLX_VLM_LOAD_TIMEOUT_SECS: u64 = 180;
/// MLX 权重就绪探测的退避区间（毫秒）。
///
/// 加载期长达几十秒：固定 250ms 轮询会在冷加载窗口打出上百次 /health 请求，
/// 客户端序列化 + 本地 HTTP 栈空转属于纯 CPU 浪费。改为从 100ms 起步、指数
/// 增长到 800ms 封顶——初期快速探测缩短「就绪 → 首字」延迟，后期降频省 CPU。
pub const MLX_READY_POLL_MIN_MS: u64 = 100;
pub const MLX_READY_POLL_MAX_MS: u64 = 800;
/// 运行时版本检查 / 外部服务探测超时（秒）。
pub const RUNTIME_PROBE_TIMEOUT_SECS: u64 = 8;
/// 在线「检查更新」单个源的超时（秒）。版本检查只是一次 JSON 请求，
/// 用 8 秒太久会让界面长时间转圈；4 秒足够，失败就走下一个源。
pub const RUNTIME_VERSION_CHECK_TIMEOUT_SECS: u64 = 4;
/// llama.cpp 随应用内置的 release tag（scripts/prepare-engines.sh 用同一值）。
/// qwen4 的分词器支持在 b12969 才合入主线（Mac 官方包从 b12973 起可用），旧版加载
/// Qwen4 会直接报 `unknown pre-tokenizer type: 'qwen4'`。
pub const LLAMACPP_MIN_QWEN4_BUILD: u64 = 12973;
/// 检查更新失败 / 离线 / GitHub latest 是无二进制的源码版时，回退到这个可安装基线。
pub const LLAMACPP_DEFAULT_TAG: &str = "b13358";

/// 默认系统提示词。这是「显示在设置界面、用户可见可改」的真实默认值，
/// 不再有代码内隐藏的兜底提示词：应用默认值即用户看到的默认值。
pub const DEFAULT_SYSTEM_PROMPT: &str = "你是一个运行在用户本机的私人 AI 助手。默认使用简体中文（用户要求其它语言时除外）。\n回答应完整、充分：对知识性问题要展开讲解，给出定义、成因、要点与示例等必要细节，并用清晰的结构（分点、小标题，必要时用表格）呈现；只在用户明确要求简短时才精简。";
