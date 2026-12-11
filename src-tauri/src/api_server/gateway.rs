//! 协议兼容网关：把三种主流 Agent 协议的请求转换成内部 `ChatReq`，
//! 再把引擎输出转换回对应协议。全部复用同一套 `EngineManager`，不重复推理逻辑。
//!
//! - `POST /v1/messages`            Anthropic Messages API（Claude Code）
//! - `POST /v1/responses`           OpenAI Responses API（Codex 新版 / Muse Code）
//! - `POST /v1beta/models/{m}:generateContent`  Gemini generateContent（Gemini CLI）
//! - `GET  /muse-code/models`       Muse Code 模型发现
//!
//! 设计取舍：非流式返回完整 JSON；流式用 SSE 逐帧转换。工具调用（tool_use /
//! function_call）在流末尾整体下发——上游引擎本就不保证逐片下发，客户端按完整
//! JSON 解析即可，这与 `/v1/chat/completions` 的处理口径一致。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::sse::{Event, Sse};
use axum::response::IntoResponse;
use axum::extract::Path;
use axum::Json;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::engine::adapter::{CancelToken, ChatDone, ChatMessage, ChatReq, Delta, EngineAdapter, ImageData};
use crate::error::AppError;
use super::{
    check_auth, collect_extra_sampling, effective_model, ensure_adapter, parse_enable_thinking,
    parse_max_tokens, parse_sampling_float, send_terminal_sse, ApiCtx, ApiError, SseEvent,
    SseStreamState, SSE_CHANNEL_CAPACITY, TEMPERATURE_RANGE, TOP_P_RANGE,
};

// ---------------------------------------------------------------------------
// 公共：内部引擎调用
// ---------------------------------------------------------------------------

/// 把外部协议的消息统一装进 ChatMessage。
fn msg(role: impl Into<String>, content: impl Into<String>) -> ChatMessage {
    msg_images(role, content, Vec::new())
}

/// 带图片的消息：保留各协议原始 MIME，适配器会按各自协议下发。
fn msg_images(
    role: impl Into<String>,
    content: impl Into<String>,
    images: Vec<ImageData>,
) -> ChatMessage {
    ChatMessage {
        role: role.into(),
        content: content.into(),
        images: (!images.is_empty()).then_some(images),
        tool_calls: None,
        tool_call_id: None,
    }
}

/// 工具调用参数规范化：引擎返回的 `arguments` 常是 JSON 字符串
/// （如 `"{\"cmd\":\"ls\"}"`），各 agent 协议期望对象。统一解析成对象。
fn parse_arguments(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(s)) => {
            serde_json::from_str(s).unwrap_or_else(|_| json!({}))
        }
        Some(v @ Value::Object(_)) => v.clone(),
        _ => json!({}),
    }
}

