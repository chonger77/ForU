//! 内置 OpenAI 兼容 API 服务（仅 127.0.0.1 + Bearer Key）。
//!
//! 让外部工具（Cline / Cursor / 任意 OpenAI 客户端）直连本应用当前加载的
//! 本地模型：`POST /v1/chat/completions`（流式 + 非流式）、`GET /v1/models`、
//! `GET /health`。请求直接转发到活跃引擎适配器；引擎未加载时自动执行
//! ensure_ready 把上次模型拉起。
//!
//! 铁律：只绑 127.0.0.1；鉴权失败一律 401；Key 变更即重启监听。

pub(crate) mod gateway;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

use crate::engine::adapter::{CancelToken, ChatDone, ChatMessage, ChatReq, Delta, EngineAdapter, ImageData};
use crate::engine::manager::{EngineManager, EngineStatus, SwitchTarget};
use crate::error::{AppError, AppResult};
use crate::constants::MLX_DEFAULT_MAX_TOKENS;

pub const DEFAULT_API_PORT: u16 = 13300;

/// axum 的 Json<T> 默认只接受 2 MiB body；Claude Code / Codex 带一张图
/// 或长上下文轻易超过，直接拿到 413。放宽到 64 MiB（真实请求仍受模型上下文限制）。
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// 单轮推理整体超时。引擎「半死不活」（TCP 已连上但不再吐 token）时
/// connect_timeout 不会触发，必须靠整体超时主动断开，否则连接与唯一的
/// 并发许可被永久占用，之后所有请求无限排队。
/// 注意：state.http 被模型下载复用，不能加全局 timeout，故在此按推理请求施加。
pub(crate) const INFER_TIMEOUT: Duration = Duration::from_secs(300);

/// 等待排队许可的上限：拿不到就回 503，而不是让客户端界面一直转圈。
pub(crate) const QUEUE_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

/// SSE 事件 channel 容量。客户端消费过慢导致积压超过该值时断流，
/// 避免无界 channel 在慢客户端场景下无限堆积内存。
pub(crate) const SSE_CHANNEL_CAPACITY: usize = 256;

/// SSE 帧类型别名。
pub(crate) type SseEvent = Result<Event, std::io::Error>;

/// 终态帧必须尽力送达：增量帧用 try_send 丢弃是可接受的（慢客户端断流），
/// 但 finish_reason / [DONE] 丢失会让严格客户端报
/// "stream ended before finish signal" 并一直等到超时。这里给积压留 2 秒缓冲，
/// 客户端已断开时 send 会立刻失败，不会额外阻塞。
pub(crate) async fn send_terminal_sse(tx: &mpsc::Sender<SseEvent>, event: SseEvent) -> bool {
    tokio::time::timeout(Duration::from_secs(2), tx.send(event))
        .await
        .is_ok_and(|result| result.is_ok())
}

/// SSE 流状态：随 SSE body 一起存活，一旦客户端断开/流结束即 abort 生产任务，
/// 防止断连后推理任务继续空跑到生成结束、白烧 GPU。
pub(crate) struct SseStreamState {
    pub rx: mpsc::Receiver<SseEvent>,
    producer: Option<tokio::task::JoinHandle<()>>,
}

impl SseStreamState {
    pub fn new(rx: mpsc::Receiver<SseEvent>, producer: tokio::task::JoinHandle<()>) -> Self {
        Self { rx, producer: Some(producer) }
    }
}

impl Drop for SseStreamState {
    fn drop(&mut self) {
        if let Some(handle) = self.producer.take() {
            handle.abort();
        }
    }
}

#[derive(Clone)]
pub struct ApiConfig {
    pub port: u16,
    pub key: String,
    /// /v1/models 对外声明的单次生成上限，来自设置页 max_tokens。
    pub max_tokens: u32,
}

struct Running {
    port: u16,
    shutdown: tokio::sync::watch::Sender<bool>,
    /// 服务任务的句柄：stop() 必须 await 它真正退出后再返回，否则紧接着
    /// 用同一端口 bind 会撞上尚未释放的监听 socket（EADDRINUSE）。
    handle: tokio::task::JoinHandle<()>,
}

pub struct ApiServer {
    inner: Mutex<Option<Running>>,
}

impl ApiServer {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    pub fn running_port(&self) -> Option<u16> {
        self.inner.lock().ok().and_then(|g| g.as_ref().map(|r| r.port))
    }

    /// 启动 / 更新 / 停止 API 服务。config=None 表示关闭。
    pub async fn apply(&self, engine: Arc<EngineManager>, config: Option<ApiConfig>) -> AppResult<()> {
        self.stop().await;
        let Some(config) = config else {
            return Ok(());
        };
        self.start(engine, config).await
    }

