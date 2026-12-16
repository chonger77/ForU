//! 引擎适配器契约（M1.3）。主进程只经 HTTP 访问子进程，禁止链接推理 crate。

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{watch, Semaphore};

use crate::error::AppResult;
use crate::types::ModelRecord;

/// 全局推理槽位：本地引擎一次只能服务一个推理请求（llama.cpp `--parallel 1`、
/// MLX 同理）。放这里是因为子智能体 / 自动诊断等路径拿不到 EngineManager，
/// 但都必须和主对话共用同一个槽位，否则并发推理会互相抢占、首字延迟飙升。
/// 用 OnceLock 建一个容量为 1 的信号量，进程内所有推理点共享。
static INFERENCE_SLOTS: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();

fn inference_semaphore() -> Arc<Semaphore> {
    INFERENCE_SLOTS
        .get_or_init(|| Arc::new(Semaphore::new(1)))
        .clone()
}

/// 占用唯一的推理槽位，直到返回的 permit 被 drop。
/// 只包住 `chat_stream` / `chat_once` 调用本身；文件 IO、shell、网络等待期间必须释放，
/// 否则一个慢工具会把整个应用的所有会话堵死。
pub async fn acquire_inference_slot() -> tokio::sync::OwnedSemaphorePermit {
    inference_semaphore()
        .acquire_owned()
        .await
        .expect("推理槽位信号量为 1 且永不关闭")
}

/// 非阻塞尝试占用推理槽位：标题生成等可选后台任务拿不到就跳过。
pub fn try_acquire_inference_slot() -> Option<tokio::sync::OwnedSemaphorePermit> {
    inference_semaphore().try_acquire_owned().ok()
}

/// 推理槽位当前是否被占用（空闲卸载守护据此跳过正在生成的引擎）。
pub fn inference_busy() -> bool {
    inference_semaphore().available_permits() == 0
}

/// 一张输入图片：保留原始 MIME，避免下游适配器把 JPEG/WebP 误标成 PNG。
/// `data` 是裸 base64（不含 `data:` 前缀），各适配器按需重建协议字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageData {
    pub mime: String,
    pub data: String,
}

impl ImageData {
    pub fn new(mime: impl Into<String>, data: impl Into<String>) -> Self {
        Self { mime: mime.into(), data: data.into() }
    }

    /// 兼容尚无 MIME 信息的调用方（历史 data URL 与旧测试）。
    pub fn png(data: impl Into<String>) -> Self {
        Self::new("image/png", data)
    }

    /// 生成 OpenAI / Responses 协议使用的 data URL。
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.data)
    }

    /// 从 `data:<mime>;base64,<payload>` 解析出 MIME 与裸 base64。
    /// 非 data URL（如 http 图片）返回 None；缺 MIME 时回退到 image/png。
    pub fn from_data_url(url: &str) -> Option<Self> {
        let idx = url.find(";base64,")?;
        let meta = &url[..idx];
        let data = &url[idx + ";base64,".len()..];
        if data.is_empty() {
            return None;
        }
        let mime = meta.rsplit_once(':').map(|(_, mime)| mime).unwrap_or("image/png");
        Some(Self::new(mime, data))
    }
}

impl From<String> for ImageData {
    fn from(data: String) -> Self {
        Self::png(data)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<ImageData>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn text(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_string(),
            content: content.into(),
            images: None,
            tool_calls: None,
            tool_call_id: None,
        }
    }
}