/// 文本分段（各协议的 content 都可能是字符串或 [{type:"text",text:...}]）。
fn extract_text(value: Option<&Value>) -> String {
    match value {
        // Gemini 的 systemInstruction / content 是 {"parts":[{text:...}]} 对象，
        // 不递归 parts 就会把系统提示静默丢掉。
        Some(Value::Object(obj)) => obj
            .get("parts")
            .map(|parts| extract_text(Some(parts)))
            .unwrap_or_default(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| {
                if p.get("type").and_then(|v| v.as_str()) == Some("text") {
                    p.get("text").and_then(|v| v.as_str()).map(str::to_string)
                } else if p.get("text").is_some() {
                    // Gemini parts:[{text:...}] 没有 type 字段。
                    p.get("text").and_then(|v| v.as_str()).map(str::to_string)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// 把 arguments JSON 按字符边界切成小片，逐片下发 input_json_delta。
/// 客户端会把所有 partial_json 拼接后再解析；整体一片也能工作，但分片更贴近
/// Anthropic 原生流式语义，且大参数不会挤在单帧里。
fn json_delta_chunks(json: &str, chunk_chars: usize) -> Vec<String> {
    let chars: Vec<char> = json.chars().collect();
    if chars.len() <= chunk_chars {
        return vec![json.to_string()];
    }
    chars
        .chunks(chunk_chars)
        .map(|c| c.iter().collect::<String>())
        .collect()
}

/// 从 data URL / 裸 base64 中提取图片数据；非图片 URL 返回 None（本地模型无法下载）。
fn image_from_url(url: &str) -> Option<ImageData> {
    ImageData::from_data_url(url)
}

/// 提取多模态图片的 base64，覆盖三种协议的常见结构：
/// - Anthropic：`{type:"image", source:{type:"base64", media_type, data}}`
/// - Responses：`{type:"input_image", image_url:"data:...;base64,..."}` 或 `{type:"input_image", image:"..."}`
/// - Gemini：`{inline_data:{mime_type, data}}` / `{inlineData:{mimeType, data}}`
///
/// 收集各协议的图片（含 MIME），与 GUI 侧 / OpenAI 适配器的 images 口径一致。
fn extract_images(value: Option<&Value>) -> Vec<ImageData> {
    let Some(value) = value else { return Vec::new() };
    let mut out = Vec::new();
    let mut visit = |v: &Value| {
        // Anthropic image block：media_type 即 MIME。
        if v.get("type").and_then(|t| t.as_str()) == Some("image") {
            if let Some(source) = v.get("source") {
                if source.get("type").and_then(|t| t.as_str()) == Some("base64") {
                    if let Some(data) = source.get("data").and_then(|d| d.as_str()) {
                        if !data.is_empty() {
                            let mime = source.get("media_type").and_then(|m| m.as_str())
                                .unwrap_or("image/png");
                            out.push(ImageData::new(mime, data));
                        }
                    }
                }
            }
        }
        // Responses input_image：data URL 自带 MIME。
        if v.get("type").and_then(|t| t.as_str()) == Some("input_image") {
            if let Some(image) = v.get("image_url").and_then(|u| u.as_str()).and_then(image_from_url) {
                out.push(image);
            } else if let Some(data) = v.get("image").and_then(|d| d.as_str()) {
                if !data.is_empty() { out.push(ImageData::png(data)); }
            }
        }
        // Gemini inline_data / inlineData：mimeType / mime_type 即 MIME。
        for key in ["inline_data", "inlineData"] {
            if let Some(inline) = v.get(key) {
                if let Some(data) = inline.get("data").and_then(|d| d.as_str()) {
                    if !data.is_empty() {
                        let mime = inline.get("mimeType").or_else(|| inline.get("mime_type"))
                            .and_then(|m| m.as_str()).unwrap_or("image/png");
                        out.push(ImageData::new(mime, data));
                    }
                }
            }
        }
        // Anthropic 也允许 source 直接是 data URL（media_type 缺失时由 URL 推断）。
        if let Some(source) = v.get("source") {
            if let Some(image) = source.get("data").and_then(|d| d.as_str()).and_then(image_from_url) {
                out.push(image);
            }
        }
    };
    match value {
        Value::Array(items) => for item in items { visit(item); },
        Value::Object(_) => visit(value),
        _ => {}
    }
    out
}

/// 把 OpenAI 风格的 tools 数组规整化；各协议字段名不同，这里统一到
/// `[{type:"function", function:{name, description, parameters}}]`。
fn normalize_tools(value: Option<&Value>, style: ToolStyle) -> Option<Value> {
    let array = value?.as_array()?;
    let mut out = Vec::new();
    for tool in array {
        let (name, description, parameters) = match style {
            ToolStyle::Anthropic => (
                tool.get("name").and_then(|v| v.as_str()),
                tool.get("description").and_then(|v| v.as_str()),
                tool.get("input_schema").cloned(),
            ),
            ToolStyle::Gemini => {
                let decl = tool.get("function_declarations").or_else(|| tool.get("functionDeclarations"));
                let Some(decls) = decl.and_then(|v| v.as_array()) else { continue };
                for d in decls {
                    out.push(json!({
                        "type": "function",
                        "function": {
                            "name": d.get("name").cloned().unwrap_or(json!("")),
                            "description": d.get("description").cloned().unwrap_or(json!("")),
                            "parameters": d.get("parameters").cloned().unwrap_or(json!({})),
                        }
                    }));
                }
                continue;
            }
            ToolStyle::OpenAi => {
                // Responses API: {type:"function", name, parameters, description}
                if let Some(func) = tool.get("function") {
                    (
                        func.get("name").and_then(|v| v.as_str()),
                        func.get("description").and_then(|v| v.as_str()),
                        func.get("parameters").cloned(),
                    )
                } else {
                    (
                        tool.get("name").and_then(|v| v.as_str()),
                        tool.get("description").and_then(|v| v.as_str()),
                        tool.get("parameters").cloned(),
                    )
                }
            }
        };
        out.push(json!({
            "type": "function",
            "function": {
                "name": name.unwrap_or(""),
                "description": description.unwrap_or(""),
                "parameters": parameters.unwrap_or_else(|| json!({})),
            }
        }));
    }
    if out.is_empty() { None } else { Some(Value::Array(out)) }
}

/// Anthropic 流式首帧必须带 usage.input_tokens；推理结束前拿不到后端精确值，
/// 这里按请求文本做字符数/4 的近似，避免 Claude Code 把 0 当成上下文预算。
fn estimate_messages_tokens(messages: &[ChatMessage]) -> i64 {
    let chars: usize = messages.iter().map(|m| m.content.chars().count()).sum();
    (chars / 4).max(1) as i64
}

#[derive(Clone, Copy)]
enum ToolStyle { Anthropic, OpenAi, Gemini }

/// 把三种协议的强制工具意图统一映射成 OpenAI 风格的 tool_choice。
/// 之前三个网关完全丢弃该字段，Claude Code / Responses 客户端指定工具时
/// 会被静默忽略。
fn parse_gateway_tool_choice(body: &Value) -> Option<Value> {
    if let Some(choice) = body.get("tool_choice").filter(|v| !v.is_null()) {
        if let Some(name) = choice.as_str() {
            return Some(json!(name));
        }
        if let Some(kind) = choice.get("type").and_then(|v| v.as_str()) {
            return match kind {
                // Anthropic: {"type":"any"} / {"type":"tool","name":"x"} / {"type":"auto"}
                "any" => Some(json!("required")),
                "tool" => {
                    let name = choice
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    Some(json!({ "type": "function", "function": { "name": name } }))
                }
                // Anthropic 默认/显式 auto 是对象 {"type":"auto"}；OpenAI 只接受
                // 字符串 "auto"，原样透传对象会被严格后端 400。未知 type 也不透传，
                // 交给后端用默认策略，避免下发它无法识别的结构。
                "auto" => Some(json!("auto")),
                _ => None,
            };
        }
    }
    // Gemini: toolConfig.functionCallingConfig.{mode,allowedFunctionNames}
    if let Some(cfg) = body
        .pointer("/toolConfig/functionCallingConfig")
        .or_else(|| body.pointer("/tool_config/function_calling_config"))
    {
        return match cfg.get("mode").and_then(|v| v.as_str()).unwrap_or("AUTO") {
            "ANY" => cfg
                .get("allowedFunctionNames")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .map(|name| json!({ "type": "function", "function": { "name": name } }))
                .or_else(|| Some(json!("required"))),
            "NONE" => Some(json!("none")),
            _ => Some(json!("auto")),
        };
    }
    None
}

/// 协议网关的采样参数。此前三个网关只透传 max_tokens，导致 temperature /
/// top_p / top_k / seed / stop 等被静默丢弃，客户端以为生效了实际没有。
#[derive(Default, Clone)]
struct GatewaySampling {
    temperature: Option<f32>,
    top_p: Option<f32>,
    max_tokens: Option<u32>,
    enable_thinking: Option<bool>,
    reasoning_effort: Option<String>,
    tool_choice: Option<Value>,
    extra_body: Option<Value>,
}

/// 从各协议的思考强度字段提取统一的 effort 档位（low/medium/high）。
/// - OpenAI / Responses：`reasoning_effort`、`reasoning.effort`
/// - Gemini：`generationConfig.thinkingConfig.thinkingBudget`（0=off，按预算分档）
/// 只接受受支持的档位，避免任意字符串下发到后端引发副作用。
fn parse_gateway_reasoning_effort(body: &Value) -> Option<String> {
    let raw = body
        .get("reasoning_effort")
        .and_then(|v| v.as_str())
        .or_else(|| body.get("reasoning").and_then(|v| v.get("effort")).and_then(|v| v.as_str()))
        .map(str::to_string)
        .or_else(|| {
            // Gemini thinkingBudget → effort 档位。预算只是提示，语义近似即可。
            let budget = body
                .get("generationConfig")
                .and_then(|v| v.get("thinkingConfig"))
                .and_then(|v| v.get("thinkingBudget"))
                .and_then(|v| v.as_i64())?;
            Some(if budget <= 0 {
                "off".to_string()
            } else if budget <= 1024 {
                "low".to_string()
            } else if budget <= 8192 {
                "medium".to_string()
            } else {
                "high".to_string()
            })
        })?;
    let normalized = raw.trim().to_ascii_lowercase();
    const ALLOWED: [&str; 4] = ["off", "low", "medium", "high"];
    if ALLOWED.contains(&normalized.as_str()) {
        Some(normalized)
    } else {
        None
    }
}

impl GatewaySampling {
    fn parse(body: &Value, max_token_key: &str) -> Result<Self, ApiError> {
        Ok(Self {
            temperature: parse_sampling_float(body, "temperature", TEMPERATURE_RANGE)?,
            top_p: parse_sampling_float(body, "top_p", TOP_P_RANGE)?,
            max_tokens: parse_max_tokens(body, max_token_key)?,
            enable_thinking: parse_enable_thinking(body),
            reasoning_effort: parse_gateway_reasoning_effort(body),
            tool_choice: parse_gateway_tool_choice(body),
            extra_body: collect_extra_sampling(body),
        })
    }
}

/// 网关端点与 chat_completions 共用单槽位信号量：--parallel 1 的 llama-server
/// 上多路并发生成会叠加 Metal 压力并触发 Compute error。带超时，拿不到就 504。
async fn acquire_permit(ctx: &ApiCtx) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    match tokio::time::timeout(
        super::QUEUE_WAIT_TIMEOUT,
        Arc::clone(&ctx.chat_semaphore).acquire_owned(),
    )
    .await
    {
        Ok(result) => result.map_err(|_| ApiError::unavailable("服务正在关闭")),
        Err(_) => Err(ApiError::gateway_timeout("引擎繁忙：等待推理许可超时，请稍后重试")),
    }
}

/// 执行一次非流式推理。
///
/// `echo_model` 仅用于内部日志语义；发给后端固定传空串，由适配器用已加载的
/// `self.model`，避免客户端伪 model 名（如 claude-sonnet-4-5）被透传去加载
/// 一个不存在的模型。响应体 model 字段由调用方回显客户端原值。
async fn chat_once(
    adapter: &Arc<dyn EngineAdapter>,
    _echo_model: String,
    messages: &[ChatMessage],
    tools: Option<&Value>,
    sampling: &GatewaySampling,
) -> Result<ChatDone, ApiError> {
    let req = ChatReq {
        model: String::new(),
        messages,
        temperature: sampling.temperature,
        top_p: sampling.top_p,
        max_tokens: sampling.max_tokens,
        num_ctx: None,
        reasoning_effort: sampling.reasoning_effort.clone(),
        enable_thinking: sampling.enable_thinking,
        tools,
        tool_choice: sampling.tool_choice.clone(),
        extra_body: sampling.extra_body.clone(),
        ..Default::default()
    };
    let cancel = CancelToken::new();
    tokio::time::timeout(super::INFER_TIMEOUT, adapter.chat_once(&req, &cancel))
        .await
        .map_err(|_| ApiError::gateway_timeout("引擎推理超时（超过 5 分钟未返回结果）"))?
        .map_err(ApiError::from)
}

/// 流式输出的公共任务：把 Delta 转成各协议自己的 SSE 帧。
/// `frame_for_delta` 把增量转成帧；`finish` 在推理结束时用完整 `ChatDone`
/// 生成收尾帧（工具调用在此整体下发，stop_reason 依是否有工具调用而定）。
/// 两者都返回该帧的 data 字符串（不含 "data: "）。
async fn stream_with<F, E>(
    adapter: Arc<dyn EngineAdapter>,
    model: String,
    messages: Vec<ChatMessage>,
    tools: Option<Value>,
    sampling: GatewaySampling,
    preamble: Vec<String>,
    frame_for_delta: F,
    finish: E,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> axum::response::Response
where
    F: Fn(&str, &Delta) -> Option<String> + Send + Sync + 'static,
    E: Fn(&str, &ChatDone, bool) -> Vec<String> + Send + Sync + 'static,
{
    let (tx, rx) = mpsc::channel::<SseEvent>(SSE_CHANNEL_CAPACITY);
    // 客户端 model 名只用于 SSE 帧回显，不参与后端请求。
    let model_for_task = model.clone();
    let model_for_finish = model;

    let producer = tokio::spawn(async move {
        // 持有并发许可直到 SSE 流真正结束，否则响应一返回许可就释放，单槽位限制形同虚设。
        let _permit = permit;
        let frame = |data: String| Ok(Event::default().data(data));
        for data in preamble {
            if tx.try_send(frame(data)).is_err() { return; }
        }
        // 记录是否已有文本块，供 Anthropic 决定 tool_use 的 content_block index。
        let saw_text = Arc::new(AtomicBool::new(false));
        let saw_text_sink = saw_text.clone();
        let mut sink = |d: Delta| {
            if d.text.as_ref().is_some_and(|t| !t.is_empty()) {
                saw_text_sink.store(true, Ordering::Relaxed);
            }
            if let Some(data) = frame_for_delta(&model_for_task, &d) {
                // 断连或积压超 256 帧：取消推理，避免空转 / 无限堆积。
                if tx.try_send(frame(data)).is_err() {
                    return Err(AppError::Cancelled);
                }
            }
            Ok(())
        };
        let cancel = CancelToken::new();
        let req = ChatReq {
            // 发给后端固定用空串 → 适配器回退到已加载的 self.model。
            // 客户端 model 名仅通过 model_for_* 回显，绝不透传给引擎。
            model: String::new(),
            messages: &messages,
            temperature: sampling.temperature,
            top_p: sampling.top_p,
            max_tokens: sampling.max_tokens,
            num_ctx: None,
            reasoning_effort: sampling.reasoning_effort.clone(),
            enable_thinking: sampling.enable_thinking,
            tools: tools.as_ref(),
            tool_choice: sampling.tool_choice.clone(),
            extra_body: sampling.extra_body.clone(),
            ..Default::default()
        };
        // 整体超时：引擎半死不活时不再无限挂起，主动断开并下发错误帧。
        let done = match tokio::time::timeout(
            super::INFER_TIMEOUT,
            adapter.chat_stream(&req, &mut sink, &cancel),
        )
        .await
        {
            Ok(Ok(done)) => done,
            Ok(Err(err)) => {
                if !matches!(err, AppError::Cancelled) {
                    send_terminal_sse(&tx, frame(
                        json!({ "error": { "message": err.message() } }).to_string()
                    )).await;
                }
                // 取消/失败也必须补齐协议收尾帧，否则严格客户端一直等结束信号。
                for data in finish(&model_for_finish, &ChatDone::default(), saw_text.load(Ordering::Relaxed)) {
                    if !send_terminal_sse(&tx, frame(data)).await { break; }
                }
                return;
            }
            Err(_) => {
                cancel.cancel();
                send_terminal_sse(&tx, frame(
                    json!({ "error": { "message": "引擎推理超时（超过 5 分钟未返回结果）" } }).to_string()
                )).await;
                for data in finish(&model_for_finish, &ChatDone::default(), saw_text.load(Ordering::Relaxed)) {
                    if !send_terminal_sse(&tx, frame(data)).await { break; }
                }
                return;
            }
        };
        // 关键：用 ChatDone 补全工具调用帧，并把 starts/ends 交给协议处理。
        // 旧实现把 chat_stream 返回的 ChatDone 整个丢弃，导致 Claude Code 永不收到 tool_use。
        for data in finish(&model_for_finish, &done, saw_text.load(Ordering::Relaxed)) {
            if !send_terminal_sse(&tx, frame(data)).await { break; }
        }
    });

    let stream = futures_util::stream::unfold(
        SseStreamState::new(rx, producer),
        |mut state| async move { state.rx.recv().await.map(|item| (item, state)) },
    );
    Sse::new(stream).into_response()
}

// ---------------------------------------------------------------------------
// Anthropic Messages API（Claude Code）
// ---------------------------------------------------------------------------

pub(super) async fn anthropic_messages(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<axum::response::Response, ApiError> {
    check_auth(&headers, &ctx)?;
    // 与 chat_completions 共用单槽位：排队期间不抢先触发模型加载。
    let permit = acquire_permit(&ctx).await?;
    let adapter = ensure_adapter(&ctx).await?;
    let model = effective_model(&ctx, body.get("model").and_then(|v| v.as_str()));

    let mut messages = Vec::new();
    // system 可以是字符串或块数组。
    let system = extract_text(body.get("system"));
    if !system.is_empty() {
        messages.push(msg("system", system));
    }
    if let Some(items) = body.get("messages").and_then(|v| v.as_array()) {
        for item in items {
            let role = item.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            match role {
                "user" => {
                    let content = item.get("content").unwrap_or(&Value::Null);
                    // Anthropic 规范里 tool_result 是 content 数组中的块：
                    // {"type":"tool_result","tool_use_id":"toolu_x","content":"..."}
                    // 旧代码只查消息顶层 tool_use_id，Claude Code 按规范回传时命中不了，
                    // 工具输出整条丢失，多轮工具循环直接断链。两种形态都兼容。
                    let mut handled_result = false;
                    if let Some(blocks) = content.as_array() {
                        for block in blocks {
                            if block.get("type").and_then(|v| v.as_str()) != Some("tool_result") {
                                continue;
                            }
                            let tool_id = block.get("tool_use_id").and_then(|v| v.as_str()).unwrap_or("");
                            let result_content = block.get("content").unwrap_or(&Value::Null);
                            let mut m = msg("tool", extract_text(Some(result_content)));
                            m.tool_call_id = Some(tool_id.to_string());
                            messages.push(m);
                            handled_result = true;
                        }
                    }
                    if handled_result {
                        // tool_result 块之外若还有正文/图片，仍保留一条 user 消息。
                        let plain_text = extract_text(Some(content));
                        let images = extract_images(Some(content));
                        if !plain_text.is_empty() || !images.is_empty() {
                            messages.push(msg_images("user", plain_text, images));
                        }
                    } else if let Some(tool_id) = item.get("tool_use_id").and_then(|v| v.as_str()) {
                        // 兼容旧的顶层 tool_result 写法。
                        let mut m = msg("tool", extract_text(Some(content)));
                        m.tool_call_id = Some(tool_id.to_string());
                        messages.push(m);
                    } else {
                        let images = extract_images(Some(content));
                        messages.push(msg_images("user", extract_text(Some(content)), images));
                    }
                }
                "assistant" => {
                    let content = item.get("content").unwrap_or(&Value::Null);
                    let images = extract_images(Some(content));
                    let mut m = msg_images("assistant", extract_text(Some(content)), images);
                    // 保留历史 tool_use，供多轮工具调用。
                    if let Some(blocks) = item.get("content").and_then(|v| v.as_array()) {
                        let calls: Vec<Value> = blocks
                            .iter()
                            .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_use"))
                            .map(|b| json!({
                                "id": b.get("id").cloned().unwrap_or(json!("")),
                                "type": "function",
                                "function": {
                                    "name": b.get("name").cloned().unwrap_or(json!("")),
                                    // OpenAI 协议要求 arguments 是 JSON 字符串；
                                    // Anthropic input 是对象，直接下发会被严格后端判 400。
                                    "arguments": serde_json::to_string(
                                        &b.get("input").cloned().unwrap_or(json!({}))
                                    ).unwrap_or_else(|_| "{}".to_string()),
                                }
                            }))
                            .collect();
                        if !calls.is_empty() {
                            m.tool_calls = Some(Value::Array(calls));
                        }
                    }
                    messages.push(m);
                }
                _ => {}
            }
        }
    }
    if messages.is_empty() {
        return Err(ApiError::bad_request("messages 不能为空"));
    }

    let tools = normalize_tools(body.get("tools"), ToolStyle::Anthropic);
    let sampling = GatewaySampling::parse(&body, "max_tokens")?;
    let stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);

    if !stream {
        let done = chat_once(&adapter, model.clone(), &messages, tools.as_ref(), &sampling).await?;
        Ok(Json(anthropic_response_json(&model, &done)).into_response())
    } else {
        let id = format!("msg_{}", uuid::Uuid::new_v4().simple());
        let input_tokens = estimate_messages_tokens(&messages);
        // Anthropic 流式要求严格帧序：message_start → content_block_start →
        // content_block_delta… → content_block_stop → message_delta → message_stop。
        // 文本块固定占 index 0（先声明，即使模型只回工具调用也可给出空文本块）。
        let preamble = vec![
            json!({
                "type": "message_start",
                "message": {
                    "id": id, "type": "message", "role": "assistant", "model": model,
                    "content": [], "stop_reason": Value::Null, "stop_sequence": Value::Null,
                    "usage": { "input_tokens": input_tokens, "output_tokens": 0 }
                }
            }).to_string(),
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "text", "text": "" }
            }).to_string(),
        ];
        let frame = move |_m: &str, d: &Delta| -> Option<String> {
            let text = d.text.as_ref()?;
            Some(json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": text }
            }).to_string())
        };
        let finish = |_m: &str, done: &ChatDone, _saw_text: bool| -> Vec<String> {
            anthropic_finish_frames(done)
        };
        Ok(stream_with(adapter, model, messages, tools, sampling, preamble, frame, finish, Some(permit)).await)
    }
}

