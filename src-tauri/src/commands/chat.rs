//! M1.7 流式聊天链路：Channel 推送、16ms 节流、断开即取消、落库。

use std::collections::{HashMap, HashSet};
use std::sync::{
    atomic::Ordering,
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, State};

use crate::constants::{
    HISTORY_MESSAGES_LIMIT, IPC_THROTTLE_MS, MAX_MESSAGE_CHARS, MLX_DEFAULT_MAX_TOKENS, RAG_TOP_K,
};
use crate::engine::adapter::{
    cancellable, stream_is_corrupted, CancelToken, ChatDone, ChatMessage, ChatReq, Delta,
    ImageData,
};
use crate::error::{AppError, AppResult};
use crate::infra::db;
use crate::infra::fsutil::{now_ms, truncate_chars};
use crate::infra::store;
use crate::state::{AppState, RequestTrace};
use crate::types::{ChatSummaryRecord, MessageRecord};

/// 单个工具的总时限。web_search 内部最多顺序探 5 个来源、每次 15s，
/// 断网时最坏要卡 75 秒；外层必须有硬上限，不能只靠用户手动取消。
const TOOL_TIMEOUT_SECS: u64 = 20;

/// 一轮对话结束时自动从 turn→取消令牌表中注销，避免长期运行后累积。
struct TurnCancelRegistration<'a> {
    state: &'a AppState,
    turn_id: String,
}

impl Drop for TurnCancelRegistration<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.state.chat_cancel_by_turn.lock() {
            map.remove(&self.turn_id);
        }
        // 早到取消标记也必须清理：否则该 turnId 被复用时，新请求会在
        // 注册令牌的瞬间被上一次的残留标记立刻取消。
        if let Ok(mut turns) = self.state.cancelled_chat_turns.lock() {
            turns.remove(&self.turn_id);
        }
    }
}

/// 后端明确拒绝图片 content 时，把原始 HTTP 错误翻译成可行动提示。
/// mlx-lm 对纯文本模型会返回 `Only 'text' content type is supported.`；
/// 其它 OpenAI 兼容服务也有类似措辞，统一在此兜底，不能让用户直接看到 404/400 原文。
fn vision_input_error(raw: &str, model: Option<&str>) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let rejected = lower.contains("only 'text' content type is supported")
        || lower.contains("only \"text\" content type is supported")
        || lower.contains("images are not supported")
        || lower.contains("does not support images")
        || lower.contains("doesn't support images")
        || lower.contains("image input is not supported")
        || lower.contains("only text content")
        || lower.contains("multimodal") && lower.contains("not supported")
        || (lower.contains("image_url") && lower.contains("not supported"));
    if !rejected {
        return None;
    }
    let model = model.filter(|name| !name.is_empty()).unwrap_or("当前模型");
    Some(format!(
        "{model} 不支持图片输入（后端只接受文本消息）。请切换到支持视觉的模型后重试，或移除图片、用文字描述内容。"
    ))
}

/// 纯图片消息在正文里的占位文本（见 stores/chat.ts 的 `（图片）`）。
/// 历史回传时若把占位符当真实文本发给模型，会让模型"看到"一个没有图的
/// "（图片）"字样，加重困惑/幻觉。统一清洗成空串。
const IMAGE_PLACEHOLDER: &str = "（图片）";

/// 历史图片回传预算：默认只回传最近若干轮带图消息，且总量受限，
/// 避免长会话里历史图片反复回传导致请求体膨胀（base64 体积约为原图 4/3）。
/// 与"当前这条消息"的图片（最多 8 张、单张 20MB，前端已限制）分开计算。
// VLM 每轮都会重新编码历史图片，视觉 token 随边长平方增长：一张 1600px 图
// 实测首字 8s，缩到 768px 后 2s。因此历史图只保留最近一轮、最多两张。
const HISTORY_IMAGE_TURNS: usize = 1;
const HISTORY_IMAGE_MAX_COUNT: usize = 2;
const HISTORY_IMAGE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// 历史消息回传的图片预算状态。
#[derive(Debug, Default)]
struct HistoryImageBudget {
    turns_with_images: usize,
    image_count: usize,
    bytes: usize,
    /// 因轮次/张数/字节预算被裁剪的历史图片数，用于给用户一条明确提示。
    dropped: usize,
}

impl HistoryImageBudget {
    /// 一条历史消息是否还允许携带图片：轮次、张数、字节三重预算都未耗尽。
    fn allows(&self) -> bool {
        self.turns_with_images < HISTORY_IMAGE_TURNS
            && self.image_count < HISTORY_IMAGE_MAX_COUNT
            && self.bytes < HISTORY_IMAGE_MAX_BYTES
    }
}

/// 解析一条历史消息的 `images_json`（data URL 字符串数组），在预算内返回可回传的图片。
/// 从最新往最旧遍历时逐条扣减预算；解析失败的图片静默跳过，不影响文本历史。
fn history_images_for_message(
    images_json: Option<&str>,
    budget: &mut HistoryImageBudget,
    compacted: Option<&Vec<String>>,
) -> Vec<ImageData> {
    // 前端已按 768px 上限压缩过的图片优先；只有「没有覆盖」时才读数据库原图。
    // 显式传入空数组表示本轮不要带这条历史图片，不能回退到数据库里的大图
    // （否则前端为省内存清空覆盖列表，后端仍把原图塞回请求体）。
    let raw = match compacted {
        Some(urls) if urls.is_empty() => return Vec::new(),
        Some(urls) => match serde_json::to_string(urls) {
            Ok(s) => std::borrow::Cow::Owned(s),
            Err(_) => return Vec::new(),
        },
        None => match images_json {
            Some(s) if !s.trim().is_empty() && s.trim() != "[]" => std::borrow::Cow::Borrowed(s),
            _ => return Vec::new(),
        },
    };
    let raw = raw.as_ref();
    let urls: Vec<String> = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    if urls.is_empty() {
        return Vec::new();
    }
    if !budget.allows() {
        budget.dropped += urls.len();
        return Vec::new();
    }
    let mut kept: Vec<ImageData> = Vec::new();
    let mut used_this_turn = false;
    for (index, url) in urls.iter().enumerate() {
        if budget.image_count >= HISTORY_IMAGE_MAX_COUNT || budget.bytes >= HISTORY_IMAGE_MAX_BYTES {
            budget.dropped += urls.len() - index;
            break;
        }
        // data URL 的 base64 体积用原始字符串长度近似，足够做预算控制。
        let approx_bytes = url.len();
        if budget.bytes.saturating_add(approx_bytes) > HISTORY_IMAGE_MAX_BYTES {
            // 含单张超限：整条剩余图片都跳过，避免塞进超大图拖垮请求。
            budget.dropped += urls.len() - index;
            break;
        }
        let data = ImageData::from_data_url(url).unwrap_or_else(|| ImageData::png(url.clone()));
        budget.bytes = budget.bytes.saturating_add(approx_bytes);
        budget.image_count += 1;
        used_this_turn = true;
        kept.push(data);
    }
    if used_this_turn {
        budget.turns_with_images += 1;
    }
    kept
}

/// 预分配历史图片预算：历史消息按时间升序存放，但预算必须**从新到旧**分配。
///
/// 旧实现在正序遍历里直接扣预算，最近 2 轮的位置反被最早的消息占满——
/// 追问「刚才那张图」时模型看到的是会话开头的图片，这是多轮看图「失忆」的
/// 残留根因。先按倒序选好、再按正序组装，既保留对话顺序又保证最近优先。
fn select_history_images(
    history: &[MessageRecord],
    overrides: Option<&HashMap<String, Vec<String>>>,
) -> (Vec<Vec<ImageData>>, HistoryImageBudget) {
    let mut budget = HistoryImageBudget::default();
    let mut selected = vec![Vec::new(); history.len()];
    for index in (0..history.len()).rev() {
        let message = &history[index];
        if message.role == "user" {
            selected[index] = history_images_for_message(
                message.images_json.as_deref(),
                &mut budget,
                overrides.and_then(|map| map.get(&message.id)),
            );
        }
    }
    (selected, budget)
}

/// 清洗历史消息正文：占位符 → 空串；其余原样保留。
fn sanitize_history_text(text: &str) -> String {
    let t = text.trim();
    if t == IMAGE_PLACEHOLDER {
        String::new()
    } else {
        text.to_string()
    }
}

/// 解析用户逃生舱 extra_body_json 为 JSON 对象。非法 JSON / 非对象一律视为空，
/// 不阻断对话。结构化采样参数由适配器按后端精准映射，逃生舱只透传适配器不认识的字段。
fn parse_extra_body(raw: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(m)) if !m.is_empty() => Some(Value::Object(m)),
        _ => None,
    }
}

/// 累加各轮推理的 usage；任一轮没有回报时保持已有总数，避免 0 覆盖真实值。
fn add_usage(total: Option<i64>, part: Option<i64>) -> Option<i64> {
    match (total, part) {
        (_, None) => total,
        (None, Some(part)) => Some(part),
        (Some(total), Some(part)) => Some(total.saturating_add(part)),
    }
}

/// 粗略 token 估算：CJK 字符按 1 token/字，其余按 4 字符/token。
///
/// 只用于 MLX 等运行时的「对话上下文软上限」裁剪。宁可略高估（多裁一点），
/// 也不要让 prompt + 输出超过模型窗口导致请求失败。
fn estimate_text_tokens(text: &str) -> u64 {
    let mut wide = 0u64;
    let mut other = 0u64;
    for ch in text.chars() {
        let code = ch as u32;
        let is_wide = (0x3000..=0x9FFF).contains(&code)   // CJK 标点 + 汉字 + 日文假名
            || (0xAC00..=0xD7AF).contains(&code)          // 韩文
            || (0xF900..=0xFAFF).contains(&code)          // CJK 兼容
            || (0xFF00..=0xFFEF).contains(&code);         // 全角符号
        if is_wide {
            wide += 1;
        } else {
            other += 1;
        }
    }
    wide + other.div_ceil(4)
}

/// 按软上限从最旧的消息开始裁剪，给输出预留空间。
///
/// 软上限是「prompt + 输出」的总预算：先按最大输出扣掉预留，再把剩余预算
/// 从新到旧分配给历史消息，超出部分直接丢弃（数据库记录不受影响）。
fn trim_history_to_soft_limit(
    history: Vec<MessageRecord>,
    limit: u64,
    max_output: u32,
    current_content: &str,
) -> Vec<MessageRecord> {
    if limit == 0 {
        return history;
    }
    // 输出预留：至少 256，最多一半窗口，避免历史把预算全吃掉。
    let reserve = (max_output as u64).clamp(256, (limit / 2).max(256));
    let budget = limit.saturating_sub(reserve).max(256);
    // 当前消息与 5% 安全余量先占用预算。
    let mut used = estimate_text_tokens(current_content) + budget / 20;
    let mut keep_from = history.len();
    for message in history.iter().rev() {
        let mut cost = estimate_text_tokens(&message.content) + 8;
        if let Some(calls) = message.tool_calls_json.as_deref() {
            cost += estimate_text_tokens(calls);
        }
        if used + cost > budget {
            break;
        }
        used += cost;
        keep_from -= 1;
    }
    history.into_iter().skip(keep_from).collect()
}

/// 把 settings 里的可拓展采样参数装配为 ChatReq 的 Option 字段——供 custom 模式使用。
struct ExtraSampling {
    top_k: Option<u32>,
    presence_penalty: Option<f32>,
    frequency_penalty: Option<f32>,
    repeat_penalty: Option<f32>,
    seed: Option<i64>,
    stop: Option<Vec<String>>,
    extra_body: Option<Value>,
}

impl ExtraSampling {
    fn from_settings(settings: &crate::types::AppSettings) -> Self {
        Self {
            top_k: (settings.top_k > 0).then_some(settings.top_k),
            presence_penalty: settings.presence_penalty,
            frequency_penalty: settings.frequency_penalty,
            repeat_penalty: settings.repeat_penalty,
            seed: (settings.seed > 0).then_some(settings.seed as i64),
            stop: (!settings.stop.is_empty()).then(|| settings.stop.clone()),
            extra_body: parse_extra_body(&settings.extra_body_json),
        }
    }
}

/// 每个流式事件都带同一组 ID，前端据此丢弃过期/其它会话的事件。
/// 这是消除多会话并发时旧流串写新消息的关键：不再只靠消息 UUID 闭包猜测。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatEventMeta {
    pub request_id: String,
    pub session_id: String,
    pub turn_id: String,
}

#[derive(Debug, Clone, Serialize)]
// rename_all 只作用于变体名；content 内字段必须靠 rename_all_fields 转 camelCase。
// 漏掉它会让前端 event.data.promptTokens/completionTokens 读到 undefined，
// token 面板与 TPS 校正因此永远为空（与 DownloadEvent 同类问题）。
#[serde(tag = "event", content = "data", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ChatEvent {
    Delta { meta: ChatEventMeta, text: String },
    Thinking { meta: ChatEventMeta, text: String },
    /// 用完整文本替换当前气泡内容（非流式重试修复逐 token 解码乱码时使用）。
    Replace {
        meta: ChatEventMeta,
        text: String,
        thinking: String,
    },
    /// 轻量提示：不改变气泡内容，只在消息下方展示一行说明（如思考截断后自动重试）。
    Notice {
        meta: ChatEventMeta,
        message: String,
    },
    ToolCall {
        meta: ChatEventMeta,
        calls: Value,
        results: Value,
    },
    Done {
        meta: ChatEventMeta,
        message: MessageRecord,
        prompt_tokens: Option<i64>,
        completion_tokens: Option<i64>,
    },
    Error {
        meta: ChatEventMeta,
        message: String,
        partial: String,
    },
    Cancelled {
        meta: ChatEventMeta,
        message: Option<MessageRecord>,
    },
}

#[derive(Default)]
struct SinkState {
    produced: String,
    produced_thinking: String,
    pending_text: String,
    pending_thinking: String,
    last_emit: Option<Instant>,
    /// 首个非空增量的时间，用于计算首 Token 延迟（TTFT）。
    first_delta_at: Option<Instant>,
    created_at: Option<Instant>,
}

impl SinkState {
    fn push(&mut self, delta: Delta) {
        let has_content = delta.text.as_ref().map(|s| !s.is_empty()).unwrap_or(false)
            || delta.thinking.as_ref().map(|s| !s.is_empty()).unwrap_or(false);
        if has_content && self.first_delta_at.is_none() {
            self.first_delta_at = Some(Instant::now());
        }
        if let Some(text) = delta.text {
            self.pending_text.push_str(&text);
            self.produced.push_str(&text);
        }
        if let Some(thinking) = delta.thinking {
            self.pending_thinking.push_str(&thinking);
            self.produced_thinking.push_str(&thinking);
        }
    }