/// 聊天请求。所有采样/思考/工具字段均为 Option，表达参数三态：
/// - `None` = 未设置，不写入请求体，沿用后端与模型自身默认（原生默认模式）。
/// - `Some(v)` = 用户明确设置，写入请求体覆盖模型默认（自定义模式）。
///
/// 这样 UI 默认值不再等于实际请求默认值，避免把 0.7/4096/medium 等
/// 静默强加给模型（终端 `ollama run` 不发这些字段，质量差异的根因）。
#[derive(Debug, Clone, Default)]
pub struct ChatReq<'a> {
    pub model: String,
    pub messages: &'a [ChatMessage],
    /// temperature（Ollama options.temperature）。
    pub temperature: Option<f32>,
    /// top_p（Ollama options.top_p）。
    pub top_p: Option<f32>,
    /// 最大生成长度（Ollama options.num_predict），不是上下文窗口。
    pub max_tokens: Option<u32>,
    /// 上下文窗口长度（Ollama options.num_ctx），与 num_predict 严格区分。
    pub num_ctx: Option<u32>,
    /// 思考等级：off / low / medium / high；None = 不发送 think，沿用模型默认。
    pub reasoning_effort: Option<String>,
    /// 思考总开关（跨模型、跨行为模式）：
    /// Some(false) = 强制关闭思考；Some(true) = 强制开启；None = 不干预。
    /// 优先级高于 reasoning_effort，用于实现「对所有思考模型生效」的全局开关。
    pub enable_thinking: Option<bool>,
    pub tools: Option<&'a Value>,
    /// OpenAI 工具选择策略（auto / none / required / 指定函数）。
    /// None = 不干预，由后端使用默认策略。
    pub tool_choice: Option<Value>,

    // ---- 可拓展采样参数：全部 Option 三态，None = 不写入 body，沿用模型默认 ----
    /// top_k（Ollama options.top_k / OpenAI 兼容 top_k）。
    pub top_k: Option<u32>,
    /// min_p（相对最高概率的采样阈值；0.0 = 显式关闭）。
    pub min_p: Option<f32>,
    /// presence_penalty（OpenAI 标准；Ollama options.presence_penalty）。
    pub presence_penalty: Option<f32>,
    /// frequency_penalty（OpenAI 标准；Ollama options.frequency_penalty）。
    pub frequency_penalty: Option<f32>,
    /// repeat_penalty（Ollama 原生；OpenAI 兼容后端若支持则透传）。
    pub repeat_penalty: Option<f32>,
    /// 随机种子：相同 seed + 相同参数应得到可复现输出。
    pub seed: Option<i64>,
    /// 停止序列：命中任一字符串即结束生成。
    pub stop: Option<Vec<String>>,
    /// 逃生舱：用户为「本次请求」填入的任意额外请求体字段（OpenAI 兼容 JSON）。
    /// 由适配器过滤掉 model/messages/stream/tools 等结构字段后合并，
    /// 使新增参数无需改动前后端多层结构即可透传（可拓展性）。
    pub extra_body: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct Delta {
    pub text: Option<String>,
    pub thinking: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ChatDone {
    pub content: String,
    pub thinking: Option<String>,
    pub tool_calls: Option<Value>,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    /// 命中提示缓存的 token 数（OpenAI 兼容的 cached_tokens / llama-server 的 cache_n）。
    /// 运行时不上报时为 None——界面据此显示「未提供」，不会伪造命中率。
    pub cached_tokens: Option<i64>,
}

/// 统计文本里的 Unicode 替换字符（U+FFFD）。
pub fn replacement_char_count(text: &str) -> usize {
    text.chars().filter(|c| *c == '\u{FFFD}').count()
}

/// 判断一段流式输出是否已被服务端逐 token 解码破坏。
///
/// 正常的中文回答不应出现 U+FFFD；只有出现多个替换字符且占比明显时才触发
/// 非流式重试，避免把用户主动要求输出的 U+FFFD 当成故障。
pub fn stream_is_corrupted(text: &str) -> bool {
    let total = text.chars().count();
    let bad = replacement_char_count(text);
    bad >= 2 && bad as f64 / total.max(1) as f64 >= 0.05
}

/// 增量式乱码检测器。
///
/// 旧实现每收到一个 SSE 块就对**已累积的全文**重扫两遍（字符总数 + U+FFFD 计数），
/// 长度为 N 的回答会累计 O(N²) 次字符遍历——长回答下这是流式主路径上最贵的一步，
/// 而判定本身只需要两个计数器。改为边流边累加后，全文只被扫描一遍，
/// 判定口径与 `stream_is_corrupted` 完全一致。
#[derive(Debug, Default, Clone)]
pub struct CorruptionTracker {
    /// 已累积的字符总数。
    total: usize,
    /// 已累积的 U+FFFD 数量。
    bad: usize,
}

impl CorruptionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// 累加新到达的文本片段。
    pub fn push(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        // 单次遍历同时统计字符总数与坏字符数。
        let mut total = 0usize;
        let mut bad = 0usize;
        for c in text.chars() {
            total += 1;
            if c == '\u{FFFD}' {
                bad += 1;
            }
        }
        self.total += total;
        self.bad += bad;
    }

    /// 与 `stream_is_corrupted` 同口径的判定。
    pub fn is_corrupted(&self) -> bool {
        self.bad >= 2 && self.bad as f64 / self.total.max(1) as f64 >= 0.05
    }
}