/// Anthropic 收尾帧序列（可单测）：关闭 index 0 文本块 → 逐工具块
/// start/input_json_delta/stop → message_delta（含 stop_reason 与 output_tokens）
/// → message_stop。工具调用必须声明 tool_use，否则 Claude Code 不执行。
fn anthropic_finish_frames(done: &ChatDone) -> Vec<String> {
    let mut frames = Vec::new();
    // 文本块在 preamble 里已 start，这里必须补 stop 关闭它（即使无文本）。
    frames.push(json!({ "type": "content_block_stop", "index": 0 }).to_string());
    // 工具块从 index 1 开始（index 0 留给文本块）。
    let mut block_index = 1;
    let mut has_tool = false;
    if let Some(calls) = done.tool_calls.as_ref().and_then(|v| v.as_array()) {
        for call in calls {
            let func = call.get("function").unwrap_or(call);
            let id = call.get("id").cloned().unwrap_or_else(|| json!(format!("toolu_{}", uuid::Uuid::new_v4().simple())));
            let name = func.get("name").cloned().unwrap_or(json!(""));
            let input = parse_arguments(func.get("arguments"));
            let idx = block_index;
            block_index += 1;
            frames.push(json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} }
            }).to_string());
            let input_json = input.to_string();
            for chunk in json_delta_chunks(&input_json, 128) {
                frames.push(json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": { "type": "input_json_delta", "partial_json": chunk }
                }).to_string());
            }
            frames.push(json!({ "type": "content_block_stop", "index": idx }).to_string());
            has_tool = true;
        }
    }
    let stop_reason = if has_tool { "tool_use" } else { "end_turn" };
    frames.push(json!({
        "type": "message_delta",
        "delta": { "stop_reason": stop_reason },
        "usage": {
            "input_tokens": done.prompt_tokens.unwrap_or(0),
            "output_tokens": done.completion_tokens.unwrap_or(0)
        }
    }).to_string());
    frames.push(json!({ "type": "message_stop" }).to_string());
    frames
}

