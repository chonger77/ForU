//! 引擎管理器：单槽位常驻，切换先停旧；崩溃重试 2 次（M1.6）。

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter};

use crate::constants::{
    BIND_HOST, DEFAULT_CTX, ENGINE_WATCH_INTERVAL_MS, LMSTUDIO_PORT, MAX_ENGINE_RETRIES,
    MLX_DEFAULT_MAX_TOKENS, MLX_VLM_VERSION, OLLAMA_PORT, PROBE_YIELD_GRACE_MS,
    PROBE_YIELD_POLL_MS, PROBE_YIELD_WINDOW_MS,
};
use crate::error::{AppError, AppResult};
use crate::infra::db::{self, Db};
use crate::infra::store::model_display_name;
use crate::platform::HardwareProfile;
use crate::state::AppPaths;
use crate::types::{ModelRecord, ProviderConfig};

use super::adapter::{Capabilities, EngineAdapter};
use super::compat;
use super::ollama::OllamaAdapter;
use super::openai_compat::OpenAiCompat;
use super::probe;
use super::registry;
use super::sidecar::SidecarProcess;

/// 服务/模型细粒度状态。
///
/// `EngineStatus.state` 保留 idle/loading/ready/error 四态用于既有流程判断，
/// `phase` 负责向用户解释「为什么不可用」：未安装 / 未启动 / 连接失败 /
/// 模型未安装 / 模型未加载 / 请求失败，另有 loading/ready/stopped 表示正常流转。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ServicePhase {
    #[default]
    NotStarted,
    Loading,
    Ready,
    NotInstalled,
    ConnectionFailed,
    ModelNotInstalled,
    ModelNotLoaded,
    RequestFailed,
    Stopped,
}

/// 当前 Unix 毫秒时间戳，用于给 loading 状态打起始时间（前端据此展示「已耗时」）。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub state: String,
    pub backend: Option<String>,
    pub model_id: Option<String>,
    pub model_name: Option<String>,
    pub message: Option<String>,
    pub capabilities: Capabilities,
    pub retries: u32,
    /// 细分状态；serde default 保证旧缓存/旧前端数据可安全反序列化。
    #[serde(default)]
    pub phase: ServicePhase,
    /// 进入 loading 的起始时间（Unix 毫秒）。前端据此展示「已耗时 Xs」，
    /// 让用户感知加载仍在进行、没有卡死。就绪/失败后置 None。
    #[serde(default)]
    pub loading_since_ms: Option<u64>,
    /// 引擎实际采用的上下文窗口长度（token）。由 status() 动态填充，供前端
    /// 做精确的上下文占用可视化；未加载模型时为 0。
    #[serde(default)]
    pub active_ctx: u64,
    /// 用户在加载时设置的「对话上下文上限」软限制（token）。
    /// 仅 MLX 等无法设置窗口的运行时使用：只限制我们发送的历史长度，
    /// 不改变模型自身窗口；0 = 未设置。
    #[serde(default)]
    pub ctx_limit: u64,
    /// 本次加载是否启用了投机解码（GGUF 的 MTP 草稿 / MLX 的草稿模型）。
    #[serde(default)]
    pub draft: bool,
    /// 本次加载是否启用了极速模式（更大的 batch / --no-mmap）。
    #[serde(default)]
    pub turbo: bool,
    /// 本次加载实际使用的 GPU 卸载层数；None = 非 llama.cpp / 未加载。
    /// -2 = 交给 llama.cpp 自动 fit（大模型避免强推 99 层导致换页）；
    /// 0 = 纯 CPU；其余为真实下发层数。
    /// 前端据此显示真实的 Metal/CPU 状态，不再无条件打印「Metal」。
    #[serde(default)]
    pub gpu_layers: Option<i32>,
    /// 加载阶段进度：当前阶段序号（0 起）。供前端画分段进度条，
    /// 让用户感知「走到哪一步」，而不是只看到一个跳动的小圆点。
    #[serde(default)]
    pub loading_stage: Option<u32>,
    /// 加载阶段总数；loading_stage 有效时才有意义。
    #[serde(default)]
    pub loading_total: Option<u32>,
}

impl Default for EngineStatus {
    fn default() -> Self {
        Self {
            state: "idle".into(),
            backend: None,
            model_id: None,
            model_name: None,
            message: None,
            capabilities: Capabilities::default(),
            retries: 0,
            phase: ServicePhase::NotStarted,
            loading_since_ms: None,
            active_ctx: 0,
            ctx_limit: 0,
            draft: false,
            turbo: false,
            gpu_layers: None,
            loading_stage: None,
            loading_total: None,
        }
    }
}

/// 把错误信息归类为细分状态。保守匹配，宁可落到 RequestFailed 也不误报「未安装」。
fn classify_failure(message: &str) -> ServicePhase {
    let lower = message.to_lowercase();
    if lower.contains("connect") || lower.contains("refused") || lower.contains("timeout")
        || lower.contains("连接") || lower.contains("无法访问")
    {
        ServicePhase::ConnectionFailed
    } else if lower.contains("model") || lower.contains("模型") {
        ServicePhase::ModelNotInstalled
    } else if lower.contains("not loaded") || lower.contains("未加载") {
        ServicePhase::ModelNotLoaded
    } else {
        ServicePhase::RequestFailed
    }
}

/// llama.cpp 的 Metal 后端在 command buffer / wired memory 失败后会进入粘性错误态：
/// 进程存活、端口继续监听、日志仍显示 "model loaded"，但此后每个请求都返回
/// `{"error":{"code":500,"message":"Compute error.","type":"server_error"}}`。
/// 重试同一个请求永远无法恢复，必须重建推理进程。
fn is_sticky_compute_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("compute error")
        || (lower.contains("server_error") && lower.contains("\"code\":500"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchTarget {
    pub model_id: String,
    pub source: String,
    pub path: Option<String>,
    pub format: Option<String>,
    pub size_bytes: Option<u64>,
    pub params_b: Option<f64>,
    /// 完整仓库名，用于运行时展示真实来源。
    #[serde(default)]
    pub repo: Option<String>,
    /// 自定义服务商连接信息（source 以 "provider:" 开头时使用）。
    #[serde(default)]
    pub provider: Option<ProviderConnection>,
    /// 显式重载：跳过「目标与当前就绪模型一致」的短路，强制 stop + 重建。
    /// 缺省为 None（普通点击走短路）；只有用户主动点「重新加载」才置 true。
    #[serde(default)]
    pub force_reload: Option<bool>,
    /// 加载时手动指定的上下文窗口（仅 GGUF / 内置 llama.cpp 生效）。
    /// None 或 0 = 按模型大小与可用内存自动选择档位。
    #[serde(default)]
    pub ctx_override: Option<u64>,
    /// 本次加载专用的 llama.cpp 参数（按模型保存，仅作用于这一个模型，
    /// 不写回全局设置）。None = 沿用全局默认/智能决策。
    #[serde(default)]
    pub launch: Option<ModelLaunchOverrides>,
}

/// 单个模型在加载弹窗里临时/持久指定的 llama.cpp 参数。
/// 全部字段都是 Option：未指定的字段回落到「智能默认」，而不是全局低内存预设，
/// 这样给大模型设的低内存参数不会污染原本全速运行的小模型。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelLaunchOverrides {
    /// 权重加载模式：auto / none / mmap / mlock / mmap+mlock / dio / lowmem。
    /// lowmem 是 UI 语义值：展开为 mmap + lazy on + 按模型大小自动 CPU 卸载。
    #[serde(default)]
    pub load_mode: Option<String>,
    /// 卸载到 GPU/Metal 的层数；0 = 纯 CPU，99 = 全部。
    #[serde(default)]
    pub gpu_layers: Option<i32>,
    /// -ot 张量缓冲覆盖，例如 `per_layer_token_embd=CPU`。
    #[serde(default)]
    pub tensor_overrides: Option<String>,
    /// --n-cpu-moe：MoE 大模型把部分专家层留在 CPU（Qwen4-35B 在 16GB 上的关键参数）。
    #[serde(default)]
    pub n_cpu_moe: Option<i32>,
    /// 附加参数（透传，白名单过滤）。
    #[serde(default)]
    pub extra_args: Option<String>,
}

/// 切换目标里携带的自定义服务商连接参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConnection {
    pub base_url: String,
    pub api_key: Option<String>,
    pub protocol: String,
    pub label: String,
    /// 健康检查路径；留空时跳过检查（直接尝试连接，由请求本身报错）。
    #[serde(default)]
    pub health_path: Option<String>,
}

#[derive(Debug, Clone)]
struct LocalSpec {
    path: String,
    format: String,
    model_id: String,
    model_name: String,
    backend_label: String,
    /// llama.cpp 上下文档位；非 gguf 后端不使用，仅占位。
    ctx: u64,
    /// MLX 投机解码草稿模型路径；非 mlx 后端为 None。
    /// 启动时确定并存入 spec，崩溃重试（local_command）必须与首次启动完全一致。
    mlx_draft: Option<String>,
    /// GGUF 多模态投影权重（mmproj）路径；启动时探测一次，崩溃重试必须复用。
    mmproj: Option<String>,
    /// GGUF 的 MTP / 草稿权重路径：llama.cpp 用它做投机解码加速；
    /// 运行时不支持时首次加载会自动回退为普通模式（此时该字段为 None）。
    draft: Option<String>,
    /// 草稿对应的 llama.cpp `--spec-type`（draft-mtp / draft-eagle3 / draft-simple）。
    draft_kind: Option<String>,
    /// 是否启用极速模式（更大的 batch / 非 mmap 加载）。加载失败会回退 false。
    turbo: bool,
    /// 是否由 mlx-vlm 承载（视觉模型，或 mlx-lm 尚未实现的新架构如 MiniCPM5 MoE）。
    /// 启动时确定并存入 spec，崩溃重试（local_command）必须与首次启动完全一致。
    use_vlm: bool,
    /// 「该模型明确不支持视觉输入」的理由；None = 支持或无法判定。
    ///
    /// 加载时算一次就够：它只取决于模型文件本身（MLX 看 config.json、
    /// GGUF 看同目录有没有 mmproj）。此前每轮发消息都要重新读文件判定，
    /// 把同步 IO 放在了异步运行时的热路径上。
    vision_reason: Option<String>,
    /// 首次启动时确定的 llama.cpp 启动参数：崩溃重试必须与首次完全一致。
    launch: LlamaLaunchOptions,
}

/// 用户在设置页配置的 llama.cpp 启动选项（仅 GGUF 生效）。
#[derive(Debug, Clone)]
struct LlamaLaunchOptions {
    turbo: bool,
    /// --load-mode：auto / mmap / none / mlock / mmap+mlock / dio。
    load_mode: String,
    /// --lazy-mode：auto / on / off。
    lazy_mode: String,
    /// --n-gpu-layers：0 = 纯 CPU，99 = 全部。
    gpu_layers: i32,
    /// 用户是否显式指定了层数（全局非默认值或单模型覆盖）。
    /// 只有「未显式指定」且模型明显超过内存时才改用自动 fit。
    explicit_gpu_layers: bool,
    /// 超过内存的 MoE 大模型不写 --n-gpu-layers，让 llama.cpp 自动决定分层。
    /// 16 GiB Mac 上强推 99 层会把 PLE/专家压进 swap，实测 40 → 14 tok/s。
    auto_fit: bool,
    /// -ot 张量缓冲覆盖，例如 `per_layer_token_embd=CPU`。
    tensor_overrides: String,
    /// --n-cpu-moe：MoE 专家层留在 CPU 的数量（Qwen4 等 MoE 大模型的关键参数）。
    n_cpu_moe: i32,
    /// 附加参数（空格分隔，支持引号），只放行安全白名单。
    extra_args: String,
}

impl Default for LlamaLaunchOptions {
    fn default() -> Self {
        Self {
            turbo: false,
            load_mode: "auto".into(),
            lazy_mode: "auto".into(),
            gpu_layers: 99,
            explicit_gpu_layers: false,
            auto_fit: false,
            tensor_overrides: String::new(),
            n_cpu_moe: 0,
            extra_args: String::new(),
        }
    }
}

impl LlamaLaunchOptions {
    /// 读取全局基线。注意：load_mode / lazy_mode / tensor_overrides / n_cpu_moe
    /// 这四项曾经是「全局手动参数」，会污染所有模型（用户 60 → 20 tok/s 的根因）。
    /// 现在改为**全局默认模板**：仅在字段为显式非默认值时作为「新模型初始值」，
    /// 且真正生效仍以 build_local 里的 target.launch（按模型）为准。
    /// 为避免历史遗留的低内存预设继续拖慢小模型，这里只保留 turbo / gpu_layers /
    /// extra_args（采样默认值，对所有模型都合理），加载策略一律回落到 auto，
    /// 需要低内存的模型请在加载弹窗里单独设置（按模型保存）。
    fn from_db(db: &Db) -> Self {
        let settings = db
            .lock()
            .ok()
            .and_then(|conn| crate::infra::db::kv_get(&conn, crate::commands::settings::SETTINGS_KEY).ok())
            .flatten()
            .and_then(|raw| serde_json::from_str::<crate::types::AppSettings>(&raw).ok());
        let Some(settings) = settings else {
            return Self::default();
        };
        // 99 是设置页的默认值，不代表用户真的想强推 99 层；只有其它正值才是
        // 明确的全局选择，才应当阻止「超大模型的自动 fit」优化。
        let explicit_gpu_layers = settings.llama_gpu_layers > 0 && settings.llama_gpu_layers != 99;
        Self {
            turbo: settings.turbo_mode,
            // 历史遗留坑：旧的数字输入框删不掉前导 0，用户的全局设置里因此存了
            // llamaGpuLayers=0，等价于 --n-gpu-layers 0（纯 CPU），实测把原本
            // 50-60 tok/s 的模型压到 8-20 tok/s。全局 0 一律按「未设置」处理，
            // 回落到默认的全量卸载（99 层）；确实要纯 CPU 的用户在单模型加载弹窗
            // 里显式指定 gpuLayers=0，不影响其它模型。
            gpu_layers: normalize_global_gpu_layers(settings.llama_gpu_layers),
            explicit_gpu_layers,
            // 加载策略不再全局套用；采样默认值（extra_args）保留。
            extra_args: settings.llama_extra_args.trim().to_string(),
            ..Self::default()
        }
    }

    /// 把「本次加载、按模型保存」的参数覆盖到全局基线上。
    /// 关键：覆盖只作用于当前模型——给 Qwen4 设的低内存参数不会污染其它模型，
    /// 这是从「全局手动参数」改造成「按模型参数」的核心。
    fn apply_overrides(&mut self, overrides: &ModelLaunchOverrides, weight_bytes: Option<u64>) {
        if let Some(mode) = overrides.load_mode.as_deref() {
            let mode = mode.trim().to_ascii_lowercase();
            if mode == "lowmem" {
                // UI 语义值：按需换页 + 懒加载。是否把专家层放 CPU 由智能决策给出，
                // 避免对所有模型无脑套用 per_layer_token_embd=CPU 拖慢速度。
                self.load_mode = "mmap".into();
                self.lazy_mode = "on".into();
                if let Some(bytes) = weight_bytes {
                    if let Some((ot, n)) = auto_lowmem_tensors(bytes) {
                        if self.tensor_overrides.is_empty() {
                            self.tensor_overrides = ot.into();
                        }
                        if n > 0 && self.n_cpu_moe == 0 {
                            self.n_cpu_moe = n;
                        }
                    }
                }
            } else if is_supported_load_mode(&mode) {
                self.load_mode = mode;
            }
        }
        if let Some(layers) = overrides.gpu_layers {
            self.gpu_layers = layers.clamp(0, 999);
            self.explicit_gpu_layers = true;
            // 用户明确要多少层就按多少层，自动 fit 不能再插手。
            self.auto_fit = false;
        }
        if let Some(ot) = overrides.tensor_overrides.as_deref() {
            self.tensor_overrides = ot.trim().to_string();
        }
        if let Some(n) = overrides.n_cpu_moe {
            self.n_cpu_moe = n.clamp(0, 999);
        }
        if let Some(extra) = overrides.extra_args.as_deref() {
            self.extra_args = extra.trim().to_string();
        }
    }

    /// 权重是否通过 mmap 按需换页（决定内存准入口径）。
    fn weight_mode(&self) -> crate::platform::WeightMode {
        match self.load_mode.as_str() {
            "none" | "mlock" => crate::platform::WeightMode::Resident,
            _ => crate::platform::WeightMode::Paged,
        }
    }

    fn with_turbo(&self, enabled: bool) -> Self {
        let mut next = self.clone();
        next.turbo = enabled;
        next
    }

    /// 高级参数导致启动失败时的安全回退：丢掉自定义参数，保留极速开关原值。
    fn safe_fallback(&self) -> Self {
        // 自动 fit 是内存安全决策，不是用户的高级参数；回退时必须保留
        // mmap + lazy，否则超内存模型会退回全量常驻并再次 swap。
        let (load_mode, lazy_mode) = if self.auto_fit {
            ("mmap", "on")
        } else {
            ("auto", "auto")
        };
        Self {
            load_mode: load_mode.into(),
            lazy_mode: lazy_mode.into(),
            gpu_layers: 99,
            tensor_overrides: String::new(),
            n_cpu_moe: 0,
            extra_args: String::new(),
            ..self.clone()
        }
    }
}

/// 低内存预设的智能张量策略：只有「明显大于本机可用内存」的模型才把张量/专家放 CPU。
/// 小模型返回 None —— 让它们保持纯 GPU 全速（这正是用户 60 tok/s 被误降到 20 的根因）。
/// Qwen4 这类 MoE 的 per_layer_token_embd 表很大且按 token 稀疏读取，放到 CPU 几乎不慢，
/// 因此优先用 -ot 而非盲目减 --n-gpu-layers。
fn auto_lowmem_tensors(weight_bytes: u64) -> Option<(&'static str, i32)> {
    let available = crate::platform::probe().available_memory_bytes;
    if available == 0 || weight_bytes <= available {
        return None;
    }
    // 超出可用内存：N-gram/逐层词嵌入表放 CPU，MoE 专家留 12 层在 CPU。
    Some(("per_layer_token_embd=CPU", 12))
}

fn is_supported_load_mode(mode: &str) -> bool {
    ["auto", "none", "mmap", "mlock", "mmap+mlock", "dio"].contains(&mode)
}

/// 全局 GPU 卸载层数的归一化。旧版本输入框删不掉前导 0，导致设置里残留 0，
/// 直接下发 `--n-gpu-layers 0` 会把所有模型变成纯 CPU（50-60 → 8-20 tok/s）。
/// 因此全局 0/负数按「未设置」处理，回落到全量卸载；纯 CPU 需求走按模型覆盖。
fn normalize_global_gpu_layers(value: i32) -> i32 {
    if value > 0 { value.clamp(1, 999) } else { 99 }
}

/// 权重明显超过可用内存时才交给 llama.cpp 自动 fit。
///
/// Qwen4-35B-A3B UD-IQ2_XXS 文件约 23 GiB，在 16 GiB Mac 上强推 -ngl 99 会
/// 把 n-gram/PLE 表和专家压进 swap；官方实测不写 -ngl 才有 36-41 tok/s。
/// 用小模型/能装进内存的模型保持原行为（显式 99 层全速）。
fn needs_auto_fit(weight_bytes: Option<u64>, usable_bytes: u64) -> bool {
    let Some(bytes) = weight_bytes.filter(|b| *b > 0) else {
        return false;
    };
    bytes as f64 > usable_bytes as f64 * 0.95
}

struct ActiveEngine {
    adapter: Arc<dyn EngineAdapter>,
    sidecar: Option<SidecarProcess>,
    backend: String,
    #[allow(dead_code)]
    model_id: String,
    model_name: String,
    capabilities: Capabilities,
    spec: Option<LocalSpec>,
}

pub struct EngineManager {
    inner: tokio::sync::Mutex<Option<ActiveEngine>>,
    status: Mutex<EngineStatus>,
    /// GUI 模式下用于推送事件；CLI headless 模式下为 None（事件是 UI 通知，
    /// 不参与任何业务逻辑，失败本就被静默忽略）。
    app: Option<AppHandle>,
    db: Db,
    http: reqwest::Client,
    paths: AppPaths,
    hw: HardwareProfile,
    generation: AtomicU64,
    /// 当前生效的上下文窗口长度（供 /v1/models、Muse Code 暴露真实能力）。
    current_ctx: AtomicU64,
    /// 用户设置的 MLX 等运行时的「对话上下文上限」软限制；0 = 未设置。
    current_ctx_limit: AtomicU64,
    /// 本次加载是否启用了投机解码（GGUF MTP / MLX 草稿）。
    current_draft: AtomicBool,
    /// 本次加载是否启用了极速模式（更大 batch / --no-mmap）。
    current_turbo: AtomicBool,
    /// 本次加载实际下发的 --n-gpu-layers 值；-1 = 未加载/不适用。
    current_gpu_layers: AtomicI32,
    crash_count: AtomicU32,
    /// 请求路径识别出 Metal 粘性计算错误时置位；看门狗据此主动重建引擎。
    /// 这类错误进程仍存活、端口仍监听，仅靠 is_running() 永远发现不了。
    restart_requested: AtomicBool,
    /// 推理槽位在 adapter 模块全局共享（子智能体/诊断也用），manager 这里只保留
    /// 方法转发，不再持有独立信号量，避免两套槽位各自为政。
    /// 串行化模型切换：抢占式连点时，避免两次 build_active 并发交错，
    /// 导致先完成的旧目标最后覆盖 inner（表现为"最后点的模型没生效"）。
    switch_lock: tokio::sync::Mutex<()>,
    log_tail: Arc<Mutex<VecDeque<String>>>,
    /// 运行时确实吐出过 thinking 的模型 id。静态白名单判定不出新模型时，
    /// 手动重新探测/切换工具开关不能把这条实测证据覆盖回 false。
    reasoning_runtime: Mutex<HashSet<String>>,
    /// 最近一次对话活动的时间戳（毫秒），用于空闲自动卸载。
    last_activity_ms: AtomicU64,
    /// 引擎状态版本号：每次状态写入自增，等待方可据此立即醒来。
    ///
    /// 等待「模型就绪」的一方（chat_send 的加载等待循环、API 服务端）此前只能
    /// 靠固定间隔轮询，白等最多一个轮询周期（60ms）才能发现模型已就绪——
    /// 这段空转直接落在首字延迟里。改成版本号 + watch 后，状态一变就立刻继续。
    /// 用 watch 而不是 Notify：Notify 存在「状态已变但等待方还没挂上」的通知
    /// 丢失窗口，watch 的 changed() 不会漏。
    state_version: tokio::sync::watch::Sender<u64>,
}