/// 模型能力声明。每个布尔表示"当前会话可否使用该能力"：
/// - tools：能否接受 tools 字段并返回 tool_calls。
/// - vision：能否处理 image_url 输入（本地由 config/mmproj 判定，外部由探测判定）。
/// - abort：能否中断进行中的生成。
/// - streaming：能否以 SSE 流式输出（不能时自动降级为非流式）。
/// - reasoning：是否识别思考/推理参数（thinking / reasoning_effort）。
/// - audio：是否支持音频输入（预留；本应用尚无音频输入链路，恒 false）。
/// - toolsExec：是否具备内置工具执行链（get_time/calculate/web_search）；
///   与 tools 区分——外部 API 可透传 tool_calls 但不执行内置工具。
/// - modelTools：**模型本身**是否支持工具调用（探测结论），与 tools（当前是否启用）分开：
///   用户可以在界面上关掉工具调用，此时 tools=false 但 modelTools 仍为 true，
///   UI 才能既显示「模型支持工具」又显示「本轮已关闭」。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub tools: bool,
    pub vision: bool,
    pub abort: bool,
    #[serde(default)]
    pub streaming: bool,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub tools_exec: bool,
    /// 探测得到的「模型支持工具调用」结论；不受用户开关影响。
    #[serde(default)]
    pub model_tools: bool,
}

impl Capabilities {
    /// 旧版本能力缓存没有 modelTools 字段（serde 默认 false）。
    /// tools=true 本身就证明模型支持工具调用，据此回填，避免旧缓存让 UI 误报「不支持工具」。
    pub fn normalize(mut self) -> Self {
        if self.tools && !self.model_tools {
            self.model_tools = true;
        }
        self
    }
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            tools: false,
            vision: false,
            abort: false,
            // streaming 的兜底为 true：所有内置适配器都走 SSE，探测失败不应
            // 让 UI 误报"不支持流式"。真正不可用时由运行时降级逻辑处理。
            streaming: true,
            reasoning: false,
            audio: false,
            // GUI 内置工具执行链对所有模型都可用（execute_tools 在 chat.rs 本地执行），
            // 但只有 tools=true 才会触发调用，故默认随 tools 语义，这里置 true 表示"具备执行器"。
            tools_exec: true,
            // 默认没有探测结论；探测成功后由 probe 写入。
            model_tools: false,
        }
    }
}

/// `sink` 返回 Err 表示前端已取消（Channel 断开），适配器应立即中断。
pub type DeltaSink<'a> = &'a mut (dyn FnMut(Delta) -> AppResult<()> + Send);

/// 请求级取消令牌。
///
/// `AtomicBool` 供热路径同步检查；`watch` 通道供 `tokio::select!` 与阻塞中的
/// `bytes_stream().next()` / `send()` 竞速。只靠 AtomicBool 时，若模型迟迟不返回
/// 首个 token，等待中的 await 无法被唤醒，点「停止」要等下一个 delta 才生效。
#[derive(Debug, Clone)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    tx: Arc<watch::Sender<bool>>,
}