    pub async fn start(&self, engine: Arc<EngineManager>, config: ApiConfig) -> AppResult<()> {
        if config.key.trim().is_empty() {
            return Err(AppError::Config("API Key 不能为空".into()));
        }
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], config.port));
        // 端口可能被 TIME_WAIT / 外部进程短暂占用：有限次重试，每次间隔递增，
        // 避免「保存设置即重启服务」因瞬时 EADDRINUSE 直接失败。
        let listener = bind_with_retry(addr).await?;

        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let ctx = Arc::new(ApiCtx {
            engine,
            key: config.key.clone(),
            max_tokens: config.max_tokens,
            shutdown: shutdown_tx.clone(),
            chat_semaphore: Arc::new(Semaphore::new(1)),
        });
        let app = Router::new()
            .route("/health", get(health))
            .route("/v1/models", get(list_models))
            .route("/v1/chat/completions", post(chat_completions))
            // 协议兼容网关：让 Claude Code / Codex / Gemini CLI / Muse Code
            // 通过各自的原生协议访问同一个本地引擎。
            .route("/v1/messages", post(gateway::anthropic_messages))
            .route("/v1/messages/count_tokens", post(gateway::anthropic_count_tokens))
            .route("/v1/responses", post(gateway::openai_responses))
            // axum 0.8 单段只允许一个参数，冒号后缀需用一个通配参数整体捕获，
            // 在 handler 内解析出模型名（见 gateway::gemini_generate）。
            .route("/v1beta/models/{*gemini_path}", post(gateway::gemini_generate))
            .route("/muse-code/models", get(gateway::muse_models))
            // 本地控制端点：供 `foru use` / `foru launch` 操作运行中的服务。
            // 仍然只绑 127.0.0.1，且必须携带同一个 Bearer Key。
            .route("/foru/use", post(foru_use))
            .route("/foru/ready", post(foru_ready))
            .route("/foru/stop", post(foru_stop))
            .route("/foru/unload", post(foru_unload))
            .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
            .with_state(ctx);

        let port = config.port;
        let handle = tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                let _ = shutdown_rx.wait_for(|v| *v).await;
            });
            if let Err(err) = server.await {
                log::warn!("API 服务({port})异常退出: {err}");
            }
        });

        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some(Running { port, shutdown: shutdown_tx, handle });
        }
        log::info!("API 服务已启动: http://127.0.0.1:{port}/v1");
        Ok(())
    }

    pub async fn stop(&self) {
        let running = self.inner.lock().ok().and_then(|mut g| g.take());
        if let Some(running) = running {
            let _ = running.shutdown.send(true);
            // 必须等旧服务真正释放监听 socket，否则紧随其后的 start() bind 同端口
            // 会撞 EADDRINUSE。超时后放弃等待（极端情况下旧任务卡死也不能挂住配置保存）。
            match tokio::time::timeout(Duration::from_secs(3), running.handle).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => log::warn!("等待 API 服务退出时任务异常: {err}"),
                Err(_) => log::warn!("等待 API 服务退出超时（3s），端口可能短暂不可用"),
            }
        }
    }

    /// 退出钩子专用：同步关闭 API 服务，不依赖 tokio runtime。
    ///
    /// `start()` 的 axum server 是独立 tokio task，进程不退出就会一直监听端口。
    /// 退出线程没有 runtime，不能 `await stop()`；这里只用同步操作：
    /// 发 shutdown 信号触发优雅关闭，并 abort 任务作为兜底（进程随即 exit，
    /// OS 会回收监听 socket）。`watch::Sender::send` 与 `JoinHandle::abort` 均不用 runtime。
    pub fn stop_sync(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(running) = guard.take() {
                let _ = running.shutdown.send(true);
                running.handle.abort();
            }
        }
    }
}

/// 带有限重试的端口绑定。
async fn bind_with_retry(addr: std::net::SocketAddr) -> AppResult<tokio::net::TcpListener> {
    const ATTEMPTS: usize = 5;
    let mut last = None;
    for attempt in 0..ATTEMPTS {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(err) => {
                last = Some(err);
                if attempt + 1 < ATTEMPTS {
                    tokio::time::sleep(Duration::from_millis(50 * (attempt as u64 + 1))).await;
                }
            }
        }
    }
    Err(AppError::Engine(format!(
        "API 端口 {} 绑定失败（重试 {ATTEMPTS} 次）: {}",
        addr.port(),
        last.map(|e| e.to_string()).unwrap_or_default()
    )))
}

impl Default for ApiServer {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) struct ApiCtx {
    engine: Arc<EngineManager>,
    key: String,
    max_tokens: u32,
    /// 供 `foru stop` 从请求处理器内部优雅关闭监听器（仍需 Bearer Key）。
    shutdown: tokio::sync::watch::Sender<bool>,
    /// 引擎是单槽位（llama-server --parallel 1）：并发请求只会叠加 Metal
    /// 计算与统一内存压力，排队执行反而更稳，也避免 Compute error 与整机卡顿。
    chat_semaphore: Arc<Semaphore>,
}

/// 统一错误响应：{"error": {"message": ...}}，与 OpenAI 错误体一致。
#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, message: message.into() }
    }

    fn unauthorized() -> Self {
        Self { status: StatusCode::UNAUTHORIZED, message: "无效的 API Key".into() }
    }

    fn unavailable(message: impl Into<String>) -> Self {
        Self { status: StatusCode::SERVICE_UNAVAILABLE, message: message.into() }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self { status: StatusCode::INTERNAL_SERVER_ERROR, message: message.into() }
    }

    /// 网关超时（504）：给 Agent 明确失败信号，触发重试/报错，而不是无限挂起。
    fn gateway_timeout(message: impl Into<String>) -> Self {
        Self { status: StatusCode::GATEWAY_TIMEOUT, message: message.into() }
    }
}

/// 采样参数合法区间。OpenAI 规范 temperature∈[0,2]、top_p∈(0,1]；
/// 放宽上界到 2.0/1.0 之外没有意义，且 NaN/Inf 会被 serde 序列化成 null 发给后端。
pub(crate) const TEMPERATURE_RANGE: (f64, f64) = (0.0, 2.0);
pub(crate) const TOP_P_RANGE: (f64, f64) = (0.0, 1.0);
/// max_tokens 上限：防止客户端误传 u64::MAX 被截断成 0，或申请超大生成耗尽内存。
const MAX_TOKENS_CAP: u64 = 128_000;

/// 解析可选浮点采样参数：拒绝 NaN/Inf 与越界值，返回 400 而非静默发 null。
pub(crate) fn parse_sampling_float(
    body: &Value,
    key: &str,
    range: (f64, f64),
) -> Result<Option<f32>, ApiError> {
    let Some(value) = body.get(key) else {
        return Ok(None);
    };
    // 显式 null 视为「未提供」，与 OpenAI 客户端常见行为一致。
    if value.is_null() {
        return Ok(None);
    }
    let Some(num) = value.as_f64() else {
        return Err(ApiError::bad_request(format!("{key} 必须是数字")));
    };
    if !num.is_finite() || num < range.0 || num > range.1 {
        return Err(ApiError::bad_request(format!(
            "{key} 必须在 [{}, {}] 之间且为有限数",
            range.0, range.1
        )));
    }
    Ok(Some(num as f32))
}

/// 解析可选 max_tokens：先按 u64 读取并校验上界，再用 try_from 转 u32，
/// 杜绝 u64→u32 静默截断（如 2^32 变 0）导致的「生成立刻结束」。
pub(crate) fn parse_max_tokens(body: &Value, key: &str) -> Result<Option<u32>, ApiError> {
    let Some(value) = body.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(num) = value.as_u64() else {
        return Err(ApiError::bad_request(format!("{key} 必须是非负整数")));
    };
    if num == 0 || num > MAX_TOKENS_CAP {
        return Err(ApiError::bad_request(format!(
            "{key} 必须在 1..={MAX_TOKENS_CAP} 之间"
        )));
    }
    let capped = u32::try_from(num)
        .map_err(|_| ApiError::bad_request(format!("{key} 超出允许范围")))?;
    Ok(Some(capped))
}