    /// 到窗口就取走待发送内容，由调用方在锁外发送。
    fn take_due(&mut self) -> (String, String) {
        let now = Instant::now();
        let due = match self.last_emit {
            None => true,
            Some(last) => now.duration_since(last) >= Duration::from_millis(IPC_THROTTLE_MS),
        };
        if !due {
            return (String::new(), String::new());
        }
        self.last_emit = Some(now);
        (std::mem::take(&mut self.pending_text), std::mem::take(&mut self.pending_thinking))
    }

    fn take_all(&mut self) -> (String, String) {
        (std::mem::take(&mut self.pending_text), std::mem::take(&mut self.pending_thinking))
    }

    /// 非流式重试成功后，用干净文本覆盖已推送/待推送的乱码内容。
    fn reset_with(&mut self, text: &str, thinking: &str) {
        self.produced = text.to_string();
        self.produced_thinking = thinking.to_string();
        self.pending_text.clear();
        self.pending_thinking.clear();
    }
}

fn send_pending(
    channel: &Channel<ChatEvent>,
    state: &mut SinkState,
    meta: &ChatEventMeta,
) -> AppResult<()> {
    let (text, thinking) = state.take_all();
    if !text.is_empty() {
        channel
            .send(ChatEvent::Delta {
                meta: meta.clone(),
                text,
            })
            .map_err(|_| AppError::Cancelled)?;
    }
    if !thinking.is_empty() {
        channel
            .send(ChatEvent::Thinking {
                meta: meta.clone(),
                text: thinking,
            })
            .map_err(|_| AppError::Cancelled)?;
    }
    Ok(())
}

fn tool_defs() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "get_time",
                "description": "获取用户电脑的当前本地时间与时区。当用户询问现在几点/今天日期时调用。",
                "parameters": { "type": "object", "properties": {}, "required": [] }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "calculate",
                "description": "在本机安全计算四则运算表达式（支持括号、正负号与 sqrt/abs/floor/ceil/round 函数）。不要自己心算复杂表达式时调用。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "expression": {
                            "type": "string",
                            "description": "要计算的算式，例如 (12.5 * 3 + 7) / 2"
                        }
                    },
                    "required": ["expression"]
                }
            }
        }
    ])
}

/// 联网搜索工具定义。仅当用户在设置中开启 search_enabled 时注入。
/// 描述中明确「何时必须调用」，模型才会主动触发而不是只在被问到时用。
fn web_search_tool_def() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "web_search",
            "description": "联网搜索互联网上的最新信息并返回标题、链接与摘要。当用户询问最新消息、实时数据、新闻、天气、股价、比赛结果、官网文档，或任何你不确定/可能过时的内容时必须调用；涉及具体数字、日期、人名、事件的事实时优先调用并给出来源链接。不要凭记忆编造实时信息。每次提问只需检索一次，拿到结果后直接回答，不要反复调用本工具。",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "搜索关键词。用简洁的中文或英文关键词，不要写成完整句子。"
                    }
                },
                "required": ["query"]
            }
        }
    })
}

/// 工具执行结果转成可入库的工具卡片数据：保留 name/arguments/result，
/// 去掉只用于回灌模型的 context（避免重复占用 SQLite 空间）。
fn tool_results_for_storage(results: &Value) -> Value {
    let items: Vec<Value> = results
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let mut copy = item.clone();
                    if let Some(obj) = copy.as_object_mut() {
                        obj.remove("context");
                    }
                    copy
                })
                .collect()
        })
        .unwrap_or_default();
    Value::Array(items)
}

/// 从落库的 tool_calls_json 恢复助手轮的工具上下文。
/// 落库结构混合了 OpenAI tool_call 分片（含 function）与工具结果
/// （含 name/result）。下一次请求必须按 `assistant(tool_calls) → tool → assistant`
/// 的合法顺序重建，否则模型对「搜索后追问」会失去依据。
fn restore_tool_context(raw: Option<&str>) -> (Option<Value>, Vec<ChatMessage>) {
    let Some(raw) = raw else {
        return (None, Vec::new());
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return (None, Vec::new());
    };
    let mut calls = Vec::new();
    let mut results = Vec::new();
    // 落库结构只含工具结果卡片（id/name/arguments/result），不带 assistant 侧的
    // function call。为每个结果记录元数据，跨轮恢复时据此合成配对的 tool_call，
    // 保证 role=tool 消息前一定有 assistant(tool_calls)，否则严格 OpenAI 后端会
    // 因 "tool_call_id 不匹配" 返回 400。
    let mut result_meta: Vec<(String, String, String)> = Vec::new();
    for item in items {
        // 兼容修复前的混合数组：直接含带 function 的 assistant call 分片。
        // 这种条目没有 name+result，不会与结果卡片混淆。
        if item.get("function").is_some()
            && !(item.get("name").is_some() && item.get("result").is_some())
        {
            calls.push(item);
        } else if item.get("name").is_some() && item.get("result").is_some() {
            let id = item
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("call_0")
                .to_string();
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let args = item
                .get("arguments")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "{}".to_string());
            result_meta.push((id.clone(), name, args));
            let payload = item
                .get("result")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "{}".to_string());
            results.push(ChatMessage {
                role: "tool".into(),
                content: payload,
                images: None,
                tool_calls: None,
                tool_call_id: Some(id),
            });
        }
    }
    // 仅当落库里没有原始 function call 时才合成，避免旧数据（function + result
    // 共存）产生重复调用。name/arguments 足以重建合法的 function tool_call。
    if calls.is_empty() {
        for (id, name, args) in result_meta {
            calls.push(json!({
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": args },
            }));
        }
    }
    let calls = if calls.is_empty() {
        None
    } else {
        Some(Value::Array(calls))
    };
    (calls, results)
}

/// 安全算术表达式求值：递归下降，只接受数字、四则运算、括号与白名单函数。
/// 不使用 eval，也不访问任何系统能力，避免工具调用成为执行入口。
fn eval_arithmetic(input: &str) -> Result<f64, String> {
    struct Parser {
        chars: Vec<char>,
        pos: usize,
    }
    impl Parser {
        fn new(input: &str) -> Self {
            Self { chars: input.chars().collect(), pos: 0 }
        }
        fn peek(&self) -> Option<char> {
            self.chars.get(self.pos).copied()
        }
        fn skip_ws(&mut self) {
            while self.peek().is_some_and(|c| c.is_whitespace()) {
                self.pos += 1;
            }
        }
        fn expr(&mut self) -> Result<f64, String> {
            let mut value = self.term()?;
            loop {
                self.skip_ws();
                match self.peek() {
                    Some('+') => {
                        self.pos += 1;
                        value += self.term()?;
                    }
                    Some('-') => {
                        self.pos += 1;
                        value -= self.term()?;
                    }
                    _ => break,
                }
            }
            Ok(value)
        }
        fn term(&mut self) -> Result<f64, String> {
            let mut value = self.factor()?;
            loop {
                self.skip_ws();
                match self.peek() {
                    Some('*') => {
                        self.pos += 1;
                        value *= self.factor()?;
                    }
                    Some('/') => {
                        self.pos += 1;
                        let divisor = self.factor()?;
                        if divisor == 0.0 {
                            return Err("除数不能为零".into());
                        }
                        value /= divisor;
                    }
                    Some('%') => {
                        self.pos += 1;
                        let divisor = self.factor()?;
                        if divisor == 0.0 {
                            return Err("除数不能为零".into());
                        }
                        value %= divisor;
                    }
                    _ => break,
                }
            }
            Ok(value)
        }
        fn factor(&mut self) -> Result<f64, String> {
            self.skip_ws();
            match self.peek() {
                Some('+') => {
                    self.pos += 1;
                    self.factor()
                }
                Some('-') => {
                    self.pos += 1;
                    Ok(-self.factor()?)
                }
                _ => self.primary(),
            }
        }
        fn primary(&mut self) -> Result<f64, String> {
            self.skip_ws();
            match self.peek() {
                Some('(') => {
                    self.pos += 1;
                    let value = self.expr()?;
                    self.skip_ws();
                    if self.peek() != Some(')') {
                        return Err("括号不匹配".into());
                    }
                    self.pos += 1;
                    Ok(value)
                }
                Some(c) if c.is_ascii_alphabetic() => {
                    let start = self.pos;
                    while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                        self.pos += 1;
                    }
                    let name: String = self.chars[start..self.pos].iter().collect();
                    self.skip_ws();
                    if self.peek() != Some('(') {
                        return Err(format!("不支持的标识符: {name}"));
                    }
                    self.pos += 1;
                    let value = self.expr()?;
                    self.skip_ws();
                    if self.peek() != Some(')') {
                        return Err("函数括号不匹配".into());
                    }
                    self.pos += 1;
                    match name.as_str() {
                        "abs" => Ok(value.abs()),
                        "sqrt" if value < 0.0 => Err("sqrt 的参数不能为负".into()),
                        "sqrt" => Ok(value.sqrt()),
                        "floor" => Ok(value.floor()),
                        "ceil" => Ok(value.ceil()),
                        "round" => Ok(value.round()),
                        _ => Err(format!("不支持的函数: {name}")),
                    }
                }
                Some(c) if c.is_ascii_digit() || c == '.' => {
                    let start = self.pos;
                    while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
                        self.pos += 1;
                    }
                    let raw: String = self.chars[start..self.pos].iter().collect();
                    raw.parse::<f64>().map_err(|_| format!("无效数字: {raw}"))
                }
                Some(c) => Err(format!("不支持的字符: {c}")),
                None => Err("表达式为空".into()),
            }
        }
    }
    let mut parser = Parser::new(input);
    let value = parser.expr()?;
    parser.skip_ws();
    if parser.pos != parser.chars.len() {
        return Err("表达式含无法解析的尾部内容".into());
    }
    if !value.is_finite() {
        return Err("结果不是有限数字".into());
    }
    Ok(value)
}

fn format_number(value: f64) -> String {
    if (value - value.round()).abs() < 1e-10 {
        format!("{}", value.round() as i64)
    } else {
        value.to_string()
    }
}

/// 判断模型本轮是否返回了工具调用（用于避免自动重试吞掉工具调用）。
fn has_tool_calls(calls: &Option<Value>) -> bool {
    calls
        .as_ref()
        .and_then(|value| value.as_array())
        .is_some_and(|array| !array.is_empty())
}

/// 乱码检测同时覆盖正文与思考文本。思考流同样可能把半个 UTF-8 解成 U+FFFD，
/// 只检测正文会让推理过程带着乱码落库并向用户展示。
fn response_is_corrupted(done: &ChatDone) -> bool {
    stream_is_corrupted(&done.content)
        || done
            .thinking
            .as_deref()
            .is_some_and(|thinking| stream_is_corrupted(thinking))
}