impl CancelToken {
    pub fn new() -> Self {
        let (tx, _) = watch::channel(false);
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            tx: Arc::new(tx),
        }
    }

    /// 幂等取消；只在 false→true 时通知，避免重复唤醒。
    pub fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::SeqCst) {
            let _ = self.tx.send(true);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 订阅取消信号。订阅发生在请求开始时，因此不会漏掉之前的 cancel。
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

/// 让任意异步操作响应取消信号。用于非流式响应体读取、工具网络 IO 等
/// 原本没有取消钩子的阻塞点：取消时立刻返回 `Cancelled`，不等待超时。
pub async fn cancellable<F: Future>(cancel: &CancelToken, future: F) -> AppResult<F::Output> {
    if cancel.is_cancelled() {
        return Err(crate::error::AppError::Cancelled);
    }
    let mut rx = cancel.subscribe();
    // watch::subscribe 以「当前版本已读」初始化 receiver。若 cancel() 恰好落在
    // 上面的 is_cancelled() 与这次 subscribe() 之间（cancel 幂等，只 send 一次），
    // 新 receiver 看到的已是「已读」的 true，changed() 永远不会触发，取消丢失。
    // 订阅后立刻 borrow_and_update 再查一次当前值，堵住这个竞态窗口。
    if *rx.borrow_and_update() {
        return Err(crate::error::AppError::Cancelled);
    }
    tokio::select! {
        _ = rx.changed() => Err(crate::error::AppError::Cancelled),
        out = future => Ok(out),
    }
}

/// 读取 HTTP 响应体为文本，同时响应取消。调用方负责 JSON 解析。
pub async fn read_body_text(resp: reqwest::Response, cancel: &CancelToken) -> AppResult<String> {
    let bytes = cancellable(cancel, resp.bytes()).await??;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[async_trait]
pub trait EngineAdapter: Send + Sync {
    #[allow(dead_code)]
    fn label(&self) -> &str;
    fn backend(&self) -> &'static str;
    async fn list_models(&self) -> AppResult<Vec<ModelRecord>>;
    /// `cancel` 必须接入 HTTP 发送与流读取，保证首 token 空闲期也能立即停止。
    ///
    /// 请求按引用传入：一次请求体可能包含整段会话历史与 base64 图片，
    /// 按值消费会迫使调用方在每轮、每次重试都克隆一份完整历史。
    async fn chat_stream(
        &self,
        req: &ChatReq<'_>,
        sink: DeltaSink<'_>,
        cancel: &CancelToken,
    ) -> AppResult<ChatDone>;
    /// 一次性生成：关闭流式，让服务端持有全部 token 后再统一 detokenize。
    ///
    /// GPT-2 这类 byte-level BPE 模型的单个 token 可能只是半个 UTF-8 字符，
    /// 服务端逐 token 输出时会自行产生 U+FFFD；非流式响应能从完整字节序列
    /// 正确还原中文。仅用于流式结果检测到高密度替换字符后的自动修复。
    async fn chat_once(&self, req: &ChatReq<'_>, cancel: &CancelToken) -> AppResult<ChatDone>;
    #[allow(dead_code)]
    async fn abort(&self) -> AppResult<()>;
    #[allow(dead_code)]
    fn capabilities(&self) -> Capabilities;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_stream_corruption_without_flagging_normal_chinese() {
        assert!(stream_is_corrupted("——\u{FFFD}—\u{FFFD}—\u{FFFD}"));
        assert!(!stream_is_corrupted("你好，世界"));
        assert!(!stream_is_corrupted("这里有一个替换符 \u{FFFD} 而已"));
        assert_eq!(replacement_char_count("a\u{FFFD}b\u{FFFD}"), 2);
    }

    #[tokio::test]
    async fn inference_slot_is_exclusive_and_reusable_after_drop() {
        let first = acquire_inference_slot().await;
        assert!(inference_busy());
        assert!(try_acquire_inference_slot().is_none(), "槽位被占时不得并发推理");

        // 第二个获取者必须等待，直到第一个 drop。
        let waiter = tokio::spawn(async {
            let _permit = acquire_inference_slot().await;
            tokio::task::yield_now().await;
        });
        tokio::task::yield_now().await;
        // 第一个仍持有，waiter 无法完成。
        assert!(!waiter.is_finished());

        drop(first);
        // 释放后 waiter 应立即拿到并完成（它可能瞬间持有，故不断言 busy 状态）。
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .expect("槽位释放后等待者应获得许可")
            .expect("任务不应 panic");
    }

    #[tokio::test]
    async fn cancel_token_notifies_waiting_subscribers() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());

        // 流读取在等待首 token 前订阅；cancel 必须让这个等待立即醒来。
        let mut rx = token.subscribe();
        assert!(!*rx.borrow());
        token.cancel();
        assert!(token.is_cancelled());
        assert!(rx.changed().await.is_ok());
        assert!(*rx.borrow_and_update());

        // 幂等：重复 cancel 不改变状态；后订阅者也能立即看到已取消。
        token.cancel();
        let late_rx = token.subscribe();
        assert!(*late_rx.borrow());
    }

    #[test]
    fn cancel_tokens_are_independent() {
        let first = CancelToken::new();
        let second = CancelToken::new();
        first.cancel();
        assert!(first.is_cancelled());
        assert!(!second.is_cancelled());
    }

    /// 增量检测器必须与「全量重扫」判定完全一致。
    #[test]
    fn corruption_tracker_matches_full_scan() {
        let samples = [
            "",
            "你好，世界",
            "——\u{FFFD}—\u{FFFD}—\u{FFFD}",
            "这里有一个替换符 \u{FFFD} 而已",
            "\u{FFFD}\u{FFFD}",
            "\u{FFFD}\u{FFFD}正常内容占绝大多数的正文内容占绝大多数的正文内容占绝大多数",
            "纯\u{FFFD}纯\u{FFFD}纯\u{FFFD}纯",
        ];
        for sample in samples {
            // 整段一次性喂入
            let mut whole = CorruptionTracker::new();
            whole.push(sample);
            assert_eq!(
                whole.is_corrupted(),
                stream_is_corrupted(sample),
                "整段喂入判定不一致: {sample:?}"
            );

            // 分片喂入（模拟流式逐块到达），判定必须在每个中间态都与
            // 「当前已累积文本的全量扫描」一致。
            let mut tracker = CorruptionTracker::new();
            let mut acc = String::new();
            for ch in sample.chars() {
                let piece = ch.to_string();
                tracker.push(&piece);
                acc.push(ch);
                assert_eq!(
                    tracker.is_corrupted(),
                    stream_is_corrupted(&acc),
                    "分片喂入判定不一致: {sample:?} @ {acc:?}"
                );
            }
        }
    }
}
