//! MLX / llama.cpp / LM Studio 共用的 OpenAI 兼容实现（M1.3 / M1.4）。

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};

use std::time::Duration;

use crate::constants::{
    INFER_REQUEST_TIMEOUT_SECS, STREAM_FIRST_TOKEN_TIMEOUT_SECS, STREAM_IDLE_TIMEOUT_SECS,
};
use crate::error::{AppError, AppResult};
use crate::infra::fsutil::now_ms;
use crate::types::ModelRecord;

use super::protocol::{self, Reasoner};
use super::adapter::{
    read_body_text, CancelToken, Capabilities, ChatDone, ChatMessage, ChatReq, CorruptionTracker,
    Delta, DeltaSink, EngineAdapter,
};
use super::stream_decode::{find_frame_boundary, Utf8StreamDecoder};

/// 单个 SSE 事件缓冲上限。上游异常（如 CRLF 分帧不匹配、永不发 `\n\n`）时
/// buffer 会无限增长直至吃满内存；超限判定流损坏，交给上层回退非流式。
const MAX_SSE_BUFFER_BYTES: usize = 8 * 1024 * 1024;

/// 把后端返回的 HTTP 400/404 错误体翻译成中文可读提示。
///
/// mlx_lm.server 先把 HTTP 端口监听起来，再在后台生成线程里加载权重。若权重
/// 加载失败（架构不支持、显存不足、文件损坏等），生成线程死亡，之后所有请求
/// 都会拿到 `404 {"error": "generation thread died"}`。这个错误既没说明原因
/// 也无排查方向，这里做专门翻译。其余错误原样透传，避免丢失后端信息。
fn translate_backend_error(status: reqwest::StatusCode, text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    // 上下文超限时绝不回显裸 HTTP 400；这里给出统一可行动提示，
    // 具体窗口/估算值由 chat 命令层的预算报告补充。
    if crate::engine::context_budget::is_context_overflow_error(text) {
        return crate::engine::context_budget::friendly_context_error(None, "OpenAI Compatible");
    }
    if !lower.contains("generation thread died") {
        return format!("HTTP {status}: {}", text.chars().take(300).collect::<String>());
    }
    format!(
        "HTTP {status}: 后端生成线程已崩溃，无法响应推理请求。\
         常见原因：模型权重加载失败（架构不被当前 MLX 运行时支持、统一内存不足或模型文件损坏）。\
         请在模型库换一个受支持的模型后重新加载；运行时详情见「诊断」。原始错误：{}",
        text.chars().take(200).collect::<String>()
    )
}

/// 把 reqwest 底层的连接类错误翻译成中文可操作提示。
///
/// 引擎进程未启动、端口未监听、进程崩溃时，`send()` 会返回 `Connection refused`、
/// `tcp connect error` 等英文错误。直接透传会让用户看到一串技术黑话，这里
/// 统一归类为「连接不上后端」并给出排查方向；非连接类错误原样保留。
fn translate_connection_error(label: &str, err: &reqwest::Error) -> String {
    if err.is_connect() {
        format!(
            "{label} 连接失败：本地推理服务未响应。可能引擎进程尚未启动、已崩溃或端口被占用。\
             请点「停止引擎」后重新加载模型，或到「诊断」查看引擎状态。原始错误：{err}"
        )
    } else if err.is_timeout() {
        format!(
            "{label} 连接超时：本地推理服务响应过慢。可能模型仍在加载或内存不足导致推理卡顿。\
             请稍候重试，或换用更小的模型。原始错误：{err}"
        )
    } else {
        format!("{label} 请求失败：{err}")
    }
}

pub struct OpenAiCompat {
    http: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    model: String,
    label: String,
}

impl OpenAiCompat {
    pub fn new(
        http: reqwest::Client,
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            model: model.into(),
            label: label.into(),
        }
    }

    fn request(&self, url: &str) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .get(url)
            // 请求级超时：只作用于本次请求，不影响共享 client 的大文件下载。
            .timeout(Duration::from_secs(INFER_REQUEST_TIMEOUT_SECS));
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        req
    }

    fn message_payload(msg: &ChatMessage) -> Value {
        let content = match &msg.images {
            Some(images) if !images.is_empty() => {
                let mut parts = vec![json!({ "type": "text", "text": msg.content })];
                for image in images {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": image.data_url() }
                    }));
                }
                json!(parts)
            }
            _ => json!(msg.content),
        };
        let mut payload = json!({ "role": msg.role, "content": content });
        if let Some(calls) = &msg.tool_calls {
            payload["tool_calls"] = calls.clone();
        }
        if let Some(id) = &msg.tool_call_id {
            payload["tool_call_id"] = json!(id);
        }
        payload
    }
}

#[async_trait]
impl EngineAdapter for OpenAiCompat {
    fn label(&self) -> &str {
        &self.label
    }