fn anthropic_response_json(model: &str, done: &ChatDone) -> Value {
    let mut content = Vec::new();
    if !done.content.is_empty() {
        content.push(json!({ "type": "text", "text": done.content }));
    }
    if let Some(calls) = &done.tool_calls {
        if let Some(array) = calls.as_array() {
            for call in array {
                let func = call.get("function").unwrap_or(call);
                content.push(json!({
                    "type": "tool_use",
                    "id": call.get("id").cloned().unwrap_or_else(|| json!(uuid::Uuid::new_v4().simple())),
                    "name": func.get("name").cloned().unwrap_or(json!("")),
                    "input": parse_arguments(func.get("arguments")),
                }));
            }
        }
    }
    let stop_reason = if content.iter().any(|c| c.get("type").and_then(|v| v.as_str()) == Some("tool_use")) {
        "tool_use"
    } else {
        "end_turn"
    };
    json!({
        "id": format!("msg_{}", uuid::Uuid::new_v4().simple()),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": done.prompt_tokens.unwrap_or(0),
            "output_tokens": done.completion_tokens.unwrap_or(0),
        }
    })
}

pub(super) async fn anthropic_count_tokens(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    check_auth(&headers, &ctx)?;
    // 严格来说这是估算：后端 tokenizer 未暴露给主进程，这里按字符数/4 近似，
    // 仅用于让 Claude Code 不因缺少端点报错。显式标注估算标记，避免调用方
    // 把它当作精确值参与上下文窗口预算（长上下文/中文场景偏差尤其大）。
    let mut chars = extract_text(body.get("system")).chars().count();
    if let Some(messages) = body.get("messages").and_then(|v| v.as_array()) {
        for m in messages {
            chars += extract_text(Some(m.get("content").unwrap_or(&Value::Null))).chars().count();
        }
    }
    Ok(Json(json!({
        "input_tokens": (chars / 4).max(1),
        "foru_estimated": true
    })))
}

// ---------------------------------------------------------------------------
// OpenAI Responses API（Codex 新版 / Muse Code）
// ---------------------------------------------------------------------------