impl EngineManager {
    /// `app` 为 None 时用于 CLI headless 模式：只跳过 UI 事件推送。
    pub fn new(
        app: Option<AppHandle>,
        db: Db,
        http: reqwest::Client,
        paths: AppPaths,
        hw: HardwareProfile,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: tokio::sync::Mutex::new(None),
            status: Mutex::new(EngineStatus::default()),
            app,
            db,
            http,
            paths,
            hw,
            generation: AtomicU64::new(0),
            current_ctx: AtomicU64::new(0),
            current_ctx_limit: AtomicU64::new(0),
            current_draft: AtomicBool::new(false),
            current_turbo: AtomicBool::new(false),
            current_gpu_layers: AtomicI32::new(-1),
            crash_count: AtomicU32::new(0),
            restart_requested: AtomicBool::new(false),
            switch_lock: tokio::sync::Mutex::new(()),
            log_tail: Arc::new(Mutex::new(VecDeque::new())),
            reasoning_runtime: Mutex::new(HashSet::new()),
            state_version: tokio::sync::watch::channel(0u64).0,
            last_activity_ms: AtomicU64::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
            ),
        })
    }

    /// 记录一次对话活动（由 chat_send 调用）。
    pub fn touch(&self) {
        self.last_activity_ms.store(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            Ordering::SeqCst,
        );
    }

    pub fn last_activity_ms(&self) -> u64 {
        self.last_activity_ms.load(Ordering::SeqCst)
    }

    /// 当前生效的上下文窗口长度（未加载模型时为 0）。
    pub fn current_ctx(&self) -> u64 {
        self.current_ctx.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> EngineStatus {
        let mut s = self.status.lock().map(|s| s.clone()).unwrap_or_default();
        // 动态填充实际采用的上下文窗口：current_ctx 是独立原子量，不随锁内
        // 快照更新，必须在读取时注入，否则前端拿到的永远是 0。
        s.active_ctx = self.current_ctx.load(Ordering::Relaxed);
        s.ctx_limit = self.current_ctx_limit.load(Ordering::Relaxed);
        s.draft = self.current_draft.load(Ordering::Relaxed);
        s.turbo = self.current_turbo.load(Ordering::Relaxed);
        s.gpu_layers = match self.current_gpu_layers.load(Ordering::Relaxed) {
            -1 => None,
            value => Some(value),
        };
        s
    }

    /// 异步任务（能力探测等）的失效令牌：generation 或 model_id 任一变化，
    /// 基于旧引擎得出的结论就必须丢弃，不能写进新模型的缓存。
    pub fn probe_token(&self) -> (u64, Option<String>) {
        (
            self.generation.load(Ordering::SeqCst),
            self.status().model_id,
        )
    }

    pub fn log_tail(&self) -> Vec<String> {
        self.log_tail
            .lock()
            .map(|tail| tail.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 占用唯一的推理槽位。只包住 adapter.chat_* 调用，调用结束 drop 即释放；
    /// 工具执行（shell/网络/文件 IO）期间不持有，其它会话可插入推理。
    pub async fn acquire_chat(&self) -> tokio::sync::OwnedSemaphorePermit {
        super::adapter::acquire_inference_slot().await
    }

    /// 非阻塞尝试占用推理槽位：标题生成等可选后台任务拿不到就跳过。
    pub fn acquire_chat_try(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        super::adapter::try_acquire_inference_slot()
    }

    /// 推理槽位是否被占用（空闲卸载守护据此跳过正在生成的引擎）。
    pub fn chat_busy(&self) -> bool {
        super::adapter::inference_busy()
    }

    pub async fn adapter(&self) -> Option<Arc<dyn EngineAdapter>> {
        self.inner.lock().await.as_ref().map(|a| a.adapter.clone())
    }

    /// 仅在测试中注入一个真实适配器（P5.3 上下文验收用）。
    /// 让端到端测试能用真实本地模型跑 production 压缩/预算路径，而不启动 sidecar。
    #[cfg(test)]
    pub(crate) async fn inject_adapter_for_test(
        &self,
        adapter: Arc<dyn EngineAdapter>,
        backend: &str,
        model_id: &str,
        ctx: u64,
    ) {
        *self.inner.lock().await = Some(ActiveEngine {
            adapter,
            sidecar: None,
            backend: backend.to_string(),
            model_id: model_id.to_string(),
            model_name: model_id.to_string(),
            capabilities: Capabilities::default(),
            spec: None,
        });
        self.current_ctx.store(ctx, Ordering::Relaxed);
        {
            let mut s = self.status.lock().unwrap();
            s.state = "ready".into();
            s.backend = Some(backend.to_string());
            s.model_id = Some(model_id.to_string());
        }
    }

    /// 按「服务商 + 模型名」单独构造一个适配器，供子智能体访问另一个模型。
    ///
    /// 不切换、不影响主引擎：主对话可以继续用本地模型，子智能体走 Ollama
    /// 或云端服务。这里不做健康检查（子智能体自己有超时与错误回灌），
    /// 但会校验地址格式，避免把明显无效的配置带进对话。
    pub async fn adapter_for_provider(
        &self,
        provider_id: &str,
        model: &str,
    ) -> AppResult<Arc<dyn EngineAdapter>> {
        let id = provider_id.trim();
        let model = model.trim();
        if id.is_empty() || model.is_empty() {
            return Err(AppError::Engine("子智能体的服务商或模型为空".into()));
        }
        let config = super::providers::find(&self.db, id)
            .await?
            .ok_or_else(|| AppError::Engine(format!("找不到服务商「{id}」，请先在模型库中配置")))?;
        // 密钥只从 Secret Service 取（find 返回的 config.api_key 恒为空）。
        let config = super::providers::hydrate(&self.db, config).await?;
        super::providers::validate_base_url(&config.base_url)?;
        let base = config.base_url.trim_end_matches('/').to_string();
        if config.protocol == "ollama" {
            return Ok(Arc::new(OllamaAdapter::new(
                self.http.clone(),
                base,
                model.to_string(),
            )));
        }
        Ok(Arc::new(OpenAiCompat::new(
            self.http.clone(),
            base,
            Some(config.api_key).filter(|key| !key.is_empty()),
            model,
            &config.name,
        )))
    }

    /// 用持久化的 active_target 拉起引擎（headless 服务专用）。
    ///
    /// P5.2 边界澄清：**GUI 发消息链路（chat_send）不得调用本方法**。
    /// 持久化的模型选择 ≠ 实际运行状态；GUI 里用户没有主动加载时，
    /// 发消息必须提示先加载，不能借此把上一次的模型悄悄恢复回来。
    /// 本方法仅保留给「用户显式启动的 headless 服务」：
    /// - `foru serve` CLI：启动服务即视为授权按需加载选中模型；
    /// - 应用内 API 服务（用户显式打开开关）：外部 agent 首个请求按需加载。
    /// 这两条路径的调用方必须自行保证「用户已显式选择服务模式」。
    pub async fn ensure_ready(self: &Arc<Self>) -> AppResult<()> {
        if self.adapter().await.is_some() {
            return Ok(());
        }
        // 正在加载/切换中时 adapter 也为空，但这是暂时状态：绝不能用旧的
        // active_target 抢占重载，否则会切走用户正在加载的目标。仅空闲态恢复。
        let current = self.status().state;
        if current == "loading" {
            return Err(AppError::Engine("模型正在加载中，请稍候".into()));
        }
        let db = self.db.clone();
        let raw = db::call(&db, |conn| db::kv_get(conn, "active_target"))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| AppError::Engine("尚未选择模型，请先加载模型".into()))?;
        let target: SwitchTarget = serde_json::from_str(&raw)
            .map_err(|_| AppError::Engine("已保存的模型信息损坏，请重新选择".into()))?;
        log::info!("检测到引擎未加载，自动重新加载上次模型: {}", target.model_id);
        self.switch(target).await.map(|_| ())
    }

    /// 向 GUI 推送事件；CLI headless 模式（app=None）下静默跳过。
    fn emit<S: serde::Serialize + Clone>(&self, event: &str, payload: S) {
        if let Some(app) = &self.app {
            let _ = app.emit(event, payload);
        }
    }

    fn set_status(&self, next: EngineStatus) {
        if let Ok(mut status) = self.status.lock() {
            *status = next.clone();
        }
        self.emit("engine:status", &next);
        // 状态变了就推进版本号：等「模型就绪」的循环立刻醒来继续，
        // 不必等下一个轮询周期（那段时间是白等的首字延迟）。
        self.state_version.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// 订阅引擎状态变化：状态每次写入都会让返回的接收端变脏。
    ///
    /// 配合 `changed().await` 使用即可在状态变化的瞬间被唤醒。
    pub fn state_watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.state_version.subscribe()
    }

    fn emit_status(&self) {
        let status = self.status();
        self.emit("engine:status", &status);
    }

    /// 更新加载阶段进度 + 文案：前端据此画分段进度条，感知「走到哪一步」。
    /// 只在当前确为 loading 态才生效，避免旧的异步加载结果覆盖新状态。
    fn set_loading_stage(&self, stage: u32, total: u32, message: impl Into<String>) {
        let mut status = self.status();
        if status.state != "loading" {
            return;
        }
        status.loading_stage = Some(stage);
        status.loading_total = Some(total);
        status.message = Some(message.into());
        self.set_status(status);
    }

    fn fail(&self, message: impl Into<String>) {
        let message = message.into();
        let mut status = self.status();
        status.state = "error".into();
        status.phase = classify_failure(&message);
        status.message = Some(message);
        status.loading_since_ms = None;
        status.loading_stage = None;
        status.loading_total = None;
        // 切换失败后没有任何模型真正加载。若保留 loading 阶段的 model_id，
        // 前端会据此把失败模型仍显示为「已选中」（勾选 + 停止按钮），且点击时
        // 被 pickLocalModel 的「已 ready 则跳过」逻辑吞掉，表现为无法重试。
        status.model_id = None;
        status.model_name = None;
        self.set_status(status);
    }

    /// 请求级失败：不改引擎就绪状态（模型仍在），只把细分状态标记为 RequestFailed。
    ///
    /// 返回面向用户的提示文本：若识别为 Metal 粘性计算错误，会请求看门狗重启
    /// 引擎并返回可读文案（原始错误保留在文案末尾供排查）；其余情况返回 None，
    /// 调用方继续展示原始错误。
    pub fn report_request_failed(&self, message: impl Into<String>) -> Option<String> {
        let raw = message.into();
        let sticky = is_sticky_compute_error(&raw);
        let recoverable = sticky
            && self.crash_count.load(Ordering::SeqCst) < MAX_ENGINE_RETRIES;
        let message = if recoverable {
            log::warn!("检测到推理后端粘性计算错误，请求自愈重启: {raw}");
            self.restart_requested.store(true, Ordering::SeqCst);
            let attempt = self.crash_count.load(Ordering::SeqCst) + 1;
            format!(
                "推理后端计算失败（Metal 内存或资源不足），正在自动重启引擎… ({attempt}/{MAX_ENGINE_RETRIES})。原始错误：{raw}"
            )
        } else if sticky {
            format!(
                "推理后端计算失败，自动重试已用尽。请点「停止引擎」后重新加载模型，或换用更小的模型。原始错误：{raw}"
            )
        } else {
            raw
        };
        let mut status = self.status();
        status.phase = ServicePhase::RequestFailed;
        status.message = Some(message.clone());
        self.set_status(status);
        // 计算类错误无论是否还能自愈，都把可读文案回给调用方展示。
        sticky.then_some(message)
    }

    /// 请求成功后清除瞬时故障标记。
    pub fn report_request_ok(&self) {
        let mut status = self.status();
        if matches!(
            status.phase,
            ServicePhase::RequestFailed | ServicePhase::ConnectionFailed
        ) {
            status.phase = ServicePhase::Ready;
            status.message = None;
            self.set_status(status);
        }
    }

    /// 主动诊断当前后端：安装情况 → 端口健康 → 模型是否驻留。
    /// 用于用户点「刷新」时得到可解释的细分状态，不侵入常规请求路径。
    pub async fn diagnose_phase(self: &Arc<Self>) -> ServicePhase {
        let status = self.status();
        let backend = status
            .backend
            .clone()
            .unwrap_or_else(|| "ollama".to_string());
        let installed = match backend.as_str() {
            "ollama" => super::services::is_installed("ollama"),
            "lmstudio" => super::services::is_installed("lmstudio"),
            _ => true, // 自定义 provider 由用户自行配置，不做本机安装判断
        };
        let phase = if !installed {
            ServicePhase::NotInstalled
        } else {
            let healthy = match backend.as_str() {
                "ollama" => super::services::ollama_healthy(&self.http).await,
                "lmstudio" => super::services::lmstudio_healthy(&self.http).await,
                _ => self.adapter().await.is_some(),
            };
            if !healthy {
                ServicePhase::NotStarted
            } else if self.adapter().await.is_none() {
                ServicePhase::ModelNotLoaded
            } else {
                ServicePhase::Ready
            }
        };
        let mut next = self.status();
        next.phase = phase;
        next.message = None;
        self.set_status(next);
        phase
    }

    /// 对外停止入口：与 switch/unload 串行化。
    /// 不持 switch_lock 时，快速 switch 写入的 ready 状态可能被本函数的
    /// Stopped 覆盖，出现「UI 显示已停止但进程还在跑」。
    pub async fn stop(self: &Arc<Self>) -> AppResult<()> {
        let _switch_guard = self.switch_lock.lock().await;
        // 卸载失败提示已经写进停止后的状态文案里，这里不需要再往外抛。
        self.stop_inner().await.map(|_| ())
    }

    /// 内部停止：调用方必须已持有 switch_lock（switch / unload / stop）。
    ///
    /// 返回值是「卸载失败提示」：调用方若要接着写自己的状态（例如切换模型时写
    /// loading 状态），必须把它一并带过去，否则这条提示会被覆盖掉——
    /// 旧权重还占着内存，用户却什么也看不到。
    async fn stop_inner(&self) -> AppResult<Option<String>> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let active = self.inner.lock().await.take();
        // 卸载失败必须让用户看见：此前无论请求成败都返回 Ok(())，于是「停止
        // 引擎」永远显示成功，但权重其实还留在 Ollama 守护进程里，内存没释放。
        // 但也不能因此中断拆解：sidecar 必须停、状态必须复位。
        // 做法：记下来，写进停止后的状态文案里由界面提示。
        let mut warnings: Vec<String> = Vec::new();
        if let Some(active) = active {
            // Ollama 没有本应用持有的 sidecar：模型驻留在 Ollama 守护进程里。
            // 必须通过 keep_alive=0 主动卸载，否则「停止引擎」后内存不会释放。
            if active.backend == "ollama" {
                let base = format!("http://127.0.0.1:{OLLAMA_PORT}");
                if let Err(err) = crate::engine::ollama::OllamaAdapter::unload_model(
                    &self.http,
                    &base,
                    &active.model_name,
                )
                .await
                {
                    log::warn!("Ollama 模型卸载失败: {}", err.message());
                    warnings.push(format!(
                        "Ollama 模型卸载失败（{}），权重可能仍驻留在内存中",
                        err.message()
                    ));
                }
            }
            if let Some(sidecar) = active.sidecar {
                // 兜底路径：目前 sidecar.stop() 总是成功，但真失败时不能把状态
                // 留在「运行中」——照样复位，并把原因写进状态文案。
                if let Err(err) = sidecar.stop().await {
                    log::warn!("推理进程停止失败: {}", err.message());
                    warnings.push(format!(
                        "推理进程停止失败（{}），进程可能仍在运行",
                        err.message()
                    ));
                }
            }
        }
        self.crash_count.store(0, Ordering::SeqCst);
        self.restart_requested.store(false, Ordering::SeqCst);
        let mut stopped = EngineStatus::default();
        stopped.phase = ServicePhase::Stopped;
        // 失败必须让用户看见：卸载失败 = 权重还占着内存；停止失败 = 进程还在跑。
        if !warnings.is_empty() {
            stopped.message = Some(format!("引擎已停止，但{}", warnings.join("；")));
        }
        self.set_status(stopped);
        Ok((!warnings.is_empty()).then(|| warnings.join("；")))
    }

    /// 用户主动卸载：停引擎 **并清除持久化的切换目标**。
    ///
    /// 与空闲自动卸载（lib.rs 调 stop()，保留 active_target 以便下次对话恢复）不同——
    /// 用户点「卸载」是明确表达「不要再加载这个模型」。若不清除 active_target，
    /// 下一次发消息时 chat_send 的 ensure_ready() 会拿旧目标把它悄悄加载回来，
    /// 表现为「卸载了还能对话」。
    pub async fn unload(self: &Arc<Self>) -> AppResult<()> {
        // 与 switch 串行化：等进行中的切换完成后再停引擎、清目标。否则切换可能
        // 在清 KV 之后完成并重新写入 active_target，导致卸载后下次对话又被加载。
        let _switch_guard = self.switch_lock.lock().await;
        let _ = self.stop_inner().await?;
        let db = self.db.clone();
        // 必须把失败传出去：清不掉 active_target 时，下一次发消息的
        // ensure_ready() 会拿它把模型悄悄加载回来——用户点了「卸载」，
        // 界面显示已卸载，模型却又活了。
        db::call(&db, |conn| {
            db::kv_delete(conn, "active_target")?;
            db::kv_delete(conn, "active_model_id")
        })
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "engine.switch", skip(self), fields(model_id = %target.model_id, source = %target.source))]
    pub async fn switch(self: &Arc<Self>, target: SwitchTarget) -> AppResult<EngineStatus> {
        // 串行化：连点多个模型时排队执行，保证「最后发起的切换」最终生效，
        // 不会因并发 build_active 完成顺序错乱而停留在更早的目标上。
        let _switch_guard = self.switch_lock.lock().await;

        // 已知不兼容的 Safetensors（如 Nanbeige 循环 Transformer）在本地已有
        // 同模型 GGUF 时自动改走 llama.cpp，避免用户眼睁睁看着引擎报裸错误。
        // 发生在短路之前：若该 GGUF 已加载，点击 Safetensors 会直接命中短路。
        let mut target = target;
        let mut fallback_notice = None;
        {
            let models_root = crate::state::resolve_models_dir(&self.db, &self.paths.models_dir);
            if let Some((next, reason)) = gguf_fallback_target(&target, &models_root) {
                tracing::info!(stage = "unsupported_safetensors_gguf_fallback", from = %target.model_id, to = %next.model_id, reason = %reason);
                target = next;
                fallback_notice = Some("该模型架构不受 mistral.rs 支持，已自动改用本地 GGUF（llama.cpp）…");
            }
        }

        // 同模型短路：目标就是当前已就绪的模型时，不必 stop + 重建。
        // 冷加载 12-20s，重复点击已加载模型会白等这段时间，还会瞬时占双份权重
        // （旧进程 stop 前新进程已加载）。显式重载（force_reload）与自愈重启
        // 需要真正重建，跳过短路。
        // 注意：这里必须在 stop() 之前判断，且必须同时校验 status 与 inner，
        // 避免 status 还是 ready 但 adapter 已被空闲卸载摘掉的情况。
        if !target.force_reload.unwrap_or(false) {
            let ready = self.status();
            let has_adapter = self.inner.lock().await.is_some();
            // 只看「引擎是否就绪」，不看 phase。
            // phase 记的是**上一次请求的结果**（report_request_failed 会把它置成
            // RequestFailed 而 state 仍是 ready）。拿它当就绪条件的话，一次
            // 偶发失败（流式空闲超时、Metal 抖动）之后，再点已加载的模型就会
            // 走不到短路 → stop + 卸载权重 + 冷加载 12~20s，表现为「点一下
            // 已加载的模型反而卡住几十秒」。
            if ready.state == "ready"
                && ready.model_id.as_deref() == Some(target.model_id.as_str())
                && has_adapter
            {
                tracing::info!(stage = "switch_short_circuit", model_id = %target.model_id);
                // 上一次请求失败留下的报错要清掉：模型其实是就绪的，界面继续
                // 显示「失败」会误导用户，也会让人以为「重选模型」没生效。
                // report_request_ok 只在确实是请求/连接失败时才复位。
                self.report_request_ok();
                return Ok(self.status());
            }
        }

        let stop_started = Instant::now();
        // switch 已持有 switch_lock，直接调内部版本，避免自锁。
        let stop_result = self.stop_inner().await;
        match &stop_result {
            Ok(_) => tracing::info!(stage = "stop_previous", elapsed_ms = stop_started.elapsed().as_millis()),
            Err(err) => tracing::warn!(stage = "stop_previous", elapsed_ms = stop_started.elapsed().as_millis(), error = %err),
        }
        // 卸载失败的提示必须跟着走到 loading 状态里去：切换模型时下面紧接着就写
        // loading 状态，不带过去的话，这条提示就只剩一行日志，用户看不到——
        // 而旧权重可能还占着内存。
        let unload_warning = match &stop_result {
            Ok(warning) => warning.clone(),
            Err(_) => None,
        };
        stop_result?;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;

        let mut loading = EngineStatus {
            state: "loading".into(),
            phase: ServicePhase::Loading,
            model_id: Some(target.model_id.clone()),
            model_name: Some(target.model_id.clone()),
            message: Some(match (fallback_notice, unload_warning) {
                (Some(notice), Some(warning)) => format!(
                    "{notice}；Ollama 模型卸载失败（{warning}），旧权重可能仍驻留在内存中"
                ),
                (Some(notice), None) => notice.to_string(),
                (None, Some(warning)) => format!(
                    "正在启动推理引擎…；Ollama 模型卸载失败（{warning}），旧权重可能仍驻留在内存中"
                ),
                (None, None) => "正在启动推理引擎…".to_string(),
            }),
            loading_since_ms: Some(now_ms()),
            ..Default::default()
        };
        self.set_status(loading.clone());

        let result = self.build_active(target.clone()).await;
        let mut active = match result {
            Ok(mut active) => {
                // 冷加载 12–20s（首次安装 runtime 可达数分钟）期间用户可能点了
                // 停止 / 一键关停 / 退出。generation 已变就必须杀掉刚起的进程，
                // 绝不能写回 inner——那会留下一个脱离 watchdog 的残留引擎。
                if self.generation.load(Ordering::SeqCst) != generation {
                    if let Some(sidecar) = active.sidecar.take() {
                        sidecar.stop().await.ok();
                    }
                    return Err(AppError::Engine("引擎已被手动停止或切换".into()));
                }
                active
            }
            Err(err) => {
                self.fail(err.message());
                // 关键：切换失败时清掉上一次成功的目标。否则下次发消息时
                // ensure_ready() 会拿旧的 active_target 自动连回 Ollama，
                // 表现为「选了本地模型却自动变成 Ollama 并报错」。
                let db = self.db.clone();
                let _ = db::call(&db, |conn| {
                    db::kv_delete(conn, "active_model_id")?;
                    db::kv_delete(conn, "active_target")
                })
                .await;
                return Err(err);
            }
        };

        loading.backend = Some(active.backend.clone());
        loading.model_name = Some(active.model_name.clone());
        // 首次加载尚无能力缓存时，active.capabilities 可能是 Default（全 false），
        // 在异步探测完成前 UI 会把所有 chip 显示成关闭。先用适配器声明兜底；
        // 下面本地模型的 vision/reasoning 确定性判定会立即修正回来。有缓存时
        // 这段声明会被缓存值覆盖，不影响用户手动设置。
        let declared_caps = active.adapter.capabilities();
        active.capabilities = declared_caps;
        loading.capabilities = active.capabilities;
        loading.state = "ready".into();
        loading.phase = ServicePhase::Ready;
        loading.message = None;
        loading.loading_since_ms = None;
        loading.loading_stage = None;
        loading.loading_total = None;

        // 本地模型的视觉能力从文件本身就能确定：MLX 看 config.json，
        // GGUF 看同目录是否有 mmproj。缓存里历史的 vision=false 不能覆盖它，
        // 否则明明支持图片的 Qwen3-VL 在 UI 上永远显示灰色「视觉」。
        let is_local = target.source.starts_with("local");
        let path = target.path.clone().unwrap_or_default();
        let format = target
            .format
            .clone()
            .unwrap_or_else(|| infer_format(&path).to_string());
        let deterministic_vision = if is_local {
            local_vision_capability(&path, &format)
        } else {
            None
        };
        let deterministic_reasoning = if is_local {
            local_reasoning_capability(&path)
        } else {
            None
        };
        let mut caps_cached = self.cached_caps(&target).await;
        if let Some(caps) = caps_cached.as_mut() {
            if let Some(vision) = deterministic_vision {
                caps.vision = vision;
            }
            if let Some(reasoning) = deterministic_reasoning {
                caps.reasoning = reasoning;
            }
        }
        if let Some(vision) = deterministic_vision {
            loading.capabilities.vision = vision;
            active.capabilities.vision = vision;
        }
        if let Some(reasoning) = deterministic_reasoning {
            loading.capabilities.reasoning = reasoning;
            active.capabilities.reasoning = reasoning;
        } else if is_local {
            // OpenAI 兼容适配器会乐观声明 reasoning=true（外部 provider 合理），
            // 但本地模型识别不出思考家族时必须按不支持处理，否则纯文本 GGUF
            // 首载后能力面板会误报「支持思考」。
            loading.capabilities.reasoning = false;
            active.capabilities.reasoning = false;
        }
        let has_sidecar = active.sidecar.is_some();
        let adapter = active.adapter.clone();
        let caps_known = caps_cached.is_some();

        if let Some(caps) = caps_cached {
            let mut active = active;
            active.capabilities = caps;
            loading.capabilities = caps;
            *self.inner.lock().await = Some(active);
        } else {
            *self.inner.lock().await = Some(active);
        }

        self.set_status(loading.clone());

        // 写回 inner/status 之后、持久化目标之前再次确认：若期间用户点了停止，
        // 不把 active_target 写回数据库，否则下次发消息会悄悄把模型重新加载。
        if self.generation.load(Ordering::SeqCst) != generation {
            return Err(AppError::Engine("引擎已被手动停止或切换".into()));
        }

        // 主动探测能力（异步，不阻塞就绪）。
        if !caps_known {
            let manager = self.clone();
            let target_key = cache_key(&target);
            // 闭包会 move 走 target，但函数后段还要用它持久化 active_target。
            let probe_model_id = target.model_id.clone();
            tokio::spawn(async move {
                // 探测必须给用户的首条消息让路。
                // 探测与主对话共用单槽位（容量 1 的信号量，且是 FIFO 排队）：
                // 若探测在这里 await 抢槽位，它会排在用户消息前面，而探测本身
                // 是一次真实推理（最长 PROBE_TIMEOUT_SECS），整段耗时会被加到
                // 首字延迟上——表现为「刚加载完模型，第一句话迟迟不出字」。
                //
                // 做法：先让出 PROBE_YIELD_GRACE_MS（用户通常在这段时间里点发送），
                // 之后只用**非阻塞**方式抢槽位，抢不到就稍后重试，直到窗口用尽。
                //
                // 为什么不用 await：单槽位信号量是 FIFO 排队，探测若在此排队就会
                // 排到用户消息前面，把整段探测耗时（最长 PROBE_TIMEOUT_SECS）
                // 加到首字延迟上——表现为「刚加载完模型，第一句话迟迟不出字」。
                // 而 try_acquire 不会插队：tokio 的信号量在有等待者时不会把
                // 空闲许可直接发出去，抢不到就说明真的有人在用。
                //
                // 为什么还要重试：抢不到就彻底放弃的话，本次加载永远不会探测，
                // 能力标签会一直停在适配器声明值。重试让探测在引擎空闲后补上，
                // 且任何时候都不会挡住用户的消息。
                tokio::time::sleep(Duration::from_millis(PROBE_YIELD_GRACE_MS)).await;
                let deadline = Instant::now() + Duration::from_millis(PROBE_YIELD_WINDOW_MS);
                let _chat_guard = loop {
                    match manager.acquire_chat_try() {
                        Some(guard) => break guard,
                        None => {
                            if Instant::now() >= deadline {
                                tracing::info!(stage = "probe_skipped_busy", model_id = %probe_model_id);
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(PROBE_YIELD_POLL_MS)).await;
                        }
                    }
                };
                if manager.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                // 切换时只探测 tools（vision 按需），省掉固定 25s 视觉探测。
                let mut caps = probe::probe_tools_only(adapter.as_ref()).await;
                // 本地模型的 vision/reasoning 已由文件确定性判定，探测结果不得改回。
                if let Some(vision) = deterministic_vision {
                    caps.vision = vision;
                }
                let runtime_confirmed = manager
                    .reasoning_runtime
                    .lock()
                    .map(|set| set.contains(&probe_model_id))
                    .unwrap_or(false);
                if runtime_confirmed {
                    caps.reasoning = true;
                } else if let Some(reasoning) = deterministic_reasoning {
                    caps.reasoning = reasoning;
                } else if is_local {
                    // 同上：本地识别不出思考家族就按 false，不能沿用适配器声明。
                    caps.reasoning = false;
                }
                if manager.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                let _ = db::call(&manager.db, move |conn| {
                    db::kv_set(conn, &target_key, &serde_json::to_string(&caps)?)
                })
                .await;
                // 写回前二次校验：db::call 是 await 点，期间用户可能已切换模型。
                // 若不校验，旧模型的探测结果会覆盖新模型的 capabilities，
                // 让 UI 显示错误能力、工具闸门也跟着错。
                let mut inner = manager.inner.lock().await;
                if manager.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                let Some(active) = inner.as_mut() else {
                    return;
                };
                if active.model_id != probe_model_id {
                    return;
                }
                active.capabilities = caps.clone();
                drop(inner);
                if let Ok(mut status) = manager.status.lock() {
                    status.capabilities = caps.clone();
                }
                manager.emit_status();
                manager.emit("engine:capabilities", &caps);
            });
        }

        // 本地 sidecar 崩溃监视。
        if has_sidecar {
            self.spawn_watch(generation);
        }

        let db = self.db.clone();
        let active_id = target.model_id.clone();
        let target_json = serde_json::to_string(&target).unwrap_or_default();
        let persist_started = Instant::now();
        let persist_result = db::call(&db, move |conn| {
            db::kv_set(conn, "active_model_id", &active_id)?;
            db::kv_set(conn, "active_target", &target_json)
        })
        .await;
        match &persist_result {
            Ok(()) => tracing::info!(stage = "persist_target", elapsed_ms = persist_started.elapsed().as_millis()),
            Err(err) => tracing::warn!(stage = "persist_target", elapsed_ms = persist_started.elapsed().as_millis(), error = %err),
        }
        log::info!(
            "引擎就绪: {}/{}",
            loading.backend.clone().unwrap_or_default(),
            loading.model_name.clone().unwrap_or_default()
        );
        Ok(loading)
    }

    async fn cached_caps(&self, target: &SwitchTarget) -> Option<Capabilities> {
        let key = cache_key(target);
        let value = db::call(&self.db, move |conn| db::kv_get(conn, &key))
            .await
            .ok()
            .flatten()?;
        // 旧缓存没有 modelTools 字段，normalize 会用 tools=true 回填「模型支持工具」。
        serde_json::from_str::<Capabilities>(&value).ok().map(Capabilities::normalize)
    }

    #[tracing::instrument(name = "engine.build_active", skip(self), fields(model_id = %target.model_id, source = %target.source))]
    async fn build_active(&self, target: SwitchTarget) -> AppResult<ActiveEngine> {
        match target.source.as_str() {
            s if s.starts_with("provider:") => {
                let conn = target.provider.clone().ok_or_else(|| {
                    AppError::Engine("自定义服务商缺少连接参数，请从模型库重新拉取模型后切换".into())
                })?;
                // 再次校验：历史 KV 里的旧配置可能绕过 save() 校验，切换时兜底拦截。
                super::providers::validate_base_url(&conn.base_url)?;
                // P1.1-B：密钥只从 Secret Service 取，不信任 target 里可能残留的明文。
                // label 即 provider id；取不到（NotFound）时留空，由请求自身报鉴权错误。
                let provider_key = {
                    let db = self.db.clone();
                    let label = conn.label.clone();
                    db::call(&db, move |c| {
                        // 未登记凭据引用的本地服务商（Ollama / LM Studio 等）直接跳过 Keychain，
                        // 避免加载本地模型时触发无关的钥匙串授权弹窗。
                        if !crate::config::secrets::has_registered_ref(c, "provider", &label) {
                            return Ok(None);
                        }
                        match crate::config::secrets::get_secret_detailed(c, "provider", &label) {
                            Ok(v) => Ok(Some(v)),
                            Err(e) if e.kind == crate::config::secrets::SecretErrorKind::NotFound => Ok(None),
                            Err(e) => Err(AppError::Secret(e.kind.as_str().to_string())),
                        }
                    })
                    .await?
                };
                let base = conn.base_url.trim_end_matches('/').to_string();
                let model = target
                    .model_id
                    .split_once(':')
                    .map(|(_, rest)| rest.to_string())
                    .unwrap_or_else(|| target.model_id.clone());
                // 仅当显式提供了健康检查路径时才预检，避免误判（如部分网关注健康端点禁用）。
                if let Some(health) = conn.health_path.as_ref().filter(|p| !p.trim().is_empty()) {
                    let probe = ProviderConfig {
                        id: conn.label.clone(),
                        name: conn.label.clone(),
                        preset: "custom".into(),
                        protocol: conn.protocol.clone(),
                        base_url: base.clone(),
                        api_key: provider_key.clone().unwrap_or_default(),
                        models_path: String::new(),
                        health_path: health.clone(),
                        start_cmd: String::new(),
                        stop_cmd: String::new(),
                        builtin: false,
                        configured: true,
                        has_secret: false,
                        created_at: 0,
                    };
                    if !super::providers::healthy(&self.http, &probe).await {
                        return Err(AppError::Engine(format!(
                            "未检测到「{}」本地服务（{}）。请先在模型库启动该服务。",
                            conn.label, base
                        )));
                    }
                }
                let adapter: Arc<dyn EngineAdapter> = if conn.protocol == "ollama" {
                    Arc::new(OllamaAdapter::new(self.http.clone(), base, model.clone()))
                } else {
                    Arc::new(OpenAiCompat::new(
                        self.http.clone(),
                        base,
                        provider_key.filter(|k| !k.is_empty()),
                        &model,
                        &conn.label,
                    ))
                };
                let backend_label = format!("provider:{}", conn.label);
                Ok(ActiveEngine {
                    adapter,
                    sidecar: None,
                    backend: backend_label,
                    model_id: target.model_id.clone(),
                    model_name: model,
                    capabilities: Capabilities::default(),
                    spec: None,
                })
            }
            "ollama" => {
                let base = format!("http://127.0.0.1:{OLLAMA_PORT}");
                if !OllamaAdapter::ping(&self.http, &base).await {
                    return Err(AppError::Engine(
                        "未检测到本机 Ollama 服务（11434）。请在下方点击「启动 Ollama」，或在模型库中加载本地 GGUF / MLX 模型后重试。".into(),
                    ));
                }
                let model = target
                    .model_id
                    .strip_prefix("ollama:")
                    .unwrap_or(&target.model_id)
                    .to_string();
                let adapter: Arc<dyn EngineAdapter> =
                    Arc::new(OllamaAdapter::new(self.http.clone(), base, &model));
                Ok(ActiveEngine {
                    adapter,
                    sidecar: None,
                    backend: "ollama".into(),
                    model_id: target.model_id.clone(),
                    model_name: model,
                    capabilities: Capabilities::default(),
                    spec: None,
                })
            }
            "lmstudio" => {
                let base = format!("http://127.0.0.1:{LMSTUDIO_PORT}");
                let probe = self
                    .http
                    .get(format!("{base}/v1/models"))
                    .timeout(Duration::from_millis(1200))
                    .send()
                    .await;
                match probe {
                    Ok(resp) if resp.status().is_success() => {}
                    _ => {
                        return Err(AppError::Engine(
                            "未检测到 LM Studio 本地服务（1234）。请在下方点击「启动 LM Studio」，或在 LM Studio 中开启 Local Server 后重试。"
                                .into(),
                        ))
                    }
                }
                let model = target
                    .model_id
                    .strip_prefix("lmstudio:")
                    .unwrap_or(&target.model_id)
                    .to_string();
                let adapter: Arc<dyn EngineAdapter> = Arc::new(OpenAiCompat::new(
                    self.http.clone(),
                    base,
                    None,
                    &model,
                    "LM Studio",
                ));
                Ok(ActiveEngine {
                    adapter,
                    sidecar: None,
                    backend: "lmstudio".into(),
                    model_id: target.model_id.clone(),
                    model_name: model,
                    capabilities: Capabilities::default(),
                    spec: None,
                })
            }
            _ => self.build_local(target).await,
        }
    }

    #[tracing::instrument(name = "engine.build_local", skip(self), fields(model_id = %target.model_id))]
    async fn build_local(&self, target: SwitchTarget) -> AppResult<ActiveEngine> {
        let prepare_started = Instant::now();
        let path = target
            .path
            .clone()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| AppError::Engine("本地模型缺少文件路径".into()))?;
        // 文件可能已被用户删除/移动，但模型库还残留记录。此时 llama-server 会
        // 拿到空路径直接退出，只报「未报告监听端口」难以定位——提前校验并给出
        // 明确提示，引导用户重新扫描模型库或重新下载。
        if !std::path::Path::new(&path).exists() {
            return Err(AppError::Engine(format!(
                "模型文件不存在：{path}。可能已被移动或删除，请在模型库重新扫描或重新下载。"
            )));
        }
        let format = if std::path::Path::new(&path).is_dir() {
            // 目录格式以 config.json 和权重为准，不能信任模型库里可能过期的 format。
            // 否则 MLX 量化 safetensors 会被误送进 mistral.rs，启动后请求返回 503。
            infer_format(&path).to_string()
        } else {
            target
                .format
                .clone()
                .unwrap_or_else(|| infer_format(&path).to_string())
        };
        self.set_loading_stage(0, 4, format!("正在识别模型格式（{format}）…"));
        // 已知架构冲突在启动引擎前拦下：与其让用户看到 mistral.rs 的裸英文报错，
        // 不如直接说明原因和可行替代（GGUF / llama.cpp）。switch 已尝试过自动兜底，
        // 走到这里说明本地没有可用的同模型 GGUF。
        if format == "safetensors" {
            if let Some(reason) = safetensors_arch_issue(&path) {
                return Err(AppError::Engine(format!(
                    "{reason}\n\n请下载该模型的 GGUF 版本（ForU 会用 llama.cpp 加载）；Safetensors 版本无法在当前引擎运行。"
                )));
            }
        }
        // FS 统计（含整目录 dir_size）放到 blocking 线程池，避免占住 Tokio worker
        // 导致全应用命令排队。target 已给出 size 时直接跳过。
        let size = if target.size_bytes.is_some() {
            target.size_bytes
        } else {
            let size_path = std::path::PathBuf::from(&path);
            let is_dir_format = matches!(format.as_str(), "mlx" | "safetensors" | "onnx");
            tokio::task::spawn_blocking(move || {
                std::fs::metadata(&size_path)
                    .ok()
                    .map(|m| m.len())
                    .or_else(|| {
                        is_dir_format
                            .then(|| crate::infra::scanner::dir_size(&size_path))
                    })
            })
            .await
            .unwrap_or(None)
        };
        // 加载前实时刷新内存口径：启动快照可能已过时（用户关闭了其它 App
        // 释放内存，或先用 Ollama 加载过模型）。避免用旧值误杀本可运行的模型。
        let fresh_hw = crate::platform::refresh_available(&self.hw);
        self.set_loading_stage(1, 4, "正在评估内存与上下文窗口…");
        // llama.cpp 启动选项在内存评估之前读取：mmap/lazy 加载不要求权重常驻，
        // 内存闸门与上下文档位必须按同一口径计算，否则仍会把大模型误杀。
        // 优先级：本次加载按模型保存的参数（target.launch）> 全局默认。
        // 关键：按模型覆盖只作用于当前模型，给大模型设的低内存参数不会污染其它
        // 原本全速运行的模型（用户 60 → 20 tok/s 的根因就是全局参数污染）。
        let mut llama_opts = if format == "gguf" {
            LlamaLaunchOptions::from_db(&self.db)
        } else {
            LlamaLaunchOptions::default()
        };
        if let Some(launch) = target.launch.as_ref() {
            llama_opts.apply_overrides(launch, size);
        }
        // 16 GiB Mac 上的大模型（如 Qwen4-35B-A3B 2-bit，文件 23 GiB）不能强推
        // --n-gpu-layers 99：实测首字即 OOM 或持续 swap，速度从约 40 掉到 14 tok/s。
        // 只在用户没有显式指定层数时启用自动 fit；小模型与其它后端完全不受影响。
        if !llama_opts.explicit_gpu_layers && needs_auto_fit(size, fresh_hw.usable_memory_bytes) {
            llama_opts.auto_fit = true;
            if llama_opts.load_mode == "auto" {
                llama_opts.load_mode = "mmap".into();
            }
            if llama_opts.lazy_mode == "auto" {
                llama_opts.lazy_mode = "on".into();
            }
            // turbo 会把 --load-mode 切到 none，把 PLE 表整份读入内存；超过内存的
            // 模型上这等于主动制造 swap，因此自动关闭（用户显式指定层数时不干预）。
            if llama_opts.turbo {
                log::warn!("模型权重超过可用内存，已关闭极速模式以避免权重常驻换页");
                llama_opts.turbo = false;
            }
            tracing::info!(
                stage = "auto_fit",
                weight_gib = size.map(|b| b / 1024 / 1024 / 1024).unwrap_or(0),
                usable_gib = fresh_hw.usable_memory_bytes / 1024 / 1024 / 1024,
                "权重超过可用内存，省略 --n-gpu-layers，使用 mmap + lazy + 自动 fit"
            );
        }
        let weight_mode = llama_opts.weight_mode();
        // 上下文档位：权重与 KV(q8_0) 都在可用预算内的最高档；未知大小用默认值。
        let mut chosen_ctx = DEFAULT_CTX;
        if let Some(size) = size.filter(|s| *s > 0) {
            chosen_ctx = crate::platform::choose_ctx_tier_with_mode(
                size,
                fresh_hw.usable_memory_bytes,
                weight_mode,
            );
        }
        // 用户在加载时显式指定的窗口优先于自动档位。只有内置 llama.cpp 接受
        // --ctx-size；MLX / ONNX 的窗口由模型自身决定，忽略该值。
        // 真实 KV 每 token 字节数（来自 GGUF 元数据）；读不到时保持 None 走旧估算。
        let mut kv_per_token: Option<u64> = None;
        if format == "gguf" {
            if let Some(override_ctx) = target.ctx_override.filter(|value| *value > 0) {
                // 下限 512、上限 1M：挡住误输入，同时保留用户自由度。
                chosen_ctx = override_ctx.clamp(512, 1_048_576);
            }
            // 旧估算漏乘 kv_heads，手填大窗口（如 12B 模型 262K）时 KV 被低估
            // 一个数量级：真实十几 GB 的 KV 分配会把加载拖成几分钟甚至换页卡死。
            // 这里读 GGUF 头部元数据（仅几 KB IO）按真实形状封顶。
            let meta_path = path.clone();
            let shape = tokio::task::spawn_blocking(move || crate::infra::gguf_meta::kv_shape(&meta_path))
                .await
                .unwrap_or(None);
            if let Some(shape) = shape {
                kv_per_token = Some(shape.kv_bytes_per_token);
                let before = chosen_ctx;
                if let Some(weight) = size.filter(|s| *s > 0) {
                    chosen_ctx = crate::platform::cap_ctx_by_kv_budget_with_mode(
                        chosen_ctx,
                        shape.kv_bytes_per_token,
                        weight,
                        fresh_hw.usable_memory_bytes,
                        weight_mode,
                    );
                }
                // 超过模型训练窗口没有意义，llama.cpp 也会拒绝。
                if shape.train_ctx > 0 {
                    chosen_ctx = chosen_ctx.min(shape.train_ctx);
                }
                if chosen_ctx < before {
                    log::warn!(
                        "上下文窗口 {before} 超出内存/训练预算，自动降为 {}（KV {} B/token）",
                        chosen_ctx,
                        shape.kv_bytes_per_token
                    );
                }
            }
        } else if matches!(format.as_str(), "mlx" | "safetensors" | "onnx") {
            // 这些运行时不接受上下文参数：自动档位只能当作「内存安全上限」，
            // 绝不能超过模型 config 里的真实窗口，否则请求必然溢出。
            if let Some(model_max) = max_context_from_config(&path) {
                chosen_ctx = chosen_ctx.min(model_max);
            }
        }
        // MLX 等运行时无法设置窗口，用户在加载时填的值改作「对话上下文软上限」：
        // 只限制我们发送的历史长度，不能超过模型真实窗口。
        let soft_ctx_limit = if format == "gguf" {
            0
        } else {
            target
                .ctx_override
                .filter(|value| *value > 0)
                .map(|value| value.min(chosen_ctx))
                .unwrap_or(0)
        };
        self.current_ctx_limit.store(soft_ctx_limit, Ordering::Relaxed);
        // 内存闸门使用最终窗口：手动加大窗口导致放不下时明确拒绝，
        // 而不是让 llama-server 在加载中途被系统杀掉。
        if let Some(size) = size.filter(|s| *s > 0) {
            // 有真实 KV 形状时按实际字节数评估，否则退回保守估算。
            let kv_bytes = kv_per_token
                .map(|per| per.saturating_mul(chosen_ctx))
                .unwrap_or_else(|| crate::platform::estimate_kv_bytes_at(chosen_ctx));
            if let crate::platform::LoadDecision::Reject { reason, .. } =
                crate::platform::evaluate_load_with_mode(&fresh_hw, size, kv_bytes, weight_mode)
            {
                let hint = target
                    .ctx_override
                    .filter(|value| *value > 0)
                    .map(|_| {
                        format!(
                            "（本次手动指定上下文 {chosen_ctx} tokens；可调小后重试，或留空使用自动档位）"
                        )
                    })
                    .unwrap_or_default();
                return Err(AppError::Engine(format!("{reason}{hint}")));
            }
        }

        if weight_mode == crate::platform::WeightMode::Paged
            && size.map_or(false, |bytes| bytes > fresh_hw.total_memory_bytes)
        {
            log::warn!(
                "权重 {} 超过物理内存 {}，使用 mmap 按需加载；首字响应可能较慢",
                crate::platform::human_gb(size.unwrap_or(0)),
                crate::platform::human_gb(fresh_hw.total_memory_bytes)
            );
            self.set_loading_stage(1, 4, "模型大于物理内存，正在以 mmap 按需加载…");
        }

        // HF 缓存快照路径的末级是 commit sha，不能当展示名；统一走仓储的
        // model_display_name（优先取 local:hf:<org>/<repo> 中的仓库名）。
        let model_name = model_display_name(&target.model_id, Some(&path), target.repo.as_deref());
        let api_key = uuid::Uuid::new_v4().simple().to_string();

        // MLX 投机解码：模型库里存在同 model_type/vocab_size 且显著更小的本地
        // 模型时作为草稿（经验上解码吞吐 +30-80%）。仅在启动期扫一次目录，
        // 没有候选时零开销、行为与从前完全一致。
        let models_root = crate::state::resolve_models_dir(&self.db, &self.paths.models_dir);
        // 草稿探测读取整个模型库目录，必须在 blocking 线程池执行。
        let mlx_draft = if format == "mlx" {
            let draft_path = path.clone();
            let draft_root = models_root.clone();
            tokio::task::spawn_blocking(move || find_draft_model(&draft_path, &draft_root))
                .await
                .unwrap_or(None)
        } else {
            None
        };

        // MLX 后端选择：视觉模型（Qwen3-VL 等）与「mlx-lm 尚未实现的新架构」
        // （如 MiniCPM5 MoE，model_type=minicpm5_moe）都由 mlx-vlm 承载；
        // 纯文本且 mlx-lm 已支持的模型继续走更快更稳的 mlx-lm。
        let mut use_vlm = false;
        // GGUF 多模态必须单独加载投影权重；llama.cpp 不会从主模型里自动拆出视觉塔。
        // 只认同目录下的 mmproj*.gguf / *projector*.gguf，避免误把另一个模型当投影。
        let mmproj = if format == "gguf" {
            find_mmproj(&path)
        } else {
            None
        };
        // MTP / 草稿权重：同目录下存在时交给 llama.cpp 做投机解码（明显提速）。
        // 运行时不支持或草稿不兼容时，下面的启动会失败一次并自动回退普通模式。
        let mtp_draft = if format == "gguf" {
            find_mtp_draft(&path)
        } else {
            None
        };
        // 极速模式：仅用户显式开启时生效，且只影响内置 llama.cpp。
        // 加大 batch/ubatch 提升 prefill 吞吐，--load-mode none 避免生成期缺页抖动。
        let turbo = format == "gguf" && llama_opts.turbo;
        let draft_path = mtp_draft.as_ref().map(|(path, _)| path.as_str());
        let draft_kind = mtp_draft.as_ref().map(|(_, kind)| *kind);
        self.set_loading_stage(2, 4, "正在准备推理运行时…");
        let (program, args, label, served_model, backend) = if format == "mlx" {
            let (program, vlm) = resolve_mlx_program(&path, &self.paths.data_dir).await?;
            use_vlm = vlm;
            // 关键：服务端收到 --port 0 时只把请求的 0 原样打印，不报告内核实际
            // 分配的端口，本应用无从得知真实监听地址。改为预分配具体端口显式传入。
            let port = super::sidecar::allocate_loopback_port()?;
            let mut args = vec![
                "--model".to_string(),
                path.clone(),
                "--host".to_string(),
                BIND_HOST.to_string(),
                "--port".to_string(),
                port.to_string(),
            ];
            if use_vlm {
                // mlx-vlm 0.8.4 起支持 --max-tokens（此前版本没有该启动参数）。
                // 给足与 mlx-lm 一致的生成预算，避免思考型模型正文被截断；
                // 投机解码草稿与这些模型架构不同，也不在这里启用。
                args.push("--max-tokens".to_string());
                args.push(MLX_DEFAULT_MAX_TOKENS.to_string());
                if std::env::var("LOCAL_LLM_MLX_API_KEY").is_ok() {
                    args.push("--api-key".into());
                    args.push(api_key.clone());
                }
            } else {
                // mlx-lm 默认预算 512 对思考型模型太小：thinking 未结束就被截断。
                args.push("--max-tokens".to_string());
                args.push(MLX_DEFAULT_MAX_TOKENS.to_string());
                args.extend(mlx_perf_args());
                if let Some(draft) = &mlx_draft {
                    args.push("--draft-model".to_string());
                    args.push(draft.clone());
                }
                if std::env::var("LOCAL_LLM_MLX_API_KEY").is_ok() {
                    args.push("--api-key".into());
                    args.push(api_key.clone());
                }
            }
            (
                program,
                args,
                if use_vlm { "MLX-VLM".to_string() } else { "MLX".to_string() },
                mlx_served_model(&path),
                // 顶栏要如实显示是哪个后端在跑：视觉模型与 mlx-lm 未实现的新架构
                // （如 MiniCPM5 MoE）由 MLX-VLM 承载，不能都显示成 MLX。
                if use_vlm { "mlx-vlm".to_string() } else { "mlx".to_string() },
            )
        } else if format == "safetensors" || path.ends_with(".safetensors") {
            // 通用 HF Safetensors 仓库：mistral.rs 原生加载，无需转换。
            let program = registry::ensure_mistralrs_runtime(&self.paths.data_dir).await?;
            let port = super::sidecar::allocate_loopback_port()?;
            let mistral_path = path.clone();
            let args = tokio::task::spawn_blocking(move || mistralrs_args(&mistral_path, port))
                .await
                .unwrap_or_else(|_| mistralrs_args(&path, port));
            (
                program,
                args,
                "mistral.rs".to_string(),
                "default".to_string(),
                "mistralrs".to_string(),
            )
        } else if format == "onnx" {
            let (program, bridge) = registry::ensure_onnx_runtime(&self.paths.data_dir).await?;
            let port = super::sidecar::allocate_loopback_port()?;
            let args = vec![
                bridge.to_string_lossy().to_string(),
                "--model".to_string(),
                path.clone(),
                "--host".to_string(),
                BIND_HOST.to_string(),
                "--port".to_string(),
                port.to_string(),
            ];
            (
                program,
                args,
                "ONNX Runtime GenAI".to_string(),
                mlx_served_model(&path),
                "onnx".to_string(),
            )
        } else {
            let program = registry::llama_server_binary(&self.paths.data_dir).ok_or_else(|| {
                AppError::Engine(
                    "未找到 llama-server。请安装 llama.cpp（brew install llama.cpp），或改用 Ollama / MLX 模型"
                        .into(),
                )
            })?;
            let args = llama_launch_args(
                &path,
                chosen_ctx,
                mmproj.as_deref(),
                draft_path,
                draft_kind,
                &llama_opts,
            );
            (
                program,
                args,
                "llama.cpp".to_string(),
                "local-model".to_string(),
                "llama.cpp".to_string(),
            )
        };

        // MLX 架构预检：mlx_lm.server 先把 HTTP 端口监听起来，再在后台生成线程
        // 里加载权重。架构不受支持时线程直接死亡，进程与端口却仍然存活，启动探测
        // 与 watchdog 都发现不了，用户直到第一次推理才拿到晦涩的
        // 「HTTP 404 {"error": "generation thread died"}」。这里在 spawn 之前
        // 用 runtime 自带的 mlx_lm/models 模块做等价判定，提前给出明确报错。
        if format == "mlx" && !use_vlm {
            precheck_mlx_architecture(&program, &path)?;
        }

        let mut spec = LocalSpec {
            path: path.clone(),
            format: format.clone(),
            model_id: target.model_id.clone(),
            model_name: model_name.clone(),
            backend_label: label.clone(),
            ctx: chosen_ctx,
            mlx_draft,
            mmproj,
            draft: mtp_draft.as_ref().map(|(path, _)| path.clone()),
            draft_kind: mtp_draft.as_ref().map(|(_, kind)| (*kind).to_string()),
            turbo,
            use_vlm,
            // 视觉支持与否只取决于模型文件：加载时判定一次即可，
            // 之后每轮发消息直接读这个字段，不再碰文件系统。
            vision_reason: local_vision_reason(&path, &format),
            launch: llama_opts.clone(),
        };
        self.current_ctx.store(chosen_ctx, Ordering::Relaxed);
        // 投机解码是否真的启用（GGUF 走 MTP、MLX 走草稿模型），供右栏展示。
        let draft_active = spec.draft.is_some() || spec.mlx_draft.is_some();
        self.current_draft.store(draft_active, Ordering::Relaxed);
        self.current_turbo.store(spec.turbo, Ordering::Relaxed);
        tracing::info!(
            stage = "runtime_prepare",
            backend = %backend,
            format = %format,
            elapsed_ms = prepare_started.elapsed().as_millis()
        );

        let mut sidecar_result = self
            .launch_sidecar(&spec, program.clone(), args, api_key.clone())
            .await;
        // 第一级回退：极速参数不被当前运行时接受时，保留草稿、退回标准参数。
        if let Err(error) = &sidecar_result {
            if spec.turbo {
                log::warn!("极速参数启动失败，保留草稿并回退标准参数：{}", error.message());
                spec.turbo = false;
                spec.launch = spec.launch.with_turbo(false);
                self.current_turbo.store(false, Ordering::Relaxed);
                let fallback = llama_launch_args(
                    &spec.path,
                    spec.ctx,
                    spec.mmproj.as_deref(),
                    spec.draft.as_deref(),
                    spec.draft_kind.as_deref(),
                    &spec.launch,
                );
                sidecar_result = self
                    .launch_sidecar(&spec, program.clone(), fallback, api_key.clone())
                    .await;
            }
        }
        // 第二级回退：草稿仍加载失败（架构/vocab 不兼容）时退回普通模式。
        if let Err(error) = &sidecar_result {
            if spec.draft.is_some() {
                log::warn!("MTP/草稿加载失败，回退普通模式：{}", error.message());
                spec.draft = None;
                spec.draft_kind = None;
                self.current_draft.store(false, Ordering::Relaxed);
                let fallback = llama_launch_args(
                    &spec.path,
                    spec.ctx,
                    spec.mmproj.as_deref(),
                    None,
                    None,
                    &spec.launch,
                );
                sidecar_result = self
                    .launch_sidecar(&spec, program.clone(), fallback, api_key.clone())
                    .await;
            }
        }
        // 第三级回退：高级参数（load-mode / lazy-mode / -ot / 附加参数）与当前
        // 运行时不兼容时，去掉这些参数再启动一次，避免用户被错误配置卡死。
        if let Err(error) = &sidecar_result {
            let custom = !spec.launch.extra_args.is_empty()
                || spec.launch.load_mode != "auto"
                || spec.launch.lazy_mode != "auto"
                || !spec.launch.tensor_overrides.is_empty();
            if custom {
                log::warn!("llama.cpp 高级参数启动失败，使用默认加载参数重试：{}", error.message());
                spec.launch = spec.launch.safe_fallback();
                let fallback = llama_launch_args(
                    &spec.path,
                    spec.ctx,
                    spec.mmproj.as_deref(),
                    spec.draft.as_deref(),
                    spec.draft_kind.as_deref(),
                    &spec.launch,
                );
                sidecar_result = self
                    .launch_sidecar(&spec, program, fallback, api_key.clone())
                    .await;
            }
        }
        let sidecar = sidecar_result?;
        // 记录真正生效的 GPU 层数（含回退后的值），供前端如实展示 Metal/CPU。
        // 非 llama.cpp 后端没有 --n-gpu-layers 概念，记为 -1（未知）；
        // 自动 fit 记为 -2，UI 显示「Metal · 自动分配」而不是谎报 99 层。
        self.current_gpu_layers.store(
            if format != "gguf" {
                -1
            } else if spec.launch.auto_fit {
                -2
            } else {
                spec.launch.gpu_layers
            },
            Ordering::Relaxed,
        );
        self.set_loading_stage(3, 4, "推理引擎已启动，正在加载模型权重…");
        if use_vlm {
            // mlx-vlm 的 /v1/models 在权重加载完成前返回空列表，此时推理会 503。
            // 不等待的话紧随其后的能力探测会拿到 503，把视觉模型误判成不支持图片。
            wait_mlx_vlm_ready(&self.http, &sidecar.base_url(), &api_key).await?;
        } else if format == "mlx" {
            // mlx_lm.server 先启动生成线程、再监听端口；/health 反映的是
            // 「生成线程是否活着」，而权重是在该线程里加载的 → 加载期间线程一直
            // 活着，/health 一直是 200。只有线程已经死了（加载 OOM / 权重损坏）
            // 才会返回 503，此时必须快速失败，否则一次明确的失败会被拖成几分钟
            // 的假死（旧的 180 秒轮询就是这样）。详见 wait_mlx_lm_ready。
            wait_mlx_lm_ready(&self.http, &sidecar.base_url()).await?;
        }
        let adapter: Arc<dyn EngineAdapter> = Arc::new(OpenAiCompat::new(
            self.http.clone(),
            sidecar.base_url(),
            Some(api_key),
            served_model,
            label.clone(),
        ));
        Ok(ActiveEngine {
            adapter,
            sidecar: Some(sidecar),
            backend,
            model_id: target.model_id,
            model_name,
            capabilities: Capabilities::default(),
            spec: Some(spec),
        })
    }

    #[tracing::instrument(name = "engine.launch_sidecar", skip_all, fields(backend = %spec.backend_label, format = %spec.format, model_id = %spec.model_id))]
    async fn launch_sidecar(
        &self,
        spec: &LocalSpec,
        program: std::path::PathBuf,
        args: Vec<String>,
        api_key: String,
    ) -> AppResult<SidecarProcess> {
        super::sidecar::spawn(super::sidecar::SpawnSpec {
            program,
            args,
            api_key,
            pid_file: self.paths.engine_pid_file.clone(),
            display_name: spec.backend_label.clone(),
            log_tail: self.log_tail.clone(),
        })
        .await
        .map_err(|err| {
            let text = err.to_string();
            let lower = text.to_ascii_lowercase();
            // 内置 llama.cpp 版本过旧，不认识新模型的分词器（如 qwen4）。
            // 这类错误改任何加载参数都绕不过去，只能升级引擎——明确告诉用户
            // 去「推理引擎」点升级，而不是让他对着英文日志猜。
            if let Some(message) = old_tokenizer_hint(&text) {
                return AppError::Engine(format!("{message}\n\n{text}"));
            }
            // 已下载到本地的模型：把引擎裸错误翻译成中文原因。
            // 这两个错误已在下载前预检中覆盖，这里兜住本地文件/旧缓存场景。
            if lower.contains("unknown model architecture") {
                let arch = quoted_value_after(&text, "unknown model architecture:")
                    .unwrap_or_else(|| "未知架构".into());
                return AppError::Engine(format!(
                    "模型架构「{arch}」不受 llama.cpp 支持：这类模型（如对比式嵌入模型）只输出向量、不做文本生成。请改用 Qwen、Llama、Gemma 等主流生成模型的 GGUF 版本。\n\n{text}"
                ));
            }
            if lower.contains("unsupported hugging face transformers")
                && lower.contains("model class")
            {
                let class = quoted_value_after(&text, "model class ")
                    .unwrap_or_else(|| "未知架构".into());
                return AppError::Engine(format!(
                    "模型架构「{class}」不受 mistral.rs 支持：这类模型依赖自定义 Transformers 实现（例如 Nanbeige 小模型的循环 Transformer），无法用 Safetensors 直接加载。请改用该模型的 GGUF 版本（走 llama.cpp）。\n\n{text}"
                ));
            }
            if lower.contains("expected exactly one architecture") {
                return AppError::Engine(format!(
                    "模型的 config.json 缺少可用的 architectures 声明，mistral.rs 要求恰好一个架构，无法加载（常见于依赖 transformers 自定义代码的嵌入/多模态模型）。请改用标准 Safetensors 生成模型或其 GGUF 版本。\n\n{text}"
                ));
            }
            let is_safetensors =
                spec.format == "safetensors" || spec.path.to_ascii_lowercase().ends_with(".safetensors");
            if is_safetensors
                && (text.contains("does not fit") || text.contains("exceeds total capacity"))
            {
                return AppError::Engine(format!(
                    "{text}\n\n建议：该 safetensors 权重即使量化后仍超出当前可用统一内存。优先下载同模型的 GGUF Q4_K_M 版本（走 llama.cpp，与 Ollama 相同的内存策略）；或关闭其它占用内存的应用后重试。"
                ));
            }
            err
        })
    }

    fn spawn_watch(self: &Arc<Self>, generation: u64) {
        let manager = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(ENGINE_WATCH_INTERVAL_MS)).await;
                if manager.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                // Metal 粘性计算错误时进程仍存活、端口仍监听，只查 is_running()
                // 永远发现不了；请求路径置位的 restart_requested 在这里兑现。
                let (crashed, reason) = {
                    let mut inner = manager.inner.lock().await;
                    let Some(active) = inner.as_mut() else { return };
                    let Some(sidecar) = active.sidecar.as_mut() else {
                        // 外部服务没有可重建的 sidecar，清掉残留标记后退出监控。
                        manager.restart_requested.store(false, Ordering::SeqCst);
                        return;
                    };
                    let dead = !sidecar.is_running();
                    let requested = manager.restart_requested.swap(false, Ordering::SeqCst);
                    (
                        dead || requested,
                        if requested { "推理后端计算错误" } else { "推理进程意外退出" },
                    )
                };
                if !crashed {
                    continue;
                }
                let count = manager.crash_count.fetch_add(1, Ordering::SeqCst) + 1;
                // 把旧 sidecar 摘出来显式异步停止：Compute error 自愈时进程仍活着，
                // 直接 drop 会走同步 stop_sync，在 tokio worker 上 sleep 最多 5s。
                let (spec, old_sidecar) = {
                    let mut inner = manager.inner.lock().await;
                    let Some(active) = inner.as_mut() else { return };
                    let old = active.sidecar.take();
                    // OOM 降档防线：连续崩溃时把 ctx 逐轮减半（下限 4096），
                    // 大档位引发的内存崩溃在下一轮重试即可恢复；
                    // 权重本身就放不下的情况不受影响，最终仍走既有报错。
                    let spec = active.spec.as_mut().map(|s| {
                        s.ctx = crate::platform::downgrade_ctx(s.ctx);
                        s.clone()
                    });
                    (spec, old)
                };
                if let Some(mut sidecar) = old_sidecar {
                    if sidecar.is_running() {
                        if let Err(err) = sidecar.stop().await {
                            log::warn!("自愈重启前停止旧进程失败: {}", err.message());
                        }
                    }
                }
                // 拿锁期间用户可能已切换模型：generation 变化则本次自愈作废，
                // 不能再写 loading/error 状态覆盖新模型。
                if manager.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                if count > MAX_ENGINE_RETRIES {
                    let mut status = manager.status();
                    status.state = "error".into();
                    status.phase = ServicePhase::RequestFailed;
                    status.retries = count;
                    status.message = Some("推理进程反复退出，已停止自动重试".into());
                    manager.set_status(status.clone());
                    manager.emit(
                        "engine:crashed",
                        serde_json::json!({
                            "retries": count,
                            "message": status.message,
                        }),
                    );
                    return;
                }
                let mut status = manager.status();
                status.state = "loading".into();
                status.phase = ServicePhase::Loading;
                status.retries = count;
                status.message = Some(format!("{reason}，正在重试… ({count}/{MAX_ENGINE_RETRIES})"));
                manager.set_status(status.clone());
                manager.emit("engine:restarting", &status);

                let Some(spec) = spec else {
                    return;
                };
                match manager.relaunch(&spec, generation).await {
                    Ok(()) => continue,
                    Err(err) => {
                        // 用户已切换到新模型：这是一次过期的自愈，静默放弃，
                        // 绝不能 fail() 覆盖刚切换成功的新模型状态。
                        if manager.generation.load(Ordering::SeqCst) != generation {
                            return;
                        }
                        log::warn!("重试启动失败: {}", err.message());
                        manager.fail(err.message());
                        return;
                    }
                }
            }
        });
    }

    #[tracing::instrument(name = "engine.relaunch", skip(self), fields(model_id = %spec.model_id, backend = %spec.backend_label))]
    async fn relaunch(self: &Arc<Self>, spec: &LocalSpec, generation: u64) -> AppResult<()> {
        let api_key = uuid::Uuid::new_v4().simple().to_string();
        // local_command 内部含整目录 read_dir / dir_size，移到 blocking 线程池。
        let spec_clone = spec.clone();
        let data_dir = self.paths.data_dir.clone();
        let cmd_key = api_key.clone();
        let (program, args, served_model) = tokio::task::spawn_blocking(move || {
            local_command(&spec_clone, &cmd_key, &data_dir)
        })
        .await
        .map_err(|e| AppError::Engine(format!("构建启动命令失败: {e}")))??;
        let sidecar = self
            .launch_sidecar(spec, program, args, api_key.clone())
            .await?;
        if self.generation.load(Ordering::SeqCst) != generation {
            sidecar.stop().await.ok();
            return Err(AppError::Engine("引擎已被手动切换".into()));
        }
        // 与首次启动一致：必须在引擎真正可用后再标 ready。
        // mlx-vlm 是端口先就绪、权重后加载（/v1/models 在加载完成前为空）；
        // mlx_lm 则相反——端口就绪即代表生成线程已启动，/health 只会在线程
        // 死掉时才是 503。两种语义都要在这里判一次，不能只看端口。
        if spec.use_vlm {
            wait_mlx_vlm_ready(&self.http, &sidecar.base_url(), &api_key).await?;
        } else if spec.format == "mlx" {
            wait_mlx_lm_ready(&self.http, &sidecar.base_url()).await?;
        }
        let adapter: Arc<dyn EngineAdapter> = Arc::new(OpenAiCompat::new(
            self.http.clone(),
            sidecar.base_url(),
            Some(api_key),
            served_model,
            spec.backend_label.clone(),
        ));
        let caps = self.status().capabilities;
        {
            let mut inner = self.inner.lock().await;
            // 最后一次确认：generation 检查与写回 inner 之间用户可能点了停止。
            // 若已被停止，绝不能把新进程登记成当前引擎——那会留下一个无人管理的
            // 残留进程继续占用几 GB 内存。
            if self.generation.load(Ordering::SeqCst) != generation {
                drop(inner);
                sidecar.stop().await.ok();
                return Err(AppError::Engine("引擎已被手动停止".into()));
            }
            *inner = Some(ActiveEngine {
                adapter,
                sidecar: Some(sidecar),
                backend: if spec.format == "mlx" {
                    // 与首次启动保持一致：MLX-VLM 承载的模型不能退回显示 MLX。
                    if spec.use_vlm { "mlx-vlm".into() } else { "mlx".into() }
                } else if spec.format == "safetensors" {
                    "mistralrs".into()
                } else if spec.format == "onnx" {
                    "onnx".into()
                } else {
                    "llama.cpp".into()
                },
                model_id: spec.model_id.clone(),
                model_name: spec.model_name.clone(),
                capabilities: caps,
                spec: Some(spec.clone()),
            });
        }
        let mut status = self.status();
        status.state = "ready".into();
        status.phase = ServicePhase::Ready;
        status.backend = Some(spec.backend_label.clone());
        status.model_id = Some(spec.model_id.clone());
        status.model_name = Some(spec.model_name.clone());
        status.message = None;
        self.set_status(status);
        Ok(())
    }

    pub async fn list_backend_models(&self) -> Vec<ModelRecord> {
        let mut out = Vec::new();
        if let Some(adapter) = self.adapter().await {
            if let Ok(models) = adapter.list_models().await {
                out.extend(models);
            }
        }
        out
    }

    pub fn capabilities(&self) -> Capabilities {
        self.status().capabilities
    }

    /// 带图请求前置检查：若当前模型**明确**不支持视觉输入，返回可展示给用户的理由。
    ///
    /// 本地 MLX 走 `mlx-vlm` / `mlx-lm.server`，对无 `vision_config` 的纯文本模型
    /// 直接拒绝 `image_url` content；GGUF 则必须配套 mmproj。这里在发请求前读
    /// 模型文件或投影文件判定，避免把用户图片发给注定失败的模型。
    ///
    /// 外部 provider 没有可从文件判定的确定性依据，统一返回 None 保持原有发送
    /// 行为；其视觉能力由 UI「重新探测」实调确认，运行时拒绝另有错误翻译兜底。
    /// 这样也避免旧版能力缓存里被 `probe_tools_only` 写死的 vision=false
    /// 在新版本里继续误拦带图请求。
    pub async fn vision_unsupported_reason(&self) -> Option<String> {
        // 加载时已判定并固化在 spec 上：这里只读字段，不再碰文件系统。
        let guard = self.inner.lock().await;
        let spec = guard.as_ref()?.spec.as_ref()?;
        spec.vision_reason.clone()
    }

    /// 手动设置能力覆盖（用户可从 UI 修正自动探测结果），并持久化到缓存。
    pub async fn set_capabilities(self: &Arc<Self>, mut caps: Capabilities) -> AppResult<EngineStatus> {
        // 旧缓存没有 modelTools 字段：tools=true 本身即证明模型支持工具，先回填再落库。
        caps = caps.normalize();
        let status = self.status();
        let source = status.backend.clone().unwrap_or_default();
        let model_id = status.model_id.clone().unwrap_or_default();
        if model_id.is_empty() {
            return Err(AppError::Engine("尚未启动推理引擎".into()));
        }
        let _ = source;
        // 运行时实测（模型真的吐过 thinking）优先于静态家族判定。
        let reasoning_runtime_confirmed = self
            .reasoning_runtime
            .lock()
            .map(|set| set.contains(&model_id))
            .unwrap_or(false);
        // 本地模型的视觉能力由 config.json / mmproj 确定性判定，手动"重新探测"
        // 若超时或误判返回 vision=false，绝不能覆盖它——否则真视觉模型被前置闸门
        // 拦成"不支持图片"。与 switch 路径（第 566 行）使用同一判定函数。
        // 与 switch 路径用同一套缓存键（含绝对路径/格式），避免手动重新探测
        // 把结果写到 v3 旧键、而 switch 读 v4 新键导致缓存永远不命中或串味。
        let (is_local, deterministic_vision, deterministic_reasoning, cache_spec) = {
            let guard = self.inner.lock().await;
            guard
                .as_ref()
                .map(|a| {
                    // 只有本地模型才有 LocalSpec；外部 provider 的 spec 为 None。
                    match a.spec.as_ref() {
                        Some(spec) => (
                            true,
                            local_vision_capability(&spec.path, &spec.format),
                            local_reasoning_capability(&spec.path),
                            Some((spec.path.clone(), spec.format.clone())),
                        ),
                        None => (false, None, None, None),
                    }
                })
                .unwrap_or((false, None, None, None))
        };
        if let Some(vision) = deterministic_vision {
            caps.vision = vision;
        }
        if reasoning_runtime_confirmed {
            // 实测证据最高优先级：手动重新探测/切换工具开关都不能把
            // 「本会话真的吐过 thinking」的模型改回 false。
            caps.reasoning = true;
        } else if let Some(reasoning) = deterministic_reasoning {
            caps.reasoning = reasoning;
        } else if is_local {
            // 识别不出思考家族时默认不沿用适配器乐观声明。
            caps.reasoning = false;
        }
        let key = match cache_spec.as_ref() {
            Some((path, format)) => cache_key_parts(&model_id, Some(path), Some(format), Some(&source)),
            None => cache_key_parts(&model_id, None, None, Some(&source)),
        };
        let value = serde_json::to_string(&caps)?;
        let db = self.db.clone();
        let _ = db::call(&db, move |conn| db::kv_set(conn, &key, &value)).await;

        if let Ok(mut s) = self.status.lock() {
            s.capabilities = caps;
        }
        let mut inner = self.inner.lock().await;
        if let Some(active) = inner.as_mut() {
            active.capabilities = caps;
        }
        drop(inner);
        self.emit_status();
        self.emit("engine:capabilities", &caps);
        Ok(self.status())
    }

    /// 运行时实测确认思考能力：本轮对话后端真的输出了 reasoning_content / thinking，
    /// 说明该模型支持思考——比静态家族白名单可靠得多（如 LFM2.5 不在白名单里却会思考）。
    /// 只把 reasoning 置 true，不改其它能力；校验 model_id + generation 防止切模型后
    /// 把旧模型的结论写进新模型；持久化到 v4 能力缓存并广播给 UI。
    pub fn confirm_reasoning_runtime(&self, model_id: &str, generation: u64) {
        // 快速路径：能力已是 true 或模型已切换/引擎重建，直接放弃。
        {
            let status = match self.status.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            if status.capabilities.reasoning
                || status.model_id.as_deref() != Some(model_id)
                || self.generation.load(Ordering::SeqCst) != generation
            {
                return;
            }
        }
        let source = self.status().backend.unwrap_or_default();
        let (cache_spec, mut caps) = {
            let guard = match self.inner.try_lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let Some(active) = guard.as_ref() else {
                return;
            };
            if active.model_id != model_id {
                return;
            }
            let spec = active
                .spec
                .as_ref()
                .map(|s| (s.path.clone(), s.format.clone(), source.clone()));
            (spec, active.capabilities.clone())
        };
        caps.reasoning = true;
        // 持久化（若 spec 可用），让重启/切回后不再误判。
        if let Some((path, format, source)) = cache_spec {
            let key = cache_key_parts(model_id, Some(&path), Some(&format), Some(&source));
            let value = serde_json::to_string(&caps).unwrap_or_default();
            let db = self.db.clone();
            tokio::spawn(async move {
                let _ = db::call(&db, move |conn| db::kv_set(conn, &key, &value)).await;
            });
        }
        // 二次校验：上面取 spec 到写回之间用户可能已切模型。
        if self.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Ok(mut set) = self.reasoning_runtime.lock() {
            set.insert(model_id.to_string());
        }
        if let Ok(mut guard) = self.inner.try_lock() {
            if let Some(active) = guard.as_mut() {
                if active.model_id == model_id {
                    active.capabilities.reasoning = true;
                }
            }
        }
        if let Ok(mut status) = self.status.lock() {
            if status.model_id.as_deref() == Some(model_id) {
                status.capabilities.reasoning = true;
                let caps = status.capabilities.clone();
                drop(status);
                self.emit("engine:capabilities", &caps);
                self.emit_status();
            }
        }
    }

    /// 应用退出时同步停止本应用启动的所有推理子进程。
    /// 不依赖 tokio runtime 存活，确保 Cmd+Q / 关窗口时释放模型内存。
    /// 先递增 generation 阻断 watchdog 自愈，再停止当前 sidecar，最后全局回收残留。
    pub fn shutdown_all(&self) {
        // 必须最先置位：否则下面 1.2s 的回收窗口里 watchdog 可能重新拉起引擎。
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.try_lock() {
            if let Some(active) = guard.take() {
                if let Some(mut sidecar) = active.sidecar {
                    sidecar.stop_sync();
                }
            }
        } else {
            // 抢不到锁说明切换/加载正持有 sidecar。不能静默跳过：把 pid 文件里的
            // 进程号记录到日志，随后交给 reaper 按 pid 精确回收，避免残留占用内存。
            let pid_hint = std::fs::read_to_string(&self.paths.engine_pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok());
            match pid_hint {
                Some(pid) => tracing::warn!(
                    pid,
                    "退出时引擎锁被占用，sidecar 交由 reaper 按 pid 回收"
                ),
                None => tracing::warn!("退出时引擎锁被占用且 pid 文件缺失，sidecar 可能残留"),
            }
        }
        // 兜底：pid 文件残留的孤儿进程，以及脱离当前槽位/其它实例遗留的进程。
        // 只匹配本应用数据目录 + 后端标记，不会误杀无关的 Python。
        super::reaper::reap_orphans(&self.paths.engine_pid_file);
        super::reaper::reap_all_owned(&self.paths.data_dir);
        self.current_ctx.store(0, Ordering::Relaxed);
        self.current_ctx_limit.store(0, Ordering::Relaxed);
        self.current_draft.store(false, Ordering::Relaxed);
        self.current_turbo.store(false, Ordering::Relaxed);
        self.current_gpu_layers.store(-1, Ordering::Relaxed);
        if let Ok(mut status) = self.status.lock() {
            *status = EngineStatus::default();
        }
    }
}