    fn backend(&self) -> &'static str {
        "openai"
    }

    async fn list_models(&self) -> AppResult<Vec<ModelRecord>> {
        let url = format!("{}/v1/models", self.base_url);
        let resp = self.request(&url).send().await.map_err(|e| {
            AppError::Engine(translate_connection_error(&self.label, &e))
        })?;
        if !resp.status().is_success() {
            return Err(AppError::Engine(format!(
                "{} 列出模型失败: HTTP {}",
                self.label,
                resp.status()
            )));
        }
        let value: Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(items) = value.get("data").and_then(|v| v.as_array()) {
            for item in items {
                if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                    out.push(ModelRecord {
                        id: id.to_string(),
                        source: self.label.clone(),
                        path: None,
                        quant: None,
                        params_b: None,
                        format: "gguf".to_string(),
                        size_bytes: None,
                        sha256: None,
                        added_at: now_ms(),
                        has_projector: false,
                        repo: None,
                        origin_url: None,
                        name: id.to_string(),
                    });
                }
            }
        }
        Ok(out)
    }

    async fn chat_stream(
        &self,
        req: &ChatReq<'_>,
        sink: DeltaSink<'_>,
        cancel: &CancelToken,
    ) -> AppResult<ChatDone> {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let mut cancel_rx = cancel.subscribe();
        let url = format!("{}/v1/chat/completions", self.base_url);
        let model = if req.model.is_empty() {
            self.model.clone()
        } else {
            req.model.clone()
        };
        let messages: Vec<Value> = req.messages.iter().map(Self::message_payload).collect();
        let body = build_chat_body(&model, messages, &req);

        // 连接 + 首响应头超时：用 tokio::time::timeout 只约束 .send()（拿到响应头即止）。
        // 不能用 RequestBuilder::timeout——那是「直到响应体消费完毕」，会掐断长生成。
        // 响应体阶段的空闲由下面的首 token / token 间隔超时接管。
        let resp = tokio::select! {
            _ = cancel_rx.changed() => return Err(AppError::Cancelled),
            res = tokio::time::timeout(
                Duration::from_secs(STREAM_FIRST_TOKEN_TIMEOUT_SECS),
                self.http
                    .post(&url)
                    .headers(self.auth_headers())
                    .json(&body)
                    .send(),
            ) => match res {
                Ok(res) => res.map_err(|e| {
                    AppError::Engine(translate_connection_error(&self.label, &e))
                })?,
                Err(_) => return Err(AppError::Engine(format!(
                    "{} 连接超时（{STREAM_FIRST_TOKEN_TIMEOUT_SECS}秒未收到响应头）",
                    self.label
                ))),
            },
        };
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::Engine(format!(
                "{} 返回 {}",
                self.label,
                translate_backend_error(status, &text)
            )));
        }

        let mut stream = resp.bytes_stream();
        // 首 token / token 间隔空闲超时；收到 finish_reason 后改用短尾帧窗口，
        // 让「发了 finish_reason 但不发 [DONE] 也不关连接」的上游正常收尾，
        // 同时保留一小段时间接收可能在其后的 usage chunk。
        let first_token_timeout = Duration::from_secs(STREAM_FIRST_TOKEN_TIMEOUT_SECS);
        let idle_timeout = Duration::from_secs(STREAM_IDLE_TIMEOUT_SECS);
        let tail_timeout = Duration::from_millis(800);
        let mut got_token = false;
        let mut decoder = Utf8StreamDecoder::new();
        let mut buffer = String::new();
        let mut done = ChatDone::default();
        let mut corruption = CorruptionTracker::new();
        let mut think_parser = Reasoner::default();
        let mut tool_calls: Vec<Value> = Vec::new();
        let mut finish_received = false;

        'outer: loop {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            let active_timeout = if finish_received {
                tail_timeout
            } else if got_token {
                idle_timeout
            } else {
                first_token_timeout
            };
            let chunk = tokio::select! {
                _ = cancel_rx.changed() => return Err(AppError::Cancelled),
                item = tokio::time::timeout(active_timeout, stream.next()) => match item {
                    Ok(Some(chunk)) => {
                        got_token = true;
                        Some(chunk)
                    },
                    // 真正 EOF，或 finish_reason 后上游一直不关连接（短窗口到期）：
                    // 两者都按「正常收尾」处理，残留帧在下面统一排空。
                    Ok(None) => None,
                    Err(_) if finish_received => None,
                    Err(_) => return Err(AppError::Engine(format!(
                        "{} 流式响应超时（{}秒未收到数据），已中止",
                        self.label,
                        active_timeout.as_secs()
                    ))),
                },
            };
            let Some(chunk) = chunk else {
                // EOF 时最后一段帧可能没有以空行结尾；不排空就丢掉最后一帧
                // （常见后果：最后一个 delta 或 usage 永久缺失）。
                if !buffer.trim().is_empty() {
                    let tail = std::mem::take(&mut buffer);
                    let _ = consume_sse_block(
                        &tail,
                        &mut done,
                        &mut tool_calls,
                        &mut corruption,
                        &mut finish_received,
                        &mut think_parser,
                        &mut *sink,
                    )?;
                }
                break 'outer;
            };
            buffer.push_str(&decoder.push(&chunk?));
            // 缓冲无上限时，畸形上游（CRLF 分帧或不发边界）会吃满内存。
            if buffer.len() > MAX_SSE_BUFFER_BYTES {
                return Err(AppError::Engine(format!(
                    "{} 流式响应帧缓冲超过 {} MiB，判定流已损坏",
                    self.label, MAX_SSE_BUFFER_BYTES / 1024 / 1024
                )));
            }
            while let Some((pos, sep_len)) = find_frame_boundary(&buffer) {
                // split_off 一次 memcpy 换出这一帧；drain(..).collect() 是逐字符
                // 拷贝，在解码热路径上每帧都要走一遍。
                let block: String = {
                    let tail = buffer.split_off(pos + sep_len);
                    std::mem::replace(&mut buffer, tail)
                };
                let finished = consume_sse_block(
                    &block,
                    &mut done,
                    &mut tool_calls,
                    &mut corruption,
                    &mut finish_received,
                    &mut think_parser,
                    &mut *sink,
                )?;
                // GPT-2 等 byte-level BPE 模型逐 token 输出时会把半个 UTF-8
                // 变成 U+FFFD；提前断开让上层用非流式响应重生成完整文本。
                if corruption.is_corrupted() {
                    break 'outer;
                }
                if finished {
                    break 'outer;
                }
            }
        }
        // 流结束时吐出被保留的尾部（可能是半个标签或最后几个 token）。
        // 尾部必须同时走 sink：此前它只进了 done.content（落库），没作为 delta
        // 推给前端，于是「流式看到的正文」比「落库的正文」少最后几个字符。
        let (tail_think, tail_content) = think_parser.finish();
        if !tail_think.is_empty() {
            done.thinking
                .get_or_insert_with(String::new)
                .push_str(&tail_think);
            sink(Delta {
                text: None,
                thinking: Some(tail_think),
            })?;
        }
        if !tail_content.is_empty() {
            corruption.push(&tail_content);
            done.content.push_str(&tail_content);
            sink(Delta {
                text: Some(tail_content),
                thinking: None,
            })?;
        }
        if !tool_calls.is_empty() {
            done.tool_calls = Some(Value::Array(tool_calls));
        }
        Ok(done)
    }

    async fn chat_once(&self, req: &ChatReq<'_>, cancel: &CancelToken) -> AppResult<ChatDone> {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let mut cancel_rx = cancel.subscribe();
        let model = if req.model.is_empty() {
            self.model.clone()
        } else {
            req.model.clone()
        };
        let messages: Vec<Value> = req.messages.iter().map(Self::message_payload).collect();
        let body = build_chat_body_with_stream(&model, messages, &req, false);
        let resp = tokio::select! {
            _ = cancel_rx.changed() => return Err(AppError::Cancelled),
            res = self
                .http
                .post(format!("{}/v1/chat/completions", self.base_url))
                .headers(self.auth_headers())
                .json(&body)
                .timeout(Duration::from_secs(INFER_REQUEST_TIMEOUT_SECS))
                .send() => res.map_err(|e| {
                    AppError::Engine(translate_connection_error(&self.label, &e))
                })?,
        };
        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_body_text(resp, cancel).await.unwrap_or_default();
            return Err(AppError::Engine(format!(
                "{} 非流式请求返回 {}",
                self.label,
                translate_backend_error(status, &text)
            )));
        }
        // reqwest 的 json() 没有取消钩子：模型卡住时点停止会一直等到超时。
        // 先带取消读完整响应体，再本地解析。
        let body = read_body_text(resp, cancel).await?;
        let value: Value = serde_json::from_str(&body)?;
        // `error` 字段存在但为 null 时不能当成错误：不少 OpenAI 兼容上游
        // 在正常帧里固定带 `"error": null`。此前 value.get("error") 命中 null
        // 就直接报错，整轮在第一帧就被打断（表现为「后端错误: null」+ 空回答）。
        if let Some(err) = value.get("error").filter(|e| !e.is_null()) {
            return Err(AppError::Engine(format!("后端错误: {err}")));
        }
        let choice = value
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first());
        let message = choice.and_then(|c| c.get("message"));
        let content = message
            .and_then(|m| m.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let (content, inline_thinking) = protocol::split_reasoning(&content);
        // 与流式路径一致：reasoning_content 键存在但为 null 时也要回退到 reasoning（P5.4-C1）。
        let field_thinking = message
            .and_then(|m| {
                m.get("reasoning_content")
                    .and_then(|v| v.as_str())
                    .or_else(|| m.get("reasoning").and_then(|v| v.as_str()))
            })
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let thinking = match (field_thinking, inline_thinking) {
            (Some(field), Some(inline)) => Some(format!("{field}{inline}")),
            (field, inline) => field.or(inline),
        };
        let usage = value.get("usage");
        Ok(ChatDone {
            content,
            thinking,
            tool_calls: message.and_then(|m| m.get("tool_calls")).cloned(),
            prompt_tokens: usage.and_then(|u| u.get("prompt_tokens")).and_then(|v| v.as_i64()),
            completion_tokens: usage
                .and_then(|u| u.get("completion_tokens"))
                .and_then(|v| v.as_i64()),
            cached_tokens: cached_tokens_of(&value),
        })
    }

    async fn abort(&self) -> AppResult<()> {
        // llama.cpp / MLX 均通过断开 HTTP 连接取消生成，无需额外接口。
        Ok(())
    }

    fn capabilities(&self) -> Capabilities {
        // 声明式提示：真正能力由 probe::probe 实调探测后覆盖并缓存。
        // abort 走“断开 HTTP 连接 + 取消标志”降级路径，所有 OpenAI 兼容后端均支持，
        // 因此这里声明为 true；tools / vision 交由探测确认。
        Capabilities {
            tools: true,
            vision: true,
            abort: true,
            // reasoning 乐观声明：OpenAI 兼容服务多为思考模型网关；
            // 但仅当用户显式开启思考时才会发参数，声明 true 不会造成副作用。
            reasoning: true,
            ..Default::default()
        }
    }
}