pub(super) async fn openai_responses(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<axum::response::Response, ApiError> {
    check_auth(&headers, &ctx)?;
    let permit = acquire_permit(&ctx).await?;
    let adapter = ensure_adapter(&ctx).await?;
    let model = effective_model(&ctx, body.get("model").and_then(|v| v.as_str()));

    let mut messages = Vec::new();
    let instructions = extract_text(body.get("instructions"));
    if !instructions.is_empty() {
        messages.push(msg("system", instructions));
    }
    // input 可以是字符串或消息数组。
    if let Some(text) = body.get("input").and_then(|v| v.as_str()) {
        messages.push(msg("user", text));
    } else if let Some(items) = body.get("input").and_then(|v| v.as_array()) {
        for item in items {
            let role = match item.get("role").and_then(|v| v.as_str()) {
                Some(r) => r,
                None => {
                    let itype = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if itype.ends_with("function_call_output") {
                        let call_id = item.get("call_id").and_then(|v| v.as_str()).unwrap_or("");
                        let mut m = msg("tool", extract_text(Some(item.get("output").unwrap_or(&Value::Null))));
                        m.tool_call_id = Some(call_id.to_string());
                        messages.push(m);
                    } else if itype == "input_image" || itype == "input_text" {
                        // Responses 允许无 role 的裸 content item：图片直接作为一条 user 消息。
                        let images = extract_images(Some(item));
                        let text = extract_text(Some(item));
                        messages.push(msg_images("user", text, images));
                    }
                    continue;
                }
            };
            let content_value = item.get("content").unwrap_or(&Value::Null);
            let content = extract_text(Some(content_value));
            // input_image 可能嵌在 content 数组里。
            let images = extract_images(Some(content_value));
            match role {
                "system" | "developer" => messages.push(msg_images("system", content, images)),
                "assistant" => {
                    let mut m = msg_images("assistant", content, images);
                    if let Some(calls) = item.get("function_call").or_else(|| item.get("tool_calls")) {
                        m.tool_calls = Some(json!([{
                            "id": calls.get("call_id").or_else(|| calls.get("id")).cloned().unwrap_or(json!("")),
                            "type": "function",
                            "function": {
                            "name": calls.get("name").cloned().unwrap_or(json!("")),
                            // 内部 ChatMessage 统一用字符串 arguments；Anthropic /
                            // Gemini 入口已经归一化，Responses 之前原样透传对象会让
                            // 严格 OpenAI 后端返回 400。
                            "arguments": match calls.get("arguments") {
                                Some(Value::String(s)) => s.clone(),
                                Some(v) => v.to_string(),
                                None => "{}".to_string(),
                            },
                            }
                        }]));
                    }
                    messages.push(m);
                }
                _ => messages.push(msg("user", content)),
            }
        }
    }
    if messages.is_empty() {
        return Err(ApiError::bad_request("input 不能为空"));
    }

    let tools = normalize_tools(body.get("tools"), ToolStyle::OpenAi);
    let sampling = GatewaySampling::parse(&body, "max_output_tokens")?;
    let stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    let id = format!("resp_{}", uuid::Uuid::new_v4().simple());

    if !stream {
        let done = chat_once(&adapter, model.clone(), &messages, tools.as_ref(), &sampling).await?;
        Ok(Json(responses_json(&id, &model, &done)).into_response())
    } else {
        Ok(responses_stream(adapter, model, messages, tools, sampling, id, permit).await)
    }
}

/// Responses API 标准流式输出。
///
/// Codex 等客户端按 `response.output_item.added -> content_part.added ->
/// output_text.delta -> ...done -> response.completed` 的事件序列组装回答。
/// 早期实现只发裸 `output_text.delta`（无 item_id / output_index，completed
/// 里 output 为空），客户端解析后就是「Worked for 8s 但没有任何回复」。
async fn responses_stream(
    adapter: Arc<dyn EngineAdapter>,
    model: String,
    messages: Vec<ChatMessage>,
    tools: Option<Value>,
    sampling: GatewaySampling,
    id: String,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> axum::response::Response {
    let (tx, rx) = mpsc::channel::<SseEvent>(SSE_CHANNEL_CAPACITY);
    let seq = Arc::new(AtomicU64::new(0));
    let item_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let text_buf = Arc::new(std::sync::Mutex::new(String::new()));

    let producer = tokio::spawn(async move {
        // 持有并发许可直到 SSE 流结束。
        let _permit = permit;
        let send = |event: &str, mut value: Value| -> Result<(), AppError> {
            let n = seq.fetch_add(1, Ordering::Relaxed) + 1;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("sequence_number".into(), json!(n));
            }
            // 断连或积压超 256 帧即报错退出，避免慢客户端无限堆积。
            tx.try_send(Ok(Event::default().event(event).data(value.to_string())))
                .map_err(|_| AppError::Cancelled)
        };
        // 终态帧专用：与普通增量不同，它用带超时的 send 保证 [DONE] 不会
        // 因 channel 瞬时积压被静默丢弃（严格客户端会一直等结束信号）。
        let terminal_event = |event: &str, mut value: Value| {
            let n = seq.fetch_add(1, Ordering::Relaxed) + 1;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("sequence_number".into(), json!(n));
            }
            Ok(Event::default().event(event).data(value.to_string()))
        };
        let response_obj = |status: &str, output: Value| json!({
            "id": id,
            "object": "response",
            "status": status,
            "created_at": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            "model": model,
            "output": output,
        });

        if send("response.created", json!({ "type": "response.created", "response": response_obj("in_progress", json!([])) })).is_err() { return; }
        if send("response.in_progress", json!({ "type": "response.in_progress", "response": response_obj("in_progress", json!([])) })).is_err() { return; }
        if send("response.output_item.added", json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": responses_message_item(&item_id, "", "in_progress"),
        })).is_err() { return; }
        if send("response.content_part.added", json!({
            "type": "response.content_part.added",
            "item_id": item_id,
            "output_index": 0,
            "content_index": 0,
            "part": { "type": "output_text", "text": "", "annotations": [] },
        })).is_err() { return; }

        let mut sink = |d: Delta| {
            let Some(text) = d.text.as_ref() else { return Ok(()) };
            text_buf.lock().unwrap().push_str(text);
            send("response.output_text.delta", json!({
                "type": "response.output_text.delta",
                "item_id": item_id,
                "output_index": 0,
                "content_index": 0,
                "delta": text,
            }))
        };
        let cancel = CancelToken::new();
        let req = ChatReq {
            // 后端固定用已加载模型；客户端 model 名只在 response_obj 里回显。
            model: String::new(),
            messages: &messages,
            temperature: sampling.temperature,
            top_p: sampling.top_p,
            max_tokens: sampling.max_tokens,
            num_ctx: None,
            reasoning_effort: sampling.reasoning_effort.clone(),
            enable_thinking: sampling.enable_thinking,
            tools: tools.as_ref(),
            tool_choice: sampling.tool_choice.clone(),
            extra_body: sampling.extra_body.clone(),
            ..Default::default()
        };
        let done = match tokio::time::timeout(
            super::INFER_TIMEOUT,
            adapter.chat_stream(&req, &mut sink, &cancel),
        )
        .await
        {
            Ok(Ok(done)) => done,
            Ok(Err(err)) => {
                if !matches!(err, AppError::Cancelled) {
                    let mut response = response_obj("failed", json!([]));
                    response["error"] = json!({ "message": err.message() });
                    send_terminal_sse(&tx, terminal_event("response.failed", json!({ "type": "response.failed", "response": response }))).await;
                    send_terminal_sse(&tx, Ok(Event::default().data("[DONE]"))).await;
                }
                return;
            }
            Err(_) => {
                cancel.cancel();
                let mut response = response_obj("failed", json!([]));
                response["error"] = json!({ "message": "引擎推理超时（超过 5 分钟未返回结果）" });
                send_terminal_sse(&tx, terminal_event("response.failed", json!({ "type": "response.failed", "response": response }))).await;
                send_terminal_sse(&tx, Ok(Event::default().data("[DONE]"))).await;
                return;
            }
        };

        // 引擎流式可能只给增量、不回填 content；以缓冲文本兜底。
        let text = if done.content.is_empty() {
            text_buf.lock().unwrap().clone()
        } else {
            done.content.clone()
        };
        if send("response.output_text.done", json!({
            "type": "response.output_text.done",
            "item_id": item_id,
            "output_index": 0,
            "content_index": 0,
            "text": text,
        })).is_err() { return; }
        if send("response.content_part.done", json!({
            "type": "response.content_part.done",
            "item_id": item_id,
            "output_index": 0,
            "content_index": 0,
            "part": { "type": "output_text", "text": text, "annotations": [] },
        })).is_err() { return; }
        if send("response.output_item.done", json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": responses_message_item(&item_id, &text, "completed"),
        })).is_err() { return; }

        let calls = responses_function_items(&done);
        for (offset, call) in calls.iter().enumerate() {
            let index = offset + 1;
            if send("response.output_item.added", json!({
                "type": "response.output_item.added",
                "output_index": index,
                "item": call,
            })).is_err() { return; }
            // 补齐 function_call_arguments 增量事件：Codex 等客户端按
            // delta 逐片拼接 arguments，再以 .done 定稿；缺了会拿不到工具参数。
            let call_item_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let arguments = call.get("arguments").and_then(|v| v.as_str()).unwrap_or("");
            for chunk in json_delta_chunks(arguments, 128) {
                if send("response.function_call_arguments.delta", json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": call_item_id,
                    "output_index": index,
                    "delta": chunk,
                })).is_err() { return; }
            }
            if send("response.function_call_arguments.done", json!({
                "type": "response.function_call_arguments.done",
                "item_id": call_item_id,
                "output_index": index,
                "arguments": arguments,
            })).is_err() { return; }
            if send("response.output_item.done", json!({
                "type": "response.output_item.done",
                "output_index": index,
                "item": call,
            })).is_err() { return; }
        }

        let mut output = vec![responses_message_item(&item_id, &text, "completed")];
        output.extend(calls);
        let mut response = response_obj("completed", json!(output));
        response["usage"] = json!({
            "input_tokens": done.prompt_tokens.unwrap_or(0),
            "output_tokens": done.completion_tokens.unwrap_or(0),
            "total_tokens": done.prompt_tokens.unwrap_or(0).saturating_add(done.completion_tokens.unwrap_or(0)),
        });
        send_terminal_sse(&tx, terminal_event("response.completed", json!({ "type": "response.completed", "response": response }))).await;
        send_terminal_sse(&tx, Ok(Event::default().data("[DONE]"))).await;
    });

    let stream = futures_util::stream::unfold(
        SseStreamState::new(rx, producer),
        |mut state| async move { state.rx.recv().await.map(|item| (item, state)) },
    );
    Sse::new(stream).into_response()
}

/// Responses API 的 assistant message 输出项。
fn responses_message_item(item_id: &str, text: &str, status: &str) -> Value {
    let content = if text.is_empty() {
        json!([])
    } else {
        json!([{ "type": "output_text", "text": text, "annotations": [] }])
    };
    json!({
        "type": "message",
        "id": item_id,
        "status": status,
        "role": "assistant",
        "content": content,
    })
}

/// 工具调用输出项。Responses API 的 `arguments` 是 JSON 字符串，不是对象。
fn responses_function_items(done: &ChatDone) -> Vec<Value> {
    let Some(calls) = &done.tool_calls else { return Vec::new() };
    let Some(array) = calls.as_array() else { return Vec::new() };
    array.iter().map(|call| {
        let func = call.get("function").unwrap_or(call);
        let arguments = match func.get("arguments") {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => "{}".into(),
        };
        json!({
            "type": "function_call",
            "id": call.get("id").cloned().unwrap_or_else(|| json!(format!("call_{}", uuid::Uuid::new_v4().simple()))),
            "call_id": call.get("call_id").or_else(|| call.get("id")).cloned().unwrap_or_else(|| json!("")),
            "name": func.get("name").cloned().unwrap_or(json!("")),
            "arguments": arguments,
            "status": "completed",
        })
    }).collect()
}