/// 本轮实际提供给模型的工具白名单。模型幻觉出的工具名一律不执行，
/// 否则原生模式下模型凭空说出 `web_search` 也会触发真实联网。
fn allowed_tool_names(tools: &Option<Value>) -> HashSet<String> {
    tools
        .as_ref()
        .and_then(|v| v.as_array())
        .map(|array| {
            array
                .iter()
                .filter_map(|tool| {
                    tool
                        .pointer("/function/name")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 执行模型请求的工具。联网搜索需要网络 IO，因此是异步的。
/// 返回的数组同时用于 UI 工具卡片展示（result）与回灌模型的上下文（context）。
async fn execute_tools(
    calls: &Value,
    http: &reqwest::Client,
    settings: &crate::types::AppSettings,
    allowed: &HashSet<String>,
    cancel: &CancelToken,
) -> AppResult<Value> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    let mut results = Vec::new();
    if let Some(array) = calls.as_array() {
        for call in array {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            let name = call
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let id = call.get("id").and_then(|v| v.as_str()).unwrap_or("");
            // arguments 有两形态：OpenAI 兼容后端给转义 JSON 字符串，Ollama
            // 原生给 JSON 对象。只按字符串解析会让 Ollama 的所有带参工具拿到 {}。
            let args = call
                .pointer("/function/arguments")
                .map(|v| match v {
                    Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({})),
                    other => other.clone(),
                })
                .unwrap_or_else(|| json!({}));
            let mut context: Option<String> = None;
            // 白名单之外的工具只返回错误卡片，绝不执行（尤其 web_search）。
            let approved = allowed.contains(name);
            let result = if !approved {
                json!({ "error": format!("本轮未向模型提供工具「{name}」，已忽略") })
            } else {
            match name {
                "get_time" => {
                    let now = chrono::Local::now();
                    json!({
                        "time": now.to_rfc3339(),
                        // 取本机真实时区偏移，避免写死 Asia/Shanghai 误导非东八区用户。
                        "timezone": now.format("%:z").to_string()
                    })
                }
                "calculate" => {
                    let expression = args.get("expression").and_then(|v| v.as_str()).unwrap_or("");
                    match eval_arithmetic(expression) {
                        Ok(value) => json!({ "expression": expression, "result": format_number(value) }),
                        Err(message) => json!({ "expression": expression, "error": message }),
                    }
                }
                "web_search" => {
                    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if query.is_empty() {
                        json!({ "query": query, "error": "搜索关键词为空" })
                    } else {
                        // 硬超时 + 手动取消双保险：断网时不再最坏卡 75 秒。
                        let searched = match tokio::time::timeout(
                            Duration::from_secs(TOOL_TIMEOUT_SECS),
                            cancellable(
                                cancel,
                                crate::infra::web_search::search(
                                    http,
                                    &settings.search_provider,
                                    query,
                                    settings.search_result_count as usize,
                                ),
                            ),
                        )
                        .await
                        {
                            Ok(result) => result?,
                            Err(_) => Err(AppError::Engine(format!(
                                "联网搜索超过 {TOOL_TIMEOUT_SECS} 秒，已跳过该来源"
                            ))),
                        };
                        match searched {
                            Ok(items) if !items.is_empty() => {
                                let formatted = crate::infra::web_search::results_to_context(&items);
                                let preview: Vec<Value> = items
                                    .iter()
                                    .map(|item| json!({
                                        "title": item.title,
                                        "url": item.url,
                                        "snippet": item.snippet,
                                    }))
                                    .collect();
                                context = Some(formatted);
                                json!({ "query": query, "results": preview })
                            }
                            Ok(_) => json!({
                                "query": query,
                                "error": "未找到相关结果，请尝试更简短的关键词（去掉具体日期或站点限定），或稍后重试",
                            }),
                            Err(error) => json!({ "query": query, "error": error.message() }),
                        }
                    }
                }
                other => json!({ "error": format!("本地未实现工具: {other}") }),
            }
            };
            let mut entry = json!({
                "id": id,
                "name": name,
                "arguments": args,
                "result": result,
            });
            if let Some(context) = context {
                entry["context"] = json!(context);
            }
            results.push(entry);
        }
    }
    Ok(Value::Array(results))
}

fn build_system_prompt(settings: &crate::types::AppSettings) -> String {
    // 用户配置值即真实生效值（默认值已显式化到设置界面并可修改）。
    // 用户若刻意清空 system prompt，则尊重其意图，不注入隐藏提示词。
    settings.system_prompt.trim().to_string()
}

/// RAG 资料片段文本块。注入位置在末尾的 user 消息而非 system prompt：
/// 检索结果逐轮变化，若拼进 system，每轮 system 都不同，整段
/// 「system + 历史」的前缀缓存全部失效，每条消息都要全量重算 prefill；
/// 放在末尾只影响本来就必变的尾部，历史前缀缓存照常命中。
fn build_rag_block(rag: &[(String, f32)]) -> Option<String> {
    if rag.is_empty() {
        return None;
    }
    let mut block = String::from("以下是用户在本机提供的资料片段，请优先参考，不要编造未出现的信息：\n");
    for (index, (text, _)) in rag.iter().enumerate() {
        block.push_str(&format!("\n[片段 {}]\n{}\n", index + 1, text));
    }
    Some(block)
}

#[tauri::command]
pub async fn chat_send(
    state: State<'_, AppState>,
    session_id: String,
    content: String,
    images: Option<Vec<String>>,
    attachment_ids: Option<Vec<String>>,
    on_event: Channel<ChatEvent>,
    turn_id: String,
    // 发送瞬间的开关状态（由前端传入，避免“改设置后立刻发消息”读到尚未落库的旧值）。
    thinking_enabled: Option<bool>,
    search_enabled: Option<bool>,
    // 本轮显式思考档位（off/low/medium/high）。设置后即使在原生模式下也下发，
    // 让「这轮想多久」成为对话内可即时控制的参数。
    thinking_effort: Option<String>,
    // 前端按消息 id 提供的降采样历史图片，覆盖数据库里的原始大图。
    history_images: Option<HashMap<String, Vec<String>>>,
) -> AppResult<()> {
    // 全程守卫：覆盖校验失败 / 加载超时等早退路径，确保早到取消标记与
    // turn→令牌映射都被清理，不会污染复用同一 turnId 的后续请求。
    let _turn_cancel_registration = TurnCancelRegistration {
        state: &state,
        turn_id: turn_id.clone(),
    };
    // 全局停止代次快照：加载/排队窗口尚未创建 CancelToken，
    // 只能靠代次变化立即响应停止。
    let start_cancel_epoch = state.global_cancel_epoch.load(Ordering::SeqCst);

    let content = content.trim().to_string();
    // 允许「只有图片、没有文字」的消息（视觉提问）；但两者不能同时为空。
    let images = images.unwrap_or_default();
    if content.is_empty() && images.is_empty() {
        return Err(AppError::Config("请输入消息或添加图片".into()));
    }
    if content.chars().count() > MAX_MESSAGE_CHARS {
        return Err(AppError::Config(format!(
            "消息过长（上限 {MAX_MESSAGE_CHARS} 字符）"
        )));
    }
    // 单条消息最多 8 张图，防止异常载荷。
    if images.len() > 8 {
        return Err(AppError::Config("单条消息最多附带 8 张图片".into()));
    }
    // 图片为 data URL（data:image/...;base64,xxx），提取 MIME + 裸 base64 供适配器使用。
    let images_data: Vec<ImageData> = images
        .iter()
        .map(|data| ImageData::from_data_url(data).unwrap_or_else(|| ImageData::png(data.clone())))
        .collect();
    let has_images = !images_data.is_empty();
    let images_json = if images.is_empty() {
        None
    } else {
        serde_json::to_string(&images).ok()
    };
    let attachment_ids_json = serde_json::to_string(&attachment_ids.unwrap_or_default()).ok();

    // 区分「正在加载」与「空闲卸载」两种 adapter 缺失：
    // - loading：切换/加载尚未完成，adapter 暂时为 none 属正常。此刻绝不能
    //   ensure_ready()——它会拿上次成功的 active_target 抢占重载，把用户正在
    //   加载的新模型悄悄切走（表现为「没加载完发消息就切到另一个模型」）。
    // - idle/stopped：空闲卸载后确实没有适配器，才用上次目标按需恢复。
    // loading：不再直接报错，也不抢 ensure_ready（会切走正在加载的目标）。
    // 有界等待 ready/error，期间响应 chat_cancel 早到登记；前端通常已在
    // load→ready 窗口把输入排队，这里是给绕过 UI 守卫的入口（编辑/重发/
    // 外部 API / CLI）兜底，避免「发消息必失败」。
    const LOAD_WAIT: Duration = Duration::from_secs(180);
    let load_deadline = Instant::now() + LOAD_WAIT;
    loop {
        let status = state.engine.status();
        if status.state == "ready" {
            break;
        }
        if status.state == "error" {
            return Err(AppError::Engine(
                status
                    .message
                    .unwrap_or_else(|| "模型加载失败，请重新选择模型".into()),
            ));
        }
        if status.state != "loading" {
            // idle/stopped：交给下面的 ensure_ready 按需恢复。
            break;
        }
        // 早到取消：turn 级写入集合、全局停止递增代次，60ms 轮询即可响应。
        // 之前全局停止在冷加载窗口完全无效（全局令牌此时没有任何消费者）。
        if state.global_cancel_epoch.load(Ordering::SeqCst) != start_cancel_epoch
            || state
                .cancelled_chat_turns
                .lock()
                .map(|mut turns| turns.remove(&turn_id))
                .unwrap_or(false)
        {
            return Err(AppError::Cancelled);
        }
        if Instant::now() >= load_deadline {
            return Err(AppError::Engine(
                "模型加载超时（3 分钟），请检查模型文件与推理日志".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    if state.engine.adapter().await.is_none() {
        state.engine.ensure_ready().await?;
    }
    let adapter = state
        .engine
        .adapter()
        .await
        .ok_or_else(|| AppError::Engine("尚未选择模型，请先在右栏选择模型".into()))?;

    // 引擎状态快照：历史裁剪、token 预算与诊断信息都基于同一份快照。
    let engine_status = state.engine.status();
    // MLX 等运行时没有上下文参数：用户在加载时填的值是「对话上下文软上限」，
    // 由应用侧限制发送的历史长度。0 = 不限制。
    let soft_ctx_limit = if matches!(
        engine_status.backend.as_deref(),
        Some("mlx") | Some("mlx-vlm") | Some("mistralrs")
    ) {
        engine_status.ctx_limit
    } else {
        0
    };

    let sid_for_cfg = session_id.clone();
    let (mut settings, session_cfg) = {
        let db = state.db.clone();
        db::call(&db, move |conn| {
            let s = crate::commands::settings::load(conn);
            let c = store::get_session_config(conn, &sid_for_cfg)?;
            Ok((s, c))
        })
        .await?
    };
    // 会话级覆盖：仅当该会话关闭「跟随全局」时生效。
    if !session_cfg.use_global {
        settings.temperature = session_cfg.temperature;
        settings.top_p = session_cfg.top_p;
        settings.max_tokens = session_cfg.max_tokens;
        if session_cfg.num_ctx > 0 {
            settings.num_ctx = session_cfg.num_ctx;
        }
        if !session_cfg.behavior_mode.is_empty() {
            settings.behavior_mode = session_cfg.behavior_mode.clone();
        }
        if !session_cfg.system_prompt.is_empty() {
            settings.system_prompt = session_cfg.system_prompt.clone();
        }
        if !session_cfg.reasoning_effort.is_empty() {
            settings.reasoning_effort = session_cfg.reasoning_effort.clone();
        }
        // 可拓展采样参数：会话里的 Some/非空值才覆盖全局。
        if session_cfg.top_k.is_some() {
            settings.top_k = session_cfg.top_k.unwrap();
        }
        if session_cfg.presence_penalty.is_some() {
            settings.presence_penalty = session_cfg.presence_penalty;
        }
        if session_cfg.frequency_penalty.is_some() {
            settings.frequency_penalty = session_cfg.frequency_penalty;
        }
        if session_cfg.repeat_penalty.is_some() {
            settings.repeat_penalty = session_cfg.repeat_penalty;
        }
        if let Some(seed) = session_cfg.seed {
            settings.seed = seed as u64;
        }
        if !session_cfg.stop.is_empty() {
            settings.stop = session_cfg.stop.clone();
        }
        if !session_cfg.extra_body_json.is_empty() {
            settings.extra_body_json = session_cfg.extra_body_json.clone();
        }
    }
    // 前端发送瞬间的开关覆盖（思考/搜索是全局控件，不属于会话级参数）。
    if let Some(enabled) = thinking_enabled {
        settings.thinking_enabled = enabled;
    }
    if let Some(enabled) = search_enabled {
        settings.search_enabled = enabled;
    }
    // 本轮显式档位优先于全局/会话配置。只在合法值时生效，避免前端脏数据
    // 把请求体写成模型不认识的参数。
    let explicit_thinking_effort = thinking_effort
        .as_deref()
        .map(str::trim)
        .filter(|effort| matches!(*effort, "auto" | "off" | "low" | "medium" | "high"))
        .map(str::to_string);
    if let Some(effort) = explicit_thinking_effort.as_deref() {
        settings.reasoning_effort = effort.to_string();
        settings.thinking_enabled = effort != "off";
    }

    // 行为模式决定请求构造（P0 核心）：
    // - native（原生默认）：不注入 system prompt、不覆盖采样参数、不发内置工具定义。
    //   Ollama / 模型使用 Modelfile 的真实默认值，与终端 `ollama run` 一致。
    //   例外（有意为之）：① 用户思考总开关默认关闭时会显式写 think=false / reasoning_effort=none，
    //   解决思考模型首字延迟高达数十秒的问题；② 用户显式开启联网搜索时仍注入 web_search。
    // - custom（自定义）：用户显式配置的 system prompt / 采样参数 / think / 工具才生效。
    let native = settings.behavior_mode != "custom";

    // 上下文消息数由设置控制：更短的 prompt 直接降低 prefill 时间与首字延迟。
    // 上限仍用 HISTORY_MESSAGES_LIMIT，避免异常配置把整段会话读进内存。
    let history_limit = settings
        .context_messages
        .clamp(4, HISTORY_MESSAGES_LIMIT as u32) as usize;
    let db = state.db.clone();
    let sid = session_id.clone();
    let user_content = content.clone();
    let user_images_json = images_json.clone();
    let user_attachment_ids_json = attachment_ids_json.clone();
    let (history, stored_summary) = db::call(&db, move |conn| {
        let session = store::get_session(conn, &sid)?
            .ok_or_else(|| AppError::Config("会话不存在".into()))?;
        // 只取最近 N 条上下文：裁剪在 SQL 层完成，避免把整个会话（含 base64 图片）
        // 读进内存再丢掉前面的部分。
        let history = store::list_messages_tail(conn, &sid, history_limit)?;
        // 上下文压缩摘要：旧消息仍然完整保留在数据库，只是不再发给模型。
        let summary = store::get_chat_summary(conn, &sid)?;
        let message = MessageRecord {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: sid.clone(),
            role: "user".into(),
            content: user_content.clone(),
            token_count: None,
            created_at: now_ms(),
            tool_calls_json: None,
            thinking: None,
            images_json: user_images_json,
            attachment_ids_json: user_attachment_ids_json,
            model: None,
        };
        store::insert_message(conn, &message)?;
        if session.title == "新对话" {
            let title = if user_content.trim().is_empty() {
                "图片对话".to_string()
            } else {
                truncate_chars(&user_content, 20)
            };
            store::rename_session(conn, &sid, &title)?;
        }
        Ok((history, summary))
    })
    .await?;
    // 已压缩区间内的消息不再回传：摘要已经替代它们，继续发送会让上下文再次膨胀。
    let history = match stored_summary.as_ref() {
        Some(summary) if summary.cutoff_at > 0 => history
            .into_iter()
            .filter(|message| message.created_at > summary.cutoff_at)
            .collect::<Vec<_>>(),
        _ => history,
    };
    // MLX 软上限：从最旧的消息开始裁剪，确保 prompt 不超出用户设定的预算。
    let history = if soft_ctx_limit > 0 {
        trim_history_to_soft_limit(history, soft_ctx_limit, settings.max_tokens, &content)
    } else {
        history
    };

    let rag = if settings.rag_enabled {
        let db = state.db.clone();
        let sid = session_id.clone();
        let query = content.clone();
        db::call(&db, move |conn| {
            store::search_chunks(conn, &sid, &query, RAG_TOP_K)
        })
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    let capabilities = state.engine.capabilities();
    let mut messages = Vec::with_capacity(history.len() + 3);
    // 原生默认模式：不注入 system 消息（与终端 `ollama run` 一致）。
    // 自定义模式：注入用户配置的 system prompt（不含 RAG——见 build_rag_block）。
    let mut system_parts: Vec<String> = Vec::new();
    if !native {
        let prompt = build_system_prompt(&settings);
        // 用户刻意清空 system prompt 时不要发送空 system 消息（部分后端会拒绝）。
        if !prompt.trim().is_empty() {
            system_parts.push(prompt);
        }
    }
    // 搜索提示必须与工具定义同时出现。否则提示词要求"必须调用 web_search"，
    // 却没有给模型工具，只会诱导它编造搜索结果。
    if settings.search_enabled && capabilities.tools {
        system_parts.push(crate::constants::SEARCH_SYSTEM_HINT.to_string());
    }
    // 上下文压缩摘要：替代 cutoff 之前的原始消息。放在 system 里而不是新增一条
    // 独立消息，尽量少改变消息序列结构；原生模式下只有存在摘要时才会出现 system。
    if let Some(summary) = stored_summary
        .as_ref()
        .map(|record| record.summary.trim())
        .filter(|text| !text.is_empty())
    {
        system_parts.push(format!(
            "以下是本会话更早对话的压缩摘要，请把它当作已经发生过的上下文，不要向用户复述：\n{summary}"
        ));
    }
    if !system_parts.is_empty() {
        messages.push(ChatMessage::text("system", system_parts.join("\n\n")));
    }
    // 历史消息回传：文本 + 图片都要带上，否则多轮看图会"失忆"——追问时模型
    // 只收到历史文字，之前发过的图片凭空消失。图片按预算回传（最近 N 轮），
    // 避免长会话把几十张 base64 图片反复塞进请求体导致 token/内存爆炸。
    let (mut selected_history_images, image_budget) =
        select_history_images(&history, history_images.as_ref());
    let dropped_history_images = image_budget.dropped;
    for (index, message) in history.into_iter().enumerate() {
        if message.role != "user" && message.role != "assistant" {
            continue;
        }
        // 图片已在 select_history_images 中按「最近优先」预分配好；这里只按
        // 原始时间顺序取出，避免打乱对话上下文。
        let history_images = if message.role == "user" {
            std::mem::take(&mut selected_history_images[index])
        } else {
            // assistant 消息不会带图（图片由用户上传），即便库里有也忽略。
            Vec::new()
        };
        let text = sanitize_history_text(&message.content);
        // 工具轮的 assistant 正文可能为空，但 tool_calls / 工具结果不能丢：
        // 否则「搜索后追问」时模型看不到自己上轮查到了什么。
        let (restored_calls, restored_results) = if message.role == "assistant" {
            restore_tool_context(message.tool_calls_json.as_deref())
        } else {
            (None, Vec::new())
        };
        let has_tool_context = restored_calls.is_some() || !restored_results.is_empty();
        // 文本与图片都为空的消息没有意义，跳过（例如纯图片消息占位符被清洗后）。
        if text.trim().is_empty() && history_images.is_empty() && !has_tool_context {
            continue;
        }
        // 合法顺序：assistant(tool_calls) → tool(result) → assistant(最终正文)。
        if let Some(calls) = restored_calls {
            messages.push(ChatMessage {
                role: "assistant".into(),
                content: String::new(),
                images: None,
                tool_calls: Some(calls),
                tool_call_id: None,
            });
        }
        if !restored_results.is_empty() {
            messages.extend(restored_results);
        }
        // 工具轮的 assistant 最终正文常为空。assistant(tool_calls) → tool → 空 assistant
        // 的三元组里，末尾空消息对严格校验消息序列的后端是多余的（可能被判 400）。
        if text.trim().is_empty() && history_images.is_empty() && has_tool_context {
            continue;
        }
        let mut cm = ChatMessage::text(&message.role, text);
        if !history_images.is_empty() {
            cm.images = Some(history_images);
        }
        messages.push(cm);
    }
    let mut user_message = ChatMessage::text("user", content.clone());
    // RAG 片段拼在本条 user 消息开头（问题在前更利于模型理解上下文；
    // 片段块在尾部不影响历史前缀缓存）。数据库里的消息保持用户原文。
    if let Some(block) = build_rag_block(&rag) {
        user_message.content = format!("{block}\n\n{}", user_message.content);
    }
    // 视觉图片随本条消息一起发送：UI 的视觉开关不再吞掉用户已附上的图片；
    // 只有模型配置/实测明确不支持视觉时才在下面（event_meta 之后）拦截。
    if !images_data.is_empty() {
        user_message.images = Some(images_data);
    }
    messages.push(user_message);

    // 工具注入：联网搜索是用户显式开启的功能，原生模式下也要生效；
    // get_time / calculate 仍保持仅在自定义模式提供（原生模式保持纯净）。
    let search_without_tools = settings.search_enabled && !capabilities.tools;
    let mut tool_values: Vec<Value> = Vec::new();
    if settings.search_enabled && capabilities.tools {
        tool_values.push(web_search_tool_def());
    }
    if !native && capabilities.tools {
        if let Some(array) = tool_defs().as_array().cloned() {
            tool_values.extend(array);
        }
    }
    let tools = if tool_values.is_empty() {
        None
    } else {
        Some(Value::Array(tool_values))
    };

    let _chat_guard = state.engine.acquire_chat().await;
    state.engine.touch();
    // 每轮请求一个全新令牌：上一轮 cancel 不应影响本轮；
    // 同时订阅 watch 通道，供适配器在空闲等待首 token 时立即被唤醒。
    let cancel_token = {
        let mut guard = state
            .chat_cancel
            .lock()
            .map_err(|_| AppError::Engine("取消状态锁异常".into()))?;
        *guard = CancelToken::new();
        guard.clone()
    };
    if let Ok(mut by_turn) = state.chat_cancel_by_turn.lock() {
        // 每个在途 turn 都由 TurnCancelRegistration::drop 注销；这里绝不能
        // clear()，否则 128 个并发请求同时失去取消令牌，点「停止」对它们全部失效。
        by_turn.insert(turn_id.clone(), cancel_token.clone());
    }
    if state
        .cancelled_chat_turns
        .lock()
        .map(|mut turns| turns.remove(&turn_id))
        .unwrap_or(false)
        || state.global_cancel_epoch.load(Ordering::SeqCst) != start_cancel_epoch
    {
        cancel_token.cancel();
    }

    // 请求诊断基础信息（脱敏：不含聊天正文与 system prompt 文本）。
    let backend = adapter.backend().to_string();
    let model_id = engine_status.model_id.clone().unwrap_or_default();
    // 本轮回复实际使用的模型显示名：优先可读名，回退 id；随助手消息一并落库。
    let reply_model = engine_status
        .model_name
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| engine_status.model_id.clone().filter(|s| !s.is_empty()));
    let options_summary = if native {
        "model defaults (no overrides)".to_string()
    } else {
        format!(
            "temperature={:.2}, top_p={:.2}, num_predict={}, num_ctx={}, think={}",
            settings.temperature,
            settings.top_p,
            settings.max_tokens,
            if settings.num_ctx > 0 { settings.num_ctx.to_string() } else { "model default".into() },
            if settings.reasoning_effort.is_empty() { "model default".into() } else { settings.reasoning_effort.clone() }
        )
    };
    let trace_base = RequestTrace {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: session_id.clone(),
        model_id: model_id.clone(),
        backend,
        behavior_mode: settings.behavior_mode.clone(),
        options_summary,
        has_system: messages.iter().any(|m| m.role == "system"),
        has_tools: tools.is_some(),
        message_count: messages.len(),
        started_at_ms: now_ms(),
        ttft_ms: None,
        duration_ms: 0,
        prompt_tokens: None,
        completion_tokens: None,
        thinking_chars: 0,
        finished: "done".to_string(),
        error: None,
    };

    // 事件元信息与诊断记录共用同一个 requestId，便于把 UI 现象和后端 trace 对齐。
    let event_meta = ChatEventMeta {
        request_id: trace_base.id.clone(),
        session_id: session_id.clone(),
        turn_id,
    };
    if search_without_tools {
        let _ = on_event.send(ChatEvent::Notice {
            meta: event_meta.clone(),
            message: "当前模型不支持工具调用，联网搜索无法自动触发；可换用支持工具调用的模型。".into(),
        });
    }
    // 历史图片被预算裁剪时给出明确提示，避免用户以为模型"忘了"旧图。
    // 复用已有的 Notice 事件，无需新增事件通道。
    if dropped_history_images > 0 {
        let _ = on_event.send(ChatEvent::Notice {
            meta: event_meta.clone(),
            message: format!(
                "本轮只回传了最近 {} 张历史图片，{} 张更早的图片未发送给模型；如需模型查看旧图，请在本轮重新上传。",
                image_budget.image_count, dropped_history_images
            ),
        });
    }
    // 带图请求前置闸门：纯文本 MLX 模型（无 vision_config）、无 mmproj 的 GGUF、
    // 实测不支持视觉的模型，对 image_url 会直接报错。分两种情形：
    // - 当前消息带图 → 明确报错（用户意图明确），给出可行动提示；切换成视觉模型
    //   后可直接重新生成这一轮。用户消息已落库。
    // - 当前是纯文本追问、仅历史回传了图片 → 若模型不支持视觉，静默剥离历史图片，
    //   让文本对话照常继续，避免"因为历史里有过图就整个请求失败"。
    let history_had_images = messages
        .iter()
        .take(messages.len().saturating_sub(1)) // 排除最后一条当前消息
        .any(|m| m.images.is_some());
    let vision_unsupported = state.engine.vision_unsupported_reason().await;
    if has_images {
        if let Some(reason) = vision_unsupported {
            let model = reply_model.as_deref().unwrap_or("当前模型");
            let message = format!(
                "{model} 不支持图片输入（{reason}）。请切换到支持视觉的模型后重试，或移除图片、用文字描述内容。"
            );
            let _ = on_event.send(ChatEvent::Error {
                meta: event_meta.clone(),
                message,
                partial: String::new(),
            });
            let mut trace = trace_base.clone();
            trace.finished = "error".into();
            trace.error = Some(reason);
            state.traces.push(trace);
            return Ok(());
        }
    } else if history_had_images && vision_unsupported.is_some() {
        for m in &mut messages {
            m.images = None;
        }
    }
    let sink = Arc::new(Mutex::new({
        let mut s = SinkState::default();
        s.created_at = Some(Instant::now());
        s
    }));
    let sink_handle = sink.clone();
    let channel_handle = on_event.clone();
    let sink_cancel = cancel_token.clone();
    let sink_meta = event_meta.clone();
    // 首个 thinking 增量到达就即时回填思考能力，让 UI 标签在「当前轮」就纠正，
    // 而不是等到整轮结束才翻成支持（用户截图里正是边思考边显示「不支持」的矛盾态）。
    let sink_engine = state.engine.clone();
    let sink_model_id = model_id.clone();
    let reasoning_confirmed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sink_reasoning_confirmed = reasoning_confirmed.clone();
    let mut delta_sink = move |delta: Delta| -> AppResult<()> {
        if sink_cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        // 长生成期间持续刷新活跃时间：空闲卸载不能把正在推理的引擎当成闲置。
        sink_engine.touch();
        {
            let mut state = sink_handle
                .lock()
                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
            state.push(delta);
            let (text, thinking) = state.take_due();
            if !text.is_empty() || !thinking.is_empty() {
                drop(state);
                if !text.is_empty() {
                    channel_handle
                        .send(ChatEvent::Delta {
                            meta: sink_meta.clone(),
                            text,
                        })
                        .map_err(|_| AppError::Cancelled)?;
                }
                if !thinking.is_empty() {
                    // 实测到思考输出 → 即时把该模型的 reasoning 能力翻正（一次性）。
                    if !sink_reasoning_confirmed.load(std::sync::atomic::Ordering::Relaxed) {
                        sink_reasoning_confirmed.store(true, std::sync::atomic::Ordering::Relaxed);
                        let (generation, current_model) = sink_engine.probe_token();
                        if current_model.as_deref() == Some(sink_model_id.as_str()) {
                            sink_engine.confirm_reasoning_runtime(&sink_model_id, generation);
                        }
                    }
                    channel_handle
                        .send(ChatEvent::Thinking {
                            meta: sink_meta.clone(),
                            text: thinking,
                        })
                        .map_err(|_| AppError::Cancelled)?;
                }
            }
        }
        Ok(())
    };

    let mut tool_calls_record: Option<Value> = None;
    // 多轮工具调用时每一轮都要落库；UI 会把卡片拼接展示，数据库不能只留最后一轮。
    let mut tool_calls_accumulated: Vec<Value> = Vec::new();
    let mut final_done = ChatDone::default();
    // 多轮工具调用时每轮都会重新推理并重新计费；只取最后一轮的 usage 会让
    // token 面板、诊断 trace 与 TPS 严重偏低。这里按轮累加，溢出时饱和。
    let mut total_prompt_tokens: Option<i64> = None;
    let mut total_completion_tokens: Option<i64> = None;
    let mut current_messages = messages;
    // 一旦执行过工具，后续轮次不再发送工具定义：模型拿到结果后必须直接回答。
    // 这是防止「反复搜索 → 轮次耗尽 → 空回答」的关键闸门。
    let mut tools_delivered = false;
    // 可拓展采样参数只装配一次，所有工具轮次/重试复用同一份快照。
    let extra_sampling = ExtraSampling::from_settings(&settings);

    let outcome = async {
        // 思考开关与档位是用户显式控制，原生模式同样必须落地：
        // 否则界面显示「思考 高」，请求里却没有任何思考参数，模型只能按模板默认走
        // （Qwen 系列默认不开启思考），表现为「切换档位没反应 / 不点就不思考」。
        let level = settings.reasoning_effort.trim().to_string();
        // auto / 空值 = 不写思考参数，完全交给模型模板的默认行为。
        let auto_level = level.is_empty() || level == "auto";
        let thinking_on = settings.thinking_enabled && !auto_level && level != "off";
        // 注意：OpenAI 兼容适配器的 backend() 统一是 "openai"，运行时类型必须取
        // 引擎状态里的 backend（mlx / mlx-vlm / mistralrs / ollama / llama.cpp）。
        let runtime_backend = engine_status.backend.clone().unwrap_or_default();
        // 需要布尔开关的运行时：mlx_lm.server 只认 chat_template_kwargs.enable_thinking，
        // 不会理解 effort 档位；Ollama 则相反，用原生 think=low/medium/high 表达强度。
        let bool_thinking_runtime = matches!(
            runtime_backend.as_str(),
            "mlx" | "mlx-vlm" | "mistralrs" | "llama.cpp" | "llamacpp" | "onnx"
        );
        // 能力未识别思考的模型不注入 enable_thinking=true（实测会让 mlx-vlm 白跑一段
        // 不可见思考）；关闭时仍显式下发 false，确保「关」真的关掉。
        // Ollama / 远端 OpenAI 兼容服务不下发 true，交给 reasoning_effort 驱动，
        // 避免把它们的低/中/高档位覆盖成同一个布尔值。
        let enable_thinking = if auto_level {
            // 跟随模型：开启状态下什么都不写；用户明确关闭总开关才强制 false。
            (!settings.thinking_enabled).then_some(false)
        } else if thinking_on {
            (bool_thinking_runtime && capabilities.reasoning).then_some(true)
        } else {
            Some(false)
        };
        // off / auto 都不写成 reasoning_effort（部分 OpenAI 兼容接口不接受这些值），
        // 交给 enable_thinking 或模型默认表达。
        let reasoning_effort = capabilities
            .reasoning
            .then_some(level.clone())
            .filter(|effort| effort != "off" && effort != "auto" && !effort.is_empty());
        // 思考需要正文预算：MLX / OpenAI 兼容服务默认只给 512 token，
        // 思考型模型会在思考阶段耗尽预算、正文为空，或在中途被截断。
        // 开启思考时显式给足预算，原生模式也一样——否则「思考」本身不可用。
        let thinking_max_tokens = thinking_on.then(|| settings.max_tokens.max(MLX_DEFAULT_MAX_TOKENS));
        // mlx_lm.server / mlx_vlm.server 的 CLI 默认是 --temp 0（贪心）+ 512 token。
        // 这不是「模型默认」而是运行时缺省值：贪心解码在思考阶段极易反复输出同一段
        // 文本（用户看到的「一直重复 thinking 同一段」）。原生模式仍不覆盖模型定义，
        // 但对这类本地运行时必须补上可用的采样默认值，否则思考功能本身不可用。
        let greedy_runtime = matches!(runtime_backend.as_str(), "mlx" | "mlx-vlm" | "mistralrs");
        // 输出上限不能固定 4096：长答案/代码会被硬截断（用户看到的「容易断」）。
        // MLX 运行时没有 num_ctx 请求字段，上下文窗口由模型决定；这里按实际窗口
        // 留出安全余量作为输出预算，效果接近终端里不设上限的体验。
        let active_ctx = engine_status.active_ctx as u32;
        let runtime_max_tokens = greedy_runtime
            .then(|| {
                let ceiling = if active_ctx > 2048 {
                    active_ctx.saturating_sub(1024)
                } else {
                    settings.max_tokens.max(MLX_DEFAULT_MAX_TOKENS)
                };
                Some(ceiling.max(MLX_DEFAULT_MAX_TOKENS))
            })
            .unwrap_or(thinking_max_tokens);
        // 软上限：输出预算压到「窗口 - 预计 prompt」以内，避免 prompt + 输出溢出。
        let runtime_max_tokens = if soft_ctx_limit > 0 {
            let estimated_prompt = current_messages
                .iter()
                .map(|message| estimate_text_tokens(&message.content) + 8)
                .sum::<u64>();
            let remain = soft_ctx_limit.saturating_sub(estimated_prompt).max(512) as u32;
            Some(
                runtime_max_tokens
                    .unwrap_or(MLX_DEFAULT_MAX_TOKENS)
                    .min(remain),
            )
        } else {
            runtime_max_tokens
        };
        for _ in 0..crate::constants::MAX_TOOL_ROUNDS {
            let active_tools = if tools_delivered { None } else { tools.as_ref() };
            // 原生默认模式：采样参数保持 None，让模型用自己的默认值。
            // 自定义模式：把用户显式配置写入请求（Option::Some）。
            let request = if native {
                ChatReq {
                    model: String::new(),
                    messages: current_messages.as_slice(),
                    tools: active_tools,
                    // 贪心运行时补上默认采样，避免复读；其余模型保持原生默认。
                    temperature: greedy_runtime.then_some(settings.temperature),
                    top_p: greedy_runtime.then_some(settings.top_p),
                    // 思考相关参数是产品显式控制，不属于「采样默认值」，原生模式下也下发。
                    max_tokens: runtime_max_tokens,
                    enable_thinking,
                    reasoning_effort: reasoning_effort.clone(),
                    ..Default::default()
                }
            } else {
                ChatReq {
                    model: String::new(),
                    messages: current_messages.as_slice(),
                    temperature: Some(settings.temperature),
                    top_p: Some(settings.top_p),
                    max_tokens: thinking_max_tokens.or(Some(settings.max_tokens)),
                    num_ctx: (settings.num_ctx > 0).then_some(settings.num_ctx),
                    reasoning_effort: reasoning_effort.clone(),
                    enable_thinking,
                    tools: active_tools,
                    top_k: extra_sampling.top_k,
                    presence_penalty: extra_sampling.presence_penalty,
                    frequency_penalty: extra_sampling.frequency_penalty,
                    repeat_penalty: extra_sampling.repeat_penalty,
                    seed: extra_sampling.seed,
                    stop: extra_sampling.stop.clone(),
                    extra_body: extra_sampling.extra_body.clone(),
                    tool_choice: None,
                }
            };
            let streamed = adapter
                .chat_stream(&request, &mut delta_sink, &cancel_token)
                .await?;
            // byte-level BPE 模型（典型：GPT-2）逐 token 流式输出时，服务端可能在
            // 单个 token 内就对半个 UTF-8 做 lossy 解码，客户端收到的是已成型的
            // U+FFFD。此时改用非流式请求让服务端一次性 detokenize 完整字节序列。
            let done = if response_is_corrupted(&streamed)
                && tool_calls_record.is_none()
                && !has_tool_calls(&streamed.tool_calls)
                && !cancel_token.is_cancelled()
            {
                let _ = on_event.send(ChatEvent::Replace {
                    meta: event_meta.clone(),
                    text: String::new(),
                    thinking: String::new(),
                });
                match adapter.chat_once(&request, &cancel_token).await {
                    Ok(once)
                        if !response_is_corrupted(&once) && !once.content.trim().is_empty() =>
                    {
                        // 非流式响应不一定带思考字段；回退到流式已收到的思考，
                        // 否则重试成功后用户已看到的推理过程会被 Replace 清空。
                        let thinking = once
                            .thinking
                            .clone()
                            .or_else(|| streamed.thinking.clone())
                            .unwrap_or_default();
                        {
                            let mut state = sink
                                .lock()
                                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
                            state.reset_with(&once.content, &thinking);
                        }
                        let _ = on_event.send(ChatEvent::Replace {
                            meta: event_meta.clone(),
                            text: once.content.clone(),
                            thinking,
                        });
                        once
                    }
                    // 取消必须原样上抛：否则部分/乱码正文会被当成成功回答落库，
                    // 用户点了「停止」却看到 Done，trace 也记成正常完成。
                    Err(err) if matches!(err, AppError::Cancelled) => return Err(err),
                    _ => {
                        // 重试失败时恢复已生成内容，至少不让用户看到空白气泡。
                        // 必须同步清掉 sink 里的残留增量：否则随后 send_pending 会
                        // 把旧尾巴再发一遍，前端在 Replace 之后又追加出重复段落。
                        let thinking = streamed.thinking.clone().unwrap_or_default();
                        {
                            let mut state = sink
                                .lock()
                                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
                            state.reset_with(&streamed.content, &thinking);
                        }
                        let _ = on_event.send(ChatEvent::Replace {
                            meta: event_meta.clone(),
                            text: streamed.content.clone(),
                            thinking,
                        });
                        streamed
                    }
                }
            } else {
                streamed
            };
            // 思考型模型可能在 thinking 阶段耗尽输出预算（服务端默认 512 token），
            // 正文尚未开始就被截断：流正常结束但 content 为空、thinking 非空。
            // 直接保存会显示「模型未返回内容」，用户误以为模型失败。这里用关闭思考
            // 的非流式请求重试一次，让服务端持有完整字节序列后再输出正文。
            let done = if done.content.trim().is_empty()
                && done.thinking.as_ref().is_some_and(|t| !t.trim().is_empty())
                && tool_calls_record.is_none()
                && !has_tool_calls(&done.tool_calls)
                && !cancel_token.is_cancelled()
            {
                let _ = on_event.send(ChatEvent::Notice {
                    meta: event_meta.clone(),
                    message: "思考过程耗尽了输出长度，已自动关闭思考重试生成正文".into(),
                });
                let retry_req = ChatReq {
                    model: String::new(),
                    messages: current_messages.as_slice(),
                    // 复用本轮 request 的采样设置：这里只关闭思考、加大正文预算，
                    // 不能把用户在自定义模式下设置的 temperature/top_p/num_ctx 抹掉。
                    temperature: request.temperature,
                    top_p: request.top_p,
                    // 思考已停止，单独给一个充足的正文预算（不受原生模式影响）。
                    max_tokens: Some(settings.max_tokens.max(MLX_DEFAULT_MAX_TOKENS)),
                    num_ctx: request.num_ctx,
                    reasoning_effort: Some("off".to_string()),
                    enable_thinking: Some(false),
                    tools: None,
                    top_k: extra_sampling.top_k,
                    presence_penalty: extra_sampling.presence_penalty,
                    frequency_penalty: extra_sampling.frequency_penalty,
                    repeat_penalty: extra_sampling.repeat_penalty,
                    seed: extra_sampling.seed,
                    stop: extra_sampling.stop.clone(),
                    extra_body: extra_sampling.extra_body.clone(),
                    tool_choice: None,
                };
                let _ = on_event.send(ChatEvent::Replace {
                    meta: event_meta.clone(),
                    text: String::new(),
                    thinking: String::new(),
                });
                match adapter.chat_once(&retry_req, &cancel_token).await {
                    Ok(once)
                        if !once.content.trim().is_empty()
                            && !response_is_corrupted(&once) =>
                    {
                        {
                            let mut state = sink
                                .lock()
                                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
                            state.reset_with(&once.content, "");
                        }
                        let _ = on_event.send(ChatEvent::Replace {
                            meta: event_meta.clone(),
                            text: once.content.clone(),
                            thinking: String::new(),
                        });
                        once
                    }
                    Err(err) if matches!(err, AppError::Cancelled) => return Err(err),
                    _ => {
                        // 重试失败：保留原始思考过程，至少让用户看到模型推理到了哪里。
                        // 同样清空 sink 残留，避免 send_pending 重复刷出旧思考。
                        let original = done.thinking.clone().unwrap_or_default();
                        {
                            let mut state = sink
                                .lock()
                                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
                            state.reset_with("", &original);
                        }
                        let _ = on_event.send(ChatEvent::Replace {
                            meta: event_meta.clone(),
                            text: String::new(),
                            thinking: original.clone(),
                        });
                        let _ = on_event.send(ChatEvent::Notice {
                            meta: event_meta.clone(),
                            message: "重试仍未生成正文，可在设置中关闭思考或调高最大生成长度".into(),
                        });
                        done
                    }
                }
            } else {
                done
            };
            {
                let mut state = sink
                    .lock()
                    .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
                send_pending(&on_event, &mut state, &event_meta)?;
            }
            // 多轮工具调用：此前每轮都直接覆盖 final_done，导致第 1 轮工具前
            // 产生的思考被第 2 轮（通常无思考）冲掉，刷新后推理过程消失。
            // 合并两轮的非空思考，保证落库内容覆盖整段推理。
            let merged_thinking = match (final_done.thinking.clone(), done.thinking.clone()) {
                (Some(prev), Some(cur)) if !prev.is_empty() && !cur.is_empty() && prev != cur => {
                    Some(format!("{prev}\n\n{cur}"))
                }
                (Some(prev), _) if !prev.is_empty() => Some(prev),
                (_, cur) => cur,
            };
            total_prompt_tokens = add_usage(total_prompt_tokens, done.prompt_tokens);
            total_completion_tokens = add_usage(total_completion_tokens, done.completion_tokens);
            final_done = done.clone();
            final_done.thinking = merged_thinking;

            let calls = done
                .tool_calls
                .clone()
                .filter(|value| value.as_array().map(|a| !a.is_empty()).unwrap_or(false));
            let Some(calls) = calls else {
                break;
            };
            if tools_delivered {
                // 工具结果已经给过，模型却还在尝试调用工具：不再执行，
                // 直接用非流式请求强制它基于已有上下文输出正文，避免把轮次烧光。
                let _ = on_event.send(ChatEvent::Notice {
                    meta: event_meta.clone(),
                    message: "已获取搜索结果，正在基于结果生成回答".into(),
                });
                let forced = if native {
                    ChatReq {
                        model: String::new(),
                        messages: current_messages.as_slice(),
                        tools: None,
                        // 工具结果已拿到，这一轮必须尽快给出正文：显式关闭思考并给足预算。
                        max_tokens: Some(settings.max_tokens.max(MLX_DEFAULT_MAX_TOKENS)),
                        enable_thinking: Some(false),
                        ..Default::default()
                    }
                } else {
                    ChatReq {
                        model: String::new(),
                        messages: current_messages.as_slice(),
                        temperature: Some(settings.temperature),
                        top_p: Some(settings.top_p),
                        max_tokens: Some(settings.max_tokens.max(MLX_DEFAULT_MAX_TOKENS)),
                        num_ctx: (settings.num_ctx > 0).then_some(settings.num_ctx),
                        reasoning_effort: None,
                        enable_thinking: Some(false),
                        tools: None,
                        top_k: extra_sampling.top_k,
                        presence_penalty: extra_sampling.presence_penalty,
                        frequency_penalty: extra_sampling.frequency_penalty,
                        repeat_penalty: extra_sampling.repeat_penalty,
                        seed: extra_sampling.seed,
                        stop: extra_sampling.stop.clone(),
                        extra_body: extra_sampling.extra_body.clone(),
                        tool_choice: None,
                    }
                };
                match adapter.chat_once(&forced, &cancel_token).await {
                    Ok(once)
                        if !once.content.trim().is_empty()
                            && !response_is_corrupted(&once) =>
                    {
                        // 与乱码重试同口径：非流式不带思考时沿用工具轮已显示的思考，
                        // 并把 sink 重置到同一份内容，避免后续 pending 再追加旧尾巴。
                        let thinking = once
                            .thinking
                            .clone()
                            .or_else(|| final_done.thinking.clone())
                            .unwrap_or_default();
                        {
                            let mut state = sink
                                .lock()
                                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
                            state.reset_with(&once.content, &thinking);
                        }
                        let _ = on_event.send(ChatEvent::Replace {
                            meta: event_meta.clone(),
                            text: once.content.clone(),
                            thinking: thinking.clone(),
                        });
                        total_prompt_tokens = add_usage(total_prompt_tokens, once.prompt_tokens);
                        total_completion_tokens = add_usage(total_completion_tokens, once.completion_tokens);
                        final_done = once;
                        final_done.thinking = Some(thinking);
                    }
                    Err(err) if matches!(err, AppError::Cancelled) => return Err(err),
                    _ => {
                        let fallback = "（已获取搜索结果，但模型未能生成最终回答，请重试或简化问题。）".to_string();
                        {
                            let mut state = sink
                                .lock()
                                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
                            state.reset_with(&fallback, "");
                        }
                        let _ = on_event.send(ChatEvent::Replace {
                            meta: event_meta.clone(),
                            text: fallback.clone(),
                            thinking: String::new(),
                        });
                        final_done.content = fallback;
                        // UI 已清空思考，落库也必须清空，否则刷新后冒出看不见的旧思考。
                        final_done.thinking = None;
                    }
                }
                break;
            }
            let allowed = allowed_tool_names(&tools);
            let results = execute_tools(
                &calls,
                &state.http,
                &settings,
                &allowed,
                &cancel_token,
            )
            .await?;
            let _ = on_event.send(ChatEvent::ToolCall {
                meta: event_meta.clone(),
                calls: calls.clone(),
                results: results.clone(),
            });
            // 入库保存「执行结果」而不是模型原始 calls：原始 calls 的字段是
            // function.arguments 字符串，前端 parseStoredCalls 读取 name/arguments/result，
            // 会话结束后卡片会变成「tool / — / —」且搜索来源无法点击。
            // results 是 execute_tools 的统一结构，与实时事件完全一致。
            let round_records = tool_results_for_storage(&results);
            if let Some(array) = round_records.as_array() {
                tool_calls_accumulated.extend(array.iter().cloned());
            }
            tool_calls_record = Some(Value::Array(tool_calls_accumulated.clone()));
            current_messages.push(ChatMessage {
                role: "assistant".into(),
                content: done.content.clone(),
                images: None,
                tool_calls: Some(calls.clone()),
                tool_call_id: None,
            });
            if let (Some(call_list), Some(result_list)) = (calls.as_array(), results.as_array()) {
                for (call, result) in call_list.iter().zip(result_list.iter()) {
                    // 与适配器合成 id 的口径一致：上游未给 id 时按 index 生成，
                    // 并行调用不能全部回落成 call_0。
                    let call_id = call
                        .get("id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            call.get("index")
                                .and_then(|v| v.as_u64())
                                .map(|i| format!("call_{i}"))
                        })
                        .unwrap_or_else(|| "call_0".to_string());
                    // web_search 返回 context（带来源链接的结构化文本），
                    // 其它工具回灌 result JSON。两者都作为 role=tool 消息交给模型。
                    let payload = result
                        .get("context")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| {
                            result.get("result").cloned().unwrap_or(Value::Null).to_string()
                        });
                    current_messages.push(ChatMessage {
                        role: "tool".into(),
                        content: payload,
                        images: None,
                        tool_calls: None,
                        tool_call_id: Some(call_id),
                    });
                }
            }
            // 结果已回灌；下一轮不再给工具定义，模型只能基于结果回答。
            tools_delivered = true;
        }
        final_done.prompt_tokens = total_prompt_tokens;
        final_done.completion_tokens = total_completion_tokens;
        Ok::<ChatDone, AppError>(final_done)
    }
    .await;

    let (produced, produced_thinking, pending_text, pending_thinking, ttft_ms, duration_ms) = {
        let mut state = sink
            .lock()
            .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
        let (pending_text, pending_thinking) = state.take_all();
        let ttft = state.first_delta_at.and_then(|first| {
            state.created_at.map(|created| first.duration_since(created).as_millis() as i64)
        });
        let duration = state
            .created_at
            .map(|created| created.elapsed().as_millis() as i64)
            .unwrap_or(0);
        (
            state.produced.clone(),
            state.produced_thinking.clone(),
            pending_text,
            pending_thinking,
            ttft,
            duration,
        )
    };
    if !pending_text.is_empty() {
        let _ = on_event.send(ChatEvent::Delta {
            meta: event_meta.clone(),
            text: pending_text,
        });
    }
    if !pending_thinking.is_empty() {
        let _ = on_event.send(ChatEvent::Thinking {
            meta: event_meta.clone(),
            text: pending_thinking,
        });
    }

    // 运行时实测回填思考能力：本地模型家族白名单永远追不上新模型（LFM2.5 等会
    // 思考却识别不出）。既然本轮后端真的吐出了 thinking，就是支持思考的铁证——
    // 把能力翻成 true 并持久化/广播，让 UI 标签、设置开关与本轮实际行为一致。
    // probe_token 实时取 generation + 当前 model_id，避免生成期间切模型后误写。
    if !produced_thinking.is_empty() {
        let (generation, current_model) = state.engine.probe_token();
        if current_model.as_deref() == Some(model_id.as_str()) {
            state.engine.confirm_reasoning_runtime(&model_id, generation);
        }
    }

    // 记录请求诊断（脱敏，只读元数据）。各结局分支用不同 finished/error 填充。
    let record_trace = |mut t: RequestTrace,
                        prompt_tokens: Option<i64>,
                        completion_tokens: Option<i64>,
                        thinking_chars: usize,
                        finished: &str,
                        error: Option<String>| {
        t.ttft_ms = ttft_ms;
        t.duration_ms = duration_ms;
        t.prompt_tokens = prompt_tokens;
        t.completion_tokens = completion_tokens;
        t.thinking_chars = thinking_chars;
        t.finished = finished.to_string();
        t.error = error;
        state.traces.push(t);
    };

    match outcome {
        Ok(done) => {
            state.engine.report_request_ok();
            let final_content = if done.content.trim().is_empty() {
                produced.clone()
            } else {
                done.content.clone()
            };
            let thinking = done
                .thinking
                .clone()
                .or_else(|| (!produced_thinking.is_empty()).then(|| produced_thinking.clone()));
            let thinking_chars = thinking.as_ref().map(|text| text.chars().count()).unwrap_or(0);
            // 落库失败不能让命令直接返回 Err：那样前端收不到任何终态事件，
            // 气泡会永远停在「生成中」。用 Error 事件把已生成的正文带回前端。
            let record = match save_assistant(
                &state,
                &session_id,
                final_content.clone(),
                thinking,
                tool_calls_record,
                done.prompt_tokens,
                done.completion_tokens,
                reply_model.clone(),
            )
            .await
            {
                Ok(record) => record,
                Err(err) => {
                    let message = format!(
                        "回答已生成，但保存失败：{}。请刷新会话查看。",
                        err.message()
                    );
                    let _ = on_event.send(ChatEvent::Error {
                        meta: event_meta.clone(),
                        message: message.clone(),
                        partial: final_content,
                    });
                    record_trace(
                        trace_base.clone(),
                        done.prompt_tokens,
                        done.completion_tokens,
                        thinking_chars,
                        "error",
                        Some(message),
                    );
                    return Ok(());
                }
            };
            let _ = on_event.send(ChatEvent::Done {
                meta: event_meta.clone(),
                message: record,
                prompt_tokens: done.prompt_tokens,
                completion_tokens: done.completion_tokens,
            });
            record_trace(
                trace_base.clone(),
                done.prompt_tokens,
                done.completion_tokens,
                thinking_chars,
                "done",
                None,
            );
            Ok(())
        }
        Err(AppError::Cancelled) => {
            let thinking_chars = produced_thinking.chars().count();
            let record = if produced.trim().is_empty() {
                None
            } else {
                save_assistant(
                    &state,
                    &session_id,
                    produced,
                    (!produced_thinking.is_empty()).then_some(produced_thinking),
                    tool_calls_record,
                    None,
                    None,
                    reply_model.clone(),
                )
                .await
                .ok()
            };
            let _ = on_event.send(ChatEvent::Cancelled {
                meta: event_meta.clone(),
                message: record,
            });
            record_trace(
                trace_base.clone(),
                None,
                None,
                thinking_chars,
                "cancelled",
                None,
            );
            Ok(())
        }
        Err(err) => {
            let thinking_chars = produced_thinking.chars().count();
            if !produced.trim().is_empty() {
                let _ = save_assistant(
                    &state,
                    &session_id,
                    produced.clone(),
                    (!produced_thinking.is_empty()).then_some(produced_thinking),
                    tool_calls_record,
                    None,
                    None,
                    reply_model.clone(),
                )
                .await;
            }
            let error_message = err.message();
            // Metal 粘性计算错误会被改写为可读提示并触发引擎自愈；
            // 追踪记录保留原始错误原文，便于事后排查。
            let display_message = state
                .engine
                .report_request_failed(error_message.clone())
                .unwrap_or_else(|| error_message.clone());
            // 前置闸门只覆盖本地 MLX config；外部 OpenAI 兼容服务的视觉拒绝在这里兜底。
            let display_message = if has_images {
                vision_input_error(&error_message, reply_model.as_deref())
                    .unwrap_or(display_message)
            } else {
                display_message
            };
            let _ = on_event.send(ChatEvent::Error {
                meta: event_meta.clone(),
                message: display_message,
                partial: produced,
            });
            record_trace(
                trace_base.clone(),
                None,
                None,
                thinking_chars,
                "error",
                Some(error_message),
            );
            Ok(())
        }
    }
}

/// 摘要提示词：保留可继续对话所需的信息，去掉寒暄与重复。
const SUMMARY_PROMPT: &str = "你负责把一段对话历史压缩成可供后续对话继续使用的摘要。

要求：
1. 保留用户的目标与需求、已确认的事实与偏好、关键数据、结论和未完成事项；
2. 删除寒暄、重复表述与无关细节；
3. 用简洁的中文条目输出，总长度不超过 400 字；
4. 只输出摘要正文，不要添加标题、前缀或解释。";

/// 单条消息进摘要前保留的最大字符数，避免一条超长回答占满摘要请求。
const SUMMARY_MESSAGE_CHARS: usize = 600;
/// 单次参与摘要的消息条数上限（优先最近的旧消息）。
const SUMMARY_MESSAGE_LIMIT: usize = 24;
/// 摘要输出上限。
const SUMMARY_MAX_TOKENS: u32 = 1024;

/// 压缩会话上下文：把「最近 keep_recent 条」之前的消息交给当前模型生成摘要。
///
/// 非破坏性：原始消息完整保留在数据库；摘要写入 kv（session.summary:<id>），
/// 由 chat_send 在组装上下文时用它替换 cutoff 之前的消息。
/// 返回 None 表示消息太少或没有新增可压缩内容（不是错误）。
#[tauri::command]
pub async fn chat_compress(
    state: State<'_, AppState>,
    session_id: String,
    keep_recent: Option<u32>,
) -> AppResult<Option<ChatSummaryRecord>> {
    // 至少保留最近 4 条，避免把正在进行的问答也摘要掉。
    let keep = keep_recent.unwrap_or(12).clamp(4, 200) as usize;
    let sid = session_id.clone();
    let db = state.db.clone();
    // 只读压缩需要的旧消息（不带图片 base64），长会话也不会整段加载。
    let (input, previous) = db::call(&db, move |conn| {
        let previous = store::get_chat_summary(conn, &sid)?;
        let after = previous.as_ref().map(|record| record.cutoff_at).unwrap_or(0);
        let input = store::load_compression_input(conn, &sid, keep, after, SUMMARY_MESSAGE_LIMIT)?;
        Ok((input, previous))
    })
    .await?;

    // 消息太少时摘要本身的开销大于收益。
    if input.total <= (keep + 2) as i64 {
        return Ok(None);
    }
    let Some(cutoff_at) = input.split_at else {
        return Ok(None);
    };
    let previous_cutoff = previous.as_ref().map(|record| record.cutoff_at).unwrap_or(0);
    // 没有比上次摘要更新的旧消息：重复压缩不会带来任何变化，直接返回。
    if cutoff_at <= previous_cutoff {
        return Ok(None);
    }

    let mut transcript = String::new();
    for message in &input.older {
        let text = sanitize_history_text(&message.content);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let role = if message.role == "user" { "用户" } else { "助手" };
        transcript.push_str(&format!(
            "{role}：{}\n\n",
            truncate_chars(text, SUMMARY_MESSAGE_CHARS)
        ));
    }
    if transcript.trim().is_empty() {
        return Ok(None);
    }

    // 压缩必须复用当前已加载模型；不在这里强制加载，避免用户只是想压缩却触发了重载。
    let adapter = state
        .engine
        .adapter()
        .await
        .ok_or_else(|| AppError::Engine("模型尚未加载，请先加载模型后再压缩上下文".into()))?;
    let previous_summary = previous
        .as_ref()
        .map(|record| record.summary.trim())
        .filter(|text| !text.is_empty());
    let prompt = match previous_summary {
        Some(prev) => format!(
            "{SUMMARY_PROMPT}\n\n此前摘要：\n{prev}\n\n需要合并压缩的新对话：\n{transcript}"
        ),
        None => format!("{SUMMARY_PROMPT}\n\n需要压缩的对话：\n{transcript}"),
    };

    let _guard = state.engine.acquire_chat().await;
    state.engine.touch();
    let cancel = CancelToken::new();
    let request_messages = vec![ChatMessage::text("user", prompt)];
    let request = ChatReq {
        model: String::new(),
        messages: &request_messages,
        temperature: Some(0.2),
        top_p: Some(0.9),
        max_tokens: Some(SUMMARY_MAX_TOKENS),
        // 摘要要便宜且直接：显式关闭思考，避免思考型模型先花一大段预算。
        enable_thinking: Some(false),
        ..Default::default()
    };
    let done = adapter.chat_once(&request, &cancel).await?;
    let summary_text = done.content.trim();
    if summary_text.is_empty() {
        return Err(AppError::Engine(
            "摘要生成失败：模型未返回内容，请确认模型可用后重试".into(),
        ));
    }

    let record = ChatSummaryRecord {
        summary: summary_text.to_string(),
        cutoff_at,
        // 被摘要覆盖的累计消息数 = 总条数 - 仍按原文发送的最近 keep 条。
        compressed_count: (input.total - keep as i64).max(0),
        updated_at: now_ms(),
    };
    let record_for_db = record.clone();
    let sid = session_id.clone();
    let db = state.db.clone();
    db::call(&db, move |conn| store::set_chat_summary(conn, &sid, &record_for_db)).await?;
    Ok(Some(record))
}

/// 读取会话的上下文压缩摘要（前端在切换会话时加载，用于展示摘要卡片）。
#[tauri::command]
pub async fn chat_summary_get(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Option<ChatSummaryRecord>> {
    let db = state.db.clone();
    let sid = session_id;
    db::call(&db, move |conn| store::get_chat_summary(conn, &sid)).await
}

///  AI 自动生成会话标题：读取会话首轮对话，用当前已加载模型归纳一个简短标题。///
///  设计：
///  - 复用当前 adapter，不额外加载模型；`max_tokens` 很小、`temperature` 低，开销可忽略。
///  - 仅当标题仍为默认「新对话」时才生成，避免覆盖用户手动重命名。
///  - 结果通过 `session:title-updated` 事件推送；失败静默返回，由前端保留本地兜底标题。
#[tauri::command]
pub async fn session_generate_title(
    state: State<'_, AppState>,
    app: AppHandle,
    session_id: String,
    fallback_title: Option<String>,
) -> AppResult<Option<String>> {
    // 1. 读取会话与消息，确认需要生成。
    //    前端在发送时已用本地规则设置了一个兜底标题（如首句截取），这里只要当前标题
    //    仍是默认标题或该兜底标题，就说明用户没有手动改过，可以安全用 AI 标题覆盖。
    let sid = session_id.clone();
    let db = state.db.clone();
    let (session, messages) = db::call(&db, move |conn| {
        let session = store::get_session(conn, &sid)?;
        let messages = store::list_messages(conn, &sid)?;
        Ok((session, messages))
    })
    .await?;
    match session {
        Some(s)
            if s.title == "新对话"
                || s.title == "图片对话"
                || fallback_title.as_deref().is_some_and(|t| !t.is_empty() && s.title == t) => {}
        _ => return Ok(None),
    }
    if messages.is_empty() {
        return Ok(None);
    }

    // 2. 复用当前已加载模型；引擎空闲卸载后无适配器时静默跳过（避免为生成标题重新加载模型）。
    let adapter = match state.engine.adapter().await {
        Some(a) => a,
        None => {
            log::debug!("跳过 AI 标题生成：引擎未加载模型");
            return Ok(None);
        }
    };

    // 3. 组装精简对话素材：最多取前 4 条，每条截断，避免长文拖慢标题生成。
    let mut transcript = String::new();
    for m in messages.iter().take(4) {
        let role = if m.role == "user" { "用户" } else { "助手" };
        let text = truncate_chars(m.content.trim(), 160);
        if text.is_empty() {
            continue;
        }
        transcript.push_str(&format!("{role}：{text}\n"));
    }
    if transcript.trim().is_empty() {
        return Ok(None);
    }
    let req = ChatReq {
        model: String::new(),
        messages: &[
            ChatMessage::text(
                "system",
                "你是会话标题生成器。根据下面的对话内容，生成一个最能概括对话主题的简短标题。" // 约束在下面单独给出，便于模型理解
            ),
            ChatMessage::text(
                "user",
                format!(
                    "对话内容：\n{transcript}\n要求：只输出一个标题，不超过 18 个汉字，不要引号、不要标点结尾、不要解释、不要前缀。标题："
                ),
            ),
        ],
        temperature: Some(0.3),
        top_p: Some(0.9),
        // 标题是短任务：强制关闭思考并留足 token，避免 thinking 吃光预算导致 content 为空、
        // 标题静默生成失败（用户反馈「不会自动总结标题」的根因）。
        max_tokens: Some(128),
        reasoning_effort: Some("off".to_string()),
        enable_thinking: Some(false),
        tools: None,
        ..Default::default()
    };

    // 标题是可选的后台任务，绝不能阻塞用户对话。用 try_lock：若当前有对话正在
    // 占用模型，直接跳过标题生成（下次新建会话仍会用本地兜底标题）。这样用户的
    // 下一条消息永远不必排在标题任务后面，首字延迟不受影响。
    let Some(_title_chat_guard) = state.engine.acquire_chat_try() else {
        log::debug!("跳过 AI 标题生成：模型正在服务对话");
        return Ok(None);
    };

    // 4. 非流式收集（标题很短，直接累积增量）。
    let mut collected = String::new();
    let mut sink = |delta: Delta| -> AppResult<()> {
        if let Some(text) = delta.text {
            collected.push_str(&text);
        }
        Ok(())
    };
    // 标题是后台短任务，不参与用户取消；传独立令牌避免误停当前对话。
    let done = adapter
        .chat_stream(&req, &mut sink, &CancelToken::new())
        .await?;
    let raw = if collected.trim().is_empty() {
        done.content
    } else {
        collected
    };

    // 5. 清洗：去首尾空白/引号、去 markdown 记号、去掉常见前缀、限长。
    let title = clean_generated_title(&raw);
    if title.is_empty() {
        log::debug!("AI 标题生成返回空内容（模型未产出可用标题），保留兜底标题");
        return Ok(None);
    }

    // 6. 再次确认仍是默认/兜底标题（对话期间用户可能已重命名）。
    let sid2 = session_id.clone();
    let title2 = title.clone();
    let fb2 = fallback_title.clone();
    let renamed = db::call(&db, move |conn| {
        let current = store::get_session(conn, &sid2)?;
        let Some(s) = current else {
            return Ok(false);
        };
        if s.title == "新对话"
            || s.title == "图片对话"
            || fb2.as_deref().is_some_and(|t| !t.is_empty() && s.title == t)
        {
            store::rename_session(conn, &sid2, &title2)?;
            Ok(true)
        } else {
            // 用户已在请求飞行期间改名：不写库，也绝不能发事件让前端覆盖。
            Ok(false)
        }
    })
    .await?;

    if !renamed {
        log::debug!("AI 标题生成期间用户已重命名，放弃覆盖");
        return Ok(None);
    }
    let _ = app.emit(
        "session:title-updated",
        serde_json::json!({ "sessionId": session_id, "title": title }),
    );
    Ok(Some(title))
}

/// 清洗模型生成的标题：只保留一行纯文本，去掉引号/markdown/常见前缀，限定 18 字。
fn clean_generated_title(raw: &str) -> String {
    let mut text = raw.trim().to_string();
    // 只取第一行，避免模型输出多行解释。
    if let Some(pos) = text.find('\n') {
        text.truncate(pos);
    }
    text = text.trim().to_string();
    // 去掉 markdown 包裹与列表记号。
    for mark in ["`", "**", "##", "#", "- ", "* "] {
        text = text.replace(mark, "");
    }
    text = text.trim().to_string();
    // 去掉首尾成对引号（中英文）。
    let pairs = [('"', '"'), ('"', '"'), ('\'', '\''), ('「', '」'), ('《', '》')];
    for (a, b) in pairs {
        if text.starts_with(a) && text.ends_with(b) && text.len() >= 2 {
            text = text[a.len_utf8()..text.len() - b.len_utf8()].trim().to_string();
        }
    }
    // 去掉常见前缀。
    for prefix in ["标题：", "标题:", "标题 ", "Topic:", "Title:"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim().to_string();
        }
    }
    // 去掉结尾标点。
    while text.ends_with(['。', '！', '？', '.', '!', '?', '，', ',']) {
        text.pop();
    }
    text = text.trim().to_string();
    // 限长 18 个 Unicode 字符。
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > 18 {
        text = chars[..18].iter().collect();
    }
    text
}

#[tauri::command]
pub async fn chat_cancel(state: State<'_, AppState>, turn_id: Option<String>) -> AppResult<()> {
    if let Some(turn_id) = turn_id {
        // 早到取消先登记，覆盖「模型尚未加载完/令牌尚未创建」的窗口。
        if let Ok(mut turns) = state.cancelled_chat_turns.lock() {
            // 淘汰单个早到标记而不是清空整表：清空会让其它在途 turn 的
            // 早到取消遗失，生成中的请求便无法按 turnId 取消。
            if turns.len() >= 128 {
                if let Some(oldest) = turns.iter().next().cloned() {
                    turns.remove(&oldest);
                }
            }
            turns.insert(turn_id.clone());
        }
        // 带 turnId 时只取消对应轮次，绝不误杀其它会话的正在生成。
        let token = state
            .chat_cancel_by_turn
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&turn_id));
        if let Some(token) = token {
            token.cancel();
        }
        return Ok(());
    }
    // 无 turnId 才是全局停止：兼容外部调用与旧的「停止全部」入口。
    // 递增代次让尚未创建 CancelToken 的加载/排队窗口也能立即停下。
    state.global_cancel_epoch.fetch_add(1, Ordering::SeqCst);
    if let Ok(guard) = state.chat_cancel.lock() {
        guard.cancel();
    }
    if let Ok(map) = state.chat_cancel_by_turn.lock() {
        for token in map.values() {
            token.cancel();
        }
    }
    Ok(())
}

async fn save_assistant(
    state: &AppState,
    session_id: &str,
    content: String,
    thinking: Option<String>,
    tool_calls: Option<Value>,
    prompt_tokens: Option<i64>,
    completion_tokens: Option<i64>,
    model: Option<String>,
) -> AppResult<MessageRecord> {
    let record = MessageRecord {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: session_id.to_string(),
        role: "assistant".into(),
        content,
        token_count: completion_tokens,
        created_at: now_ms(),
        tool_calls_json: tool_calls.map(|v| v.to_string()),
        thinking,
        images_json: None,
        attachment_ids_json: None,
        model,
    };
    let db = state.db.clone();
    let insert = record.clone();
    db::call(&db, move |conn| store::insert_message(conn, &insert)).await?;
    let _ = prompt_tokens;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::{add_usage, allowed_tool_names, build_rag_block, build_system_prompt, clean_generated_title, eval_arithmetic, execute_tools, format_number, has_tool_calls, history_images_for_message, response_is_corrupted, restore_tool_context, sanitize_history_text, select_history_images, tool_defs, tool_results_for_storage, trim_history_to_soft_limit, vision_input_error, web_search_tool_def, ChatEvent, ChatEventMeta, HistoryImageBudget, HISTORY_IMAGE_MAX_BYTES};
    use crate::engine::adapter::{CancelToken, ChatDone};
    use crate::types::MessageRecord;

    #[test]
    fn usage_accumulates_across_tool_rounds() {
        assert_eq!(add_usage(None, Some(10)), Some(10));
        assert_eq!(add_usage(Some(10), Some(5)), Some(15));
        assert_eq!(add_usage(Some(10), None), Some(10));
        assert_eq!(add_usage(Some(i64::MAX), Some(10)), Some(i64::MAX));
    }

    #[test]
    fn soft_limit_keeps_newest_messages_only() {
        let make = |id: &str| MessageRecord {
            id: id.into(),
            session_id: "s".into(),
            role: "user".into(),
            content: "x".repeat(8_000),
            token_count: None,
            created_at: 0,
            tool_calls_json: None,
            thinking: None,
            images_json: None,
            attachment_ids_json: None,
            model: None,
        };
        let history = (0..5).map(|index| make(&index.to_string())).collect::<Vec<_>>();
        // 上限 8192、输出 8192 → 输出预留一半（4096），prompt 预算 4096。
        // 每条约 2008 tokens，只能容纳最新一条。
        let trimmed = trim_history_to_soft_limit(history, 8192, 8192, "");
        assert_eq!(trimmed.len(), 1);
        assert_eq!(trimmed[0].id, "4");

        // 不设上限时原样返回，不做任何裁剪。
        let history = (0..3).map(|index| make(&index.to_string())).collect::<Vec<_>>();
        assert_eq!(trim_history_to_soft_limit(history, 0, 4096, "").len(), 3);
    }

    #[test]
    fn chat_event_done_fields_are_camel_case() {
        // 前端按 promptTokens/completionTokens 读取，字段一旦是 snake_case
        // 就只剩 null，token 面板会静默失效。
        let meta = ChatEventMeta {
            request_id: "r".into(),
            session_id: "s".into(),
            turn_id: "t".into(),
        };
        let message = MessageRecord {
            id: "m".into(),
            session_id: "s".into(),
            role: "assistant".into(),
            content: "hi".into(),
            token_count: None,
            created_at: 1,
            tool_calls_json: None,
            thinking: None,
            images_json: None,
            attachment_ids_json: None,
            model: None,
        };
        let value = serde_json::to_value(ChatEvent::Done {
            meta,
            message,
            prompt_tokens: Some(12),
            completion_tokens: Some(34),
        })
        .unwrap();
        assert_eq!(value["event"], "done");
        assert_eq!(value["data"]["promptTokens"], serde_json::json!(12));
        assert_eq!(value["data"]["completionTokens"], serde_json::json!(34));
        assert_eq!(value["data"]["meta"]["turnId"], "t");
    }

    #[test]
    fn empty_history_image_override_suppresses_database_images() {
        // 前端显式传空覆盖表示「本轮不要带历史图片」，不能回退到数据库原图。
        let db_images = serde_json::json!(["data:image/png;base64,AAAA"]).to_string();
        let empty: Vec<String> = Vec::new();
        let none: Option<&Vec<String>> = None;
        let mut budget = HistoryImageBudget::default();
        assert!(history_images_for_message(Some(&db_images), &mut budget, Some(&empty)).is_empty());
        assert!(!history_images_for_message(Some(&db_images), &mut budget, none).is_empty());
    }

    #[test]
    fn restore_tool_context_rebuilds_calls_and_results() {
        let raw = serde_json::json!([
            {"index":0,"id":"call_1","type":"function","function":{"name":"web_search","arguments":"{\"query\":\"价格\"}"}},
            {"id":"call_1","name":"web_search","arguments":{"query":"价格"},"result":{"query":"价格","results":[]}}
        ])
        .to_string();
        let (calls, results) = restore_tool_context(Some(&raw));
        let calls = calls.expect("工具调用必须恢复");
        assert_eq!(calls[0]["id"], "call_1");
        assert_eq!(calls[0]["function"]["name"], "web_search");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].role, "tool");
        assert_eq!(results[0].tool_call_id.as_deref(), Some("call_1"));
        assert!(results[0].content.contains("价格"));
    }

    #[test]
    fn restore_tool_context_synthesizes_call_from_result_only() {
        // 真实落库路径：tool_calls_json 只存结果卡片，没有 assistant 侧 function call。
        // 跨轮恢复必须合成配对的 tool_call，否则严格 OpenAI 后端会因孤儿 tool 消息 400。
        let raw = serde_json::json!([
            {"id":"call_9","name":"web_search","arguments":{"query":"新闻"},"result":{"query":"新闻","results":[{"title":"a"}]}}
        ])
        .to_string();
        let (calls, results) = restore_tool_context(Some(&raw));
        let calls = calls.expect("结果卡片也必须恢复出配对的 assistant tool_calls");
        assert_eq!(calls[0]["id"], "call_9");
        assert_eq!(calls[0]["function"]["name"], "web_search");
        assert_eq!(calls.as_array().map(|a| a.len()), Some(1), "不能重复合成");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].tool_call_id.as_deref(), Some("call_9"));
    }

    #[test]
    fn restore_tool_context_ignores_malformed_payload() {
        assert_eq!(restore_tool_context(None).0, None);
        assert_eq!(restore_tool_context(Some("not json")).1.len(), 0);
        assert_eq!(restore_tool_context(Some("[]")).0, None);
    }

    fn test_tools() -> std::collections::HashSet<String> {
        allowed_tool_names(&Some(serde_json::json!([
            { "function": { "name": "get_time" } },
            { "function": { "name": "calculate" } },
            { "function": { "name": "web_search" } },
        ])))
    }
    use crate::types::AppSettings;

    const PNG_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";

    #[test]
    fn sanitize_history_text_drops_only_image_placeholder() {
        assert_eq!(sanitize_history_text("（图片）"), "");
        assert_eq!(sanitize_history_text("  （图片）  "), "");
        // 占位符只是正文的一部分时保留原文，避免误删用户真实文字。
        assert_eq!(sanitize_history_text("看这张图（图片）"), "看这张图（图片）");
        assert_eq!(sanitize_history_text("这是什么？"), "这是什么？");
    }

    #[test]
    fn history_images_respect_turn_and_count_budget() {
        let json = serde_json::to_string(&vec![PNG_DATA_URL; 3]).unwrap();
        let mut budget = HistoryImageBudget::default();
        assert_eq!(history_images_for_message(Some(&json), &mut budget, None).len(), 2);
        // 轮次预算（最近 1 轮）已耗尽：更早的历史图片不再回传。
        assert!(history_images_for_message(Some(&json), &mut budget, None).is_empty());
        assert_eq!(budget.turns_with_images, 1);
        assert_eq!(budget.image_count, 2);
        assert_eq!(budget.dropped, 4, "被张数/轮次预算裁掉的图片要计数，供 UI 提示");
    }

    #[test]
    fn history_images_budget_prefers_most_recent_messages() {
        let json = serde_json::to_string(&vec![PNG_DATA_URL; 3]).unwrap();
        let message = |content: &str| MessageRecord {
            id: content.to_string(),
            session_id: "session".into(),
            role: "user".into(),
            content: content.into(),
            token_count: None,
            created_at: 0,
            tool_calls_json: None,
            thinking: None,
            images_json: Some(json.clone()),
            attachment_ids_json: None,
            model: None,
        };
        // 历史按时间升序：[最早, 中间, 最近]，预算只够最近一轮的最多两张。
        let history = vec![message("oldest"), message("middle"), message("newest")];
        let (selected, budget) = select_history_images(&history, None);
        assert!(selected[0].is_empty(), "最早的图应被裁剪，不能占掉最近轮的预算");
        assert!(selected[1].is_empty());
        assert_eq!(selected[2].len(), 2);
        assert_eq!(budget.turns_with_images, 1);
        assert_eq!(budget.dropped, 7);
    }

    #[test]
    fn history_images_skip_invalid_or_empty_payloads() {
        let mut budget = HistoryImageBudget::default();
        assert!(history_images_for_message(None, &mut budget, None).is_empty());
        assert!(history_images_for_message(Some("[]"), &mut budget, None).is_empty());
        assert!(history_images_for_message(Some("not json"), &mut budget, None).is_empty());
        assert_eq!(budget.turns_with_images, 0);
    }

    #[test]
    fn history_images_prefer_compacted_override() {
        let big = format!("data:image/png;base64,{}", "A".repeat(1000));
        let json = serde_json::to_string(&vec![big]).unwrap();
        let compacted = vec![PNG_DATA_URL.to_string()];
        let mut budget = HistoryImageBudget::default();
        let images = history_images_for_message(Some(&json), &mut budget, Some(&compacted));
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].data_url(), PNG_DATA_URL);
        assert!(budget.bytes < 200, "预算应按压缩后的图片计算");
    }

    #[test]
    fn history_images_skip_single_oversized_image() {
        let huge = format!("data:image/png;base64,{}", "A".repeat(HISTORY_IMAGE_MAX_BYTES + 16));
        let json = serde_json::to_string(&vec![huge]).unwrap();
        let mut budget = HistoryImageBudget::default();
        // 单张就超字节预算：整条跳过，不塞超大图拖垮请求。
        assert!(history_images_for_message(Some(&json), &mut budget, None).is_empty());
        assert_eq!(budget.image_count, 0);
        assert_eq!(budget.dropped, 1);
    }

    #[test]
    fn vision_rejection_is_rewritten_with_model_name() {
        let raw = "MLX 返回 HTTP 404 Not Found: {\"error\": \"Only 'text' content type is supported.\"}";
        let message = vision_input_error(raw, Some("Qwen3.5-9B-MLX-4bit")).unwrap();
        assert!(message.contains("Qwen3.5-9B-MLX-4bit"));
        assert!(message.contains("不支持图片输入"));
        assert!(message.contains("切换到支持视觉的模型"));
        assert!(!message.contains("404"));

        // llama.cpp / Ollama 的常见措辞也要能翻译。
        assert!(vision_input_error("model does not support images", None).is_some());
        assert!(vision_input_error("multimodal is not supported by this backend", None).is_some());

        // 普通 HTTP 错误不能被误判为视觉能力问题。
        assert!(vision_input_error("HTTP 500: model crashed", None).is_none());
        assert!(vision_input_error("invalid image_url format", None).is_none());
    }

    #[test]
    fn stored_tool_results_keep_card_fields_and_drop_context() {
        let raw = serde_json::json!([{
            "id": "call_1",
            "name": "web_search",
            "arguments": { "query": "AI agent" },
            "result": { "query": "AI agent", "results": [{ "title": "t", "url": "https://e.com", "snippet": "s" }] },
            "context": "很长的回灌文本"
        }]);
        let stored = tool_results_for_storage(&raw);
        assert!(stored[0].get("context").is_none());
        assert_eq!(stored[0]["name"], "web_search");
        assert_eq!(stored[0]["arguments"]["query"], "AI agent");
        assert_eq!(stored[0]["result"]["results"][0]["url"], "https://e.com");
    }

    #[test]
    fn default_system_prompt_is_explicit_and_encourages_complete_answers() {
        // 回归：默认提示词曾隐藏在代码里、界面显示为空，用户不知情。
        // 现在默认值是 AppSettings 的真实默认值，界面可见可改。
        let settings = AppSettings::default();
        let prompt = build_system_prompt(&settings);
        assert!(!prompt.contains("简洁"), "默认提示词不应再约束模型简洁回答");
        assert!(prompt.contains("完整") && prompt.contains("充分"));
        assert!(prompt.contains("简体中文"));
        assert_eq!(prompt, crate::constants::DEFAULT_SYSTEM_PROMPT);
    }

    #[test]
    fn empty_system_prompt_is_respected() {
        // 用户刻意清空提示词 → 不注入任何隐藏内容，真正裸提示。
        let mut settings = AppSettings::default();
        settings.system_prompt = String::new();
        let prompt = build_system_prompt(&settings);
        assert!(prompt.is_empty());
    }

    #[test]
    fn custom_system_prompt_still_takes_effect() {
        let mut settings = AppSettings::default();
        settings.system_prompt = "  你是一名律师，回答严谨。  ".to_string();
        let prompt = build_system_prompt(&settings);
        assert_eq!(prompt, "你是一名律师，回答严谨。");
    }

    #[test]
    fn rag_fragments_go_into_user_message_not_system() {
        // RAG 片段逐轮变化，拼进 system 会打断前缀缓存；必须注入到末尾的
        // user 消息（build_rag_block），system 保持稳定。
        let rag = vec![("牛顿第一定律内容".to_string(), 0.9_f32)];
        let block = build_rag_block(&rag).expect("有片段时应返回 Some");
        assert!(block.contains("牛顿第一定律内容"));
        assert!(block.contains("片段 1"));
        // 空片段返回 None，user 消息保持原文。
        assert!(build_rag_block(&[]).is_none());
        let settings = AppSettings::default();
        assert!(!build_system_prompt(&settings).contains("片段"));
    }

    #[test]
    fn cleans_quotes_and_markdown() {
        assert_eq!(clean_generated_title("「本地模型的优势」"), "本地模型的优势");
        assert_eq!(clean_generated_title("**标题内容**"), "标题内容");
        assert_eq!(clean_generated_title("`一句话概括`"), "一句话概括");
    }

    #[test]
    fn strips_prefix_and_trailing_punctuation() {
        assert_eq!(clean_generated_title("标题：如何使用本地模型。"), "如何使用本地模型");
        assert_eq!(clean_generated_title("Title: Hello World!"), "Hello World");
    }

    #[test]
    fn keeps_first_line_and_limits_length() {
        assert_eq!(clean_generated_title("第一行标题\n第二行解释"), "第一行标题");
        let long = "一二三四五六七八九十一二三四五六七八九十超长标题";
        let cleaned = clean_generated_title(long);
        assert_eq!(cleaned.chars().count(), 18);
    }

    #[test]
    fn handles_empty_and_punctuation_only() {
        assert_eq!(clean_generated_title("   "), "");
        assert_eq!(clean_generated_title("！！！"), "");
    }

    #[test]
    fn arithmetic_evaluator_handles_precedence_and_functions() {
        assert_eq!(eval_arithmetic("1 + 2 * 3").unwrap(), 7.0);
        assert_eq!(eval_arithmetic("(12.5 * 3 + 7) / 2").unwrap(), 22.25);
        assert_eq!(eval_arithmetic("-3 + abs(-2)").unwrap(), -1.0);
        assert_eq!(eval_arithmetic("sqrt(16)").unwrap(), 4.0);
        assert_eq!(eval_arithmetic("10 % 4").unwrap(), 2.0);
        assert_eq!(format_number(7.0), "7");
        assert_eq!(format_number(22.25), "22.25");
    }

    #[test]
    fn arithmetic_evaluator_rejects_unsafe_input() {
        assert!(eval_arithmetic("process.exit()").is_err());
        assert!(eval_arithmetic("1; rm -rf /").is_err());
        assert!(eval_arithmetic("1/0").is_err());
        assert!(eval_arithmetic("sqrt(-1)").is_err());
        assert!(eval_arithmetic("").is_err());
    }

    #[test]
    fn tool_defs_expose_real_local_tools() {
        let defs = tool_defs();
        let names: Vec<&str> = defs
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d.pointer("/function/name").unwrap().as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["get_time", "calculate"]);
    }

    #[test]
    fn web_search_tool_def_is_self_contained() {
        let def = web_search_tool_def();
        assert_eq!(def.pointer("/function/name").unwrap().as_str().unwrap(), "web_search");
        assert_eq!(
            def.pointer("/function/parameters/required/0").unwrap().as_str().unwrap(),
            "query"
        );
    }

    #[test]
    fn has_tool_calls_ignores_empty_arrays() {
        assert!(!has_tool_calls(&None));
        assert!(!has_tool_calls(&Some(serde_json::json!([]))));
        assert!(has_tool_calls(&Some(serde_json::json!([{"id":"a"}]))));
    }

    #[tokio::test]
    async fn get_time_uses_local_offset_not_hardcoded_timezone() {
        let calls = serde_json::json!([{
            "id": "t1",
            "function": { "name": "get_time", "arguments": "{}" }
        }]);
        let results = execute_tools(&calls, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), &CancelToken::new()).await.unwrap();
        let tz = results[0]["result"]["timezone"].as_str().unwrap();
        assert!(!tz.is_empty());
        assert_ne!(tz, "Asia/Shanghai", "时区偏移必须来自本机");
    }

    #[tokio::test]
    async fn calculate_tool_returns_result_or_error() {
        let calls = serde_json::json!([{
            "id": "c1",
            "function": { "name": "calculate", "arguments": "{\"expression\":\"2*(3+4)\"}" }
        }]);
        let results = execute_tools(&calls, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), &CancelToken::new()).await.unwrap();
        assert_eq!(results[0]["result"]["result"].as_str().unwrap(), "14");
        let bad = serde_json::json!([{
            "id": "c2",
            "function": { "name": "calculate", "arguments": "{\"expression\":\"__import__('os')\"}" }
        }]);
        let results = execute_tools(&bad, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), &CancelToken::new()).await.unwrap();
        assert!(results[0]["result"]["error"].is_string());
    }

    #[tokio::test]
    async fn calculate_tool_accepts_object_arguments_from_ollama() {
        // Ollama 原生把 arguments 给成 JSON 对象而非转义字符串，必须同样能执行。
        let calls = serde_json::json!([{
            "id": "c1",
            "function": { "name": "calculate", "arguments": {"expression": "6*7"} }
        }]);
        let results = execute_tools(&calls, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), &CancelToken::new()).await.unwrap();
        assert_eq!(results[0]["result"]["result"].as_str().unwrap(), "42");
        assert_eq!(results[0]["arguments"]["expression"], serde_json::json!("6*7"));
    }

    #[test]
    fn corruption_check_covers_thinking_text() {
        let clean = ChatDone {
            content: "正常正文".into(),
            thinking: None,
            ..Default::default()
        };
        assert!(!response_is_corrupted(&clean));
        let corrupted = ChatDone {
            content: "正常正文".into(),
            thinking: Some("推理中\u{FFFD}\u{FFFD}\u{FFFD}".into()),
            ..Default::default()
        };
        assert!(response_is_corrupted(&corrupted));
    }

    #[tokio::test]
    async fn unoffered_tool_is_rejected_without_execution() {
        let calls = serde_json::json!([{
            "id": "w1",
            "function": { "name": "web_search", "arguments": "{\"query\":\"test\"}" }
        }]);
        // 空白名单模拟原生模式：模型幻觉出 web_search 也不能真的联网。
        let results = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &AppSettings::default(),
            &Default::default(),
            &CancelToken::new(),
        )
        .await
        .unwrap();
        assert!(results[0]["result"]["error"].as_str().unwrap().contains("已忽略"));
        assert!(results[0]["context"].is_null());
    }

    #[tokio::test]
    async fn cancelled_token_aborts_tool_execution() {
        let calls = serde_json::json!([{
            "id": "t1",
            "function": { "name": "get_time", "arguments": "{}" }
        }]);
        let token = CancelToken::new();
        token.cancel();
        let result = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &AppSettings::default(),
            &test_tools(),
            &token,
        )
        .await;
        assert!(matches!(result, Err(crate::error::AppError::Cancelled)));
    }

    #[tokio::test]
    async fn web_search_with_empty_query_reports_error_without_network() {
        let calls = serde_json::json!([{
            "id": "w1",
            "function": { "name": "web_search", "arguments": "{\"query\":\"\"}" }
        }]);
        let results = execute_tools(&calls, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), &CancelToken::new()).await.unwrap();
        assert!(results[0]["result"]["error"].is_string());
    }
}