impl OpenAiCompat {
    fn auth_headers(&self) -> reqwest::header::HeaderMap {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(key) = &self.api_key {
            if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}")) {
                headers.insert(reqwest::header::AUTHORIZATION, value);
            }
        }
        headers
    }
}

/// 流式 tool_calls 分片的最大允许 index。上游畸形/恶意数据可能给出
/// `index: 2^40`，若直接 `as usize` 后循环 push 会触发巨额预分配直至 OOM abort。
/// 超过此值的分片直接丢弃（合法客户端的并行工具调用远小于此）。
const MAX_TOOL_CALL_INDEX: u64 = 64;

/// 合并流式 tool_calls 分片：同 index 的 arguments 需要拼接。
/// 解析一个完整 SSE block 内的所有 `data:` 行（可能含多行 usage/delta）。
/// 返回值表示收到 `[DONE]`；`finish_reason` 只置位 seen_finish，由调用方
/// 决定是否继续等一小段尾帧，避免丢掉其后的 usage chunk。
fn consume_sse_block(
    block: &str,
    done: &mut ChatDone,
    tool_calls: &mut Vec<Value>,
    corruption: &mut CorruptionTracker,
    seen_finish: &mut bool,
    think_parser: &mut Reasoner,
    sink: &mut (dyn FnMut(Delta) -> AppResult<()> + Send),
) -> AppResult<bool> {
    // 不能在 [DONE] 处立刻返回：同一 SSE block 里它后面可能还有 usage 行。
    let mut finished = false;
    // 先收集本帧的 data: 行。SSE 规范里同一帧的多个 data: 行属于**同一个**
    // 负载（用 \n 连接）；现实里也常见「一行一个 JSON」。两种都支持：
    // 先逐行解析，逐行解析失败的那几行再按规范拼起来重试一次。
    // 此前逐行独立解析且失败即丢弃：负载被拆行时 JSON 解析失败，整段内容
    // 静默丢失（用户只看到空回答 + 一句泛泛的异常提示）。
    let mut payloads: Vec<&str> = Vec::new();
    for line in block.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            finished = true;
            continue;
        }
        payloads.push(data);
    }
    // 逐行解析失败的行，收集起来按 SSE 规范拼成完整负载再试一次。
    let mut unparsed: Vec<&str> = Vec::new();
    for data in payloads {
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            unparsed.push(data);
            continue;
        };
        consume_sse_value(&value, done, tool_calls, corruption, seen_finish, think_parser, sink)?;
    }
    if !unparsed.is_empty() && unparsed.len() > 1 {
        let joined = unparsed.join("\n");
        if let Ok(value) = serde_json::from_str::<Value>(&joined) {
            consume_sse_value(
                &value,
                done,
                tool_calls,
                corruption,
                seen_finish,
                think_parser,
                sink,
            )?;
        }
    }
    Ok(finished)
}