fn responses_json(id: &str, model: &str, done: &ChatDone) -> Value {
    let mut output = Vec::new();
    if !done.content.is_empty() {
        output.push(responses_message_item(
            &format!("msg_{}", uuid::Uuid::new_v4().simple()),
            &done.content,
            "completed",
        ));
    }
    output.extend(responses_function_items(done));
    json!({
        "id": id,
        "object": "response",
        "created_at": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "status": "completed",
        "model": model,
        "output": output,
        "usage": {
            "input_tokens": done.prompt_tokens.unwrap_or(0),
            "output_tokens": done.completion_tokens.unwrap_or(0),
            "total_tokens": done.prompt_tokens.unwrap_or(0).saturating_add(done.completion_tokens.unwrap_or(0)),
        }
    })
}

// ---------------------------------------------------------------------------
// Gemini generateContent（Gemini CLI）
// ---------------------------------------------------------------------------

pub(super) async fn gemini_generate(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
    Path(gemini_path): Path<String>,
    Json(body): Json<Value>,
) -> Result<axum::response::Response, ApiError> {
    check_auth(&headers, &ctx)?;
    let permit = acquire_permit(&ctx).await?;
    let adapter = ensure_adapter(&ctx).await?;
    // 通配路径形如 `qwen3:generateContent` 或 `qwen3:streamGenerateContent`。
    // 取冒号前的模型名；若模型名本身含冒号（如 `model:tag`），以最后一个冒号分段。
    let (model_name, method) = gemini_path
        .rsplit_once(':')
        .map(|(name, method)| (name.to_string(), method.to_string()))
        .unwrap_or((gemini_path.clone(), "generateContent".to_string()));
    let is_stream = method == "streamGenerateContent";
    let model = effective_model(&ctx, Some(&model_name));

    let mut messages = Vec::new();
    if let Some(system) = body.get("system_instruction").or_else(|| body.get("systemInstruction")) {
        let text = extract_text(Some(system));
        if !text.is_empty() { messages.push(msg("system", text)); }
    }
    if let Some(contents) = body.get("contents").and_then(|v| v.as_array()) {
        for item in contents {
            let raw_role = item.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            let role = if raw_role == "model" { "assistant" } else { raw_role };
            let parts = item.get("parts").unwrap_or(&Value::Null);
            // Gemini 把工具结果放在 parts[].functionResponse。不处理的话
            // 会拼出一条空文本 user 消息，多轮工具调用直接断链。
            let mut tool_results = Vec::new();
            let mut tool_calls = Vec::new();
            if let Some(array) = parts.as_array() {
                for part in array {
                    if let Some(response) = part.get("functionResponse") {
                        let name = response
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let payload = response
                            .get("response")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let mut m = msg("tool", payload.to_string());
                        // Gemini 用 name 关联 functionCall / functionResponse。
                        m.tool_call_id = Some(name.to_string());
                        tool_results.push(m);
                    }
                    if let Some(call) = part.get("functionCall") {
                        let name = call
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        tool_calls.push(json!({
                            "id": name,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": serde_json::to_string(
                                    &call.get("args").cloned().unwrap_or_else(|| json!({}))
                                ).unwrap_or_else(|_| "{}".to_string()),
                            }
                        }));
                    }
                }
            }
            let text = extract_text(Some(parts));
            let images = extract_images(Some(parts));
            // 工具轮只有 functionCall/Response，没有普通文本：不能产生空 user 消息。
            if !text.is_empty() || !images.is_empty() || tool_calls.is_empty() && tool_results.is_empty() {
                let mut m = msg_images(role, text, images);
                if !tool_calls.is_empty() {
                    m.tool_calls = Some(Value::Array(tool_calls));
                }
                messages.push(m);
            }
            messages.extend(tool_results);
        }
    }
    if messages.is_empty() {
        return Err(ApiError::bad_request("contents 不能为空"));
    }

    let tools = normalize_tools(body.get("tools"), ToolStyle::Gemini);
    let cfg = body.get("generationConfig").or_else(|| body.get("generation_config"));
    // Gemini 把采样参数放在 generationConfig 里且字段名不同；先归一化成统一
    // 的蛇形键，再复用同一套校验/透传，避免 gateway 之间行为不一致。
    let mut sampling_body = cfg.cloned().unwrap_or_else(|| json!({}));
    for (from, to) in [("topP", "top_p"), ("topK", "top_k"), ("stopSequences", "stop")] {
        if let Some(value) = sampling_body.get(from).cloned() {
            sampling_body[to] = value;
        }
    }
    let max_value = sampling_body
        .get("maxOutputTokens")
        .or_else(|| sampling_body.get("max_output_tokens"))
        .cloned()
        .unwrap_or(Value::Null);
    sampling_body["maxOutputTokens"] = max_value;
    let mut sampling = GatewaySampling::parse(&sampling_body, "maxOutputTokens")?;
    // toolConfig.functionCallingConfig 位于请求顶层，不在 generationConfig 里。
    // GatewaySampling::parse 收到的是归一化后的 sampling_body，读不到它，
    // 因此用完整 body 单独解析工具选择策略再覆盖，否则 ANY/NONE 语义被静默丢弃。
    sampling.tool_choice = parse_gateway_tool_choice(&body);
    let max_tokens = sampling.max_tokens;

    if is_stream {
        Ok(gemini_stream(adapter, model, messages, tools, sampling, permit).await)
    } else {
        let done = chat_once(&adapter, model.clone(), &messages, tools.as_ref(), &sampling).await?;
        Ok(Json(gemini_response_json(&model, &done, max_tokens)).into_response())
    }
}

/// Gemini streamGenerateContent：按 SSE 逐帧下发 `data: {candidate}`。
/// 每帧一个文本增量；末尾补一帧含 functionCall 与 finishReason 的收尾 candidate，
/// 让 Gemini CLI 既能实时显示文本，也能拿到工具调用。
async fn gemini_stream(
    adapter: Arc<dyn EngineAdapter>,
    model: String,
    messages: Vec<ChatMessage>,
    tools: Option<Value>,
    sampling: GatewaySampling,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> axum::response::Response {
    let (tx, rx) = mpsc::channel::<SseEvent>(SSE_CHANNEL_CAPACITY);
    let _ = model; // Gemini 流式帧不含 model 字段，仅保留参数签名一致性。

    let producer = tokio::spawn(async move {
        let _permit = permit;
        let frame = |data: String| Ok(Event::default().data(data));
        let candidate = |parts: Value, finish: Option<&str>| -> String {
            let mut c = json!({
                "candidates": [{ "content": { "role": "model", "parts": parts }, "index": 0 }]
            });
            if let Some(reason) = finish {
                c["candidates"][0]["finishReason"] = json!(reason);
            }
            c.to_string()
        };

        let mut sink = |d: Delta| {
            if let Some(text) = d.text.as_ref() {
                let data = candidate(json!([{ "text": text }]), None);
                // 断连或积压超 256 帧：取消推理。
                if tx.try_send(frame(data)).is_err() {
                    return Err(AppError::Cancelled);
                }
            }
            Ok(())
        };
        let cancel = CancelToken::new();
        let req = ChatReq {
            // 后端固定用已加载模型；model_for_frame 仅用于日志语义。
            model: String::new(),
            messages: &messages,
            temperature: sampling.temperature,
            top_p: sampling.top_p,
            max_tokens: sampling.max_tokens,
            num_ctx: None,
            reasoning_effort: sampling.reasoning_effort.clone(),
            enable_thinking: sampling.enable_thinking,
            tools: tools.as_ref(),
            tool_choice: sampling.tool_choice.clone(),
            extra_body: sampling.extra_body.clone(),
            ..Default::default()
        };
        let done = match tokio::time::timeout(
            super::INFER_TIMEOUT,
            adapter.chat_stream(&req, &mut sink, &cancel),
        )
        .await
        {
            Ok(Ok(done)) => done,
            Ok(Err(err)) => {
                if !matches!(err, AppError::Cancelled) {
                    send_terminal_sse(&tx, frame(json!({ "error": { "message": err.message() } }).to_string())).await;
                }
                send_terminal_sse(&tx, frame(candidate(json!([]), Some("STOP")))).await;
                return;
            }
            Err(_) => {
                cancel.cancel();
                send_terminal_sse(&tx, frame(
                    json!({ "error": { "message": "引擎推理超时（超过 5 分钟未返回结果）" } }).to_string()
                )).await;
                send_terminal_sse(&tx, frame(candidate(json!([]), Some("STOP")))).await;
                return;
            }
        };

        // 收尾帧：工具调用按 functionCall 整体给出；Gemini 用 STOP 同时表示
        // 文本与函数调用结束，触达 token 上限时改报 MAX_TOKENS。
        let mut parts = Vec::new();
        if let Some(calls) = done.tool_calls.as_ref().and_then(|v| v.as_array()) {
            for call in calls {
                let func = call.get("function").unwrap_or(call);
                parts.push(json!({
                    "functionCall": {
                        "name": func.get("name").cloned().unwrap_or(json!("")),
                        "args": parse_arguments(func.get("arguments")),
                    }
                }));
            }
        }
        let reason = gemini_finish_reason(&done, sampling.max_tokens);
        send_terminal_sse(&tx, frame(candidate(json!(parts), Some(reason)))).await;
    });

    let stream = futures_util::stream::unfold(
        SseStreamState::new(rx, producer),
        |mut state| async move { state.rx.recv().await.map(|item| (item, state)) },
    );
    Sse::new(stream).into_response()
}

/// Gemini finishReason 映射：Gemini 协议没有独立的 tool_calls 原因，
/// 函数调用结束用 STOP 表达；仅在输出 token 触达上限时上报 MAX_TOKENS
/// （CLI 据此提示用户增大 maxOutputTokens，而不是误以为正常收尾）。
fn gemini_finish_reason(done: &ChatDone, max_tokens: Option<u32>) -> &'static str {
    match (done.completion_tokens, max_tokens) {
        (Some(used), Some(limit)) if limit > 0 && used >= i64::from(limit) => "MAX_TOKENS",
        _ => "STOP",
    }
}