/// 从引擎输出中提取形如 `unknown model architecture: 'mistral_contrastive'` 的引号值。
/// 引擎因「内置 llama.cpp 版本过旧、不认识新分词器」而失败时，给出可操作的中文提示。
/// 这类错误（如 qwen4）无法通过加载参数绕过，只能升级引擎，必须明确告诉用户入口。
fn old_tokenizer_hint(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if !lower.contains("unknown pre-tokenizer") && !lower.contains("unknown pre_tokenizer") {
        return None;
    }
    let tokenizer = quoted_value_after(text, "unknown pre-tokenizer type:")
        .or_else(|| quoted_value_after(text, "unknown pre_tokenizer type:"))
        .or_else(|| quoted_value_after(text, "pre-tokenizer type:"))
        .unwrap_or_else(|| "新模型".into());
    Some(format!(
        "当前 llama.cpp 版本过旧，不支持本模型的分词器「{tokenizer}」（常见于 Qwen4 等新模型）。\n\
         这无法通过调整加载参数解决，必须升级引擎：打开「推理引擎 / 运行时中心」，展开 llama.cpp 的\n\
         「查看版本 / 升级」，安装 b13358（推荐）或 b12973 及以上，再重新加载本模型。\n\
         注意：界面版本徽标显示的是实际二进制版本；若显示「版本未知」，也请按旧版处理并升级。"
    ))
}