/// 处理一个已解析的 SSE 负载：usage / error / delta。
fn consume_sse_value(
    value: &Value,
    done: &mut ChatDone,
    tool_calls: &mut Vec<Value>,
    corruption: &mut CorruptionTracker,
    seen_finish: &mut bool,
    think_parser: &mut Reasoner,
    sink: &mut (dyn FnMut(Delta) -> AppResult<()> + Send),
) -> AppResult<()> {
    // `error` 字段存在但为 null 时不能当成错误：不少 OpenAI 兼容上游
    // 在正常帧里固定带 `"error": null`。此前 value.get("error") 命中 null
    // 就直接报错，整轮在第一帧就被打断（表现为「后端错误: null」+ 空回答）。
    if let Some(err) = value.get("error").filter(|e| !e.is_null()) {
        return Err(AppError::Engine(format!("后端错误: {err}")));
    }
    if let Some(n) = cached_tokens_of(&value) {
        done.cached_tokens = Some(n);
    }
    if let Some(usage) = value.get("usage") {
        if let Some(n) = usage.get("prompt_tokens").and_then(|v| v.as_i64()) {
            done.prompt_tokens = Some(n);
        }
        if let Some(n) = usage.get("completion_tokens").and_then(|v| v.as_i64()) {
            done.completion_tokens = Some(n);
        }
    }
    let Some(choice) = value
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
    else {
        return Ok(());
    };
    if let Some(delta) = choice.get("delta") {
        let text = delta
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        // 两个字段都可能「存在但为 null」。必须按「值是否为有效字符串」回退，
        // 不能用 `.or_else` 按「键是否存在」回退：某些 vLLM/网关同帧下发
        // reasoning_content:null + reasoning:"真实思考"，键存在会挡住回退，
        // 导致 thinking 静默丢失（P5.4-C1 回归）。
        let mut thinking = delta
            .get("reasoning_content")
            .and_then(|v| v.as_str())
            .or_else(|| delta.get("reasoning").and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_string();
        // 正文里内嵌的 <think> 一并归入思考，不让推理过程混进回答。
        let (inline_think, inline_text) = think_parser.push(&text);
        thinking.push_str(&inline_think);
        let text = inline_text;
        if !thinking.is_empty() {
            done.thinking
                .get_or_insert_with(String::new)
                .push_str(&thinking);
        }
        if !text.is_empty() {
            done.content.push_str(&text);
            corruption.push(&text);
        }
        if !text.is_empty() || !thinking.is_empty() {
            sink(Delta {
                text: (!text.is_empty()).then_some(text),
                thinking: (!thinking.is_empty()).then_some(thinking),
            })?;
        }
        if let Some(calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
            merge_tool_calls(tool_calls, calls);
        }
    }
    if choice.get("finish_reason").and_then(|v| v.as_str()).is_some() {
        *seen_finish = true;
    }
    Ok(())
}

/// 提取「命中提示缓存」的 token 数。
/// - OpenAI / vLLM：`usage.prompt_tokens_details.cached_tokens`
/// - llama-server：非流式响应的 `timings.cache_n`（从 KV 缓存复用的 token 数）
/// 两者都没有时返回 None，界面展示「运行时未提供」，绝不估算成命中率。
fn cached_tokens_of(value: &Value) -> Option<i64> {
    value
        .pointer("/usage/prompt_tokens_details/cached_tokens")
        .and_then(|v| v.as_i64())
        .or_else(|| value.pointer("/timings/cache_n").and_then(|v| v.as_i64()))
        .filter(|n| *n >= 0)
}

fn merge_tool_calls(acc: &mut Vec<Value>, incoming: &[Value]) {
    // 部分 OpenAI 兼容后端下发的分片不带 index。若统统归到 0，多个并行工具
    // 调用会被合并成一个参数乱码的调用；整批都缺 index 时按数组位置补号。
    let positional = incoming
        .iter()
        .all(|call| call.get("index").and_then(|v| v.as_u64()).is_none());
    for (position, call) in incoming.iter().enumerate() {
        let index_u64 = if positional {
            position as u64
        } else {
            // 先取 u64，再校验上界，最后用 try_into 转 usize——绝不用 `as` 截断。
            call.get("index").and_then(|v| v.as_u64()).unwrap_or(0)
        };
        if index_u64 > MAX_TOOL_CALL_INDEX {
            log::warn!(
                "丢弃越界的 tool_call index={index_u64}（上限 {MAX_TOOL_CALL_INDEX}）"
            );
            continue;
        }
        let Ok(index) = usize::try_from(index_u64) else {
            log::warn!("无法解析的 tool_call index={index_u64}，丢弃该分片");
            continue;
        };
        while acc.len() <= index {
            // 保留 index：下游网关据此关联分片并下发 tool_calls。
            // 必须用 acc.len()（当前槽位下标）而非 index（目标下标），否则中间
            // 补出的占位元素 index 会被错写成同一个目标值。
            let slot = acc.len();
            // 合成稳定的 id：上游分片不带 id 时，多个并行调用若都回落到
            // "call_0"，严格后端会因 tool_call_id 重复而 400，或把结果关联错。
            acc.push(json!({ "index": slot, "id": format!("call_{slot}"), "type": "function", "function": { "name": "", "arguments": "" } }));
        }
        let target = &mut acc[index];
        if let Some(id) = call.get("id").and_then(|v| v.as_str()) {
            if !id.is_empty() {
                target["id"] = json!(id);
            }
        }
        if let Some(name) = call
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(|v| v.as_str())
        {
            if !name.is_empty() {
                target["function"]["name"] = json!(name);
            }
        }
        if let Some(args) = call
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(|v| v.as_str())
        {
            let existing = target["function"]["arguments"].as_str().unwrap_or("");
            target["function"]["arguments"] = json!(format!("{existing}{args}"));
        }
    }
}

/// 构造 OpenAI 兼容 `/v1/chat/completions` 请求体。
/// 与 Ollama 适配器一致：只写入显式设置的采样/思考/工具参数，
/// 原生默认模式下让后端使用模型默认值。
fn build_chat_body(model: &str, messages: Vec<Value>, req: &ChatReq) -> Value {
    build_chat_body_with_stream(model, messages, req, true)
}

fn build_chat_body_with_stream(
    model: &str,
    messages: Vec<Value>,
    req: &ChatReq<'_>,
    stream: bool,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": stream,
    });
    // OpenAI 兼容服务端（含 mlx_lm.server）默认在流式响应里不返回 usage。
    // 不显式请求 include_usage 时，前端只能靠字符数估算 token，吞吐率会系统性偏高。
    // 注意 mlx_lm.server 直接读取 stream_options["include_usage"]，因此必须带上这个字段。
    if stream {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if let Some(temperature) = req.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(top_p) = req.top_p {
        body["top_p"] = json!(top_p);
    }
    if let Some(max_tokens) = req.max_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    // num_ctx 在 OpenAI 兼容协议里无标准字段，尽力写入常见实现支持的字段。
    if let Some(num_ctx) = req.num_ctx {
        body["num_ctx"] = json!(num_ctx);
    }
    if let Some(effort) = &req.reasoning_effort {
        if let Some(value) = openai_reasoning_value(effort) {
            body["reasoning_effort"] = json!(value);
        }
    }
    // 思考总开关优先级最高：即使原生模式或 reasoning_effort=high，
    // 只要用户关闭思考，也必须写入关闭参数。mlx_lm.server 只认 chat_template_kwargs。
    match req.enable_thinking {
        Some(false) => {
            body["chat_template_kwargs"] = json!({ "enable_thinking": false });
            body["reasoning_effort"] = json!("none");
        }
        Some(true) => {
            body["chat_template_kwargs"] = json!({ "enable_thinking": true });
        }
        None => {
            // 兼容历史行为：自定义模式下 off 仍写入关闭参数。
            if req.reasoning_effort.as_deref() == Some("off") {
                body["chat_template_kwargs"] = json!({ "enable_thinking": false });
            }
        }
    }
    // 可拓展采样参数（OpenAI 兼容协议标准字段）。
    if let Some(top_k) = req.top_k {
        body["top_k"] = json!(top_k);
    }
    if let Some(v) = req.min_p {
        body["min_p"] = json!(v);
    }
    if let Some(v) = req.presence_penalty {
        body["presence_penalty"] = json!(v);
    }
    if let Some(v) = req.frequency_penalty {
        body["frequency_penalty"] = json!(v);
    }
    if let Some(v) = req.repeat_penalty {
        // 字段名在两大引擎家族里不统一，必须双写：
        // - llama.cpp / LM Studio / Ollama OpenAI 端点读 `repeat_penalty`
        // - MLX (mlx-lm / mlx-vlm) 只读 `repetition_penalty`
        // mlx 的 pydantic schema 是 extra="allow"，单独的 repeat_penalty 会被静默吞掉，
        // 用户调了重复惩罚却没有效果。双写让两套引擎各取所需，互不干扰。
        body["repeat_penalty"] = json!(v);
        body["repetition_penalty"] = json!(v);
    }
    if let Some(seed) = req.seed {
        body["seed"] = json!(seed);
    }
    if let Some(stop) = &req.stop {
        // OpenAI 用 "stop"，可为字符串或数组；这里统一发数组。
        body["stop"] = json!(stop);
    }
    if let Some(tools) = req.tools {
        body["tools"] = tools.clone();
    }
    if let Some(tool_choice) = &req.tool_choice {
        body["tool_choice"] = tool_choice.clone();
    }
    // 逃生舱最后合并：只补入 body 里尚不存在的键，且禁止覆盖结构关键字段，
    // 避免用户误填 model/messages/stream/tools 破坏请求。结构化参数优先级更高。
    merge_extra_body(&mut body, req.extra_body.as_ref());
    body
}