/// 从外部请求的 body 里收集本应用新增的可拓展采样参数。
/// 它们没有进入 StreamParams，因此统一放进 ChatReq.extra_body，
/// 由适配器按后端（OpenAI 兼容 / Ollama）精准映射到 options 或顶层字段。
pub(crate) fn collect_extra_sampling(body: &Value) -> Option<Value> {
    const KEYS: [&str; 6] = [
        "top_k", "presence_penalty", "frequency_penalty", "repeat_penalty", "seed", "stop",
    ];
    let mut map = serde_json::Map::new();
    for key in KEYS {
        if let Some(v) = body.get(key) {
            if !v.is_null() {
                map.insert(key.to_string(), v.clone());
                // MLX / mlx-vlm 只认 repetition_penalty。经外部 API 网关下发时
                // req.repeat_penalty 为 None，适配器的双写分支不会触发，
                // 必须在这里同步写别名，否则采样参数被静默吞掉。
                if key == "repeat_penalty" && !map.contains_key("repetition_penalty") {
                    map.insert("repetition_penalty".to_string(), v.clone());
                }
            }
        }
    }
    // Anthropic 用 stop_sequences，OpenAI/Ollama 用 stop。未显式传 stop 时归一化，
    // 避免 Claude Code 传的停止序列被静默丢弃。
    if !map.contains_key("stop") {
        if let Some(v) = body.get("stop_sequences").filter(|v| !v.is_null()) {
            map.insert("stop".to_string(), v.clone());
        }
    }
    if map.is_empty() {
        None
    } else {
        Some(Value::Object(map))
    }
}

/// 解析显式的思考开关。支持三种常见写法：
/// - `chat_template_kwargs.enable_thinking`（本应用 UI / mlx-lm）
/// - 顶层 `enable_thinking`
/// - Anthropic 风格的 `thinking: { "type": "enabled" }`
/// 不传时返回 None，沿用模型/会话默认。
pub(crate) fn parse_enable_thinking(body: &Value) -> Option<bool> {
    if let Some(flag) = body
        .get("chat_template_kwargs")
        .and_then(|v| v.get("enable_thinking"))
        .and_then(|v| v.as_bool())
    {
        return Some(flag);
    }
    if let Some(flag) = body.get("enable_thinking").and_then(|v| v.as_bool()) {
        return Some(flag);
    }
    match body.get("thinking").and_then(|v| v.get("type")).and_then(|v| v.as_str()) {
        Some("enabled") => Some(true),
        Some("disabled") => Some(false),
        _ => None,
    }
}