fn quoted_value_after(text: &str, marker: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let start = lower.find(marker)? + marker.len();
    let rest = text.get(start..)?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '\'' && quote != '"' && quote != '`' {
        return None;
    }
    let offset = quote.len_utf8();
    let end = rest[offset..].find(quote)?;
    Some(rest[offset..offset + end].to_string())
}

/// 本地 Safetensors 目录是否存在「已知架构级不兼容」。
/// 只引用 compat 里确认过的冲突（如 Nanbeige 循环 Transformer），
/// 不套用下载前的 config 完整性规则，避免突然拒绝用户早已下载的模型。
fn safetensors_arch_issue(path: &str) -> Option<String> {
    let target = Path::new(path);
    let config_path = if target.is_dir() {
        target.join("config.json")
    } else {
        target.parent()?.join("config.json")
    };
    let raw = std::fs::read_to_string(config_path).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    compat::known_arch_issue("safetensors", Some(&compat::ModelArchInfo::from_json(&value)))
}

/// 在模型库根目录里找同模型的量化 GGUF。
/// 只认「目录名 = 原模型名 + 量化后缀」的兄弟目录（如 Nanbeige4.3-3B-Q8_0），
/// 跳过未完成的 .part 分片；优先通用性最好的 Q4_K_M，其次接近无损的档位。
fn sibling_gguf(model_dir: &str, models_root: &Path) -> Option<PathBuf> {
    let source = Path::new(model_dir);
    if !source.is_dir() {
        return None;
    }
    let base = source.file_name()?.to_str()?.to_ascii_lowercase();
    let mut ranked: Vec<(u8, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(models_root).ok()?.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || dir == source {
            continue;
        }
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let lower = name.to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix(&base) else {
            continue;
        };
        let Some(suffix) = rest.strip_prefix(['-', '_']) else {
            continue;
        };
        let Some(quant) = crate::infra::scanner::infer_quant(suffix) else {
            continue;
        };
        let rank = match quant.as_str() {
            "Q4_K_M" => 0,
            "Q5_K_M" => 1,
            "Q6_K" => 2,
            "Q8_0" => 3,
            _ => 4,
        };
        for file in std::fs::read_dir(&dir).ok()?.flatten() {
            let path = file.path();
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            // .part / .part.segN 是下载中的临时文件，不能当完整权重加载。
            if !file_name.to_ascii_lowercase().ends_with(".gguf") {
                continue;
            }
            if !file
                .metadata()
                .map(|m| m.len() >= 32 * 1024 * 1024)
                .unwrap_or(false)
            {
                continue;
            }
            ranked.push((rank, path));
        }
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().next().map(|(_, path)| path)
}

/// 已知不兼容的 Safetensors 若本地已有同模型 GGUF，改走 llama.cpp。
/// 返回新的切换目标与原因；模型 ID 按扫描器的 `local:<相对路径>` 规则重建，
/// 保证后续会话、持久化目标与 UI 显示都指向真正加载的文件。
fn gguf_fallback_target(target: &SwitchTarget, models_root: &Path) -> Option<(SwitchTarget, String)> {
    let path = target.path.as_deref()?;
    let reason = safetensors_arch_issue(path)?;
    let gguf = sibling_gguf(path, models_root)?;
    let relative = gguf
        .strip_prefix(models_root)
        .unwrap_or(&gguf)
        .to_string_lossy()
        .replace('\\', "/");
    let mut next = target.clone();
    next.path = Some(gguf.to_string_lossy().to_string());
    next.format = Some("gguf".to_string());
    next.model_id = format!("local:{relative}");
    next.repo = None;
    next.size_bytes = std::fs::metadata(&gguf).ok().map(|m| m.len());
    Some((next, reason))
}

/// 判断本地 MLX 模型是否需要 mlx-vlm 才能处理图片。
///
/// mlx-lm 0.32 的 processors 只注册了 `muse_spark`：其它带 `vision_config`
/// 的模型虽能生成文本，但 `image_url` 会被 server.py 以
/// "Only 'text' content type is supported." 直接拒绝。mlx-vlm 提供 OpenAI
/// 兼容服务并支持 Qwen3-VL 等主流视觉模型，这类模型改由它加载。
fn needs_mlx_vlm(path: &str) -> bool {
    let Some(config) = read_mlx_config_json(path) else {
        return false;
    };
    let has_vision = config
        .get("vision_config")
        .and_then(Value::as_object)
        .is_some_and(|object| !object.is_empty());
    let model_type = config.get("model_type").and_then(Value::as_str).unwrap_or("");
    has_vision && model_type != "muse_spark"
}

/// 读取本地 MLX 模型的 config.json 原文。路径可能是模型目录，也可能是目录里的某个文件。
fn read_mlx_config_json(path: &str) -> Option<Value> {
    let target = Path::new(path);
    let config_path = if target.is_dir() {
        target.join("config.json")
    } else {
        target.parent()?.join("config.json")
    };
    let text = std::fs::read_to_string(config_path).ok()?;
    serde_json::from_str::<Value>(&text).ok()
}

/// 模型的 MLX 架构名（已按 mlx-lm 的别名表归一）。
fn mlx_model_type(path: &str) -> Option<String> {
    let config = read_mlx_config_json(path)?;
    let raw = config.get("model_type").and_then(Value::as_str)?;
    let mapped = remap_mlx_model_type(raw, &config);
    (!mapped.is_empty()).then_some(mapped)
}

/// 为本地 MLX 模型挑选推理运行时，返回 (可执行文件, 是否 mlx-vlm)。
///
/// 两条路由：
/// ① 视觉模型（config.json 带非空 vision_config）固定走 mlx-vlm——mlx-lm 0.32
///    的 processors 只注册了 muse_spark，其它视觉模型的 image_url 会被直接拒绝；
/// ② 纯文本模型优先走 mlx-lm（更快更稳）；但若 mlx-lm 尚未实现该架构
///    （MiniCPM5 MoE 的 model_type=minicpm5_moe 即属此类），而 mlx-vlm 已经实现，
///    则改由 mlx-vlm 加载。
///
/// 两者都没有实现时返回 mlx-lm，由架构预检给出明确报错。
async fn resolve_mlx_program(model_path: &str, data_dir: &Path) -> AppResult<(PathBuf, bool)> {
    if needs_mlx_vlm(model_path) {
        let program = registry::ensure_mlx_vlm_runtime(data_dir).await?;
        return Ok((program, true));
    }
    let lm = registry::ensure_mlx_runtime(data_dir).await?;
    let Some(model_type) = mlx_model_type(model_path) else {
        return Ok((lm, false));
    };
    match mlx_runtime_supports(&lm, "mlx_lm", &model_type) {
        // mlx-lm 已实现该架构：走更快更稳的 mlx-lm。
        Some(true) => return Ok((lm, false)),
        // 定位不到 mlx-lm 的 models 目录：判定不了就保持原有行为，
        // 不为此多装一个 mlx-vlm。
        None => return Ok((lm, false)),
        // mlx-lm 确实没有该架构：mlx-vlm 可能是唯一实现（MiniCPM5 MoE）。
        Some(false) => {}
    }
    let vlm = registry::ensure_mlx_vlm_runtime(data_dir).await?;
    if mlx_runtime_supports(&vlm, "mlx_vlm", &model_type) == Some(true) {
        tracing::info!(
            model_type = %model_type,
            "mlx-lm 未实现该架构，改由 mlx-vlm 加载"
        );
        return Ok((vlm, true));
    }
    Ok((lm, false))
}

/// 某个运行时（mlx_lm / mlx_vlm）的 models 目录里是否有该架构的实现。
///
/// 返回 None 表示「判定不了」（定位不到该运行时的 models 目录），调用方应
/// 保持原有行为，而不是当成「不支持」。
fn mlx_runtime_supports(program: &Path, package: &str, model_type: &str) -> Option<bool> {
    let models_dir = registry::mlx_models_dir(program, package)?;
    Some(
        models_dir.join(format!("{model_type}.py")).is_file()
            || models_dir.join(model_type).is_dir(),
    )
}

/// 提前判定本地 MLX 模型的架构是否被当前 runtime 支持。
///
/// mlx-lm 的 `_get_classes()` 用 `importlib.import_module(f"mlx_lm.models.{model_type}")`
/// 定位实现（见 mlx_lm/utils.py）；mlx-vlm 同理。这里直接查 runtime 的
/// `models/` 目录里是否存在同名 `.py` / 子包，做等价判定。优点：
/// - 零子进程开销（不启动 Python）；
/// - 自动适配运行时升级/降级——用户装了含新架构实现的版本后自动放行；
/// - 能给出中文明确报错，避免用户等到推理时才发现生成线程早已死亡。
///
/// 保守策略：只有「能读到 config.json 且明确取到了 model_type、且该类型确实
/// 在 mlx-lm 与 mlx-vlm 里都没有对应模块」时才拦截。读不到配置、畸形 JSON、
/// 找不到 models 目录等情况一律放行，交给运行时自身处理，避免误伤。
fn precheck_mlx_architecture(program: &std::path::Path, model_path: &str) -> AppResult<()> {
    let Some(config) = read_mlx_config_json(model_path) else {
        return Ok(());
    };
    let Some(raw_type) = config.get("model_type").and_then(Value::as_str) else {
        return Ok(());
    };
    let model_type = remap_mlx_model_type(raw_type, &config);
    if model_type.is_empty() {
        return Ok(());
    }
    // mlx-lm 与 mlx-vlm 装在同一个 venv 里，从同一个可执行文件就能定位两者。
    // 判定规则：
    // - mlx-lm 已实现 → 放行；
    // - mlx-lm 明确没有、但 mlx-vlm 有 → 放行（会被路由到 mlx-vlm 加载）；
    // - mlx-lm 明确没有、mlx-vlm 也没有（或没装）→ 明确报错；
    // - 连 mlx-lm 的 models 目录都定位不到（判定不了）→ 放行，避免误伤。
    let lm_support = mlx_runtime_supports(program, "mlx_lm", &model_type);
    let vlm_support = mlx_runtime_supports(program, "mlx_vlm", &model_type);
    match lm_support {
        None => return Ok(()),
        Some(true) => return Ok(()),
        Some(false) => {
            if vlm_support == Some(true) {
                return Ok(());
            }
        }
    }

    let arch = config
        .get("architectures")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or("");
    let arch_hint = if arch.is_empty() {
        String::new()
    } else {
        format!("（架构 {arch}）")
    };
    Err(AppError::Engine(format!(
        "模型架构「{raw_type}」{arch_hint}不被当前 MLX 运行时支持。\n\n\
         当前运行时（mlx-lm 与 mlx-vlm {MLX_VLM_VERSION}）里都没有对应的模型实现\
         （mlx_lm.models.{model_type} / mlx_vlm.models.{model_type}），强行加载会导致 \
         生成线程崩溃、推理返回 404。\n\n\
         建议：① 在「运行时中心」升级 MLX 运行时（mlx-vlm 需 0.8.4 及以上，\
         MiniCPM5 等新架构只在该版本之后才有实现）；\
         ② 改用受支持的架构（如 Qwen3 / Qwen3.5、Llama、Gemma、Mistral 等 MLX 版本）；\
         ③ 换用该模型的 GGUF 版本走 llama.cpp。"
    )))
}

/// 复刻 mlx-lm 的 MODEL_REMAPPING / MODEL_ARCHITECTURE_REMAPPING，
/// 与 mlx_lm/utils.py 的 `_get_classes()` 保持一致，避免把可加载的别名架构误判为不支持。
fn remap_mlx_model_type(raw: &str, config: &Value) -> String {
    if let Some(architectures) = config.get("architectures").and_then(Value::as_array) {
        for architecture in architectures.iter().filter_map(Value::as_str) {
            let remapped = match (raw, architecture) {
                ("bailing_hybrid", "BailingMoeV3ForCausalLM") => Some("bailing_moe_v3"),
                _ => None,
            };
            if let Some(value) = remapped {
                return value.to_string();
            }
        }
    }
    let aliased = match raw {
        "mistral" => "llama",
        "llava" => "mistral3",
        "phi-msft" => "phixtral",
        "falcon_mamba" => "mamba",
        "joyai_llm_flash" => "deepseek_v3",
        "kimi_k2" => "deepseek_v3",
        "qwen2_5_vl" => "qwen2_vl",
        "minimax_m2" => "minimax",
        "iquestcoder" => "llama",
        "xverse" => "llama",
        "gemma4_unified" => "gemma4",
        "deepseek_v41_text" => "deepseek_v41",
        other => other,
    };
    aliased.to_string()
}

/// 在主模型同目录查找 GGUF 视觉投影权重。llama.cpp 多模态必须显式传 `--mmproj`，
/// 只靠主模型文件名里的 VL 字样没用。返回 None 时启动的是纯文本实例。
fn find_mmproj(model_path: &str) -> Option<String> {
    let path = Path::new(model_path);
    let dir = if path.is_dir() {
        path
    } else {
        path.parent()?
    };
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates: Vec<std::path::PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !crate::infra::scanner::is_mmproj_name(&name) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            meta.is_file().then_some(entry.path())
        })
        .collect();
    candidates.sort_by_key(|p| {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // mmproj*.gguf 是最常见的命名，优先于其它 projector 命名。
        (!name.to_ascii_lowercase().starts_with("mmproj"), name)
    });
    candidates
        .into_iter()
        .next()
        .map(|p| p.to_string_lossy().into_owned())
}