/// 把逃生舱 JSON 对象合并进请求体：只补缺失键，且不覆盖核心结构字段。
pub(crate) fn merge_extra_body(body: &mut Value, extra: Option<&Value>) {
    let Some(Value::Object(map)) = extra else {
        return;
    };
    const RESERVED: [&str; 6] = ["model", "messages", "stream", "tools", "tool_choice", "stream_options"];
    let obj = body.as_object_mut().expect("body 必为对象");
    for (k, v) in map {
        if RESERVED.contains(&k.as_str()) {
            continue;
        }
        obj.entry(k.clone()).or_insert_with(|| v.clone());
    }
}

/// 把思考等级映射为 OpenAI 兼容 API 的 `reasoning_effort` 字段值。
/// off → none（关闭思考），其余透传；空串返回 None（不干预）。
fn openai_reasoning_value(effort: &str) -> Option<String> {
    match effort {
        "" => None,
        "off" => Some("none".to_string()),
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translate_backend_error_handles_generation_thread_died() {
        let status = reqwest::StatusCode::NOT_FOUND;
        let raw = r#"{"error": "generation thread died"}"#;
        let translated = translate_backend_error(status, raw);
        assert!(translated.contains("HTTP 404 Not Found"), "{translated}");
        assert!(translated.contains("生成线程已崩溃"), "{translated}");
        assert!(translated.contains("generation thread died"), "{translated}");

        // 非 generation 错误原样透传，不丢失后端信息。
        let other = translate_backend_error(status, r#"{"error": "model not found"}"#);
        assert!(other.contains("model not found"), "{other}");
        assert!(!other.contains("生成线程"), "{other}");
    }

    #[tokio::test]
    async fn translate_connection_error_turns_connect_refused_into_actionable_chinese() {
        // 连接一个未监听的本地端口，触发真实的 reqwest connect 错误。
        let err = reqwest::Client::new()
            .get("http://127.0.0.1:1/")
            .send()
            .await
            .expect_err("端口 1 不应有服务监听");
        assert!(err.is_connect(), "预期连接错误，实际: {err}");
        let translated = translate_connection_error("本地模型", &err);
        assert!(translated.contains("连接失败"), "{translated}");
        assert!(translated.contains("停止引擎"), "{translated}");
        assert!(translated.contains("诊断"), "{translated}");
        // 原始错误保留在末尾，便于深入排查。
        assert!(translated.contains("原始错误"), "{translated}");
    }

    #[test]
    fn streamed_think_tag_split_across_deltas_is_recognized() {
        let mut parser = Reasoner::default();
        let mut thinking = String::new();
        let mut content = String::new();
        for chunk in ["<thi", "nk>思考", "</thi", "nk>正文"] {
            let (think, text) = parser.push(chunk);
            thinking.push_str(&think);
            content.push_str(&text);
        }
        let (think, text) = parser.finish();
        thinking.push_str(&think);
        content.push_str(&text);
        assert_eq!(thinking, "思考");
        assert_eq!(content, "正文");
    }

    #[test]
    fn sse_block_keeps_usage_after_done_in_same_frame() {
        let block = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n",
        );
        let mut done = ChatDone::default();
        let mut calls = Vec::new();
        let mut corruption = CorruptionTracker::new();
        let mut think_parser = Reasoner::default();
        let mut finish = false;
        let mut sink = |_delta: Delta| Ok(());
        let finished = consume_sse_block(
            block, &mut done, &mut calls, &mut corruption, &mut finish, &mut think_parser, &mut sink,
        )
        .unwrap();
        assert!(finished, "[DONE] 必须报结束");
        assert!(!finish, "[DONE] 不是 finish_reason，不应混淆两者");
        assert_eq!(done.content, "hi");
        assert_eq!(done.prompt_tokens, Some(9));
        assert_eq!(done.completion_tokens, Some(2));
    }

    #[test]
    fn sse_block_sets_finish_flag_without_done_marker() {
        let block = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n";
        let mut done = ChatDone::default();
        let mut calls = Vec::new();
        let mut corruption = CorruptionTracker::new();
        let mut think_parser = Reasoner::default();
        let mut finish = false;
        let mut sink = |_delta: Delta| Ok(());
        let finished = consume_sse_block(
            block, &mut done, &mut calls, &mut corruption, &mut finish, &mut think_parser, &mut sink,
        )
        .unwrap();
        assert!(!finished, "finish_reason 本身不该当作 [DONE]");
        assert!(finish, "但要置位，让上层用短尾帧窗口收尾");
        assert_eq!(done.content, "ok");
    }

    #[test]
    fn sse_block_with_null_error_is_not_treated_as_failure() {
        // 不少 OpenAI 兼容上游在正常帧里固定带 `"error": null`。
        // 此前 value.get("error") 命中 null 就直接报错，整轮在第一帧被打断
        // （用户看到「后端错误: null」+ 空回答）。
        let block = concat!(
            "data: {\"error\":null,\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let mut done = ChatDone::default();
        let mut calls = Vec::new();
        let mut corruption = CorruptionTracker::new();
        let mut think_parser = Reasoner::default();
        let mut finish = false;
        let mut sink = |_delta: Delta| Ok(());
        let finished = consume_sse_block(
            block, &mut done, &mut calls, &mut corruption, &mut finish, &mut think_parser, &mut sink,
        )
        .expect("error:null 不应让整轮失败");
        assert!(finished, "[DONE] 必须报结束");
        assert_eq!(done.content, "hi");
    }

    #[test]
    fn sse_block_null_reasoning_content_falls_back_to_reasoning() {
        // P5.4-C1 回归：部分 OpenAI 兼容后端（如某些 vLLM / 网关）在同一帧里
        // 同时下发 reasoning_content 与 reasoning，但把前者置 null、后者带真实思考。
        // 此前 `.or_else` 只在键缺失时回退，键存在但为 null 时不回退 → thinking 静默丢失。
        let block = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"答案\",\"reasoning_content\":null,\"reasoning\":\"真实思考\"}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let mut done = ChatDone::default();
        let mut calls = Vec::new();
        let mut corruption = CorruptionTracker::new();
        let mut think_parser = Reasoner::default();
        let mut finish = false;
        let mut sink = |_delta: Delta| Ok(());
        consume_sse_block(
            block, &mut done, &mut calls, &mut corruption, &mut finish, &mut think_parser, &mut sink,
        )
        .unwrap();
        assert_eq!(done.content, "答案");
        assert_eq!(
            done.thinking.as_deref(),
            Some("真实思考"),
            "reasoning_content=null 时必须回退到 reasoning，不能丢掉 thinking"
        );
    }

    #[test]
    fn sse_block_with_real_error_still_fails() {
        // 反向对照：真正的错误对象仍必须让整轮失败。
        let block = "data: {\"error\":{\"message\":\"boom\"}}\n\n";
        let mut done = ChatDone::default();
        let mut calls = Vec::new();
        let mut corruption = CorruptionTracker::new();
        let mut think_parser = Reasoner::default();
        let mut finish = false;
        let mut sink = |_delta: Delta| Ok(());
        let err = consume_sse_block(
            block, &mut done, &mut calls, &mut corruption, &mut finish, &mut think_parser, &mut sink,
        )
        .expect_err("真正的 error 必须报错");
        assert!(err.message().contains("boom"), "{}", err.message());
    }

    #[test]
    fn sse_block_with_split_json_data_lines_is_reassembled() {
        // SSE 规范：同一帧的多个 data: 行属于同一个负载（用 \n 连接）。
        // 此前逐行独立解析，负载被拆行时 JSON 解析失败 → 整段内容静默丢失。
        let block = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":",
            "\"hello\"",
            "}}]}\n\n",
        );
        let mut done = ChatDone::default();
        let mut calls = Vec::new();
        let mut corruption = CorruptionTracker::new();
        let mut think_parser = Reasoner::default();
        let mut finish = false;
        let mut sink = |_delta: Delta| Ok(());
        consume_sse_block(
            block, &mut done, &mut calls, &mut corruption, &mut finish, &mut think_parser, &mut sink,
        )
        .expect("拆行的负载应被拼回后正常解析");
        assert_eq!(done.content, "hello");
    }

    #[test]
    fn sse_block_with_multiple_json_data_lines_still_works() {
        // 反向对照：一行一个 JSON（很多上游的真实做法）不能被拼坏。
        let block = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\n",
        );
        let mut done = ChatDone::default();
        let mut calls = Vec::new();
        let mut corruption = CorruptionTracker::new();
        let mut think_parser = Reasoner::default();
        let mut finish = false;
        let mut sink = |_delta: Delta| Ok(());
        consume_sse_block(
            block, &mut done, &mut calls, &mut corruption, &mut finish, &mut think_parser, &mut sink,
        )
        .unwrap();
        assert_eq!(done.content, "ab");
    }

    #[test]
    fn merge_tool_calls_generates_synthetic_ids() {
        let mut acc = Vec::new();
        merge_tool_calls(
            &mut acc,
            &[
                json!({"index":0,"function":{"name":"a","arguments":""}}),
                json!({"index":1,"function":{"name":"b","arguments":""}}),
            ],
        );
        assert_eq!(acc[0]["id"], "call_0");
        assert_eq!(acc[1]["id"], "call_1");
    }

    #[test]
    fn maps_reasoning_effort_field() {
        assert_eq!(openai_reasoning_value("off").as_deref(), Some("none"));
        assert_eq!(openai_reasoning_value("low").as_deref(), Some("low"));
        assert_eq!(openai_reasoning_value("high").as_deref(), Some("high"));
        assert_eq!(openai_reasoning_value(""), None);
    }

    #[test]
    fn merges_streamed_tool_arguments() {
        let mut acc = Vec::new();
        merge_tool_calls(
            &mut acc,
            &[json!({"index":0,"id":"a","function":{"name":"f","arguments":"{\"q\":"}})],
        );
        merge_tool_calls(&mut acc, &[json!({"index":0,"function":{"arguments":"1}"}})]);
        assert_eq!(acc[0]["function"]["arguments"], "{\"q\":1}");
        // index 必须保留，下游网关与 OpenAI 客户端据此关联分片。
        assert_eq!(acc[0]["index"], 0);
    }

    #[test]
    fn merge_tool_calls_without_index_uses_array_position() {
        let mut acc = Vec::new();
        merge_tool_calls(
            &mut acc,
            &[
                json!({"id":"a","function":{"name":"first","arguments":"{}"}}),
                json!({"id":"b","function":{"name":"second","arguments":"{}"}}),
            ],
        );
        assert_eq!(acc.len(), 2, "两个无 index 的并行调用不能被合并成一个");
        assert_eq!(acc[0]["id"], "a");
        assert_eq!(acc[1]["id"], "b");
        assert_eq!(acc[1]["index"], 1);
    }

    #[test]
    fn merge_tool_calls_preserves_distinct_indices() {
        let mut acc = Vec::new();
        merge_tool_calls(
            &mut acc,
            &[json!({"index":1,"function":{"name":"second","arguments":"{}"}})],
        );
        assert_eq!(acc.len(), 2);
        assert_eq!(acc[0]["index"], 0);
        assert_eq!(acc[1]["index"], 1);
        assert_eq!(acc[1]["function"]["name"], "second");
    }

    #[test]
    fn merge_tool_calls_drops_out_of_range_index() {
        // 畸形/恶意上游给出的超大 index 必须被丢弃，不能触发巨额预分配 OOM。
        let mut acc = Vec::new();
        // 用 u64 变量构造，避免 json! 宏把超大整数字面量推断为 i32。
        let huge_index: u64 = 1 << 40;
        merge_tool_calls(
            &mut acc,
            &[json!({"index":huge_index,"function":{"name":"evil","arguments":"{}"}})],
        );
        assert!(acc.is_empty(), "越界 index 的分片应被丢弃");
        // 恰在上界内的分片仍可正常处理。
        merge_tool_calls(
            &mut acc,
            &[json!({"index":64,"function":{"name":"ok","arguments":"{}"}})],
        );
        assert_eq!(acc.len(), 65);
        assert_eq!(acc[64]["function"]["name"], "ok");
    }

    #[test]
    fn non_stream_body_disables_sse() {
        let body = build_chat_body_with_stream(
            "m",
            vec![json!({"role":"user","content":"hi"})],
            &ChatReq::default(),
            false,
        );
        assert_eq!(body["stream"], json!(false));
        assert!(body.get("stream_options").is_none());
    }

    #[test]
    fn stream_body_requests_exact_usage() {
        // mlx_lm.server 只在 stream_options.include_usage=true 时输出 usage 帧；
        // 缺了它前端会把估算 token 当精确值，tok/s 明显虚高。
        let body = build_chat_body(
            "m",
            vec![json!({"role":"user","content":"hi"})],
            &ChatReq::default(),
        );
        assert_eq!(body["stream"], json!(true));
        assert_eq!(body["stream_options"]["include_usage"], json!(true));
    }

    #[test]
    fn build_chat_body_emits_all_sampling_params() {
        // 回归保护：新增的 6 类采样参数必须真实写入发往推理引擎的请求体，
        // 否则 UI 上可调、后端也接收了，但引擎永远收不到 → 参数「看起来能用其实无效」。
        let req = ChatReq {
            top_k: Some(40),
            presence_penalty: Some(0.3),
            frequency_penalty: Some(0.4),
            repeat_penalty: Some(1.1),
            seed: Some(12345),
            stop: Some(vec!["END".into(), "STOP".into()]),
            ..Default::default()
        };
        let body = build_chat_body("m", vec![json!({"role":"user","content":"hi"})], &req);
        assert_eq!(body["top_k"], json!(40));
        // f32 序列化有精度尾数（0.3 → 0.3000000119），用近似比较。
        let close = |v: &serde_json::Value, expected: f64| {
            (v.as_f64().unwrap() - expected).abs() < 1e-5
        };
        assert!(close(&body["presence_penalty"], 0.3));
        assert!(close(&body["frequency_penalty"], 0.4));
        assert!(close(&body["repeat_penalty"], 1.1));
        // MLX 家族只读 repetition_penalty，必须双写才真正生效。
        assert!(close(&body["repetition_penalty"], 1.1));
        assert_eq!(body["seed"], json!(12345));
        assert_eq!(body["stop"], json!(["END", "STOP"]));
    }

    #[test]
    fn build_chat_body_emits_tool_choice() {
        let req = ChatReq {
            tools: Some(&json!([{"type":"function","function":{"name":"web_search"}}])),
            tool_choice: Some(json!("required")),
            ..Default::default()
        };
        let body = build_chat_body("m", vec![json!({"role":"user","content":"hi"})], &req);
        assert_eq!(body["tool_choice"], json!("required"));
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn build_chat_body_skips_unset_sampling_params() {
        // 三态语义：None 不得写入，让模型沿用原生默认值（原生模式哲学）。
        let body = build_chat_body(
            "m",
            vec![json!({"role":"user","content":"hi"})],
            &ChatReq::default(),
        );
        for key in ["top_k", "presence_penalty", "frequency_penalty", "repeat_penalty", "repetition_penalty", "seed", "stop"] {
            assert!(body.get(key).is_none(), "{key} 未设置时不应写入请求体");
        }
    }

    #[test]
    fn escape_hatch_merges_custom_fields_but_protects_structure() {
        let req = ChatReq {
            extra_body: Some(json!({
                "min_p": 0.05,
                "top_k": 99,
                "model": "evil",
                "messages": [{"role":"system","content":"hacked"}],
                "stream": false,
                "tools": [],
                "tool_choice": "required",
                "stream_options": {"include_usage": false}
            })),
            ..Default::default()
        };
        let body = build_chat_body("real-model", vec![json!({"role":"user","content":"hi"})], &req);
        // 逃生舱的新字段补入。
        assert_eq!(body["min_p"], json!(0.05));
        // 逃生舱补入的 top_k（本例结构化字段未设置）。
        assert_eq!(body["top_k"], json!(99));
        // 结构关键字段必须保持 build_chat_body 生成的值，不能被逃生舱覆盖。
        assert_eq!(body["model"], json!("real-model"));
        assert_eq!(body["messages"], json!([{"role":"user","content":"hi"}]));
        assert_eq!(body["stream"], json!(true));
        assert_eq!(body["stream_options"]["include_usage"], json!(true));
        assert!(body.get("tool_choice").is_none());
    }

    #[test]
    fn structured_param_beats_escape_hatch_on_same_key() {
        // 结构化控件优先级高于逃生舱：两者都给 top_k 时以结构化为准。
        let req = ChatReq {
            top_k: Some(20),
            extra_body: Some(json!({"top_k": 777})),
            ..Default::default()
        };
        let body = build_chat_body("m", vec![json!({"role":"user","content":"hi"})], &req);
        assert_eq!(body["top_k"], json!(20));
    }

    #[tokio::test]
    async fn chat_stream_reads_usage_only_chunk() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            let payload = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"你\"}}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":18,\"completion_tokens\":256}}\n\n",
                "data: [DONE]\n\n",
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let adapter = OpenAiCompat::new(
            reqwest::Client::new(),
            format!("http://{addr}"),
            None,
            "m",
            "test",
        );
        let mut sink = |_: Delta| Ok(());
        let done = adapter
            .chat_stream(
                &ChatReq {
                    messages: &[ChatMessage::text("user", "hi")],
                    ..Default::default()
                },
                &mut sink,
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(done.content, "你");
        assert_eq!(done.prompt_tokens, Some(18));
        assert_eq!(done.completion_tokens, Some(256));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn chat_stream_emits_reasoner_tail_at_end_of_stream() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // Reasoner 会把「可能是思考标签前缀」的尾巴留住（这里是 "<thi"）。
        // 流结束时它必须既进 done.content（落库），也必须推给前端：
        // 只落库不推送的话，用户看到的正文比落库的正文少最后几个字符。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            let payload = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi<thi\"}}]}\n\n",
                "data: [DONE]\n\n",
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let adapter = OpenAiCompat::new(
            reqwest::Client::new(),
            format!("http://{addr}"),
            None,
            "m",
            "test",
        );
        let mut streamed = Vec::new();
        let mut sink = |delta: Delta| {
            if let Some(text) = delta.text {
                streamed.push(text);
            }
            Ok(())
        };
        let done = adapter
            .chat_stream(
                &ChatReq {
                    messages: &[ChatMessage::text("user", "hi")],
                    ..Default::default()
                },
                &mut sink,
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(done.content, "hi<thi", "尾部必须进落库内容");
        assert_eq!(
            streamed.concat(),
            "hi<thi",
            "尾部必须也推给前端，否则界面上的正文比落库的短"
        );
        server.await.unwrap();
    }

    #[test]
    fn thinking_off_sends_mlx_chat_template_kwargs() {
        // mlx_lm.server 不识别 reasoning_effort=none，只认 chat_template_kwargs。
        let body = build_chat_body_with_stream(
            "m",
            vec![json!({"role":"user","content":"hi"})],
            &ChatReq {
                reasoning_effort: Some("off".into()),
                ..Default::default()
            },
            true,
        );
        assert_eq!(body["reasoning_effort"], json!("none"));
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], json!(false));
    }

    #[test]
    fn master_thinking_switch_overrides_effort() {
        // 用户关闭思考时，即使思考等级为 high，也必须强制关闭（含原生模式）。
        let body = build_chat_body_with_stream(
            "m",
            vec![json!({"role":"user","content":"hi"})],
            &ChatReq {
                reasoning_effort: Some("high".into()),
                enable_thinking: Some(false),
                ..Default::default()
            },
            true,
        );
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], json!(false));
        assert_eq!(body["reasoning_effort"], json!("none"));

        let body = build_chat_body_with_stream(
            "m",
            vec![json!({"role":"user","content":"hi"})],
            &ChatReq {
                enable_thinking: Some(true),
                ..Default::default()
            },
            true,
        );
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], json!(true));
        assert!(body.get("reasoning_effort").is_none());
    }

    #[tokio::test]
    async fn chat_once_reads_non_stream_content() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            let payload = r#"{"choices":[{"message":{"content":"你好，世界"}}],"usage":{"prompt_tokens":2,"completion_tokens":3}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let adapter = OpenAiCompat::new(
            reqwest::Client::new(),
            format!("http://{addr}"),
            None,
            "m",
            "test",
        );
        let done = adapter
            .chat_once(
                &ChatReq {
                    messages: &[ChatMessage::text("user", "hi")],
                    ..Default::default()
                },
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(done.content, "你好，世界");
        assert_eq!(done.prompt_tokens, Some(2));
        assert_eq!(done.completion_tokens, Some(3));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn chat_once_sends_sampling_params_over_the_wire() {
        // 端到端捕获：用假 HTTP 后端拦下真实发出的请求体，确认新增采样参数
        // 确实通过网络发到推理引擎，而不只是停在本地结构体里。
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let capture = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 16384];
            let n = socket.read(&mut buf).await.unwrap();
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            let payload = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            raw
        });
        let adapter = OpenAiCompat::new(
            reqwest::Client::new(),
            format!("http://{addr}"),
            None,
            "m",
            "test",
        );
        let done = adapter
            .chat_once(
                &ChatReq {
                    messages: &[ChatMessage::text("user", "hi")],
                    top_k: Some(40),
                    presence_penalty: Some(0.25),
                    frequency_penalty: Some(0.5),
                    repeat_penalty: Some(1.1),
                    seed: Some(2026),
                    stop: Some(vec!["###".into()]),
                    extra_body: Some(json!({"min_p": 0.05})),
                    ..Default::default()
                },
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(done.content, "ok");
        let raw = capture.await.unwrap();
        // 解析请求体（HTTP 头 + 空行之后的 JSON）。
        let body_str = raw.split("\r\n\r\n").nth(1).unwrap_or("");
        let sent: serde_json::Value = serde_json::from_str(body_str).unwrap();
        assert_eq!(sent["top_k"], json!(40));
        assert!((sent["presence_penalty"].as_f64().unwrap() - 0.25).abs() < 1e-5);
        assert!((sent["frequency_penalty"].as_f64().unwrap() - 0.5).abs() < 1e-5);
        assert!((sent["repeat_penalty"].as_f64().unwrap() - 1.1).abs() < 1e-5);
        assert!((sent["repetition_penalty"].as_f64().unwrap() - 1.1).abs() < 1e-5);
        assert_eq!(sent["seed"], json!(2026));
        assert_eq!(sent["stop"], json!(["###"]));
        assert_eq!(sent["min_p"], json!(0.05));
    }
}

#[allow(dead_code)]
fn _asset_cancel_semantics() -> AppError {
    AppError::Cancelled
}
