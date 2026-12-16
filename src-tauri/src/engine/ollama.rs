//! Ollama / LM Studio 适配（M1.5）：主通道 /api/chat。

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

use super::adapter::{
    read_body_text, CancelToken, Capabilities, ChatDone, ChatMessage, ChatReq, CorruptionTracker,
    Delta, DeltaSink, EngineAdapter,
};
use super::stream_decode::Utf8StreamDecoder;

/// 单行 JSON 缓冲上限：上游持续输出无换行的畸形数据时防止内存无限增长。
const MAX_JSON_LINE_BUFFER_BYTES: usize = 8 * 1024 * 1024;

pub struct OllamaAdapter {
    http: reqwest::Client,
    base_url: String,
    model: String,
}

impl OllamaAdapter {
    pub fn new(http: reqwest::Client, base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model: model.into(),
        }
    }

    pub async fn ping(http: &reqwest::Client, base_url: &str) -> bool {
        http.get(format!("{base_url}/api/tags"))
            .timeout(std::time::Duration::from_millis(1200))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    /// 当前驻留内存的模型（`/api/ps`），用于精确卸载，避免整机内存被占用。
    ///
    /// 「查不到」与「没有驻留模型」必须区分开：前者说明 Ollama 没响应，
    /// 这时对外报「已释放 0 个模型、全部成功」就是在骗用户——内存可能压根
    /// 没释放过。
    pub async fn running_models(
        http: &reqwest::Client,
        base_url: &str,
    ) -> AppResult<Vec<String>> {
        let resp = http
            .get(format!("{base_url}/api/ps"))
            .timeout(std::time::Duration::from_millis(1500))
            .send()
            .await
            .map_err(|e| AppError::Engine(format!("查询 Ollama 驻留模型失败：{e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::Engine(format!(
                "查询 Ollama 驻留模型失败（{}）",
                resp.status()
            )));
        }
        let value = resp
            .json::<Value>()
            .await
            .map_err(|e| AppError::Engine(format!("解析 Ollama 驻留模型列表失败：{e}")))?;
        Ok(value
            .get("models")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| {
                        m.get("name")
                            .or_else(|| m.get("model"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// 立即卸载一个驻留模型：`keep_alive: 0` 是 Ollama 官方的卸载方式。
    pub async fn unload_model(
        http: &reqwest::Client,
        base_url: &str,
        model: &str,
    ) -> AppResult<()> {
        if model.trim().is_empty() {
            return Ok(());
        }
        let body = json!({ "model": model, "keep_alive": 0, "prompt": "" });
        let resp = http
            .post(format!("{base_url}/api/generate"))
            .json(&body)
            .timeout(std::time::Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| AppError::Engine(format!("卸载 Ollama 模型失败：{e}")))?;
        // 必须看状态码：此前无论请求成败都返回 Ok(())，于是「停止引擎」
        // 永远显示成功，但权重其实还留在 Ollama 守护进程里，内存没释放。
        // 404 = 模型已经不在驻留列表里，视为已卸载。
        let status = resp.status();
        if status.is_success() || status == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(AppError::Engine(format!(
            "卸载 Ollama 模型失败（{status}）：{}",
            text.trim()
        )))
    }

    /// 卸载全部驻留模型，返回卸载结果。
    ///
    /// 单个模型卸载失败不能中断整轮清扫：否则后面的驻留模型永远不会被卸载，
    /// 而用户看到的还是「已卸载 0 个模型」。失败的逐个记日志，**并一并返回给
    /// 调用方**——只写日志的话，用户点了「停止服务」却看不到权重其实还占着内存。
    pub async fn unload_all(http: &reqwest::Client, base_url: &str) -> AppResult<UnloadReport> {
        let models = Self::running_models(http, base_url).await?;
        let mut report = UnloadReport::default();
        for model in &models {
            match Self::unload_model(http, base_url, model).await {
                Ok(()) => report.unloaded += 1,
                Err(err) => {
                    log::warn!("卸载 Ollama 模型 {model} 失败: {}", err.message());
                    report.failures.push(format!("{model}：{}", err.message()));
                }
            }
        }
        Ok(report)
    }
}

/// 卸载全部驻留模型的结果。
#[derive(Debug, Clone, Default)]
pub struct UnloadReport {
    /// 成功卸载的模型数量。
    pub unloaded: usize,
    /// 卸载失败的模型及原因（用户可见，不能只写日志）。
    pub failures: Vec<String>,
}

/// 把 Ollama 外部服务的连接类错误翻译成中文可操作提示。
/// Ollama 是独立进程，连接失败最常见的原因是服务未启动。
fn translate_ollama_connection(err: &reqwest::Error) -> String {
    if err.is_connect() {
        format!(
            "无法连接 Ollama 服务（11434 端口）。请确认 Ollama 已启动（可运行 `ollama serve`），\
             或到模型库点「启动 Ollama」。原始错误：{err}"
        )
    } else if err.is_timeout() {
        format!("Ollama 响应超时，可能模型仍在加载或推理卡顿。请稍候重试。原始错误：{err}")
    } else {
        format!("Ollama 请求失败：{err}")
    }
}

fn parse_params(size: Option<&str>) -> Option<f64> {
    let text = size?.trim().to_ascii_lowercase();
    let number = text.trim_end_matches('b').trim();
    number.parse::<f64>().ok()
}

fn message_payload(msg: &ChatMessage) -> Value {
    let mut value = json!({ "role": msg.role, "content": msg.content });
    if let Some(images) = &msg.images {
        if !images.is_empty() {
            // Ollama 的 images 字段只接受裸 base64，MIME 由服务端自行探测。
            value["images"] = json!(images.iter().map(|image| &image.data).collect::<Vec<_>>());
        }
    }
    if let Some(calls) = &msg.tool_calls {
        // Ollama 要求 tool_calls[].function.arguments 是 JSON 对象，而内部统一格式
        // （GUI 落库恢复、各协议网关）常存成转义 JSON 字符串。下发前还原成对象，
        // 否则多轮工具调用第二轮起参数解析失败、工具链断裂。
        let normalized = match calls {
            Value::Array(arr) => Value::Array(
                arr.iter()
                    .map(|call| {
                        let mut c = call.clone();
                        if let Some(args) = c.pointer_mut("/function/arguments") {
                            if let Value::String(s) = args {
                                *args = serde_json::from_str::<Value>(s)
                                    .unwrap_or_else(|_| json!({}));
                            }
                        }
                        c
                    })
                    .collect(),
            ),
            other => other.clone(),
        };
        value["tool_calls"] = normalized;
    }
    if let Some(id) = &msg.tool_call_id {
        value["tool_call_id"] = json!(id);
    }
    value
}

/// 解析 Ollama 流式响应的一行 JSON。返回 true 表示上游已给出结束信号。
/// 抽成独立函数是为了 EOF 时能排空最后一段没有换行的残缓冲。
fn consume_ollama_line(
    line: &str,
    done: &mut ChatDone,
    tool_calls: &mut Vec<Value>,
    corruption: &mut CorruptionTracker,
    sink: &mut (dyn FnMut(Delta) -> AppResult<()> + Send),
) -> AppResult<bool> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(false);
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Ok(false);
    };
    if let Some(err) = value.get("error").and_then(|v| v.as_str()) {
        return Err(AppError::Engine(format!("Ollama: {err}")));
    }
    if let Some(message) = value.get("message") {
        let text = message
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let thinking = message
            .get("thinking")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !thinking.is_empty() {
            done.thinking
                .get_or_insert_with(String::new)
                .push_str(&thinking);
        }
        if !text.is_empty() {
            done.content.push_str(&text);
            corruption.push(&text);
        }
        // 空数组不代表有工具调用，且并行调用的分片要累积而非覆盖。
        if let Some(calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
            tool_calls.extend(calls.iter().filter(|c| c.is_object()).cloned());
        }
        if !text.is_empty() || !thinking.is_empty() {
            sink(Delta {
                text: (!text.is_empty()).then_some(text),
                thinking: (!thinking.is_empty()).then_some(thinking),
            })?;
        }
    }
    // byte-level BPE 模型逐 token 输出时，服务端自己会把半个 UTF-8
    // 变成 U+FFFD。继续等完整流没有意义，提前退出让上层走非流式重试。
    if corruption.is_corrupted() {
        return Ok(true);
    }
    if value.get("done").and_then(|v| v.as_bool()).unwrap_or(false) {
        done.prompt_tokens = value.get("prompt_eval_count").and_then(|v| v.as_i64());
        done.completion_tokens = value.get("eval_count").and_then(|v| v.as_i64());
        return Ok(true);
    }
    Ok(false)
}

#[async_trait]
impl EngineAdapter for OllamaAdapter {
    fn label(&self) -> &str {
        "Ollama"
    }

    fn backend(&self) -> &'static str {
        "ollama"
    }

    async fn list_models(&self) -> AppResult<Vec<ModelRecord>> {
        let resp = self
            .http
            .get(format!("{}/api/tags", self.base_url))
            .timeout(Duration::from_secs(INFER_REQUEST_TIMEOUT_SECS))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(AppError::Engine(format!(
                "Ollama 不可用: HTTP {}",
                resp.status()
            )));
        }
        let value: Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(models) = value.get("models").and_then(|v| v.as_array()) {
            for item in models {
                let name = item
                    .get("name")
                    .or_else(|| item.get("model"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let details = item.get("details");
                out.push(ModelRecord {
                    id: format!("ollama:{name}"),
                    source: "ollama".to_string(),
                    path: None,
                    quant: details
                        .and_then(|d| d.get("quantization_level"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    params_b: details
                        .and_then(|d| d.get("parameter_size"))
                        .and_then(|v| v.as_str())
                        .and_then(|s| parse_params(Some(s))),
                    format: details
                        .and_then(|d| d.get("format"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("gguf")
                        .to_string(),
                    size_bytes: item.get("size").and_then(|v| v.as_i64()),
                    sha256: item.get("digest").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    added_at: now_ms(),
                    has_projector: false,
                    repo: None,
                    origin_url: None,
                    name,
                });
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
        let model = if req.model.is_empty() {
            self.model.clone()
        } else {
            req.model.clone()
        };
        let messages: Vec<Value> = req.messages.iter().map(message_payload).collect();
        let body = build_chat_body(&model, messages, &req);

        // 连接阶段也参与取消：服务无响应时点停止无需等待响应头。
        // 用 tokio::time::timeout 只约束 .send()（拿到响应头即止），不能用
        // RequestBuilder::timeout——那会覆盖整个响应体消费、掐断长生成。
        let resp = tokio::select! {
            _ = cancel_rx.changed() => return Err(AppError::Cancelled),
            res = tokio::time::timeout(
                Duration::from_secs(STREAM_FIRST_TOKEN_TIMEOUT_SECS),
                self.http
                    .post(format!("{}/api/chat", self.base_url))
                    .json(&body)
                    .send(),
            ) => match res {
                Ok(res) => res.map_err(|e| AppError::Engine(translate_ollama_connection(&e)))?,
                Err(_) => return Err(AppError::Engine(format!(
                    "Ollama 连接超时（{STREAM_FIRST_TOKEN_TIMEOUT_SECS}秒未收到响应头）"
                ))),
            },
        };
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::Engine(format!(
                "Ollama 返回 HTTP {status}: {}",
                text.chars().take(300).collect::<String>()
            )));
        }

        let mut stream = resp.bytes_stream();
        let first_token_timeout = Duration::from_secs(STREAM_FIRST_TOKEN_TIMEOUT_SECS);
        let idle_timeout = Duration::from_secs(STREAM_IDLE_TIMEOUT_SECS);
        let mut got_token = false;
        let mut decoder = Utf8StreamDecoder::new();
        let mut buffer = String::new();
        let mut done = ChatDone::default();
        let mut corruption = CorruptionTracker::new();
        let mut tool_calls: Vec<Value> = Vec::new();

        'stream: loop {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            // 首 token 空闲期也能立即响应停止：流读取与取消信号竞速。
            // 同时叠加首 token / token 间隔超时，防止引擎半死不活时无限挂起。
            let active_timeout = if got_token { idle_timeout } else { first_token_timeout };
            let chunk = tokio::select! {
                _ = cancel_rx.changed() => return Err(AppError::Cancelled),
                item = tokio::time::timeout(active_timeout, stream.next()) => match item {
                    Ok(Some(chunk)) => {
                        got_token = true;
                        Some(chunk)
                    },
                    Ok(None) => None,
                    Err(_) => return Err(AppError::Engine(format!(
                        "Ollama 流式响应超时（{}秒未收到数据），已中止",
                        active_timeout.as_secs()
                    ))),
                },
            };
            let Some(chunk) = chunk else {
                // 上游最后一行可能没有以换行结尾；不排空就丢掉最后一帧。
                if !buffer.trim().is_empty() {
                    let tail = std::mem::take(&mut buffer);
                    let _ = consume_ollama_line(
                        &tail,
                        &mut done,
                        &mut tool_calls,
                        &mut corruption,
                        &mut *sink,
                    )?;
                }
                break 'stream;
            };
            let chunk = chunk?;
            buffer.push_str(&decoder.push(&chunk));
            if buffer.len() > MAX_JSON_LINE_BUFFER_BYTES {
                return Err(AppError::Engine(format!(
                    "Ollama 流式响应行缓冲超过 {} MiB，判定流已损坏",
                    MAX_JSON_LINE_BUFFER_BYTES / 1024 / 1024
                )));
            }
            while let Some(pos) = buffer.find('\n') {
                // split_off 一次 memcpy 换出这一行；drain(..).collect() 是逐字符
                // 拷贝，在解码热路径上每行都要走一遍。
                let line: String = {
                    let tail = buffer.split_off(pos + 1);
                    std::mem::replace(&mut buffer, tail)
                };
                if consume_ollama_line(
                    &line,
                    &mut done,
                    &mut tool_calls,
                    &mut corruption,
                    &mut *sink,
                )? {
                    break 'stream;
                }
            }
        }
        if !tool_calls.is_empty() {
            done.tool_calls = Some(Value::Array(tool_calls));
        }
        Ok(done)
    }

/// 解析 Ollama 流式响应的一行 JSON。返回 true 表示上游已给出结束信号。
/// 抽成独立函数是为了 EOF 时能排空最后一段没有换行的残缓冲。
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
        let messages: Vec<Value> = req.messages.iter().map(message_payload).collect();
        let body = build_chat_body_with_stream(&model, messages, &req, false);
        let resp = tokio::select! {
            _ = cancel_rx.changed() => return Err(AppError::Cancelled),
            res = self
                .http
                .post(format!("{}/api/chat", self.base_url))
                .json(&body)
                .timeout(Duration::from_secs(INFER_REQUEST_TIMEOUT_SECS))
                .send() => res.map_err(|e| AppError::Engine(translate_ollama_connection(&e)))?,
        };
        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_body_text(resp, cancel).await.unwrap_or_default();
            return Err(AppError::Engine(format!(
                "Ollama 非流式请求返回 HTTP {status}: {}",
                text.chars().take(300).collect::<String>()
            )));
        }
        let body = read_body_text(resp, cancel).await?;
        let value: Value = serde_json::from_str(&body)?;
        if let Some(err) = value.get("error").and_then(|v| v.as_str()) {
            return Err(AppError::Engine(format!("Ollama: {err}")));
        }
        let message = value.get("message");
        Ok(ChatDone {
            content: message
                .and_then(|m| m.get("content"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            thinking: message
                .and_then(|m| m.get("thinking"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            tool_calls: message.and_then(|m| m.get("tool_calls")).cloned(),
            prompt_tokens: value.get("prompt_eval_count").and_then(|v| v.as_i64()),
            completion_tokens: value.get("eval_count").and_then(|v| v.as_i64()),
            // Ollama 当前不回报提示缓存命中数，保持 None（界面显示「运行时未提供」）。
            cached_tokens: None,
        })
    }

    async fn abort(&self) -> AppResult<()> {
        Ok(())
    }

    fn capabilities(&self) -> Capabilities {
        // 乐观声明：实际能力由 probe 实调确认并缓存到 EngineManager。
        Capabilities {
            tools: true,
            vision: true,
            abort: true,
            reasoning: true,
            ..Default::default()
        }
    }
}

/// 构造 Ollama `/api/chat` 请求体。
///
/// 核心契约：未显式设置的字段一律不写入 body。原生默认模式下 temperature/top_p/
/// num_predict/think/tools 全为 None，body 只有 model/messages/stream，Ollama 因此
/// 使用模型 Modelfile 的真实默认值——与终端 `ollama run` 完全一致。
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
    let mut options = serde_json::Map::new();
    if let Some(temperature) = req.temperature {
        options.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = req.top_p {
        options.insert("top_p".into(), json!(top_p));
    }
    if let Some(max_tokens) = req.max_tokens {
        options.insert("num_predict".into(), json!(max_tokens));
    }
    if let Some(num_ctx) = req.num_ctx {
        options.insert("num_ctx".into(), json!(num_ctx));
    }
    // 可拓展采样参数：Ollama 把它们都放在 options 对象里。
    if let Some(top_k) = req.top_k {
        options.insert("top_k".into(), json!(top_k));
    }
    if let Some(v) = req.min_p {
        options.insert("min_p".into(), json!(v));
    }
    if let Some(v) = req.presence_penalty {
        options.insert("presence_penalty".into(), json!(v));
    }
    if let Some(v) = req.frequency_penalty {
        options.insert("frequency_penalty".into(), json!(v));
    }
    if let Some(v) = req.repeat_penalty {
        options.insert("repeat_penalty".into(), json!(v));
    }
    if let Some(seed) = req.seed {
        options.insert("seed".into(), json!(seed));
    }
    if let Some(stop) = &req.stop {
        options.insert("stop".into(), json!(stop));
    }
    // 逃生舱字段补进 options（结构化已写入的键被 or_insert 跳过 → 结构化优先）。
    // 关键：必须在 options 落进 body 之前合并，否则外部 API 只带 extra_body、
    // 结构化字段全 None 时 options 为空根本不存在，参数会全部丢失。
    // 这里不对采样字段做 RESERVED 过滤——or_insert 本身已保证不覆盖结构化值；
    // 原实现无条件跳过这些键，导致外部 API 的采样参数全部丢失。
    if let Some(Value::Object(map)) = req.extra_body.as_ref() {
        const NOT_OPTION: [&str; 6] =
            ["model", "messages", "stream", "tools", "think", "options"];
        for (k, v) in map {
            if NOT_OPTION.contains(&k.as_str()) {
                continue;
            }
            options.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    if !options.is_empty() {
        body["options"] = Value::Object(options);
    }
    if let Some(effort) = &req.reasoning_effort {
        if let Some(think) = ollama_think_value(effort) {
            body["think"] = think;
        }
    }
    // 思考总开关优先级高于 reasoning_effort：关闭时强制 think=false。
    if let Some(enabled) = req.enable_thinking {
        body["think"] = json!(enabled);
    }
    if let Some(tools) = req.tools {
        body["tools"] = tools.clone();
    }
    // 逃生舱顶层字段：只补真正的顶层键（stream/format 等）。
    // options 类字段已在上面合并进 options，这里必须跳过，避免在顶层产生无效副本。
    if let Some(Value::Object(map)) = req.extra_body.as_ref() {
        const RESERVED_TOP: [&str; 6] =
            ["model", "messages", "stream", "tools", "think", "options"];
        const OPTION_KEYS: [&str; 11] = [
            "temperature", "top_p", "top_k", "num_predict", "num_ctx",
            "presence_penalty", "frequency_penalty", "repeat_penalty", "seed", "stop", "mirostat",
        ];
        if let Some(obj) = body.as_object_mut() {
            for (k, v) in map {
                if RESERVED_TOP.contains(&k.as_str()) || OPTION_KEYS.contains(&k.as_str()) {
                    continue;
                }
                obj.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    body
}

/// 把思考等级映射为 Ollama 原生 `think` 字段值。
/// 空串返回 None（不传该字段，沿用后端默认），避免对非思考模型产生副作用。
fn ollama_think_value(effort: &str) -> Option<Value> {
    match effort {
        "" => None,
        "off" => Some(json!(false)),
        "low" => Some(json!("low")),
        "medium" => Some(json!("medium")),
        "high" => Some(json!("high")),
        other => Some(json!(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::{build_chat_body, build_chat_body_with_stream, message_payload, ollama_think_value, translate_ollama_connection, OllamaAdapter};
    use crate::engine::adapter::{CancelToken, ChatMessage, ChatReq, EngineAdapter};

    #[tokio::test]
    async fn translate_ollama_connection_guides_user_to_start_service() {
        let err = reqwest::Client::new()
            .get("http://127.0.0.1:1/")
            .send()
            .await
            .expect_err("端口 1 不应有服务监听");
        assert!(err.is_connect(), "预期连接错误，实际: {err}");
        let translated = translate_ollama_connection(&err);
        assert!(translated.contains("Ollama"), "{translated}");
        assert!(translated.contains("ollama serve"), "{translated}");
        assert!(translated.contains("启动 Ollama"), "{translated}");
        assert!(translated.contains("原始错误"), "{translated}");
    }

    #[test]
    fn tool_call_arguments_normalized_to_object() {
        // 内部统一格式里 arguments 是转义 JSON 字符串；Ollama 要求对象。
        let mut assistant = ChatMessage::text("assistant", "");
        assistant.tool_calls = Some(serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": {
                "name": "web_search",
                "arguments": "{\"query\":\"天气\"}"
            }
        }]));
        let payload = message_payload(&assistant);
        let args = &payload["tool_calls"][0]["function"]["arguments"];
        assert!(args.is_object(), "字符串 arguments 必须还原成对象，实际: {args}");
        assert_eq!(args["query"], serde_json::json!("天气"));

        // 已经是对象时保持原样。
        let mut assistant2 = ChatMessage::text("assistant", "");
        assistant2.tool_calls = Some(serde_json::json!([{
            "function": {"name": "f", "arguments": {"x": 1}}
        }]));
        let payload2 = message_payload(&assistant2);
        assert_eq!(payload2["tool_calls"][0]["function"]["arguments"]["x"], serde_json::json!(1));
    }

    #[test]
    fn maps_reasoning_effort_to_think() {
        assert_eq!(ollama_think_value("off"), Some(serde_json::json!(false)));
        assert_eq!(ollama_think_value("low"), Some(serde_json::json!("low")));
        assert_eq!(ollama_think_value("medium"), Some(serde_json::json!("medium")));
        assert_eq!(ollama_think_value("high"), Some(serde_json::json!("high")));
        assert_eq!(ollama_think_value(""), None);
    }

    /// 原生默认模式：所有参数 None，请求体只有 model/messages/stream。
    /// 这是"终端与软件回答质量不一致"修复的核心回归测试。
    #[test]
    fn native_mode_sends_no_overrides() {
        let req = ChatReq {
            model: String::new(),
            messages: &[],
            ..Default::default()
        };
        let body = build_chat_body("qwen3.5:4b-mlx", vec![], &req);
        assert_eq!(body["model"], serde_json::json!("qwen3.5:4b-mlx"));
        assert_eq!(body["stream"], serde_json::json!(true));
        assert!(body.get("options").is_none(), "原生模式不得发送 options");
        assert!(body.get("think").is_none(), "原生模式不得发送 think");
        assert!(body.get("tools").is_none(), "原生模式不得发送 tools");
    }

    /// 自定义模式：显式参数被写入，且 num_predict 与 num_ctx 严格分离。
    #[test]
    fn custom_mode_sends_explicit_params_with_distinct_ctx() {
        let tools = serde_json::json!([]);
        let req = ChatReq {
            temperature: Some(0.7),
            top_p: Some(0.9),
            max_tokens: Some(4096),
            num_ctx: Some(32768),
            reasoning_effort: Some("high".into()),
            tools: Some(&tools),
            ..Default::default()
        };
        let body = build_chat_body("m", vec![], &req);
        let temperature = body["options"]["temperature"].as_f64().unwrap();
        assert!((temperature - 0.7).abs() < 1e-6, "temperature 应写入 0.7");
        assert_eq!(body["options"]["num_predict"], serde_json::json!(4096));
        assert_eq!(body["options"]["num_ctx"], serde_json::json!(32768));
        assert_eq!(body["think"], serde_json::json!("high"));
        assert!(body.get("tools").is_some());
    }

    #[test]
    fn escape_hatch_sampling_params_reach_options_when_structured_are_none() {
        // BUG-1 回归：外部 API 请求把采样参数放进 extra_body、结构化字段全 None。
        // 修复前 options 因结构化全空而不存在，6 个参数全部丢失。
        let extra = serde_json::json!({
            "top_k": 40,
            "presence_penalty": 0.2,
            "frequency_penalty": 0.3,
            "repeat_penalty": 1.05,
            "seed": 42,
            "stop": ["END"]
        });
        let req = ChatReq {
            extra_body: Some(extra),
            ..Default::default()
        };
        let body = build_chat_body("m", vec![], &req);
        assert_eq!(body["options"]["top_k"], serde_json::json!(40));
        assert!((body["options"]["presence_penalty"].as_f64().unwrap() - 0.2).abs() < 1e-5);
        assert!((body["options"]["frequency_penalty"].as_f64().unwrap() - 0.3).abs() < 1e-5);
        assert!((body["options"]["repeat_penalty"].as_f64().unwrap() - 1.05).abs() < 1e-5);
        assert_eq!(body["options"]["seed"], serde_json::json!(42));
        assert_eq!(body["options"]["stop"], serde_json::json!(["END"]));
        // options 类字段绝不能泄漏到 body 顶层。
        assert!(body.get("seed").is_none());
        assert!(body.get("stop").is_none());
    }

    #[test]
    fn structured_sampling_beats_escape_hatch_in_options() {
        // 两者同时给出同一字段时，结构化控件（UI）优先于逃生舱。
        let req = ChatReq {
            top_k: Some(20),
            seed: Some(100),
            extra_body: Some(serde_json::json!({"top_k": 777, "seed": 999, "min_p": 0.05})),
            ..Default::default()
        };
        let body = build_chat_body("m", vec![], &req);
        assert_eq!(body["options"]["top_k"], serde_json::json!(20));
        assert_eq!(body["options"]["seed"], serde_json::json!(100));
        // 逃生舱的未知字段仍须补入。
        assert_eq!(body["options"]["min_p"], serde_json::json!(0.05));
    }

    #[test]
    fn non_stream_body_disables_api_stream() {
        let body = build_chat_body_with_stream(
            "m",
            vec![serde_json::json!({"role":"user","content":"hi"})],
            &ChatReq::default(),
            false,
        );
        assert_eq!(body["stream"], serde_json::json!(false));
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
            let payload = r#"{"model":"m","message":{"role":"assistant","content":"你好，世界"},"prompt_eval_count":2,"eval_count":3,"done":true}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let adapter = OllamaAdapter::new(reqwest::Client::new(), format!("http://{addr}"), "m");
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
}