/// 在主模型同目录查找 MTP / 草稿权重（llama.cpp 投机解码用）。
///
/// 判定与 compat::classify_file 的 Draft 角色一致（文件名含 mtp / draft 等整词）。
/// 只接受明显小于主模型的权重，避免把同一目录里的另一个模型误当草稿。
/// 返回值第二个元素是 llama.cpp 需要的 `--spec-type`：
/// 新版 llama.cpp 只传 `--model-draft` 不会真正启用投机解码，必须显式指定类型。
fn find_mtp_draft(model_path: &str) -> Option<(String, &'static str)> {
    let path = Path::new(model_path);
    if !path.is_file() {
        return None;
    }
    let dir = path.parent()?;
    let main_size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates: Vec<(u64, std::path::PathBuf, &'static str)> = entries
        .flatten()
        .filter_map(|entry| {
            let file_path = entry.path();
            if !file_path.is_file() || file_path.as_path() == path {
                return None;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.ends_with(".gguf") {
                return None;
            }
            let kind = draft_kind_of(&name)?;
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            // 草稿必须显著更小，否则投机验证反而拖慢解码。
            if main_size > 0 && size.saturating_mul(10) > main_size.saturating_mul(7) {
                return None;
            }
            Some((size, file_path, kind))
        })
        .collect();
    candidates.sort_by_key(|(size, _, _)| *size);
    candidates
        .into_iter()
        .next()
        .map(|(_, candidate, kind)| (candidate.to_string_lossy().into_owned(), kind))
}

/// 根据草稿文件名判断 llama.cpp 的投机解码类型。
fn draft_kind_of(name: &str) -> Option<&'static str> {
    let tokens: Vec<&str> = name
        .split(['-', '_', '.', '/', ' '])
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.contains(&"mtp") {
        Some("draft-mtp")
    } else if tokens.contains(&"eagle") || tokens.contains(&"eagle3") {
        Some("draft-eagle3")
    } else if tokens.contains(&"dflash") {
        Some("draft-dflash")
    } else if tokens.contains(&"draft") || tokens.contains(&"medusa") {
        Some("draft-simple")
    } else {
        None
    }
}


/// 本地模型的视觉能力可由文件本身确定，不必发一张测试图等 25 秒：
/// MLX 看 config.json 的 vision_config，GGUF 看同目录有没有 mmproj 投影权重。
/// 返回 None 表示无法从文件判定（外部服务/特殊格式），交给探测或运行时错误兜底。
fn local_vision_capability(path: &str, format: &str) -> Option<bool> {
    let target = Path::new(path);
    let config_path = if target.is_dir() {
        target.join("config.json")
    } else {
        target.parent()?.join("config.json")
    };
    match format {
        "mlx" => {
            let text = std::fs::read_to_string(config_path).ok()?;
            let config: Value = serde_json::from_str(&text).ok()?;
            Some(
                config
                    .get("vision_config")
                    .and_then(Value::as_object)
                    .is_some_and(|object| !object.is_empty()),
            )
        }
        "gguf" => Some(find_mmproj(path).is_some()),
        _ => None,
    }
}

/// 本地模型的推理（思考）能力启发式判定：读 config.json 的 model_type /
/// architectures / 目录名，识别常见思考模型家族。返回 None 表示无法判定，
/// 保持默认；UI 侧会标注该能力为"推断"，用户可手动覆盖。
fn local_reasoning_capability(path: &str) -> Option<bool> {
    let target = Path::new(path);
    let (model_name, dir) = if target.is_dir() {
        (
            target
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            Some(target),
        )
    } else {
        // GGUF 等单文件模型直接放在 models/ 下，父目录名没有家族信息；
        // 必须用文件 stem（如 Gemma-4-E4B-...-IQ3_M）判断，否则全部落到 None。
        (
            target
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            target.parent(),
        )
    };
    let dir = dir?;
    // 模型名 + 所在目录名 + config 里的类型名一起判断。
    let mut type_names = model_name;
    if let Some(parent_name) = dir.file_name() {
        type_names.push(' ');
        type_names.push_str(&parent_name.to_string_lossy());
    }
    let config_path = dir.join("config.json");
    if let Ok(text) = std::fs::read_to_string(config_path) {
        if let Ok(config) = serde_json::from_str::<Value>(&text) {
            if let Some(mt) = config.get("model_type").and_then(Value::as_str) {
                type_names.push(' ');
                type_names.push_str(mt);
            }
            if let Some(archs) = config.get("architectures").and_then(Value::as_array) {
                for a in archs.iter().filter_map(Value::as_str) {
                    type_names.push(' ');
                    type_names.push_str(a);
                }
            }
        }
    }
    let lower = type_names.to_ascii_lowercase();
    // 明确的思考/推理家族标记。这是首载时让 UI 立刻正确显示的启发式，
    // 但白名单永远追不上新模型——运行时一旦实测到 thinking 输出会再回填 true
    // （见 confirm_reasoning_runtime），所以这里宁可漏判也不要错判为 true。
    const THINKING_MARKERS: &[&str] = &[
        "deepseek-r1", "deepseek_r1", "r1-", "-r1", "qwen3", "qwq",
        "thinking", "reasoning", "gemma3", "gemma4", "gemma-4",
        // LFM2.5 系列（Liquid AI）：原生支持 thinking，文件名如
        // LFM2.5-8B-A1B-Q4_K_M、LFM2-1.2B；config.model_type 为 lfm2。
        "lfm2.5", "lfm2-", "lfm2_", "lfm2.",
        // 其他常见开源思考家族。
        "phi-4-reasoning", "phi4-reasoning", "gpt-oss", "glm-4.5", "glm-4.6",
        "kimi-k2", "kimi-k2-thinking", "nemotron", "minimax-m1", "minimax-m2",
        "qwen-3", "ernie-4.5", "step-3",
    ];
    // 仅"绝对不会思考"的强否定标记。注意不要把 `vl-` 放进来：qwen3-vl 等
    // 视觉模型同样支持思考，宽泛的 vl 前缀会把它们误判成不支持。
    const NON_THINKING_MARKERS: &[&str] = &[
        "embed", "embedding", "contrastive", "instruct-4b", "qwen2.5", "qwen2_5",
    ];
    if NON_THINKING_MARKERS.iter().any(|m| lower.contains(m)) {
        return Some(false);
    }
    if THINKING_MARKERS.iter().any(|m| lower.contains(m)) {
        return Some(true);
    }
    None
}

/// 等待 mlx_lm.server 的生成线程可用。
///
/// mlx_lm.server 的启动顺序（mlx_lm/server.py 的 `run()`）：先构造
/// ResponseGenerator（它**立刻启动**生成线程），再开始监听端口。而 `/health`
/// 的语义是「生成线程还活着吗」：
///
///     generation_available() = thread.is_alive() and not _generation_failed
///
/// 权重是在生成线程里 `load_default()` 加载的，**线程在整个加载过程中都活着**，
/// 所以 `/health` 在加载期间返回 200 —— 它并不反映「权重是否加载完」。
///
/// 由此得到两条结论：
/// - 端口出现即代表生成线程已启动 → 不需要等权重加载完，放行即可（mlx-lm 会把
///   请求排队到权重就绪，用户看到的是「等首字」而不是请求失败）；
/// - `/health` 返回 503 意味着生成线程**已经死了**（加载 OOM / 权重损坏）。
///   此时再等满 180 秒毫无意义，只会把一个明确的失败拖成 3 分钟的假死，
///   而且报错文案还是误导性的「加载超时」。这里只给一个很短的宽限期，
///   随后立刻报错并指向真实原因。
async fn wait_mlx_lm_ready(http: &reqwest::Client, base_url: &str) -> AppResult<()> {
    /// 生成线程已死时的宽限期：给偶发的探测抖动留点余量，够短才不会假死。
    const HEALTH_GRACE_MS: u64 = 3_000;
    /// 绝对上限：端口此前已经在监听，/health 却始终给不出「线程活着」的信号，
    /// 说明服务本身行为异常（代理/中间层改写状态码等）。没有这个上限就会无限
    /// 轮询——模型加载既不结束也不报错，直接挂死。
    const HEALTH_HARD_LIMIT_MS: u64 = 30_000;
    wait_mlx_lm_ready_with(
        http,
        base_url,
        Duration::from_millis(HEALTH_GRACE_MS),
        Duration::from_millis(HEALTH_HARD_LIMIT_MS),
    )
    .await
}

/// [`wait_mlx_lm_ready`] 的可注入时限版本（测试用短时限驱动各种异常分支）。
async fn wait_mlx_lm_ready_with(
    http: &reqwest::Client,
    base_url: &str,
    grace: Duration,
    hard_limit: Duration,
) -> AppResult<()> {
    use crate::constants::{MLX_READY_POLL_MAX_MS, MLX_READY_POLL_MIN_MS};

    let url = format!("{base_url}/health");
    let deadline = Instant::now() + grace;
    let hard_deadline = Instant::now() + hard_limit;
    // 与 mlx-vlm 同样的指数退避：正常情况下只有第一次探测，之后要么放行、
    // 要么快速失败；万一引擎处于异常状态，也不会用固定频率空转几十秒。
    let mut poll_ms = MLX_READY_POLL_MIN_MS;
    loop {
        match http.get(&url).timeout(Duration::from_secs(2)).send().await {
            // 线程活着 → 可以放行（权重可能仍在加载，mlx-lm 会把请求排队）。
            Ok(response) if response.status().is_success() => return Ok(()),
            Ok(response) if response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE => {
                if Instant::now() >= deadline {
                    return Err(AppError::Engine(
                        "MLX 推理线程已退出（加载时可能内存不足或权重文件损坏），\
                         请查看推理日志确认原因后重试"
                            .into(),
                    ));
                }
            }
            // 连不上：sidecar 是等到引擎打印监听端口才返回的，此时端口已经在监听，
            // 连不上说明进程已经死了（被系统 OOM 回收 / 崩溃退出）。再等下去只会把
            // 一个明确的失败拖成假死——这正是原先 180 秒轮询的老毛病，必须快速失败。
            Err(_) => {
                if Instant::now() >= deadline {
                    return Err(AppError::Engine(
                        "MLX 引擎无响应或进程已退出（加载时可能被系统回收或内存不足），\
                         请查看推理日志确认原因后重试"
                            .into(),
                    ));
                }
            }
            // 其它状态码：服务还在但行为异常，给一个绝对上限，别无限轮询。
            Ok(_) => {
                if Instant::now() >= hard_deadline {
                    return Err(AppError::Engine(
                        "MLX 引擎健康检查持续异常（/health 始终无法返回正常状态），\
                         请查看推理日志确认引擎状态后重试"
                            .into(),
                    ));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
        poll_ms = (poll_ms * 2).min(MLX_READY_POLL_MAX_MS);
    }
}

/// 等待 mlx-vlm 完成异步权重加载。
/// 端口就绪早于模型可用：`/v1/models` 的 data 为空时推理请求会返回 503。
async fn wait_mlx_vlm_ready(
    http: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> AppResult<()> {
    use crate::constants::{
        MLX_READY_POLL_MAX_MS, MLX_READY_POLL_MIN_MS, MLX_VLM_LOAD_TIMEOUT_SECS,
    };

    let url = format!("{base_url}/v1/models");
    let deadline = Instant::now() + Duration::from_secs(MLX_VLM_LOAD_TIMEOUT_SECS);
    // 与 wait_mlx_lm_ready 同样用指数退避：这段轮询 JSON 比 /health 更重，
    // 后期降到 800ms 而不是每 300ms 一次，冷加载期的 CPU/HTTP 开销下降明显。
    let mut poll_ms = MLX_READY_POLL_MIN_MS;
    loop {
        let mut request = http.get(&url).timeout(Duration::from_secs(3));
        if !api_key.is_empty() {
            request = request.bearer_auth(api_key);
        }
        if let Ok(response) = request.send().await {
            if let Ok(value) = response.json::<Value>().await {
                if value
                    .get("data")
                    .and_then(Value::as_array)
                    .is_some_and(|models| !models.is_empty())
                {
                    return Ok(());
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(AppError::Engine(format!(
                "mlx-vlm 模型加载超时（{MLX_VLM_LOAD_TIMEOUT_SECS} 秒），请检查模型文件是否完整"
            )));
        }
        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
        poll_ms = (poll_ms * 2).min(MLX_READY_POLL_MAX_MS);
    }
}

/// 读取本地 MLX 模型目录的 config.json，判断是否为纯文本模型。
/// 路径可能是模型目录，也可能是目录里的某个文件；两种都兼容。
fn vision_reason_from_mlx_model(path: &str) -> Option<String> {
    let target = Path::new(path);
    let config_path = if target.is_dir() {
        target.join("config.json")
    } else {
        target.parent()?.join("config.json")
    };
    let text = std::fs::read_to_string(config_path).ok()?;
    let config: Value = serde_json::from_str(&text).ok()?;
    vision_reason_from_config(&config)
}

/// 纯函数便于测试：mlx-lm 的 `load_processor()` 要求 config 有非空 `vision_config`，
/// 否则收到 image_url content 时必然抛 "Only 'text' content type is supported."。
fn vision_reason_from_config(config: &Value) -> Option<String> {
    let has_vision = config
        .get("vision_config")
        .and_then(Value::as_object)
        .is_some_and(|object| !object.is_empty());
    if has_vision {
        None
    } else {
        Some("模型配置中没有视觉编码器（vision_config），MLX 运行时只接受文本输入".into())
    }
}

/// 加载时算一次「该模型是否明确不支持视觉输入」的理由。
///
/// 只取决于模型文件本身，因此可以固化到 spec 上，避免每轮发消息都去读
/// config.json / 扫模型目录（同步 IO 落在异步运行时的热路径上）。
/// 返回 None = 支持视觉，或无法判定（保持原有放行行为）。
fn local_vision_reason(path: &str, format: &str) -> Option<String> {
    match format {
        "mlx" => vision_reason_from_mlx_model(path),
        "gguf" => {
            // GGUF 多模态必须配套 mmproj；没有投影文件时发送图片必然失败或「盲答」。
            if find_mmproj(path).is_none() {
                Some(
                    "当前 GGUF 缺少配套 mmproj 视觉投影文件，llama.cpp 只能处理文本。请在「模型库 → 发现模型」粘贴该模型仓库链接，选择「下载主模型 + 视觉投影」一次下载，完成后重新加载模型即可传图；若原模型本身是纯文本，请改用支持视觉的模型。".into(),
                )
            } else {
                None
            }
        }
        _ => None,
    }
}

fn cache_key(target: &SwitchTarget) -> String {
    cache_key_parts(
        &target.model_id,
        target.path.as_deref(),
        target.format.as_deref(),
        Some(&target.source),
    )
}

/// 能力缓存键：本地模型 id 只是 `local:<文件名>`，不含路径。两个不同目录的
/// 同名 GGUF 会共用缓存，导致 tools 能力按错误模型放行/拦截。纳入绝对路径、
/// 格式与来源区分；外部模型 source 已在 model_id 中编码，退回即可。
fn cache_key_parts(
    model_id: &str,
    path: Option<&str>,
    format: Option<&str>,
    source: Option<&str>,
) -> String {
    let discriminator = path
        .filter(|p| !p.is_empty())
        .map(|path| format!("{}:{}", path, format.unwrap_or("")))
        .unwrap_or_else(|| format!("{}:{}", source.unwrap_or(""), model_id));
    format!("caps:v4:{}:{}", model_id, discriminator)
}

/// mlx_lm.server 用请求的 `model` 字段定位已加载模型：必须是启动时的 `--model`
/// 路径。传 "default" 或目录名会被当成 HF repo 联网拉取（401 Repository Not Found）。
fn mlx_served_model(path: &str) -> String {
    path.to_string()
}

/// MLX Apple Silicon 性能参数。
///
/// - prompt cache：聊天请求每次都带完整历史，缓存未变化的前缀可省掉重复 prefill；
///   默认 10 条偏少，这里提到 16，同时用内存上限兜底防止 KV cache 无限增长。
///   `mlx_lm.server` 的 `--prompt-cache-bytes` 只接受十进制 MB/GB 字符串。
/// - prefill step：大内存机器用更大的步进减少 prefill 循环次数；小内存保持默认 2048，
///   避免一次性占用过多统一内存反而触发换页。
fn mlx_perf_args() -> Vec<String> {
    let hw = crate::platform::probe();
    let cache_bytes = (hw.total_memory_bytes / 8)
        .clamp(512 * 1024 * 1024, 3 * 1024 * 1024 * 1024);
    let prefill_step = if hw.apple_silicon && hw.total_memory_bytes >= 32 * 1024 * 1024 * 1024 {
        4096
    } else {
        2048
    };
    vec![
        "--prompt-cache-size".to_string(),
        "16".to_string(),
        "--prompt-cache-bytes".to_string(),
        format!("{}MB", cache_bytes / 1_000_000),
        "--prefill-step-size".to_string(),
        prefill_step.to_string(),
    ]
}

/// llama-server 的 Metal 性能参数。
///
/// - flash-attn + KV q8_0：KV 内存减半且近似无损（12B-A2.5B 实测 56.7→61 tok/s）。
///   q8_0 的 V cache 必须搭配 flash-attn，两者成对出现，缺一启动即报错。
/// - batch 1024 / ubatch 512：Metal 的 command buffer 与激活内存随 batch 线性增长。
///   4096/2048 在小模型 + 32K ctx 下会把 GPU wired memory 顶到预算外，表现为
///   `Compute error.`（上游 llama.cpp #32759 的粘性错误态）与整机换页卡顿；
///   降到 1024/512 后 prefill 只多几轮循环，但峰值内存降到约 1/4。
/// - cache-reuse 256：历史裁剪后允许 KV shift 复用残段前缀，避免全量重算。
/// - no-webui：桌面壳自带界面，关掉 llama.cpp 内置 UI 的启动开销。
/// - jinja 在当前构建（b12728）默认启用，无需显式传入。
fn llama_perf_args() -> Vec<String> {
    vec![
        "--flash-attn".to_string(),
        "on".to_string(),
        "--cache-type-k".to_string(),
        "q8_0".to_string(),
        "--cache-type-v".to_string(),
        "q8_0".to_string(),
        "--batch-size".to_string(),
        "1024".to_string(),
        "--ubatch-size".to_string(),
        "512".to_string(),
        "--cache-reuse".to_string(),
        "256".to_string(),
        "--no-webui".to_string(),
    ]
}

/// llama.cpp 的完整启动参数。build_local 与 local_command 必须使用同一份，
/// 否则崩溃重试（走 local_command）后行为会静默偏离首次启动。
fn llama_command_args(path: &str, ctx: u64, mmproj: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "--model".to_string(),
        path.to_string(),
        "--host".to_string(),
        BIND_HOST.to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--ctx-size".to_string(),
        ctx.to_string(),
        "--parallel".to_string(),
        "1".to_string(),
    ];
    if let Some(projector) = mmproj.filter(|p| !p.is_empty()) {
        args.push("--mmproj".to_string());
        args.push(projector.to_string());
    }
    args.extend(llama_perf_args());
    args
}

/// llama.cpp 启动参数（含加速项与用户高级设置）。首次加载与崩溃重试都必须走这里，
/// 保证 draft / load-mode / -ot 行为一致，不会在重试后静默降级或偏离。
fn llama_launch_args(
    path: &str,
    ctx: u64,
    mmproj: Option<&str>,
    draft: Option<&str>,
    draft_kind: Option<&str>,
    opts: &LlamaLaunchOptions,
) -> Vec<String> {
    let mut args = llama_command_args(path, ctx, mmproj);
    // 大模型自动 fit：完全不写 --n-gpu-layers，让运行时按 Metal 可用内存分层。
    // 写 99 会让 Qwen4-35B 在 16 GiB Mac 上把 23 GiB 权重全往 GPU 塞并换页。
    if opts.auto_fit {
        args.push("--no-warmup".to_string());
    } else {
        args.push("--n-gpu-layers".to_string());
        args.push(opts.gpu_layers.to_string());
    }
    if opts.turbo {
        // 极速模式：把基础参数里的 batch / ubatch 直接改写为更大档位
        // （避免同一参数出现两次）。--load-mode 统一在下面按用户设置追加，
        // 极速模式缺省等价于 none（--no-mmap 已被新版 llama.cpp 移除）。
        let mut upgraded = Vec::with_capacity(args.len() + 4);
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            if arg == "--batch-size" || arg == "--ubatch-size" {
                let value = if arg == "--batch-size" { "2048" } else { "1024" };
                upgraded.push(arg);
                upgraded.push(value.to_string());
                let _ = iter.next();
                continue;
            }
            upgraded.push(arg);
        }
        args = upgraded;
    }
    let load_mode = if opts.turbo && opts.load_mode == "auto" {
        "none".to_string()
    } else {
        opts.load_mode.clone()
    };
    if load_mode != "auto" {
        args.push("--load-mode".to_string());
        args.push(load_mode.clone());
    }
    // --lazy-mode on 需要 mmap；用户同时选了 none/mlock 时忽略，避免 llama-server
    // 直接报启动错误。auto 是运行时默认值，不必显式传递。
    if opts.lazy_mode != "auto" && matches!(load_mode.as_str(), "auto" | "mmap" | "mmap+mlock" | "dio") {
        args.push("--lazy-mode".to_string());
        args.push(opts.lazy_mode.clone());
    }
    if let Some(overrides) = opts.tensor_overrides.split_whitespace().next() {
        args.push("-ot".to_string());
        args.push(overrides.to_string());
    }
    // MoE 专家层的 CPU 卸载：Qwen4-35B-A3B 这类模型每 token 只激活少量专家，
    // 把部分专家留在 CPU 可显著降低显存/统一内存压力而几乎不损失速度。
    if opts.n_cpu_moe > 0 {
        args.push("--n-cpu-moe".to_string());
        args.push(opts.n_cpu_moe.to_string());
    }
    // 逃生舱：附加参数（含 --temp/--top-p/--min-p 等采样默认值）。
    // 只允许不破坏本地服务协议的开关，避免误填 --port / --model 导致进程失联。
    let extra = split_extra_args(&opts.extra_args);
    let mut index = 0;
    while index < extra.len() {
        let token = &extra[index];
        if is_safe_extra_arg(token) {
            args.push(token.clone());
        } else if token.starts_with('-')
            && extra.get(index + 1).is_some_and(|value| !value.starts_with('-'))
        {
            // 被拦掉的开关若带独立取值，值也要一起丢掉，否则 --port 1234
            // 只剩一个游离的 1234 被 llama.cpp 当成位置参数。
            index += 1;
        }
        index += 1;
    }
    if let Some(draft) = draft.filter(|value| !value.is_empty()) {
        // 同目录的 MTP 草稿权重：交给 llama.cpp 做投机解码（-md）。
        args.push("--model-draft".to_string());
        args.push(draft.to_string());
        // 新版 llama.cpp 默认 --spec-type none：只传 --model-draft 不会真正启用，
        // 必须按草稿类型显式打开，否则下载的 MTP 文件等于没用上。
        args.push("--spec-type".to_string());
        args.push(draft_kind.unwrap_or("draft-simple").to_string());
        // 显式指定层数时才关掉 fit；自动 fit 模式下必须保留它，否则又退回
        // 全量卸载，PLE 表会被压进 swap。
        if !opts.auto_fit {
            args.push("--fit".to_string());
            args.push("off".to_string());
        }
    }
    args
}

/// 按空格切分附加参数，支持单/双引号和反斜杠转义。
fn split_extra_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaping = false;
    for ch in raw.chars() {
        if escaping {
            current.push(ch);
            escaping = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaping = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// 附加参数白名单：只想放行采样/内存类开关，不允许改写模型路径、监听地址、
/// 端口、API key，也不允许重复设置由专用字段管理的参数。
fn is_safe_extra_arg(token: &str) -> bool {
    const BLOCKED: [&str; 16] = [
        "--model", "-m", "--host", "--port", "--api-key", "--mmproj", "--model-draft",
        "--ctx-size", "-c", "--load-mode", "-lm", "--lazy-mode", "-lzm", "--override-tensor",
        "-ot", "--prompt",
    ];
    !BLOCKED.iter().any(|prefix| token.starts_with(prefix))
}

/// mistral.rs 的 `--host/--port/--no-ui/--max-seqs/--max-num-batched-tokens/--paged-attn`
/// 属于 `serve` 顶层参数，必须放在 `auto` 子命令之前；`--isq` 属于 `auto` 的
/// 子命令参数，必须放在 `auto` 之后。放错层级会被 clap 当成未知参数。
///
/// 内存策略：mistral.rs 的 auto_device_map 会把 Metal 的可用内存当硬上限，
/// 并在加载前预留 activation / KV cache；不像 llama.cpp（Ollama）那样可以
/// 超额使用统一内存。因此桌面单用户场景固定 1 并发、关闭 PagedAttention，
/// 并按「权重 vs 实时可用内存」自动选择 ISQ 量化级别。
fn mistralrs_args(path: &str, port: u16) -> Vec<String> {
    let available = crate::platform::probe().available_memory_bytes;
    let weights = local_weight_bytes(path);
    let mut args = vec![
        "serve".to_string(),
        "--host".to_string(),
        BIND_HOST.to_string(),
        "--port".to_string(),
        port.to_string(),
        "--no-ui".to_string(),
        "--max-seqs".to_string(),
        "1".to_string(),
        "--max-num-batched-tokens".to_string(),
        "2048".to_string(),
        "--paged-attn".to_string(),
        "off".to_string(),
        "auto".to_string(),
        "-m".to_string(),
        path.to_string(),
    ];
    if let Some(level) = choose_isq(weights, available) {
        args.push("--isq".to_string());
        args.push(level.to_string());
    }
    args
}

/// 统计目录内 safetensors 权重字节数；单文件直接取其大小。
fn local_weight_bytes(path: &str) -> u64 {
    let target = std::path::Path::new(path);
    if target.is_file() {
        return std::fs::metadata(target).map(|m| m.len()).unwrap_or(0);
    }
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(target) {
        for entry in entries.flatten() {
            let file = entry.path();
            if !file.is_file() {
                continue;
            }
            let name = file.to_string_lossy().to_ascii_lowercase();
            if name.ends_with(".safetensors") || name.ends_with(".gguf") {
                total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
    total
}

/// 按可用内存选即时量化级别，留出约 45% 给 activation、KV cache 与系统波动。
/// BF16→Q4K 约 35%，Q3K 约 28%，Q2K 约 25%。小模型保持原精度不量化。
fn choose_isq(weight_bytes: u64, available_bytes: u64) -> Option<&'static str> {
    if weight_bytes == 0 || available_bytes == 0 {
        return None;
    }
    let budget = available_bytes * 55 / 100;
    if weight_bytes <= budget {
        return None;
    }
    if weight_bytes * 35 / 100 <= budget {
        Some("q4k")
    } else if weight_bytes * 28 / 100 <= budget {
        Some("q3k")
    } else {
        Some("q2k")
    }
}

/// 在模型库里找 MLX 投机解码草稿：与主模型同 model_type、同 vocab_size、
/// 且体量不超过主模型 40% 的最小本地 MLX 模型。
///
/// 兼容性判定读两边的 config.json：model_type 一致保证架构同族，
/// vocab_size 一致保证词表对齐——投机解码要求草稿与主模型共享分词器，
/// 不满足时 mlx_lm.server 会启动失败，所以任何字段缺失/不一致都直接放弃
/// （返回 None，行为与没有该功能时完全相同，绝不冒启动失败的风险）。
fn find_draft_model(main_path: &str, models_root: &std::path::Path) -> Option<String> {
    let main_dir = std::path::Path::new(main_path);
    if !main_dir.is_dir() || !models_root.is_dir() {
        return None;
    }
    let main_config = read_model_config(&main_dir.join("config.json"))?;
    let main_size = crate::infra::scanner::dir_size(main_dir);
    if main_size == 0 {
        return None;
    }

    let mut best: Option<(u64, std::path::PathBuf)> = None;
    let entries = std::fs::read_dir(models_root).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path();
        if !candidate.is_dir() || candidate == main_dir {
            continue;
        }
        // 候选必须是完整的 MLX 目录：config.json + 至少一个权重文件。
        if !candidate.join("config.json").is_file() {
            continue;
        }
        let has_weights = std::fs::read_dir(&candidate).ok().map(|inner| {
            inner.flatten().any(|f| {
                let name = f.file_name().to_string_lossy().to_ascii_lowercase();
                name.ends_with(".safetensors") || name.ends_with(".npz")
            })
        });
        if has_weights != Some(true) {
            continue;
        }
        let Some(config) = read_model_config(&candidate.join("config.json")) else {
            continue;
        };
        if config.model_type != main_config.model_type
            || config.vocab_size != main_config.vocab_size
        {
            continue;
        }
        let size = crate::infra::scanner::dir_size(&candidate);
        // 草稿必须显著小于主模型，否则投机验证本身反而拖慢解码。
        if size == 0 || size * 5 >= main_size * 2 {
            continue;
        }
        if best.as_ref().map(|(s, _)| size < *s).unwrap_or(true) {
            best = Some((size, candidate));
        }
    }
    best.map(|(_, path)| path.to_string_lossy().to_string())
}

/// 读取 config.json 中投机解码兼容性所需的两个字段。
fn read_model_config(path: &std::path::Path) -> Option<ModelConfig> {
    let raw = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some(ModelConfig {
        model_type: value.get("model_type")?.as_str()?.to_string(),
        vocab_size: value.get("vocab_size")?.as_u64()?,
    })
}

struct ModelConfig {
    model_type: String,
    vocab_size: u64,
}

/// 从模型目录的 config.json 读取真实上下文窗口。
///
/// MLX / mlx-vlm / mistral.rs / ONNX 的窗口由模型配置决定，运行时不接受
/// 上下文长度参数；这里读取 `max_position_embeddings`（VLM 常嵌在
/// `text_config` 下），供加载时限制自动档位、前端展示真实窗口。
pub fn max_context_from_config(target: &str) -> Option<u64> {
    fn pick(value: &serde_json::Value) -> Option<u64> {
        if let Some(direct) = value.get("max_position_embeddings").and_then(|v| v.as_u64()) {
            return Some(direct);
        }
        for key in ["text_config", "llm_config", "language_config"] {
            if let Some(found) = value
                .get(key)
                .and_then(|nested| nested.get("max_position_embeddings"))
                .and_then(|v| v.as_u64())
            {
                return Some(found);
            }
        }
        None
    }

    let path = std::path::Path::new(target);
    let config_path = if path.is_dir() {
        path.join("config.json")
    } else {
        path.parent()?.join("config.json")
    };
    let raw = std::fs::read_to_string(config_path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    pick(&value).filter(|value| *value >= 512)
}

fn infer_format(path: &str) -> &'static str {    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".gguf") {
        return "gguf";
    }
    if lower.ends_with(".safetensors") {
        return "safetensors";
    }
    let dir = std::path::Path::new(path);
    if crate::infra::scanner::is_onnx_bundle(dir) {
        return "onnx";
    }
    if dir.is_dir() && dir.join("config.json").is_file() {
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path);
        return crate::infra::scanner::bundle_format(name, dir);
    }
    "mlx"
}

fn local_command(
    spec: &LocalSpec,
    api_key: &str,
    data_dir: &std::path::Path,
) -> AppResult<(std::path::PathBuf, Vec<String>, String)> {
    if spec.format == "mlx" {
        // 崩溃自愈必须复用首次启动的后端，否则视觉模型会被重新交给 mlx-lm 并拒绝图片，
        // MiniCPM5 MoE 这类「只有 mlx-vlm 实现」的架构也会被重新交给 mlx-lm 而找不到实现。
        let use_vlm = spec.use_vlm;
        let program = if use_vlm {
            // 必须与首次启动（ensure_mlx_vlm_runtime）取同一个二进制：走 PATH 会拉起
            // 用户全局安装的旧版 mlx_vlm.server，版本不受运行时中心控制，升级也修不好。
            let venv = registry::venv_mlx_vlm_server(data_dir);
            if !venv.is_file() {
                return Err(AppError::Engine(
                    "未找到 mlx_vlm.server，请重新加载模型以自动安装".into(),
                ));
            }
            venv
        } else {
            registry::mlx_server_binary(data_dir)
                .ok_or_else(|| AppError::Engine("未找到 mlx_lm.server".into()))?
        };
        // 与首次启动一致：显式预分配端口，避免 --port 0 不报告真实监听端口。
        let port = super::sidecar::allocate_loopback_port()?;
        let mut args = vec![
            "--model".to_string(),
            spec.path.clone(),
            "--host".to_string(),
            BIND_HOST.to_string(),
            "--port".to_string(),
            port.to_string(),
        ];
        if !use_vlm {
            args.push("--max-tokens".to_string());
            args.push(MLX_DEFAULT_MAX_TOKENS.to_string());
            args.extend(mlx_perf_args());
            if let Some(draft) = &spec.mlx_draft {
                args.push("--draft-model".to_string());
                args.push(draft.clone());
                // mlx-lm 默认草稿数偏保守；提高到 4 让投机解码每轮多验证几个
                // token，实测在 4B 级别模型上吞吐更稳定（草稿质量差时由后续
                // 验证失败自动退回，不影响正确性）。mlx-vlm 没有这个参数。
                if !spec.use_vlm {
                    args.push("--num-draft-tokens".to_string());
                    args.push("4".to_string());
                }
            }
        }
        if std::env::var("LOCAL_LLM_MLX_API_KEY").is_ok() {
            args.push("--api-key".into());
            args.push(api_key.to_string());
        }
        Ok((program, args, mlx_served_model(&spec.path)))
    } else if spec.format == "safetensors" || spec.path.ends_with(".safetensors") {
        let program = registry::mistralrs_binary(data_dir)
            .ok_or_else(|| AppError::Engine("未找到 mistral.rs，请重新加载模型以自动安装".into()))?;
        let port = super::sidecar::allocate_loopback_port()?;
        let args = mistralrs_args(&spec.path, port);
        Ok((program, args, "default".to_string()))
    } else if spec.format == "onnx" {
        let python = if cfg!(windows) {
            data_dir.join("runtime/onnx-venv/Scripts/python.exe")
        } else {
            data_dir.join("runtime/onnx-venv/bin/python")
        };
        let bridge = data_dir.join("runtime/onnx_bridge.py");
        if !python.is_file() || !bridge.is_file() {
            return Err(AppError::Engine("ONNX Runtime 未安装，请重新加载模型".into()));
        }
        let port = super::sidecar::allocate_loopback_port()?;
        let args = vec![
            bridge.to_string_lossy().to_string(),
            "--model".to_string(),
            spec.path.clone(),
            "--host".to_string(),
            BIND_HOST.to_string(),
            "--port".to_string(),
            port.to_string(),
        ];
        Ok((python, args, mlx_served_model(&spec.path)))
    } else {
        let program = registry::llama_server_binary(data_dir)
            .ok_or_else(|| AppError::Engine("未找到 llama-server".into()))?;
        let args = llama_launch_args(
            &spec.path,
            spec.ctx,
            spec.mmproj.as_deref(),
            spec.draft.as_deref(),
            spec.draft_kind.as_deref(),
            &spec.launch,
        );
        Ok((program, args, "local-model".to_string()))
    }
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_safetensors_falls_back_only_to_complete_sibling_gguf() {
        let root = std::env::temp_dir().join(format!("foru_fallback_{}", uuid::Uuid::new_v4()));
        let src = root.join("Nanbeige4.3-3B");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("config.json"),
            r#"{"model_type":"nanbeige","architectures":["NanbeigeForCausalLM"],"num_loops":2}"#,
        )
        .unwrap();

        // 下载中的 Q6_K 只有 .part，不能被当成完整权重兜底。
        let q6 = root.join("Nanbeige4.3-3B-Q6_K");
        std::fs::create_dir_all(&q6).unwrap();
        std::fs::File::create(q6.join("Nanbeige4.3-3B-Q6_K.gguf.part"))
            .unwrap()
            .set_len(40 * 1024 * 1024)
            .unwrap();
        // Q8_0 已下载完整。
        let q8 = root.join("Nanbeige4.3-3B-Q8_0");
        std::fs::create_dir_all(&q8).unwrap();
        std::fs::File::create(q8.join("Nanbeige4.3-3B-Q8_0.gguf"))
            .unwrap()
            .set_len(40 * 1024 * 1024)
            .unwrap();

        let target = SwitchTarget {
            model_id: "local:Nanbeige4.3-3B".into(),
            source: "local".into(),
            path: Some(src.to_string_lossy().to_string()),
            format: Some("safetensors".into()),
            size_bytes: None,
            params_b: None,
            repo: None,
            provider: None,
            force_reload: None,
            ctx_override: None,
            launch: None,
        };
        assert!(safetensors_arch_issue(&target.path.clone().unwrap()).is_some());
        let (next, reason) = gguf_fallback_target(&target, &root).expect("应找到完整 GGUF 兜底");
        assert!(reason.contains("nanbeige"));
        assert_eq!(next.format.as_deref(), Some("gguf"));
        assert_eq!(
            next.model_id,
            "local:Nanbeige4.3-3B-Q8_0/Nanbeige4.3-3B-Q8_0.gguf"
        );
        assert!(next.path.as_deref().unwrap().ends_with(".gguf"));
        assert_eq!(next.size_bytes, Some(40 * 1024 * 1024));

        // 普通架构不能被误伤。
        std::fs::write(
            src.join("config.json"),
            r#"{"model_type":"llama","architectures":["LlamaForCausalLM"]}"#,
        )
        .unwrap();
        assert!(safetensors_arch_issue(&target.path.unwrap()).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remap_mlx_model_type_matches_mlx_lm_aliases() {
        // 与 mlx_lm/utils.py 的 MODEL_REMAPPING 保持一致：别名要映射到真实模块名，
        // 否则预检会把本来能加载的别名架构误判为不支持。
        assert_eq!(remap_mlx_model_type("mistral", &serde_json::json!({})), "llama");
        assert_eq!(remap_mlx_model_type("qwen2_5_vl", &serde_json::json!({})), "qwen2_vl");
        assert_eq!(remap_mlx_model_type("gemma4_unified", &serde_json::json!({})), "gemma4");
        assert_eq!(remap_mlx_model_type("qwen3_5", &serde_json::json!({})), "qwen3_5");
        // 架构级重映射。
        let cfg = serde_json::json!({
            "model_type": "bailing_hybrid",
            "architectures": ["BailingMoeV3ForCausalLM"]
        });
        assert_eq!(remap_mlx_model_type("bailing_hybrid", &cfg), "bailing_moe_v3");
    }

    #[test]
    fn precheck_mlx_architecture_rejects_unsupported_and_passes_supported() {
        let root = std::env::temp_dir().join(format!("foru_mlx_precheck_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // 造一个假的 runtime 目录：bin/mlx_lm.server + lib/python3.99/site-packages/mlx_lm/models
        let bin = root.join("runtime/bin");
        let models = root.join("runtime/lib/python3.99/site-packages/mlx_lm/models");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&models).unwrap();
        let program = bin.join("mlx_lm.server");
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        // 假定 runtime 只支持 qwen3 这一个模块。
        std::fs::write(models.join("qwen3.py"), b"# stub\n").unwrap();

        let model_dir = root.join("models");
        std::fs::create_dir_all(&model_dir).unwrap();
        let config_path = model_dir.join("config.json");

        // 不支持的架构：报明确错误，并带上 model_type 与架构名。
        std::fs::write(
            &config_path,
            serde_json::json!({
                "model_type": "minicpm5_moe",
                "architectures": ["MiniCPM5MoEForCausalLM"]
            })
            .to_string(),
        )
        .unwrap();
        let err = precheck_mlx_architecture(&program, model_dir.to_str().unwrap()).unwrap_err();
        let message = err.message();
        assert!(message.contains("minicpm5_moe"), "{message}");
        assert!(message.contains("MiniCPM5MoEForCausalLM"), "{message}");
        assert!(message.contains("不被当前 MLX 运行时支持"), "{message}");

        // 受支持的架构：放过。
        std::fs::write(
            &config_path,
            serde_json::json!({ "model_type": "qwen3", "architectures": ["Qwen3ForCausalLM"] }).to_string(),
        )
        .unwrap();
        assert!(precheck_mlx_architecture(&program, model_dir.to_str().unwrap()).is_ok());

        // 别名架构（mistral→llama）：runtime 里只有 llama 模块时也应放过。
        std::fs::write(models.join("llama.py"), b"# stub\n").unwrap();
        std::fs::write(
            &config_path,
            serde_json::json!({ "model_type": "mistral", "architectures": ["MistralForCausalLM"] }).to_string(),
        )
        .unwrap();
        assert!(precheck_mlx_architecture(&program, model_dir.to_str().unwrap()).is_ok());

        // 读不到 config / 缺 model_type：保守放行。
        std::fs::remove_file(&config_path).unwrap();
        assert!(precheck_mlx_architecture(&program, model_dir.to_str().unwrap()).is_ok());
        std::fs::write(&config_path, serde_json::json!({}).to_string()).unwrap();
        assert!(precheck_mlx_architecture(&program, model_dir.to_str().unwrap()).is_ok());

        // 软链场景（实际应用用 ~/.foru/runtime/mlx_lm.server 软链）：
        // canonicalize 后要能解析到真实 venv 的 models 目录。
        let link = root.join("runtime/mlx_lm.server.link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&program, &link).unwrap();
        std::fs::write(
            &config_path,
            serde_json::json!({ "model_type": "minicpm5_moe" }).to_string(),
        )
        .unwrap();
        #[cfg(unix)]
        assert!(precheck_mlx_architecture(&link, model_dir.to_str().unwrap()).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// MiniCPM5 MoE 这类架构只在 mlx-vlm 里有实现：mlx-lm 缺模块但 mlx-vlm
    /// 有时不能报「不支持」——它会被路由到 mlx-vlm 正常加载。
    #[test]
    fn precheck_passes_when_only_mlx_vlm_implements_the_architecture() {
        let root = std::env::temp_dir().join(format!("foru_mlx_vlm_arch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("runtime/bin");
        let lm_models = root.join("runtime/lib/python3.99/site-packages/mlx_lm/models");
        let vlm_models = root.join("runtime/lib/python3.99/site-packages/mlx_vlm/models");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&lm_models).unwrap();
        std::fs::create_dir_all(vlm_models.join("minicpm5_moe")).unwrap();
        let program = bin.join("mlx_lm.server");
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        std::fs::write(lm_models.join("qwen3.py"), b"# stub\n").unwrap();

        let model_dir = root.join("models");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("config.json"),
            serde_json::json!({
                "model_type": "minicpm5_moe",
                "architectures": ["MiniCPM5MoEForCausalLM"]
            })
            .to_string(),
        )
        .unwrap();

        // mlx-lm 没有、mlx-vlm 有 → 放过（由路由改用 mlx-vlm 加载）。
        assert!(precheck_mlx_architecture(&program, model_dir.to_str().unwrap()).is_ok());
        // mlx-vlm 也没有 → 明确报错。
        std::fs::remove_dir_all(vlm_models.join("minicpm5_moe")).unwrap();
        let err = precheck_mlx_architecture(&program, model_dir.to_str().unwrap()).unwrap_err();
        assert!(err.message().contains("mlx_vlm.models.minicpm5_moe"), "{}", err.message());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn vision_reason_distinguishes_text_only_and_vision_configs() {
        let text = serde_json::json!({
            "model_type": "qwen3_5",
            "architectures": ["Qwen3_5ForCausalLM"]
        });
        assert!(vision_reason_from_config(&text).is_some());

        let vision = serde_json::json!({
            "model_type": "muse_spark",
            "vision_config": { "hidden_size": 768 }
        });
        assert!(vision_reason_from_config(&vision).is_none());

        // 空对象 / 错误类型等同「没有视觉编码器」，不要让图片发过去再报错。
        assert!(vision_reason_from_config(&serde_json::json!({ "vision_config": {} })).is_some());
        assert!(vision_reason_from_config(&serde_json::json!({ "vision_config": null })).is_some());
        assert!(vision_reason_from_config(&serde_json::json!({ "vision_config": 7 })).is_some());
    }

    #[test]
    fn vision_reason_reads_config_from_model_dir_or_file() {
        let root = std::env::temp_dir().join(format!("foru_vision_cfg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.json"),
            serde_json::json!({ "model_type": "qwen3_5" }).to_string(),
        )
        .unwrap();
        assert!(vision_reason_from_mlx_model(root.to_str().unwrap()).is_some());
        let weight = root.join("model.safetensors");
        std::fs::write(&weight, b"x").unwrap();
        assert!(vision_reason_from_mlx_model(weight.to_str().unwrap()).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mlx_vlm_selected_for_vision_models_except_muse_spark() {
        let root = std::env::temp_dir().join(format!("foru_vlm_cfg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let config = root.join("config.json");

        // Qwen3-VL：本地复现的真实配置，vision_config 非空但 mlx-lm 无 processor。
        std::fs::write(
            &config,
            serde_json::json!({
                "model_type": "qwen3_vl",
                "architectures": ["Qwen3VLForConditionalGeneration"],
                "vision_config": { "hidden_size": 1024 }
            })
            .to_string(),
        )
        .unwrap();
        assert!(needs_mlx_vlm(root.to_str().unwrap()));

        // mlx-lm 0.32 唯一注册了 processor 的视觉模型，仍走 mlx-lm。
        std::fs::write(
            &config,
            serde_json::json!({
                "model_type": "muse_spark",
                "vision_config": { "hidden_size": 768 }
            })
            .to_string(),
        )
        .unwrap();
        assert!(!needs_mlx_vlm(root.to_str().unwrap()));

        // 纯文本模型不受影响。
        std::fs::write(
            &config,
            serde_json::json!({ "model_type": "qwen3" }).to_string(),
        )
        .unwrap();
        assert!(!needs_mlx_vlm(root.to_str().unwrap()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mlx_model_field_must_be_loaded_path() {
        // mlx_lm.server 把请求 model 当作要加载的模型标识。传 "default"/短名
        // 会触发联网拉取 HF repo（401），必须回传 --model 的完整本地路径。
        let path = "/Users/me/.foru/models/Qwen2.5-0.5B-Instruct";
        let served = mlx_served_model(path);
        assert_eq!(served, path);
        assert_ne!(served, "default");
        assert!(served.contains("Qwen2.5-0.5B-Instruct"));
    }

    #[test]
    fn mlx_perf_args_enable_bounded_prompt_cache() {
        let args = mlx_perf_args();
        let value = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(value("--prompt-cache-size"), "16");
        let bytes = value("--prompt-cache-bytes");
        assert!(bytes.ends_with("MB"), "bytes = {bytes}");
        let step = value("--prefill-step-size").parse::<u32>().unwrap();
        assert!(step == 2048 || step == 4096);
    }

    #[test]
    fn turbo_args_upgrade_batch_and_disable_mmap() {
        let args = llama_launch_args(
            "/tmp/m.gguf",
            8192,
            None,
            None,
            None,
            &LlamaLaunchOptions { turbo: true, ..Default::default() },
        );
        let value = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(value("--batch-size"), "2048");
        assert_eq!(value("--ubatch-size"), "1024");
        assert_eq!(value("--load-mode"), "none");
        // 标准模式保持保守参数，确保极速模式可以随时关掉对比。
        let normal = llama_launch_args("/tmp/m.gguf", 8192, None, None, None, &LlamaLaunchOptions::default());
        assert!(!normal.iter().any(|a| a == "--load-mode"));
        assert_eq!(
            normal[normal.iter().position(|a| a == "--batch-size").unwrap() + 1],
            "1024"
        );
    }

    #[test]
    fn legacy_zero_global_gpu_layers_do_not_force_cpu_only() {
        // 用户设置里因旧输入框残留的 0 不能再把所有模型降成纯 CPU。
        assert_eq!(normalize_global_gpu_layers(0), 99);
        assert_eq!(normalize_global_gpu_layers(-1), 99);
        assert_eq!(normalize_global_gpu_layers(40), 40);
        assert_eq!(normalize_global_gpu_layers(1200), 999);
        let args = llama_launch_args(
            "/tmp/m.gguf",
            8192,
            None,
            None,
            None,
            &LlamaLaunchOptions {
                gpu_layers: normalize_global_gpu_layers(0),
                ..Default::default()
            },
        );
        let i = args.iter().position(|a| a == "--n-gpu-layers").unwrap();
        assert_eq!(args[i + 1], "99");
    }

    #[test]
    fn oversized_model_uses_auto_fit_instead_of_forcing_all_layers() {
        // 16 GiB Mac 上 23 GiB 的 Qwen4 2-bit：不写 --n-gpu-layers，
        // 用 mmap + lazy + no-warmup 让运行时自动决定分层，避免 swap 掉速。
        let usable = 14 * 1024 * 1024 * 1024;
        assert!(needs_auto_fit(Some(23 * 1024 * 1024 * 1024), usable));
        assert!(!needs_auto_fit(Some(6 * 1024 * 1024 * 1024), usable));
        assert!(!needs_auto_fit(None, usable));
        let opts = LlamaLaunchOptions {
            auto_fit: true,
            load_mode: "mmap".into(),
            lazy_mode: "on".into(),
            ..Default::default()
        };
        let args = llama_launch_args("/tmp/qwen4.gguf", 4096, None, None, None, &opts);
        assert!(!args.iter().any(|a| a == "--n-gpu-layers"));
        assert!(args.iter().any(|a| a == "--no-warmup"));
        assert_eq!(args[args.iter().position(|a| a == "--load-mode").unwrap() + 1], "mmap");
        assert_eq!(args[args.iter().position(|a| a == "--lazy-mode").unwrap() + 1], "on");
        // 用户显式指定层数时，自动 fit 必须让位。
        let mut explicit = LlamaLaunchOptions { auto_fit: true, ..Default::default() };
        explicit.apply_overrides(
            &ModelLaunchOverrides { gpu_layers: Some(25), ..Default::default() },
            None,
        );
        assert!(!explicit.auto_fit);
        assert_eq!(explicit.gpu_layers, 25);
    }

    #[test]
    fn auto_fit_keeps_fit_enabled_for_draft_and_survives_fallback() {
        let opts = LlamaLaunchOptions { auto_fit: true, ..Default::default() };
        let args = llama_launch_args(
            "/tmp/qwen4.gguf",
            4096,
            None,
            Some("/tmp/mtp.gguf"),
            Some("draft-mtp"),
            &opts,
        );
        assert!(!args.iter().any(|a| a == "--fit"), "自动 fit 不能被 --fit off 关掉");
        let fallback = opts.safe_fallback();
        assert!(fallback.auto_fit);
        assert_eq!(fallback.load_mode, "mmap");
        assert_eq!(fallback.lazy_mode, "on");
        let fallback_args = llama_launch_args("/tmp/qwen4.gguf", 4096, None, None, None, &fallback);
        assert!(!fallback_args.iter().any(|a| a == "--n-gpu-layers"));
    }

    #[test]
    fn low_memory_options_add_mmap_lazy_and_tensor_override() {
        let opts = LlamaLaunchOptions {
            load_mode: "mmap".into(),
            lazy_mode: "on".into(),
            gpu_layers: 40,
            tensor_overrides: "per_layer_token_embd=CPU".into(),
            extra_args: "--temp 1.0 --top-p 0.95 --min-p 0.01 --presence-penalty 1.5".into(),
            ..Default::default()
        };
        let args = llama_launch_args("/tmp/m.gguf", 8192, None, None, None, &opts);
        let value = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(value("--load-mode"), "mmap");
        assert_eq!(value("--lazy-mode"), "on");
        assert_eq!(value("-ot"), "per_layer_token_embd=CPU");
        assert_eq!(value("--n-gpu-layers"), "40");
        assert_eq!(value("--min-p"), "0.01");
        assert_eq!(value("--presence-penalty"), "1.5");
        assert_eq!(opts.weight_mode(), crate::platform::WeightMode::Paged);
    }

    #[test]
    fn old_tokenizer_error_points_to_engine_upgrade() {
        let raw = "llama_model_load: error loading model vocabulary: unknown pre-tokenizer type: 'qwen4'";
        let hint = old_tokenizer_hint(raw).expect("应识别旧引擎分词器错误");
        assert!(hint.contains("qwen4"));
        assert!(hint.contains("升级"));
        assert!(hint.contains("b12973"));
        // 其它错误不应被误判为分词器问题。
        assert!(old_tokenizer_hint("unknown model architecture: bert").is_none());
        assert!(old_tokenizer_hint("inference error").is_none());
    }

    #[test]
    fn n_cpu_moe_is_emitted_for_moe_models() {
        let opts = LlamaLaunchOptions {
            n_cpu_moe: 12,
            ..Default::default()
        };
        let args = llama_launch_args("/tmp/qwen4.gguf", 8192, None, None, None, &opts);
        let i = args.iter().position(|a| a == "--n-cpu-moe").expect("--n-cpu-moe 应存在");
        assert_eq!(args[i + 1], "12");
        // 默认不传该参数，交给 llama.cpp 自动决定。
        let normal = llama_launch_args("/tmp/m.gguf", 8192, None, None, None, &LlamaLaunchOptions::default());
        assert!(!normal.iter().any(|a| a == "--n-cpu-moe"));
    }

    #[test]
    fn per_model_overrides_do_not_leak_into_defaults() {
        // 大模型设了低内存参数后，另一默认模型必须仍是全速（auto / 无 CPU 覆盖）。
        let mut big = LlamaLaunchOptions::default();
        big.apply_overrides(
            &ModelLaunchOverrides {
                load_mode: Some("lowmem".into()),
                tensor_overrides: Some("per_layer_token_embd=CPU".into()),
                n_cpu_moe: Some(12),
                ..Default::default()
            },
            Some(40 * 1024 * 1024 * 1024),
        );
        assert_eq!(big.load_mode, "mmap");
        assert_eq!(big.n_cpu_moe, 12);
        let big_args = llama_launch_args("/tmp/big.gguf", 8192, None, None, None, &big);
        assert!(big_args.iter().any(|a| a == "--n-cpu-moe"));

        // 默认模型完全不受影响：auto 加载、无 mmap/lazy/-ot/n-cpu-moe。
        let small = LlamaLaunchOptions::default();
        let small_args = llama_launch_args("/tmp/small.gguf", 8192, None, None, None, &small);
        assert!(!small_args.iter().any(|a| a == "--load-mode" || a == "--n-cpu-moe" || a == "-ot"));
        assert_eq!(small.weight_mode(), crate::platform::WeightMode::Paged); // auto 允许按需换页，不强制常驻
    }

    #[test]
    fn lowmem_profile_without_explicit_overrides_uses_auto_load_mode() {
        // 只给 loadMode='lowmem'（UI 默认值）时，后端自动推导 mmap；
        // 但未显式给张量覆盖时，不写死 per_layer_token_embd=CPU（避免拖慢小模型）。
        let mut opts = LlamaLaunchOptions::default();
        opts.apply_overrides(
            &ModelLaunchOverrides { load_mode: Some("lowmem".into()), ..Default::default() },
            None,
        );
        assert_eq!(opts.load_mode, "mmap");
        assert_eq!(opts.lazy_mode, "on");
        assert!(opts.tensor_overrides.is_empty());
        assert_eq!(opts.n_cpu_moe, 0);
    }

    #[test]
    fn extra_args_cannot_override_engine_protocol() {
        let opts = LlamaLaunchOptions {
            extra_args: "--port 1234 --host 0.0.0.0 --model /evil.gguf --fit off --top-k 20".into(),
            ..Default::default()
        };
        let args = llama_launch_args("/tmp/m.gguf", 8192, None, None, None, &opts);
        assert!(!args.iter().any(|a| a == "1234" || a == "0.0.0.0" || a == "/evil.gguf"));
        // 基础参数本身有且仅有一组 --model/--host/--port，附加参数不能重复注入。
        for flag in ["--port", "--host", "--model"] {
            assert_eq!(args.iter().filter(|a| *a == flag).count(), 1, "flag = {flag}");
        }
        assert!(args.iter().any(|a| a == "--fit"));
        assert_eq!(args[args.iter().position(|a| a == "--top-k").unwrap() + 1], "20");
    }

    #[test]
    fn mtp_args_enable_spec_type_and_disable_fit() {
        let args = llama_launch_args(
            "/tmp/m.gguf",
            8192,
            None,
            Some("/tmp/mtp.gguf"),
            Some("draft-mtp"),
            &LlamaLaunchOptions::default(),
        );
        let value = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(value("--model-draft"), "/tmp/mtp.gguf");
        // 只传 --model-draft 时新版 llama.cpp 默认 spec-type=none，不会真正加速。
        assert_eq!(value("--spec-type"), "draft-mtp");
        assert_eq!(value("--fit"), "off");
    }

    #[test]
    fn llama_args_carry_metal_perf_flags() {
        let args = llama_command_args("/tmp/m.gguf", 8192, None);
        let value = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(value("--ctx-size"), "8192");
        assert_eq!(value("--flash-attn"), "on");
        assert_eq!(value("--cache-type-k"), "q8_0");
        assert_eq!(value("--cache-type-v"), "q8_0");
        assert_eq!(value("--cache-reuse"), "256");
        assert_eq!(value("--batch-size"), "1024");
        assert_eq!(value("--ubatch-size"), "512");
        assert!(args.iter().any(|a| a == "--no-webui"));
        // flash-attn 与 KV 量化必须成对出现（q8_0 的 V cache 依赖 FA）。
        assert!(args.iter().any(|a| a == "--flash-attn") && args.iter().any(|a| a == "--cache-type-v"));
    }

    #[test]
    fn llama_args_pass_chosen_ctx_tier() {
        // 档位选择结果必须原样进 --ctx-size：32k 大档与 4096 下限都要生效。
        for ctx in [32768u64, 16384, 4096] {
            let args = llama_command_args("/tmp/m.gguf", ctx, None);
            let i = args.iter().position(|a| a == "--ctx-size").unwrap();
            assert_eq!(args[i + 1], ctx.to_string());
        }
    }

    #[test]
    fn llama_args_attach_mmproj_when_present() {
        let args = llama_command_args(
            "/models/model-Q4_K_M.gguf",
            8192,
            Some("/models/mmproj-model-f16.gguf"),
        );
        let i = args.iter().position(|a| a == "--mmproj").unwrap();
        assert_eq!(args[i + 1], "/models/mmproj-model-f16.gguf");
        // 没有投影文件时不能带空参数，否则 llama-server 启动即失败。
        let plain = llama_command_args("/models/model.gguf", 8192, None);
        assert!(!plain.iter().any(|a| a == "--mmproj"));
    }

    #[test]
    fn local_vision_capability_uses_mmproj_and_mlx_config() {
        let root = std::env::temp_dir().join(format!("foru_vision_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let model = root.join("model-Q4_K_M.gguf");
        std::fs::write(&model, b"gguf").unwrap();
        assert_eq!(local_vision_capability(model.to_str().unwrap(), "gguf"), Some(false));

        let projector = root.join("mmproj-model-f16.gguf");
        std::fs::write(&projector, b"projector").unwrap();
        assert_eq!(local_vision_capability(model.to_str().unwrap(), "gguf"), Some(true));
        assert_eq!(
            find_mmproj(model.to_str().unwrap()).as_deref(),
            Some(projector.to_str().unwrap())
        );

        let mlx = root.join("Qwen3-VL");
        std::fs::create_dir_all(&mlx).unwrap();
        std::fs::write(
            mlx.join("config.json"),
            r#"{"model_type":"qwen3_vl","vision_config":{"hidden_size":768}}"#,
        )
        .unwrap();
        assert_eq!(local_vision_capability(mlx.to_str().unwrap(), "mlx"), Some(true));
        std::fs::write(mlx.join("config.json"), r#"{"model_type":"qwen3"}"#).unwrap();
        assert_eq!(local_vision_capability(mlx.to_str().unwrap(), "mlx"), Some(false));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn local_reasoning_capability_detects_thinking_families() {
        let root = std::env::temp_dir().join(format!("foru_reason_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 目录名带 qwen3 且 config 声明 qwen3 → 支持思考。
        let qwen = root.join("Qwen3-8B-MLX-4bit");
        std::fs::create_dir_all(&qwen).unwrap();
        std::fs::write(qwen.join("config.json"), r#"{"model_type":"qwen3"}"#).unwrap();
        assert_eq!(local_reasoning_capability(qwen.to_str().unwrap()), Some(true));

        // 明确的非思考标记（嵌入/对比/纯 VL）优先返回 false。
        let embed = root.join("Mistral-Multimodal-Embed-1B");
        std::fs::create_dir_all(&embed).unwrap();
        std::fs::write(embed.join("config.json"), r#"{"model_type":"qwen3"}"#).unwrap();
        assert_eq!(local_reasoning_capability(embed.to_str().unwrap()), Some(false));

        // GGUF 单文件必须按文件名判定：父目录只是 models/，看目录会全部漏判。
        let thinking_gguf = root.join("Gemma-4-E4B-Uncensored-IQ3_M.gguf");
        std::fs::write(&thinking_gguf, b"gguf").unwrap();
        assert_eq!(
            local_reasoning_capability(thinking_gguf.to_str().unwrap()),
            Some(true),
            "实测 Gemma-4 会返回 reasoning_content，能力面板应显示支持思考"
        );

        // 无任何标记的普通模型 → 无法判定（None），保持默认不误报。
        let plain_gguf = root.join("Meta-Llama-3.1-8B-Instruct-Q4_K_M.gguf");
        std::fs::write(&plain_gguf, b"gguf").unwrap();
        assert_eq!(local_reasoning_capability(plain_gguf.to_str().unwrap()), None);
        let plain = root.join("Llama-3.2-3B");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
        assert_eq!(local_reasoning_capability(plain.to_str().unwrap()), None);

        // 回归：LFM2.5-8B-A1B-Q4_K_M 原生支持 thinking，旧白名单漏判成 false。
        let lfm = root.join("LFM2.5-8B-A1B-Q4_K_M.gguf");
        std::fs::write(&lfm, b"gguf").unwrap();
        assert_eq!(
            local_reasoning_capability(lfm.to_str().unwrap()),
            Some(true),
            "LFM2.5 会输出 reasoning_content，能力面板必须显示支持思考"
        );
        // qwen3-vl 等视觉思考模型不能被宽泛的 vl- 前缀误判成不支持。
        let qwen_vl = root.join("Qwen3-VL-8B-MLX-4bit");
        std::fs::create_dir_all(&qwen_vl).unwrap();
        std::fs::write(qwen_vl.join("config.json"), r#"{"model_type":"qwen3_vl"}"#).unwrap();
        assert_eq!(local_reasoning_capability(qwen_vl.to_str().unwrap()), Some(true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn local_spec_ctx_feeds_retry_command() {
        // 崩溃重试走的 local_command 必须读 spec.ctx（与首次启动同一份），
        // 且降档发生在 watcher 持久化 spec.ctx 之后，两处口径一致。
        let spec = LocalSpec {
            path: "/tmp/m.gguf".into(),
            format: "gguf".into(),
            model_id: "local:test".into(),
            model_name: "m".into(),
            backend_label: "llama.cpp".into(),
            ctx: 32768,
            mlx_draft: None,
            mmproj: None,
            draft: None,
            draft_kind: None,
            turbo: false,
            launch: LlamaLaunchOptions::default(),
            use_vlm: false,
            vision_reason: None,
        };
        assert_eq!(crate::platform::downgrade_ctx(spec.ctx), 16384);
    }

    fn write_mlx_model(dir: &std::path::Path, model_type: &str, vocab_size: u64) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            serde_json::json!({ "model_type": model_type, "vocab_size": vocab_size }).to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("model.safetensors"), b"weights").unwrap();
    }

    #[test]
    fn finds_smallest_compatible_draft() {
        let root = std::env::temp_dir().join(format!("foru_draft_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // 主模型 10KB：草稿必须 < 40% 才合格，对应真实场景 5.5GB 主模型 + 1.2GB 草稿。
        let main = root.join("Qwen3.5-9B-4bit");
        write_mlx_model(&main, "qwen3_5", 151_669);
        std::fs::write(main.join("model.safetensors"), vec![0u8; 10_000]).unwrap();
        // 同族两个候选：2B 与 0.5B，应选更小的 0.5B。
        let draft2b = root.join("Qwen3.5-2B-4bit");
        write_mlx_model(&draft2b, "qwen3_5", 151_669);
        std::fs::write(draft2b.join("model.safetensors"), vec![0u8; 3_000]).unwrap();
        let draft05b = root.join("Qwen3.5-0.5B-4bit");
        write_mlx_model(&draft05b, "qwen3_5", 151_669);
        std::fs::write(draft05b.join("model.safetensors"), vec![0u8; 1_000]).unwrap();
        // 不同族：模型类型/词表不一致，必须被排除。
        let other = root.join("Llama-3.2-1B");
        write_mlx_model(&other, "llama", 128_256);
        std::fs::write(other.join("model.safetensors"), vec![0u8; 2_000]).unwrap();

        let draft = find_draft_model(main.to_str().unwrap(), &root).unwrap();
        assert_eq!(draft, draft05b.to_string_lossy(), "应选中同族中最小的候选");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn draft_requires_matching_vocab_and_meaningful_size() {
        let root = std::env::temp_dir().join(format!("foru_draft_neg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let main = root.join("Qwen3.5-9B-4bit");
        write_mlx_model(&main, "qwen3_5", 151_669);
        // 词表不一致 → 不合格。
        let wrong_vocab = root.join("same-type-diff-vocab");
        write_mlx_model(&wrong_vocab, "qwen3_5", 99_999);
        // 与主模型几乎同大 → 不合格（投机验证反而拖慢）。
        let same_size = root.join("same-size");
        write_mlx_model(&same_size, "qwen3_5", 151_669);
        std::fs::write(same_size.join("extra.bin"), vec![0u8; 4096]).unwrap();

        assert!(find_draft_model(main.to_str().unwrap(), &root).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn draft_skips_non_mlx_candidates() {
        let root = std::env::temp_dir().join(format!("foru_draft_nx_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let main = root.join("Qwen3.5-9B-4bit");
        write_mlx_model(&main, "qwen3_5", 151_669);
        // 有 config 但没有权重文件 → 不合格。
        let no_weights = root.join("no-weights");
        std::fs::create_dir_all(&no_weights).unwrap();
        std::fs::write(
            no_weights.join("config.json"),
            serde_json::json!({ "model_type": "qwen3_5", "vocab_size": 151_669 }).to_string(),
        )
        .unwrap();
        // GGUF 单文件目录（无 config.json）→ 不合格。
        let gguf_dir = root.join("gguf-only");
        std::fs::create_dir_all(&gguf_dir).unwrap();
        std::fs::write(gguf_dir.join("model.gguf"), b"gguf").unwrap();

        assert!(find_draft_model(main.to_str().unwrap(), &root).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finds_mtp_draft_next_to_main_model() {
        let root = std::env::temp_dir().join(format!("foru_mtp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("gemma-4-12b-it-Q4_K_M.gguf");
        std::fs::write(&main, vec![0u8; 1_000]).unwrap();
        let mtp = root.join("mtp-gemma-4-12b-it-Q8_0.gguf");
        std::fs::write(&mtp, vec![0u8; 200]).unwrap();
        // 与主模型几乎同大：不像草稿，不能被误用。
        let too_big = root.join("mtp-huge.gguf");
        std::fs::write(&too_big, vec![0u8; 900]).unwrap();

        let found = find_mtp_draft(main.to_str().unwrap());
        assert_eq!(
            found.as_ref().map(|(path, _)| path.as_str()),
            Some(mtp.to_str().unwrap())
        );
        // MTP 文件必须映射到 llama.cpp 的 draft-mtp，否则只加载不启用。
        assert_eq!(found.map(|(_, kind)| kind), Some("draft-mtp"));

        // 目录里没有主模型文件时不猜测草稿。
        assert!(find_mtp_draft(root.to_str().unwrap()).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mistralrs_server_flags_precede_auto_subcommand() {
        let args = mistralrs_args("/tmp/Qwen2.5-0.5B-Instruct", 45678);
        assert_eq!(args[0], "serve");
        let auto_index = args.iter().position(|a| a == "auto").unwrap();
        for flag in [
            "--host",
            "--port",
            "--no-ui",
            "--max-seqs",
            "--max-num-batched-tokens",
            "--paged-attn",
        ] {
            assert!(args[..auto_index].iter().any(|a| a == flag), "{flag} 必须在 auto 之前");
        }
        assert_eq!(args[auto_index + 2], "/tmp/Qwen2.5-0.5B-Instruct");
        // --isq 是 auto 子命令参数，若存在只能出现在 auto 之后。
        if let Some(isq) = args.iter().position(|a| a == "--isq") {
            assert!(isq > auto_index);
        }
    }

    #[test]
    fn mistralrs_isq_scales_with_available_memory() {
        const MIB: u64 = 1024 * 1024;
        // 0.5B 小模型：内存充足时保持 BF16 原精度。
        assert_eq!(choose_isq(942 * MIB, 6240 * MIB), None);
        // 4B / 7.6GB：用户当时约 6.2GB 可用，Q4K 后约 2.7GB 可装下。
        assert_eq!(choose_isq(7672 * MIB, 6240 * MIB), Some("q4k"));
        // 极端低内存：逐级降到 Q3K / Q2K，尽最大可能启动。
        assert_eq!(choose_isq(7672 * MIB, 2434 * MIB), Some("q2k"));
        assert_eq!(choose_isq(14000 * MIB, 8000 * MIB), Some("q3k"));
        assert_eq!(choose_isq(0, 0), None);
    }

    /// 启动一个只回应固定状态码的本地 HTTP 服务，驱动健康检查的各个分支。
    fn spawn_status_server(status_line: &'static str) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("绑定本地端口");
        let port = listener.local_addr().expect("读取端口").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = "ok";
                let response = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    /// /health 返回 200 = 生成线程还活着：必须立即放行。
    /// 权重可能仍在加载，但不能因此误判为失败。
    #[tokio::test]
    async fn mlx_ready_passes_when_health_is_ok() {
        let port = spawn_status_server("200 OK");
        let http = reqwest::Client::new();
        super::wait_mlx_lm_ready_with(
            &http,
            &format!("http://127.0.0.1:{port}"),
            Duration::from_millis(200),
            Duration::from_millis(5_000),
        )
        .await
        .expect("健康检查通过必须放行");
    }

    /// /health 一直 503 = 生成线程已经死了：必须在宽限期内快速失败，
    /// 不能继续轮询满 180 秒——那会把一次明确的失败拖成几分钟的假死。
    #[tokio::test]
    async fn mlx_ready_fails_fast_when_generation_thread_is_dead() {
        let port = spawn_status_server("503 Service Unavailable");
        let http = reqwest::Client::new();
        let started = Instant::now();
        let err = super::wait_mlx_lm_ready_with(
            &http,
            &format!("http://127.0.0.1:{port}"),
            Duration::from_millis(200),
            Duration::from_millis(5_000),
        )
        .await
        .expect_err("线程已死必须报错");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "必须在宽限期内失败，不能无限轮询"
        );
        assert!(
            err.message().contains("线程已退出"),
            "错误文案要指向真实原因：{}",
            err.message()
        );
    }

    /// 引擎进程已经不在（端口连不上）：同样必须快速失败。
    /// 此前这条分支没有截止时间 → 无限轮询 → 模型加载永远不结束也不报错。
    #[tokio::test]
    async fn mlx_ready_fails_fast_when_engine_process_is_gone() {
        let http = reqwest::Client::new();
        let started = Instant::now();
        let err = super::wait_mlx_lm_ready_with(
            &http,
            "http://127.0.0.1:1",
            Duration::from_millis(200),
            Duration::from_millis(5_000),
        )
        .await
        .expect_err("引擎进程不在必须报错");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "必须在宽限期内失败，不能无限轮询"
        );
        assert!(
            err.message().contains("无响应") || err.message().contains("已退出"),
            "错误文案：{}",
            err.message()
        );
    }

    /// 其它状态码（被中间层改写等异常）：必须有绝对上限，不能无限轮询。
    #[tokio::test]
    async fn mlx_ready_gives_up_on_unexpected_status() {
        let port = spawn_status_server("404 Not Found");
        let http = reqwest::Client::new();
        let started = Instant::now();
        let err = super::wait_mlx_lm_ready_with(
            &http,
            &format!("http://127.0.0.1:{port}"),
            Duration::from_millis(200),
            Duration::from_millis(600),
        )
        .await
        .expect_err("异常状态码必须最终报错");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "必须在绝对上限内失败"
        );
        assert!(
            err.message().contains("健康检查"),
            "错误文案：{}",
            err.message()
        );
    }
}