impl From<AppError> for ApiError {
    fn from(err: AppError) -> Self {
        // 客户端参数错误（Config）必须是 400：若升级成 500，OpenAI/Claude Code
        // 等客户端会对 5xx 无限重试，把一个永久性参数错误变成重试风暴。
        match err {
            AppError::Config(_) => Self::bad_request(err.message()),
            _ => Self::internal(err.message()),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        let body = json!({ "error": { "message": self.message } });
        (self.status, Json(body)).into_response()
    }
}

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    value.strip_prefix("Bearer ").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// 从常见鉴权头中提取 key。
/// - `Authorization: Bearer <key>`（OpenAI 兼容 / Claude Code AUTH_TOKEN）
/// - `x-api-key: <key>`（Anthropic API Key 原生头）
/// - `x-goog-api-key: <key>`（Gemini CLI / Google GenAI SDK）
/// 让各 agent 用其原生鉴权方式即可，无需手工改 header。
fn extract_key(headers: &HeaderMap) -> Option<String> {
    if let Some(key) = extract_bearer(headers) {
        return Some(key);
    }
    for name in ["x-api-key", "x-goog-api-key"] {
        if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// 常量时间字符串比较：遍历长度固定为服务端 key 长度，且中途不提前返回。
/// 普通 `==` 会在首个不同字节处返回，攻击者可据此逐字节爆破 Bearer Key。
fn constant_time_eq(provided: &str, expected: &str) -> bool {
    let a = provided.as_bytes();
    let b = expected.as_bytes();
    // 用异或累积长度差，不引入分支。
    let mut diff = a.len() ^ b.len();
    for i in 0..b.len() {
        diff |= (a.get(i).copied().unwrap_or(0) ^ b[i]) as usize;
    }
    diff == 0
}

fn check_auth(headers: &HeaderMap, ctx: &ApiCtx) -> Result<(), ApiError> {
    match extract_key(headers) {
        Some(key) if constant_time_eq(&key, &ctx.key) => Ok(()),
        _ => Err(ApiError::unauthorized()),
    }
}

/// 未选模型是配置问题（400），让客户端停止无意义重试；加载/连接失败才是 503。
fn model_error(message: impl Into<String>) -> ApiError {
    let message = message.into();
    if message.contains("尚未选择模型") {
        ApiError::bad_request(format!(
            "{message}。请执行 `foru models` 查看模型，再用 `foru use <序号或模型ID>` 选择；或 `foru serve --model <模型>` 启动。"
        ))
    } else {
        ApiError::unavailable(message)
    }
}

/// 等待引擎进入 ready。加载中不再秒回 503 让 Agent 反复重连，
/// 而是原地等待（最多 5 分钟）；idle 时按 active_target 自动拉起。
async fn wait_ready(ctx: &ApiCtx) -> Result<(), ApiError> {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let status = ctx.engine.status();
        if status.state == "ready" && ctx.engine.adapter().await.is_some() {
            return Ok(());
        }
        if status.state == "error" {
            return Err(model_error(format!(
                "模型加载失败：{}",
                status.message.unwrap_or_default()
            )));
        }
        if Instant::now() >= deadline {
            return Err(ApiError::unavailable("等待模型加载超时（5 分钟）"));
        }
        if ctx.engine.adapter().await.is_none() && status.state != "loading" {
            ctx.engine.ensure_ready().await.map_err(|e| model_error(e.message()))?;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

/// 供各协议网关复用：确保引擎就绪，返回活跃适配器。
pub(crate) async fn ensure_adapter(ctx: &ApiCtx) -> Result<Arc<dyn EngineAdapter>, ApiError> {
    wait_ready(ctx).await?;
    ctx.engine
        .adapter()
        .await
        .ok_or_else(|| ApiError::unavailable("引擎未就绪"))
}

/// `POST /foru/use`：让运行中的服务切换模型（CLI `foru use` 调用）。
async fn foru_use(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
    Json(target): Json<SwitchTarget>,
) -> Result<Json<EngineStatus>, ApiError> {
    check_auth(&headers, &ctx)?;
    let status = ctx
        .engine
        .switch(target)
        .await
        .map_err(|e| model_error(e.message()))?;
    Ok(Json(status))
}

/// `POST /foru/ready`：确保模型已加载，供 launch 启动 Agent 前等待。
async fn foru_ready(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
) -> Result<Json<EngineStatus>, ApiError> {
    check_auth(&headers, &ctx)?;
    wait_ready(&ctx).await?;
    Ok(Json(ctx.engine.status()))
}

/// `POST /foru/stop`：停止 API 服务并卸载模型（CLI `foru stop` 调用）。
/// 先回包再触发关闭，避免调用方把连接中断误判为失败；GUI 内的服务只会
/// 关闭 API 监听与卸载模型，不会退出桌面应用。
async fn foru_stop(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    check_auth(&headers, &ctx)?;
    let shutdown = ctx.shutdown.clone();
    let engine = ctx.engine.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        // shutdown_all 内含同步 stop_sync（SIGTERM + 轮询等待），必须在 blocking
        // 线程池执行，否则会卡住 Tokio worker 最长 5s。
        let engine_for_block = engine.clone();
        let _ = tokio::task::spawn_blocking(move || engine_for_block.shutdown_all()).await;
        let _ = shutdown.send(true);
    });
    Ok(Json(json!({ "status": "stopping" })))
}

/// `POST /foru/unload`：只卸载已加载模型并释放显存/内存，服务继续运行。
async fn foru_unload(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    check_auth(&headers, &ctx)?;
    // shutdown_all 内含同步 stop_sync（SIGTERM + 轮询等待最长 5s），必须在
    // blocking 线程池执行，否则独占 Tokio worker，拖垮同一 worker 上的 SSE 与看门狗。
    let engine = ctx.engine.clone();
    let _ = tokio::task::spawn_blocking(move || engine.shutdown_all()).await;
    Ok(Json(json!({ "status": "idle", "engine": "idle" })))
}

/// 供各协议网关复用：取当前生效的模型名。
pub(crate) fn effective_model(ctx: &ApiCtx, requested: Option<&str>) -> String {
    requested
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| ctx.engine.status().model_name.clone())
        .unwrap_or_else(|| "local-model".to_string())
}

async fn health(State(ctx): State<Arc<ApiCtx>>) -> impl IntoResponse {
    let status = ctx.engine.status();
    // model_id / message 供 CLI 轮询加载进度；字段是追加的，旧客户端不受影响。
    Json(json!({
        "status": "ok",
        "engine": status.state,
        "model": status.model_name,
        "model_id": status.model_id,
        "message": status.message,
    }))
}

async fn list_models(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    check_auth(&headers, &ctx)?;
    let status = ctx.engine.status();
    // 暴露真实上下文窗口：不再让客户端按 32768 硬编码估算，避免长上下文被
    // 客户端提前截断或错误分块。未加载模型时 context_window 为 0。
    let context_window = ctx.engine.current_ctx();
    let data = status
        .model_id
        .map(|id| {
            json!([{
                "id": id,
                "object": "model",
                "owned_by": "foru",
                "context_window": context_window,
                "max_tokens": ctx.max_tokens,
            }])
        })
        .unwrap_or_else(|| json!([]));
    Ok(Json(json!({ "object": "list", "data": data })))
}

#[derive(Default)]
struct ParsedMessage {
    text: String,
    images: Vec<ImageData>,
}

/// 解析 OpenAI content：字符串或分段数组（text / image_url）。
/// image_url 支持 data URL（base64 直接提取）与 http(s) URL（跳过——
/// 本地模型无法下载网络图片，保留文本部分继续生成）。
fn parse_content(content: &Value) -> ParsedMessage {
    let mut parsed = ParsedMessage::default();
    match content {
        Value::String(text) => parsed.text = text.clone(),
        Value::Array(parts) => {
            for part in parts {
                let kind = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if kind == "text" {
                    if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                        parsed.text.push_str(text);
                    }
                } else if kind == "image_url" {
                    if let Some(url) = part
                        .get("image_url")
                        .and_then(|v| v.get("url"))
                        .and_then(|v| v.as_str())
                    {
                        if let Some(image) = ImageData::from_data_url(url) {
                            parsed.images.push(image);
                        }
                    }
                }
            }
        }
        Value::Null => {}
        other => parsed.text = other.to_string(),
    }
    parsed
}

/// OpenAI messages 数组 → 内部 ChatMessage 列表。
fn convert_messages(messages: &[Value]) -> AppResult<Vec<ChatMessage>> {
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        let role = message
            .get("role")
            .and_then(|v| v.as_str())
            .filter(|r| !r.trim().is_empty())
            .ok_or_else(|| AppError::Config("消息缺少 role 字段".into()))?;
        let parsed = parse_content(message.get("content").unwrap_or(&Value::Null));
        let mut converted = ChatMessage {
            role: role.to_string(),
            content: parsed.text,
            images: (!parsed.images.is_empty()).then_some(parsed.images),
            tool_calls: message.get("tool_calls").cloned(),
            tool_call_id: message
                .get("tool_call_id")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        };
        // OpenAI 协议的 assistant.tool_calls 是数组；Ollama 等后端也按数组理解。
        if converted.role == "assistant" {
            if let Some(calls) = &converted.tool_calls {
                if !calls.is_array() {
                    converted.tool_calls = None;
                }
            }
        }
        out.push(converted);
    }
    Ok(out)
}