fn gemini_response_json(model: &str, done: &ChatDone, max_tokens: Option<u32>) -> Value {
    let mut parts = Vec::new();
    if !done.content.is_empty() {
        parts.push(json!({ "text": done.content }));
    }
    if let Some(calls) = &done.tool_calls {
        if let Some(array) = calls.as_array() {
            for call in array {
                let func = call.get("function").unwrap_or(call);
                parts.push(json!({
                    "functionCall": {
                        "name": func.get("name").cloned().unwrap_or(json!("")),
                        "args": parse_arguments(func.get("arguments")),
                    }
                }));
            }
        }
    }
    json!({
        "candidates": [{
            "content": { "role": "model", "parts": parts },
            "finishReason": gemini_finish_reason(done, max_tokens),
            "index": 0,
        }],
        "modelVersion": model,
        "usageMetadata": {
            "promptTokenCount": done.prompt_tokens.unwrap_or(0),
            "candidatesTokenCount": done.completion_tokens.unwrap_or(0),
            "totalTokenCount": done.prompt_tokens.unwrap_or(0).saturating_add(done.completion_tokens.unwrap_or(0)),
        }
    })
}

// ---------------------------------------------------------------------------
// Muse Code 模型发现
// ---------------------------------------------------------------------------

pub(super) async fn muse_models(
    State(ctx): State<Arc<ApiCtx>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    check_auth(&headers, &ctx)?;
    let status = ctx.engine.status();
    let id = status.model_id.or(status.model_name).unwrap_or_else(|| "local-model".into());
    // 真实上下文窗口：未加载模型时回退到默认档，避免 Muse 按硬编码 32768 分块。
    let ctx_limit = ctx.engine.current_ctx();
    let ctx_limit = if ctx_limit > 0 { ctx_limit } else { 8192 };
    Ok(Json(json!({
        "schema_version": 1,
        "data": [{
            "provider_id": "foru",
            "profile_id": "local",
            "id": id,
            "model_id": id,
            "display_label": format!("ForU · {id}"),
            "visibility": "public",
            "context_limit": ctx_limit,
            "output_limit": 8192,
        }]
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_tool_choice_maps_all_three_protocols() {
        assert_eq!(
            parse_gateway_tool_choice(&json!({"tool_choice": {"type": "any"}})),
            Some(json!("required"))
        );
        assert_eq!(
            parse_gateway_tool_choice(&json!({"tool_choice": {"type": "tool", "name": "get_time"}})),
            Some(json!({"type": "function", "function": {"name": "get_time"}}))
        );
        assert_eq!(
            parse_gateway_tool_choice(&json!({
                "toolConfig": {"functionCallingConfig": {"mode": "ANY"}}
            })),
            Some(json!("required"))
        );
        assert_eq!(
            parse_gateway_tool_choice(&json!({
                "toolConfig": {"functionCallingConfig": {"mode": "NONE"}}
            })),
            Some(json!("none"))
        );
        assert_eq!(parse_gateway_tool_choice(&json!({})), None);
    }

    #[test]
    fn gateway_sampling_keeps_client_params() {
        let body = json!({
            "temperature": 0.3,
            "top_p": 0.9,
            "max_tokens": 128,
            "top_k": 20,
            "seed": 7,
            "stop": ["END"],
            "enable_thinking": true
        });
        let s = GatewaySampling::parse(&body, "max_tokens").unwrap();
        assert!((s.temperature.unwrap() - 0.3).abs() < 1e-5);
        assert!((s.top_p.unwrap() - 0.9).abs() < 1e-5);
        assert_eq!(s.max_tokens, Some(128));
        assert_eq!(s.enable_thinking, Some(true));
        let extra = s.extra_body.unwrap();
        assert_eq!(extra["top_k"], json!(20));
        assert_eq!(extra["seed"], json!(7));
        assert_eq!(extra["stop"], json!(["END"]));
    }

    #[test]
    fn anthropic_preamble_estimates_input_tokens() {
        let messages = vec![msg("user", "a".repeat(80))];
        assert!(estimate_messages_tokens(&messages) >= 20);
    }

    #[test]
    fn extract_text_handles_string_and_blocks() {
        assert_eq!(extract_text(Some(&json!("hello"))), "hello");
        assert_eq!(
            extract_text(Some(&json!([
                { "type": "text", "text": "a" },
                { "type": "image", "source": "x" },
                { "type": "text", "text": "b" }
            ]))),
            "ab"
        );
        // Gemini parts 没有 type 字段。
        assert_eq!(
            extract_text(Some(&json!([{ "text": "gemini" }]))),
            "gemini"
        );
    }

    #[test]
    fn normalize_anthropic_tools() {
        let tools = json!([{
            "name": "get_weather",
            "description": "查天气",
            "input_schema": { "type": "object", "properties": { "city": { "type": "string" } } }
        }]);
        let normalized = normalize_tools(Some(&tools), ToolStyle::Anthropic).unwrap();
        let arr = normalized.as_array().unwrap();
        assert_eq!(arr[0]["type"], "function");
        assert_eq!(arr[0]["function"]["name"], "get_weather");
        assert_eq!(arr[0]["function"]["description"], "查天气");
        assert!(arr[0]["function"]["parameters"]["properties"]["city"].is_object());
    }

    #[test]
    fn normalize_gemini_tools() {
        let tools = json!([{
            "functionDeclarations": [{
                "name": "read_file",
                "description": "读文件",
                "parameters": { "type": "object" }
            }]
        }]);
        let normalized = normalize_tools(Some(&tools), ToolStyle::Gemini).unwrap();
        let arr = normalized.as_array().unwrap();
        assert_eq!(arr[0]["function"]["name"], "read_file");
    }

    #[test]
    fn normalize_openai_responses_tools() {
        let tools = json!([{
            "type": "function",
            "name": "search",
            "description": "搜索",
            "parameters": { "type": "object" }
        }]);
        let normalized = normalize_tools(Some(&tools), ToolStyle::OpenAi).unwrap();
        assert_eq!(normalized[0]["function"]["name"], "search");
    }

    #[test]
    fn anthropic_response_maps_tool_calls() {
        let done = ChatDone {
            content: String::new(),
            tool_calls: Some(json!([{
                "id": "call_1",
                "type": "function",
                "function": { "name": "bash", "arguments": "{\"cmd\":\"ls\"}" }
            }])),
            ..Default::default()
        };
        let value = anthropic_response_json("m", &done);
        assert_eq!(value["stop_reason"], "tool_use");
        let block = &value["content"][0];
        assert_eq!(block["type"], "tool_use");
        assert_eq!(block["id"], "call_1");
        assert_eq!(block["name"], "bash");
        assert_eq!(block["input"]["cmd"], "ls");
    }

    #[test]
    fn responses_message_item_shape() {
        let item = responses_message_item("msg_1", "你好", "completed");
        assert_eq!(item["type"], "message");
        assert_eq!(item["id"], "msg_1");
        assert_eq!(item["role"], "assistant");
        assert_eq!(item["content"][0]["type"], "output_text");
        assert_eq!(item["content"][0]["text"], "你好");
        assert_eq!(responses_message_item("msg_2", "", "in_progress")["content"], json!([]));
    }

    #[test]
    fn responses_function_items_use_json_string_arguments() {
        let done = ChatDone {
            tool_calls: Some(json!([{
                "id": "call_1",
                "type": "function",
                "function": { "name": "read", "arguments": "{\"path\":\"a.txt\"}" }
            }])),
            ..Default::default()
        };
        let items = responses_function_items(&done);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["type"], "function_call");
        assert_eq!(items[0]["call_id"], "call_1");
        assert_eq!(items[0]["name"], "read");
        assert_eq!(items[0]["arguments"], "{\"path\":\"a.txt\"}");
    }

    #[test]
    fn responses_json_maps_function_call() {
        let done = ChatDone {
            content: "ok".into(),
            tool_calls: Some(json!([{
                "id": "call_1",
                "type": "function",
                "function": { "name": "read", "arguments": "{}" }
            }])),
            ..Default::default()
        };
        let value = responses_json("resp_1", "m", &done);
        assert_eq!(value["id"], "resp_1");
        assert_eq!(value["status"], "completed");
        assert!(value["output"].as_array().unwrap().iter().any(|o| o["type"] == "function_call"));
        assert!(value["output"].as_array().unwrap().iter().any(|o| o["type"] == "message"));
    }

    #[test]
    fn gemini_response_maps_text_and_tools() {
        let done = ChatDone {
            content: "你好".into(),
            ..Default::default()
        };
        let value = gemini_response_json("m", &done, None);
        assert_eq!(value["candidates"][0]["content"]["parts"][0]["text"], "你好");
        assert_eq!(value["candidates"][0]["finishReason"], "STOP");
    }

    // --- A1: arguments 分片 ---
    #[test]
    fn json_delta_chunks_preserves_all_content() {
        let json = "{\"cmd\":\"echo 你好世界\",\"path\":\"/tmp/a\"}";
        let chunks = json_delta_chunks(json, 8);
        assert!(chunks.len() > 1, "长 JSON 应被切成多片");
        assert_eq!(chunks.concat(), json, "分片必须无损拼接");
    }

    #[test]
    fn json_delta_chunks_short_json_is_single_chunk() {
        let chunks = json_delta_chunks("{}", 128);
        assert_eq!(chunks, vec!["{}".to_string()]);
    }

    // --- A4: 多模态图片提取 ---
    #[test]
    fn extract_images_anthropic_blocks() {
        let content = json!([
            { "type": "text", "text": "看图" },
            { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "QUJD" } }
        ]);
        assert_eq!(extract_images(Some(&content)), vec![ImageData::png("QUJD")]);
        // URL 类型无 data，不采集。
        let url = json!([{ "type": "image", "source": { "type": "url", "url": "https://x/y.png" } }]);
        assert!(extract_images(Some(&url)).is_empty());
    }

    #[test]
    fn extract_images_responses_input_image() {
        let content = json!([
            { "type": "input_text", "text": "hi" },
            { "type": "input_image", "image_url": "data:image/jpeg;base64,REVG" }
        ]);
        assert_eq!(extract_images(Some(&content)), vec![ImageData::new("image/jpeg", "REVG")]);
        let bare = json!([{ "type": "input_image", "image": "R0hJ" }]);
        assert_eq!(extract_images(Some(&bare)), vec![ImageData::png("R0hJ")]);
    }

    #[test]
    fn extract_images_gemini_inline_data() {
        let parts = json!([
            { "text": "描述" },
            { "inlineData": { "mimeType": "image/png", "data": "SlVL" } }
        ]);
        assert_eq!(extract_images(Some(&parts)), vec![ImageData::png("SlVL")]);
        let snake = json!([{ "inline_data": { "mime_type": "image/png", "data": "TE1O" } }]);
        assert_eq!(extract_images(Some(&snake)), vec![ImageData::png("TE1O")]);
    }

    #[test]
    fn msg_images_sets_images_only_when_present() {
        assert!(msg("user", "hi").images.is_none());
        let m = msg_images("user", "hi", vec![ImageData::png("QUJD")]);
        assert_eq!(m.images.unwrap(), vec![ImageData::png("QUJD")]);
    }

    // --- P2-11: 网关协议转换集成测试 ---

    #[test]
    fn anthropic_stream_finish_frames_have_required_order() {
        let done = ChatDone {
            content: "hi".into(),
            completion_tokens: Some(12),
            tool_calls: Some(json!([{
                "id": "call_1",
                "type": "function",
                "function": { "name": "ls", "arguments": "{\"p\":1}" }
            }])),
            ..Default::default()
        };
        let parsed: Vec<Value> = anthropic_finish_frames(&done).iter()
            .map(|f| serde_json::from_str(f).unwrap()).collect();
        let types: Vec<&str> = parsed.iter().map(|v| v["type"].as_str().unwrap()).collect();
        assert_eq!(types.first().copied(), Some("content_block_stop"));
        assert_eq!(types.last().copied(), Some("message_stop"));
        // 文本块 stop(index 0) 必须存在，工具块 start/delta/stop 必须成对。
        assert!(parsed.iter().any(|v| v["type"] == "content_block_stop" && v["index"] == 0));
        assert_eq!(types.iter().filter(|t| **t == "content_block_start").count(), 1);
        assert_eq!(types.iter().filter(|t| **t == "content_block_stop").count(), 2);
        // stop_reason 必须为 tool_use，且 output_tokens 回填。
        let delta = parsed.iter().find(|v| v["type"] == "message_delta").unwrap();
        assert_eq!(delta["delta"]["stop_reason"], "tool_use");
        assert_eq!(delta["usage"]["output_tokens"], 12);
    }

    #[test]
    fn anthropic_stream_pure_text_has_end_turn_and_balanced_blocks() {
        let done = ChatDone { content: "ok".into(), ..Default::default() };
        let parsed: Vec<Value> = anthropic_finish_frames(&done).iter()
            .map(|f| serde_json::from_str(f).unwrap()).collect();
        let delta = parsed.iter().find(|v| v["type"] == "message_delta").unwrap();
        assert_eq!(delta["delta"]["stop_reason"], "end_turn");
        // 无工具时只有文本块的 stop，工具块 start/stop 不出现。
        assert_eq!(parsed.iter().filter(|v| v["type"] == "content_block_start").count(), 0);
        assert_eq!(parsed.iter().filter(|v| v["type"] == "content_block_stop").count(), 1);
    }

    #[test]
    fn gemini_finish_reason_maps_token_limit() {
        let done = ChatDone { completion_tokens: Some(100), ..Default::default() };
        assert_eq!(gemini_finish_reason(&done, Some(100)), "MAX_TOKENS");
        assert_eq!(gemini_finish_reason(&done, Some(200)), "STOP");
        assert_eq!(gemini_finish_reason(&done, None), "STOP");
        // 工具调用不改变 finishReason（Gemini 用 STOP 表达）。
        let with_tool = ChatDone {
            completion_tokens: Some(3),
            tool_calls: Some(json!([{ "function": { "name": "f" } }])),
            ..Default::default()
        };
        assert_eq!(gemini_finish_reason(&with_tool, None), "STOP");
    }

    #[test]
    fn gateway_reasoning_effort_maps_all_protocols() {
        // OpenAI / Responses 风格。
        assert_eq!(
            parse_gateway_reasoning_effort(&json!({"reasoning_effort": "high"})),
            Some("high".to_string())
        );
        assert_eq!(
            parse_gateway_reasoning_effort(&json!({"reasoning": {"effort": "low"}})),
            Some("low".to_string())
        );
        // Gemini thinkingBudget 分档。
        assert_eq!(
            parse_gateway_reasoning_effort(&json!({
                "generationConfig": {"thinkingConfig": {"thinkingBudget": 0}}
            })),
            Some("off".to_string())
        );
        assert_eq!(
            parse_gateway_reasoning_effort(&json!({
                "generationConfig": {"thinkingConfig": {"thinkingBudget": 4000}}
            })),
            Some("medium".to_string())
        );
        assert_eq!(
            parse_gateway_reasoning_effort(&json!({
                "generationConfig": {"thinkingConfig": {"thinkingBudget": 20000}}
            })),
            Some("high".to_string())
        );
        // 未知档位不透传，避免下游副作用。
        assert_eq!(parse_gateway_reasoning_effort(&json!({"reasoning_effort": "ultra"})), None);
        assert_eq!(parse_gateway_reasoning_effort(&json!({})), None);
    }
}