async fn chat_completions(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
    body: Json<Value>,
) -> Result<axum::response::Response, ApiError> {
    check_auth(&headers, &ctx)?;
    // 在 ensure_adapter 之前排队：等候中的请求不应抢先触发模型加载。
    // 带超时：引擎半死不活占着唯一许可时，后续请求最多等 30s 就返回 503，
    // 让 Agent/界面拿到明确错误，而不是永远转圈。
    let permit = match tokio::time::timeout(
        QUEUE_WAIT_TIMEOUT,
        Arc::clone(&ctx.chat_semaphore).acquire_owned(),
    )
    .await
    {
        Ok(result) => result.map_err(|_| ApiError::unavailable("服务正在关闭"))?,
        Err(_) => return Err(ApiError::gateway_timeout("引擎繁忙：等待推理许可超时，请稍后重试")),
    };
    let body = body.0;
    let stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);

    // 引擎未就绪时等待/自动加载，加载期间不秒回 503 触发 Agent 重连风暴。
    let adapter = ensure_adapter(&ctx).await?;

    let messages = body
        .get("messages")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if messages.is_empty() {
        return Err(ApiError::bad_request("messages 不能为空"));
    }
    let converted = convert_messages(&messages).map_err(ApiError::from)?;
    let status = ctx.engine.status();
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or(status.model_name.clone())
        .unwrap_or_else(|| "local-model".to_string());

    let reasoning_effort = body
        .get("reasoning_effort")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let req = ChatReq {
        // 后端固定用已加载模型；客户端 model 名只通过 model 变量回显响应。
        // 防止伪 model 名被透传去加载一个不存在的模型。
        model: String::new(),
        messages: &converted,
        temperature: parse_sampling_float(&body, "temperature", TEMPERATURE_RANGE)?,
        top_p: parse_sampling_float(&body, "top_p", TOP_P_RANGE)?,
        max_tokens: parse_max_tokens(&body, "max_tokens")?
            .or_else(|| parse_max_tokens(&body, "max_completion_tokens").ok().flatten()),
        num_ctx: None,
        reasoning_effort,
        enable_thinking: parse_enable_thinking(&body),
        tools: body.get("tools").filter(|v| v.is_array()),
        tool_choice: body.get("tool_choice").cloned(),
        extra_body: collect_extra_sampling(&body),
        ..Default::default()
    };
    let include_usage = body
        .get("stream_options")
        .and_then(|v| v.get("include_usage"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if stream {
        let params = StreamParams {
            model: model.clone(),
            temperature: req.temperature,
            top_p: req.top_p,
            max_tokens: req.max_tokens,
            reasoning_effort: req.reasoning_effort.clone(),
            enable_thinking: req.enable_thinking,
            tool_choice: req.tool_choice.clone(),
            include_usage,
            extra_body: req.extra_body.clone(),
        };
        let tools = req.tools.cloned();
        // messages 的所有权搬进生成任务，ChatReq 在任务内部构造——
        // ChatReq 按引用借用 messages，跨任务就需要 'static 数据。
        Ok(stream_response(adapter, converted, tools, params, permit).await)
    } else {
        let cancel = CancelToken::new();
        let done = tokio::time::timeout(INFER_TIMEOUT, adapter.chat_once(&req, &cancel))
            .await
            .map_err(|_| ApiError::gateway_timeout("引擎推理超时（超过 5 分钟未返回结果）"))?
            .map_err(ApiError::from)?;
        // 思考烧穿预算：正文为空但思考非空。关闭思考、加大正文预算重试一次，
        // 避免客户端拿到空回答（CLI `foru run` 与其他 OpenAI 客户端都走这条路）。
        let done = if needs_thinking_retry(&done) {
            let retry_req = retry_without_thinking(&req);
            match tokio::time::timeout(INFER_TIMEOUT, adapter.chat_once(&retry_req, &cancel))
                .await
            {
                Ok(Ok(once)) if !once.content.trim().is_empty() => once,
                // 重试失败保留原结果：思考内容仍可通过 reasoning_content 给到客户端，
                // 至少能看到模型推理到了哪里，而不是凭空消失。
                _ => done,
            }
        } else {
            done
        };
        Ok(Json(completion_json(&model, &done)).into_response())
    }
}

/// 由原请求派生一份「关闭思考 + 加大正文预算」的重试请求。
/// 复用温度/top_p/num_ctx/额外采样参数，不抹掉用户在请求里指定的采样设置。
fn retry_without_thinking<'a>(req: &'a ChatReq<'a>) -> ChatReq<'a> {
    ChatReq {
        model: req.model.clone(),
        messages: req.messages,
        temperature: req.temperature,
        top_p: req.top_p,
        max_tokens: Some(req.max_tokens.unwrap_or(MLX_DEFAULT_MAX_TOKENS).max(MLX_DEFAULT_MAX_TOKENS)),
        num_ctx: req.num_ctx,
        reasoning_effort: Some("off".to_string()),
        enable_thinking: Some(false),
        tools: req.tools,
        tool_choice: req.tool_choice.clone(),
        top_k: req.top_k,
        min_p: req.min_p,
        presence_penalty: req.presence_penalty,
        frequency_penalty: req.frequency_penalty,
        repeat_penalty: req.repeat_penalty,
        seed: req.seed,
        stop: req.stop.clone(),
        extra_body: req.extra_body.clone(),
    }
}

/// 思考型模型可能在 thinking 阶段烧穿输出预算：流正常结束，但正文为空、
/// 思考非空（桌面 GUI 侧 `commands/chat.rs` 有同样的兜底）。此时客户端只会
/// 收到一个空回答。返回 true 表示应关闭思考、加大正文预算重试一次。
///
/// 有工具调用的请求不重试：正文为空往往是模型打算只回 tool_calls 的正常形态，
/// 重试会吞掉工具调用、打断 Agent 循环。
fn needs_thinking_retry(done: &ChatDone) -> bool {
    done.content.trim().is_empty()
        && done
            .thinking
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
        && !done
            .tool_calls
            .as_ref()
            .and_then(|v| v.as_array())
            .is_some_and(|c| !c.is_empty())
}

fn usage_json(done: &crate::engine::adapter::ChatDone) -> Value {
    match (done.prompt_tokens, done.completion_tokens) {
        (None, None) => json!(null),
        (prompt, completion) => json!({
            "prompt_tokens": prompt.unwrap_or(0),
            "completion_tokens": completion.unwrap_or(0),
            "total_tokens": prompt.unwrap_or(0).saturating_add(completion.unwrap_or(0)),
        }),
    }
}

fn completion_json(model: &str, done: &crate::engine::adapter::ChatDone) -> Value {
    // 与流式分支同口径：带了工具调用必须是 tool_calls，否则 OpenAI SDK /
    // Agent 会把工具结果当成普通文本结束，工作流直接中断。
    let has_calls = done
        .tool_calls
        .as_ref()
        .and_then(|value| value.as_array())
        .is_some_and(|calls| !calls.is_empty());
    let finish_reason = if has_calls { "tool_calls" } else { "stop" };
    let mut message = json!({ "role": "assistant", "content": done.content });
    if let Some(thinking) = &done.thinking {
        message["reasoning_content"] = json!(thinking);
    }
    // 空 tool_calls 数组与非流式的 stop 口径保持一致，不向客户端下发伪工具帧。
    if has_calls {
        message["tool_calls"] = done.tool_calls.clone().unwrap();
        if done.content.is_empty() {
            message["content"] = json!(null);
        }
    }
    json!({
        "id": format!("chatcmpl-foru-{}", uuid::Uuid::new_v4().simple()),
        "object": "chat.completion",
        "created": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason,
        }],
        "usage": usage_json(done),
    })
}

struct StreamParams {
    model: String,
    temperature: Option<f32>,
    top_p: Option<f32>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<String>,
    enable_thinking: Option<bool>,
    tool_choice: Option<Value>,
    include_usage: bool,
    /// 本应用新增的可拓展采样参数（逃生舱），交给适配器精准映射。
    extra_body: Option<Value>,
}

/// 流式：把引擎增量转成 OpenAI SSE 帧。工具调用在流末尾整体下发一次
/// （上游 llama.cpp / MLX 也不保证逐片下发 tool_calls，客户端按完整 JSON 解析即可）。
/// 客户端断开时 SSE 接收端被 drop → 通道发送失败 → sink 返回 Err 并取消令牌，
/// 引擎适配器的 HTTP 读取随之中断，不会空转烧卡。
async fn stream_response(
    adapter: Arc<dyn EngineAdapter>,
    messages: Vec<ChatMessage>,
    tools: Option<Value>,
    params: StreamParams,
    permit: OwnedSemaphorePermit,
) -> axum::response::Response {
    let (tx, rx) = mpsc::channel::<SseEvent>(SSE_CHANNEL_CAPACITY);
    let id = format!("chatcmpl-foru-{}", uuid::Uuid::new_v4().simple());
    let created = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);

    let producer = tokio::spawn(async move {
        // 持有到 SSE 流真正结束（客户端断开 / [DONE]），否则响应一返回
        // 许可就释放，并发限制形同虚设。
        let _permit = permit;
        let cancel = CancelToken::new();
        let frame = |payload: Value| {
            Ok(Event::default().data(payload.to_string()))
        };
        let mut sink = |delta: Delta| {
            let mut d = json!({});
            if let Some(thinking) = &delta.thinking {
                d["reasoning_content"] = json!(thinking);
            }
            if let Some(text) = &delta.text {
                d["content"] = json!(text);
            }
            let payload = json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": params.model,
                "choices": [{ "index": 0, "delta": d, "finish_reason": Value::Null }],
            });
            if tx.try_send(frame(payload)).is_err() {
                // 接收端已 drop（客户端断开）或积压超 256 帧（慢客户端）：
                // 取消令牌让适配器立即退出，避免空转烧卡 / 无限堆积内存。
                cancel.cancel();
                return Err(AppError::Cancelled);
            }
            Ok(())
        };
        // 首帧声明 role，兼容严格按 OpenAI 协议解析的客户端。
        let role_frame = json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": params.model,
            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "" }, "finish_reason": Value::Null }],
        });
        if tx.try_send(frame(role_frame)).is_err() {
            return;
        }

        let req = ChatReq {
            // params.model 只是客户端请求里的回显名（可能是 gpt-4o 等伪名），
            // 绝不能透传给后端，否则 Ollama / mlx-lm 会去加载不存在的模型而 404。
            // 与非流式分支保持同一口径：空串让适配器使用启动时已加载的模型。
            model: String::new(),
            messages: &messages,
            temperature: params.temperature,
            top_p: params.top_p,
            max_tokens: params.max_tokens,
            num_ctx: None,
            reasoning_effort: params.reasoning_effort.clone(),
            enable_thinking: params.enable_thinking,
            tools: tools.as_ref(),
            tool_choice: params.tool_choice.clone(),
            extra_body: params.extra_body.clone(),
            ..Default::default()
        };
        let done = match tokio::time::timeout(
            INFER_TIMEOUT,
            adapter.chat_stream(&req, &mut sink, &cancel),
        )
        .await
        {
            Ok(Ok(done)) => done,
            Ok(Err(err)) => {
                if !matches!(err, AppError::Cancelled) {
                    let payload = json!({ "error": { "message": err.message() } });
                    send_terminal_sse(&tx, frame(payload)).await;
                    // 严格客户端（Vercel AI SDK 等）要求流在 [DONE] 前收到结束 chunk，
                    // 否则报 "stream ended before finish signal"，用户看不到任何提示。
                    send_terminal_sse(&tx, frame(json!({
                        "id": id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": params.model,
                        "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                    }))).await;
                    send_terminal_sse(&tx, Ok(Event::default().data("[DONE]"))).await;
                }
                return;
            }
            Err(_) => {
                // 超时后主动取消，让适配器断开 HTTP 读取、释放底层连接。
                cancel.cancel();
                let payload = json!({ "error": { "message": "引擎推理超时（超过 5 分钟未返回结果）" } });
                send_terminal_sse(&tx, frame(payload)).await;
                send_terminal_sse(&tx, frame(json!({
                    "id": id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": params.model,
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                }))).await;
                send_terminal_sse(&tx, Ok(Event::default().data("[DONE]"))).await;
                return;
            }
        };
        // 思考烧穿预算：思考已流式输出，但正文一个字都没来。关闭思考重试一次，
        // 把正文作为 content delta 补发。客户端看到的是「思考过程 + 随后补出的正文」，
        // 而不是一个空回答。重试仍失败则保留原状，交给客户端按空回答处理。
        let done = if needs_thinking_retry(&done) {
            let retry_req = retry_without_thinking(&req);
            match tokio::time::timeout(INFER_TIMEOUT, adapter.chat_once(&retry_req, &cancel))
                .await
            {
                Ok(Ok(once)) if !once.content.trim().is_empty() => {
                    let payload = json!({
                        "id": id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": params.model,
                        "choices": [{ "index": 0, "delta": { "content": once.content }, "finish_reason": Value::Null }],
                    });
                    send_terminal_sse(&tx, frame(payload)).await;
                    once
                }
                _ => done,
            }
        } else {
            done
        };
        let has_calls = done
            .tool_calls
            .as_ref()
            .and_then(|value| value.as_array())
            .is_some_and(|calls| !calls.is_empty());
        if has_calls {
            let calls = done.tool_calls.as_ref().unwrap();
            // 每个 tool_call 必须带 index，客户端才能把 arguments 分片关联到同一调用。
            // Ollama 等后端下发的 tool_calls 无 index，这里按数组下标补齐。
            let mut indexed = Vec::new();
            if let Some(array) = calls.as_array() {
                for (i, call) in array.iter().enumerate() {
                    let mut call = call.clone();
                    if call.get("index").is_none() {
                        call["index"] = json!(i);
                    }
                    indexed.push(call);
                }
            }
            let payload = json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": params.model,
                "choices": [{ "index": 0, "delta": { "tool_calls": indexed }, "finish_reason": Value::Null }],
            });
            send_terminal_sse(&tx, frame(payload)).await;
        }
        if params.include_usage {
            let payload = json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": params.model,
                "choices": [],
                "usage": usage_json(&done),
            });
            send_terminal_sse(&tx, frame(payload)).await;
        }
        // OpenAI 流式协议要求先发带 finish_reason 的结束 chunk，再发 [DONE]。
        // Vercel AI SDK（MiMo Code、OpenCode 等基于 @ai-sdk 的客户端）依赖
        // finish_reason 判断流是否正常结束；缺失会报 "stream ended before finish signal"。
        let finish_reason = if has_calls { "tool_calls" } else { "stop" };
        let payload = json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": params.model,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": finish_reason }],
        });
        send_terminal_sse(&tx, frame(payload)).await;
        send_terminal_sse(&tx, Ok(Event::default().data("[DONE]"))).await;
    });

    let stream = futures_util::stream::unfold(
        SseStreamState::new(rx, producer),
        |mut state| async move {
            state.rx.recv().await.map(|item| (item, state))
        },
    );
    Sse::new(stream).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_retry_only_when_body_empty_with_thinking_and_no_tools() {
        let done = |content: &str, thinking: Option<&str>, calls: Option<Value>| ChatDone {
            content: content.into(),
            thinking: thinking.map(str::to_string),
            tool_calls: calls,
            prompt_tokens: None,
            completion_tokens: None,
            cached_tokens: None,
        };

        // 复现实测问题：思考烧穿预算，正文为空、思考非空 → 需要重试。
        assert!(needs_thinking_retry(&done("", Some("想了很久..."), None)));
        assert!(needs_thinking_retry(&done("   ", Some("理由"), None)));

        // 正文已正常返回 → 不重试。
        assert!(!needs_thinking_retry(&done("RPC 是远程过程调用", Some("理由"), None)));
        // 无思考的空正文（普通模型没话说）→ 不重试，避免无意义二次请求。
        assert!(!needs_thinking_retry(&done("", None, None)));
        assert!(!needs_thinking_retry(&done("", Some("   "), None)));
        // 带工具调用的空正文是正常形态 → 不重试，否则吞掉 tool_calls 打断 Agent。
        assert!(!needs_thinking_retry(&done(
            "",
            Some("要用工具"),
            Some(json!([{ "id": "c1", "function": { "name": "get_time" } }]))
        )));
        // 空 tool_calls 数组等同无工具。
        assert!(needs_thinking_retry(&done("", Some("想了很久"), Some(json!([])))));
    }

    #[test]
    fn retry_request_disables_thinking_and_raises_token_budget() {
        let messages: Vec<ChatMessage> = Vec::new();
        let req = ChatReq {
            model: String::new(),
            messages: &messages,
            temperature: Some(0.3),
            top_p: Some(0.9),
            max_tokens: Some(512),
            reasoning_effort: Some("high".into()),
            enable_thinking: Some(true),
            seed: Some(42),
            ..Default::default()
        };
        let retry = retry_without_thinking(&req);
        assert_eq!(retry.enable_thinking, Some(false));
        assert_eq!(retry.reasoning_effort.as_deref(), Some("off"));
        assert!(retry.max_tokens.unwrap() >= MLX_DEFAULT_MAX_TOKENS);
        // 采样参数必须保留，不能因重试被抹掉。
        assert_eq!(retry.temperature, Some(0.3));
        assert_eq!(retry.top_p, Some(0.9));
        assert_eq!(retry.seed, Some(42));
    }

    #[test]
    fn completion_finish_reason_follows_tool_calls() {
        use crate::engine::adapter::ChatDone;

        let make = |tool_calls: Option<Value>| ChatDone {
            content: "hi".into(),
            thinking: None,
            tool_calls,
            prompt_tokens: None,
            completion_tokens: None,
            cached_tokens: None,
        };
        let value = completion_json("local-model", &make(None));
        assert_eq!(value["choices"][0]["finish_reason"], "stop");

        let with_calls = make(Some(json!([{ "id": "c1", "function": { "name": "get_time" } }])));
        let value = completion_json("local-model", &with_calls);
        assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");

        // 空数组不算工具调用，避免客户端进入无意义的 tool 轮次。
        let empty_calls = make(Some(json!([])));
        assert_eq!(
            completion_json("local-model", &empty_calls)["choices"][0]["finish_reason"],
            "stop"
        );
    }

    #[test]
    fn parse_enable_thinking_accepts_explicit_clients() {
        assert_eq!(
            parse_enable_thinking(&json!({ "chat_template_kwargs": { "enable_thinking": false } })),
            Some(false)
        );
        assert_eq!(parse_enable_thinking(&json!({ "enable_thinking": true })), Some(true));
        assert_eq!(
            parse_enable_thinking(&json!({ "thinking": { "type": "enabled" } })),
            Some(true)
        );
        assert_eq!(parse_enable_thinking(&json!({})), None);
    }

    #[test]
    fn sampling_params_reject_nan_inf_and_out_of_range() {
        // NaN/Inf 无法从 JSON 构造（serde_json 会转 null），is_finite() 作防御性拦截；
        // 这里覆盖可构造的越界值与非数字类型。
        for value in [3.0f64, -0.1] {
            let bad = json!({ "temperature": value });
            assert!(
                parse_sampling_float(&bad, "temperature", TEMPERATURE_RANGE).is_err(),
                "越界 temperature 应被拒绝: {value}"
            );
        }
        // top_p=0 是合法值（贪心解码，闭区间），只拒绝真正的越界值。
        for value in [-0.1f64, 1.5] {
            let bad = json!({ "top_p": value });
            assert!(
                parse_sampling_float(&bad, "top_p", TOP_P_RANGE).is_err(),
                "越界 top_p 应被拒绝: {value}"
            );
        }
        assert_eq!(
            parse_sampling_float(&json!({ "top_p": 0.0 }), "top_p", TOP_P_RANGE).unwrap(),
            Some(0.0),
            "top_p=0 是合法的闭区间边界"
        );
        assert!(parse_sampling_float(&json!({ "temperature": "high" }), "temperature", TEMPERATURE_RANGE).is_err());
        // 显式 null 视为未提供。
        assert!(parse_sampling_float(&json!({ "temperature": null }), "temperature", TEMPERATURE_RANGE)
            .unwrap()
            .is_none());
        // 合法值通过。
        assert_eq!(
            parse_sampling_float(&json!({ "temperature": 0.7 }), "temperature", TEMPERATURE_RANGE)
                .unwrap(),
            Some(0.7)
        );
    }

    #[test]
    fn max_tokens_rejects_truncation_and_overflow() {
        // 2^32 若用 `as u32` 会静默截断成 0，导致生成立刻结束；必须拒绝。
        let err = parse_max_tokens(&json!({ "max_tokens": 4294967296u64 }), "max_tokens").unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(parse_max_tokens(&json!({ "max_tokens": 0 }), "max_tokens").is_err());
        assert!(parse_max_tokens(&json!({ "max_tokens": -1 }), "max_tokens").is_err());
        assert_eq!(
            parse_max_tokens(&json!({ "max_tokens": 4096 }), "max_tokens").unwrap(),
            Some(4096)
        );
    }

    #[test]
    fn config_error_maps_to_bad_request() {
        // 客户端参数错误若是 500，OpenAI/Claude Code 会无限重试。
        let err = ApiError::from(AppError::Config("bad param".into()));
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        // 引擎内部错误仍归 500。
        let err = ApiError::from(AppError::Engine("boom".into()));
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn parse_content_extracts_text_and_base64_images() {
        let parsed = parse_content(&json!("你好"));
        assert_eq!(parsed.text, "你好");
        assert!(parsed.images.is_empty());

        let parsed = parse_content(&json!([
            { "type": "text", "text": "看这张图：" },
            { "type": "image_url", "image_url": { "url": "data:image/png;base64,QUJD" } },
            { "type": "image_url", "image_url": { "url": "https://example.com/a.png" } },
        ]));
        assert_eq!(parsed.text, "看这张图：");
        assert_eq!(parsed.images, vec![ImageData::png("QUJD")], "仅 data URL 提取 base64 与 MIME");
        let parsed = parse_content(&json!([
            { "type": "image_url", "image_url": { "url": "data:image/webp;base64,REVG" } },
        ]));
        assert_eq!(parsed.images, vec![ImageData::new("image/webp", "REVG")], "JPEG/WebP 的 MIME 需保留");
    }

    #[test]
    fn convert_messages_maps_roles_and_tool_fields() {
        let messages = vec![
            json!({ "role": "system", "content": "指令" }),
            json!({ "role": "user", "content": "问题" }),
            json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{ "id": "t1", "type": "function", "function": { "name": "f", "arguments": "{}" } }],
            }),
            json!({ "role": "tool", "tool_call_id": "t1", "content": "结果" }),
        ];
        let converted = convert_messages(&messages).unwrap();
        assert_eq!(converted[0].role, "system");
        assert_eq!(converted[1].content, "问题");
        assert!(converted[2].tool_calls.is_some());
        assert_eq!(converted[2].content, "");
        assert_eq!(converted[3].tool_call_id.as_deref(), Some("t1"));
    }

    #[test]
    fn convert_messages_requires_role() {
        let err = convert_messages(&[json!({ "content": "没有 role" })]).unwrap_err();
        assert!(err.message().contains("role"));
    }

    #[test]
    fn completion_json_includes_tool_calls_and_usage() {
        let done = crate::engine::adapter::ChatDone {
            content: String::new(),
            tool_calls: Some(json!([{ "id": "t1", "type": "function", "function": { "name": "f" } }])),
            prompt_tokens: Some(10),
            completion_tokens: Some(5),
            ..Default::default()
        };
        let value = completion_json("m", &done);
        let message = &value["choices"][0]["message"];
        assert!(message["tool_calls"].is_array());
        assert!(message["content"].is_null(), "纯工具调用时 content 为 null");
        assert_eq!(value["usage"]["total_tokens"], 15);
        assert_eq!(value["object"], "chat.completion");
    }

    #[test]
    fn usage_json_null_when_no_counts() {
        let done = crate::engine::adapter::ChatDone::default();
        assert!(usage_json(&done).is_null());
    }

    #[test]
    fn collect_extra_sampling_extracts_all_new_fields() {
        // 外部 API 客户端（OpenAI/Claude Code）传来的新参数必须被提取进 extra_body，
        // 否则这些客户端用不了新参数，只有桌面 UI 能用。
        let body = json!({
            "model": "m",
            "messages": [],
            "top_k": 40,
            "presence_penalty": 0.2,
            "frequency_penalty": 0.3,
            "repeat_penalty": 1.05,
            "seed": 42,
            "stop": ["END"],
            "temperature": 0.7
        });
        let extra = collect_extra_sampling(&body).expect("应提取出新参数");
        assert_eq!(extra["top_k"], json!(40));
        assert_eq!(extra["presence_penalty"], json!(0.2));
        assert_eq!(extra["frequency_penalty"], json!(0.3));
        assert_eq!(extra["repeat_penalty"], json!(1.05));
        assert_eq!(extra["seed"], json!(42));
        assert_eq!(extra["stop"], json!(["END"]));
        // temperature 走结构化字段，不应混进 extra_body。
        assert!(extra.get("temperature").is_none());
        assert!(extra.get("messages").is_none());
    }

    #[test]
    fn collect_extra_sampling_skips_nulls_and_returns_none_when_empty() {
        let body = json!({"top_k": null, "seed": null, "temperature": 0.5});
        assert!(collect_extra_sampling(&body).is_none());
        let body = json!({});
        assert!(collect_extra_sampling(&body).is_none());
    }

    /// 退出钩子在普通线程（无 tokio runtime）里调用 stop_sync，
    /// 即使服务从未启动也必须安全空转、不 panic。
    #[test]
    fn stop_sync_without_runtime_is_noop_when_not_running() {
        let server = ApiServer::new();
        assert_eq!(server.running_port(), None);
        server.stop_sync();
        assert_eq!(server.running_port(), None);
    }
}
