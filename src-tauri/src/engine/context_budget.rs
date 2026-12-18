//! 统一的上下文预算管理（P1）。
//!
//! 这一层与具体后端无关：所有 EngineAdapter 共用同一套「窗口解析 → 分项统计 →
//! 压缩决策 → 降级」流程。设计目标：
//!
//! 1. 请求进入引擎**之前**拦住超预算请求，杜绝 `exceed_context_size_error` 的裸 400；
//! 2. 统计口径覆盖 system / 历史 / 当前输入 / 工具定义 / 工具调用与结果 / 图片，
//!    并把分项通过结构化日志与 `ContextUsage` 事件暴露，便于定位 53,493 token 的构成；
//! 3. 优先用引擎自己回报的 `prompt_tokens`（即模型自带 tokenizer 的精确计数）做校准，
//!    拿不到时退化为保守估算，并明确记录方法与误差；
//! 4. 任何降级路径都不会把「明显超预算」的请求继续发给引擎。

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::Value;

use super::adapter::ChatMessage;
use super::manager::EngineStatus;

/// 每张图（前端已降采样到 1600px 内）的视觉 token 预算。与前端
/// `src/lib/contextEstimate.ts::IMAGE_TOKENS` 保持一致。
pub const IMAGE_TOKENS: u64 = 800;

/// 估算相对模型 tokenizer 的系统性误差上界（保守估算时按此放大）。
/// 非精确计数，仅用于日志/UI 标注，不参与「是否超预算」的判定放松。
pub const HEURISTIC_MARGIN_PERCENT: u32 = 25;

/// 校准系数允许的区间：引擎实测与本地估算可能差好几倍，钳制避免异常样本把
/// 后续所有请求都判成超限或都放过。
const CALIBRATION_MIN: f64 = 0.6;
const CALIBRATION_MAX: f64 = 2.5;

/// 计数方法。精确值只来自引擎 usage（模型 tokenizer），本地一律标记估算。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CountMethod {
    /// 引擎回报的 prompt_tokens（模型 tokenizer 精确计数）。
    EngineUsage,
    /// 本地启发式估算；`calibrated` 表示是否用过引擎历史实测校准。
    Heuristic { calibrated: bool },
}

impl CountMethod {
    pub fn is_exact(self) -> bool {
        matches!(self, CountMethod::EngineUsage)
    }
}

/// 一个来源的 token 占用。label 与前端 `ContextMeter` 的分段展示一一对应。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetSegment {
    pub label: String,
    pub tokens: u64,
}

impl BudgetSegment {
    pub fn new(label: impl Into<String>, tokens: u64) -> Self {
        Self { label: label.into(), tokens }
    }
}

/// 分项标签常量：集中定义，避免统计端与展示端各写一份中文字符串而对不上。
pub mod label {
    pub const SYSTEM: &str = "系统提示";
    pub const HISTORY: &str = "历史对话";
    pub const TOOLS: &str = "工具定义";
    pub const TOOL_RESULTS: &str = "工具结果";
    pub const CURRENT: &str = "本轮输入";
    pub const IMAGES: &str = "图片";
}

/// 预算快照：一次请求的完整 token 账本。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetReport {
    /// 有效窗口（token）。0 表示后端未上报窗口，无法做硬判定。
    pub window: u64,
    /// 窗口来源的可读说明（`engineActive` / `softLimit` / `configured` / `unknown`）。
    pub window_source: String,
    /// 本次为生成预留的 token。
    pub reserve: u64,
    /// 输入可用上限 = window - reserve - safety。
    pub ceiling: u64,
    /// 安全余量（窗口的 3%，至少 128）。
    pub safety: u64,
    pub segments: Vec<BudgetSegment>,
    pub total: u64,
    pub method: CountMethod,
    /// 估算误差百分比（精确计数为 0）。
    pub margin_percent: u32,
    /// 是否触发了校准。
    pub calibration: f64,
}

impl BudgetReport {
    /// 不可压缩的硬开销：系统提示 + 工具定义 + 本轮输入 + 图片。
    /// 即便把历史全丢掉也必须装下这部分；装不下说明单条输入本身就太大。
    pub fn irreducible(&self) -> u64 {
        self.segments
            .iter()
            .filter(|s| {
                s.label == label::SYSTEM
                    || s.label == label::TOOLS
                    || s.label == label::CURRENT
                    || s.label == label::IMAGES
            })
            .map(|s| s.tokens)
            .sum()
    }

    /// 可压缩的历史开销：历史对话 + 工具调用结果。
    pub fn compressible(&self) -> u64 {
        self.segments
            .iter()
            .filter(|s| s.label == label::HISTORY || s.label == label::TOOL_RESULTS)
            .map(|s| s.tokens)
            .sum()
    }
}

/// 预算决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetAction {
    /// 预算充足（或后端未上报窗口，只能降级放行）。
    Send,
    /// 超过预算但可通过压缩历史挽回。
    Compact { reason: String },
    /// 连不可压缩部分都超过窗口：压缩救不了，必须提示用户。
    CannotFit { reason: String },
}

/// 窗口来源信息。
#[derive(Debug, Clone, Copy)]
pub struct WindowInfo {
    pub tokens: u64,
    pub source: &'static str,
}

/// 解析当前模型的**真实**上下文窗口，后端无关。
///
/// 优先级：
/// 1. `active_ctx`：引擎加载时实际采用的窗口（GGUF/MLX/Ollama/LM Studio 都会上报），
///    这是最可信的值；
/// 2. `ctx_limit`：MLX 等运行时由用户设置的「对话上下文软上限」，比真实窗口更严格时取它；
/// 3. `settings.num_ctx`：用户配置的窗口（引擎未上报时的保守回退，标记 `configured`）；
/// 4. 全部为 0：`unknown`，不做硬判定，但照样输出分项统计日志。
pub fn resolve_window(status: &EngineStatus, configured: u32) -> WindowInfo {
    let active = status.active_ctx;
    let soft = status.ctx_limit;
    if active > 0 {
        if soft > 0 && soft < active {
            return WindowInfo { tokens: soft, source: "softLimit" };
        }
        return WindowInfo { tokens: active, source: "engineActive" };
    }
    if soft > 0 {
        return WindowInfo { tokens: soft, source: "softLimit" };
    }
    if configured > 0 {
        return WindowInfo {
            tokens: configured as u64,
            source: "configured",
        };
    }
    WindowInfo { tokens: 0, source: "unknown" }
}

/// 为生成预留的 token：至少 256，最多窗口一半；再叠加 3% 安全余量（至少 128）。
/// 思考型模型在正文前会先消耗一段推理预算，因此在用户 max_tokens 基础上再加一档。
pub fn reserve_for_output(window: u64, max_output: u32, thinking: bool) -> (u64, u64) {
    // 先乘后除：window / 100 * 3 会先截断到整数百分比，16k 窗口少算 2~3 tokens。
    let safety = (window * 3 / 100).max(128);
    if window == 0 {
        return (max_output as u64, safety);
    }
    let mut reserve = (max_output as u64).clamp(256, window / 2);
    if thinking {
        reserve = reserve.saturating_add((window / 8).min(1024)).min(window / 2);
    }
    (reserve, safety)
}

/// 本地保守估算：CJK 字符按 1.25 token，其余按 4 字符/token。
///
/// 这是**估算而不是把字符数当 token 数**：不同 tokenizer 对汉字的切分差异很大
/// （Qwen 约 1/字，LLaMA 系常到 1.5/字），取 1.25 是偏保守的中位值；
/// 非 CJK 显式按 4 字符/token 折算。引擎回报 `prompt_tokens` 后还会按实测比值校准，
/// `BudgetReport.margin_percent` 标注剩余误差。
pub fn estimate_text_tokens(text: &str) -> u64 {
    let mut wide = 0u64;
    let mut other = 0u64;
    for ch in text.chars() {
        let code = ch as u32;
        let is_wide = (0x3000..=0x9FFF).contains(&code)
            || (0xAC00..=0xD7AF).contains(&code)
            || (0xF900..=0xFAFF).contains(&code)
            || (0xFF00..=0xFFEF).contains(&code);
        if is_wide {
            wide += 1;
        } else {
            other += 1;
        }
    }
    wide.saturating_mul(5).div_ceil(4) + other.div_ceil(4)
}

/// JSON 值（工具定义、tool_calls）的 token 估算。
pub fn estimate_value_tokens(value: &Value) -> u64 {
    let raw = value.to_string();
    // JSON 里大量是标点/键名（ASCII），沿用 4 字符/token；键名重复利于分词，
    // 不再额外放大，避免把工具定义算得过大而误触发压缩。
    estimate_text_tokens(&raw)
}

/// 统计一条已组装好的 ChatMessage 的 token（正文 + tool_calls + tool_call_id + 图片）。
pub fn count_message_tokens(message: &ChatMessage) -> u64 {
    let mut tokens = estimate_text_tokens(&message.content);
    if let Some(calls) = message.tool_calls.as_ref() {
        tokens = tokens.saturating_add(estimate_value_tokens(calls));
    }
    if let Some(id) = message.tool_call_id.as_ref() {
        tokens = tokens.saturating_add(estimate_text_tokens(id));
    }
    if let Some(images) = message.images.as_ref() {
        tokens = tokens.saturating_add(images.len() as u64 * IMAGE_TOKENS);
    }
    tokens
}

/// 从已组装的完整请求（messages + tools）构造预算报告。
/// 这是请求进入引擎前的「精确预检」——所有参与推理的内容都在这里。
pub fn budget_from_assembled(
    messages: &[ChatMessage],
    tools: Option<&Value>,
    window: WindowInfo,
    max_output: u32,
    thinking: bool,
    calibration: f64,
) -> BudgetReport {
    let mut system = 0u64;
    let mut history = 0u64;
    let mut tool_results = 0u64;
    let mut current = 0u64;
    let mut images = 0u64;
    let last = messages.len().saturating_sub(1);
    for (index, message) in messages.iter().enumerate() {
        let base = estimate_text_tokens(&message.content)
            + message
                .tool_calls
                .as_ref()
                .map(estimate_value_tokens)
                .unwrap_or(0)
            + message
                .tool_call_id
                .as_ref()
                .map(|id| estimate_text_tokens(id))
                .unwrap_or(0);
        let img = message
            .images
            .as_ref()
            .map(|v| v.len() as u64 * IMAGE_TOKENS)
            .unwrap_or(0);
        images += img;
        match message.role.as_str() {
            "system" => system += base,
            "tool" => tool_results += base,
            _ if index == last => current += base,
            _ => history += base,
        }
    }
    let segments = vec![
        BudgetSegment::new(label::SYSTEM, system),
        BudgetSegment::new(label::TOOLS, tools.map(estimate_value_tokens).unwrap_or(0)),
        BudgetSegment::new(label::HISTORY, history),
        BudgetSegment::new(label::TOOL_RESULTS, tool_results),
        BudgetSegment::new(label::IMAGES, images),
        BudgetSegment::new(label::CURRENT, current),
    ];
    build_report(
        segments,
        window,
        max_output,
        thinking,
        calibration,
        None,
    )
}

/// 危险内容分组：一条 assistant(tool_calls) 及其随后的 tool 结果必须作为整体保留或丢弃，
/// 否则会留下孤儿 tool 消息，触发严格后端的 400（正是本次要避免的错误）。
fn is_tool_pair(message: &ChatMessage) -> bool {
    message.tool_calls.is_some() || message.role == "tool"
}

/// 就地安全裁剪已组装的请求视图，返回被丢弃的消息条数。
///
/// 规则：
/// - system 消息（索引 0，若存在）与最后一条当前输入**永不丢弃**；
/// - 从最旧的 history 开始，按「工具轮次」整组丢弃（assistant(tool_calls) + 后续 tool）；
/// - 有摘要时把它并入 system 消息，让模型在本轮就能看到被裁剪的内容要点；
/// - 裁剪到 ceiling 以内即停止；group 粒度保证工具调用链始终完整。
///
/// 数据库原始消息不受影响——这里只改本次请求的上下文视图（P3）。
pub fn safe_trim_messages(
    messages: &mut Vec<ChatMessage>,
    summary_text: Option<&str>,
    ceiling: u64,
) -> usize {
    if messages.is_empty() {
        return 0;
    }
    // 注入摘要：优先并入已有 system 消息；原生模式没有 system 时新建一条。
    if let Some(summary) = summary_text.filter(|s| !s.trim().is_empty()) {
        let block = format!(
            "以下是本会话更早对话的压缩摘要，请把它当作已经发生过的上下文，不要向用户复述：\n{summary}"
        );
        if messages.first().is_some_and(|m| m.role == "system") {
            messages[0].content = format!("{}\n\n{}", messages[0].content, block);
        } else {
            messages.insert(0, ChatMessage::text("system", block));
        }
    }

    // 可裁剪区间 [start, end)：不含 system（若有）与最后一条当前输入。
    let has_system = messages.first().is_some_and(|m| m.role == "system");
    let start = if has_system { 1 } else { 0 };
    if messages.len() <= start + 1 {
        return 0;
    }

    let total = |slice: &[ChatMessage]| -> u64 { slice.iter().map(count_message_tokens).sum() };
    let mut dropped = 0usize;
    // end 必须在每轮重算：之前缓存的 end 在 drain 后会越过末尾，
    // 极端情况下会把「当前用户输入」当成历史删掉——这是绝不能接受的。
    while messages.len() > start + 1 && total(messages) > ceiling {
        let end = messages.len() - 1; // 最后一条（当前输入）永不进入裁剪区
        let mut group_end = start + 1;
        if is_tool_pair(&messages[start]) {
            // assistant(tool_calls) 与随后的 tool 结果必须同进同退。
            while group_end < end && messages[group_end].role == "tool" {
                group_end += 1;
            }
        }
        messages.drain(start..group_end);
        dropped += group_end - start;
    }
    dropped
}

/// 校准系数存储：key = model_id，value = 上次引擎实测 / 本地估算。
/// 只有成功拿到 `prompt_tokens` 的请求才会写入。
pub type CalibrationStore = Mutex<HashMap<String, f64>>;

/// 用引擎实测值更新校准系数。返回更新后的系数。
pub fn observe_calibration(
    store: &CalibrationStore,
    model_id: &str,
    estimated: u64,
    actual: u64,
) -> f64 {
    if model_id.is_empty() || estimated == 0 || actual == 0 {
        return 1.0;
    }
    let ratio = (actual as f64 / estimated as f64)
        .clamp(CALIBRATION_MIN, CALIBRATION_MAX);
    if let Ok(mut map) = store.lock() {
        // 指数滑动平均：单次异常样本不会让校准剧烈抖动。
        let next = match map.get(model_id) {
            Some(old) => old * 0.6 + ratio * 0.4,
            None => ratio,
        }
        .clamp(CALIBRATION_MIN, CALIBRATION_MAX);
        map.insert(model_id.to_string(), next);
        next
    } else {
        ratio
    }
}

/// 读取校准系数；没有历史样本返回 1.0。
pub fn calibration_for(store: &CalibrationStore, model_id: &str) -> f64 {
    store
        .lock()
        .ok()
        .and_then(|map| map.get(model_id).copied())
        .unwrap_or(1.0)
        .clamp(CALIBRATION_MIN, CALIBRATION_MAX)
}

/// 把原始估算按校准系数折算为最终估算。
pub fn calibrated(tokens: u64, calibration: f64) -> u64 {
    (tokens as f64 * calibration).ceil() as u64
}

/// 构造预算报告。
///
/// `segments` 为**未校准**的原始分项；此函数统一应用校准系数，并计算 ceiling。
/// `exact_prompt_tokens` 传入本轮引擎实测值时方法标记为 `EngineUsage`。
pub fn build_report(
    raw_segments: Vec<BudgetSegment>,
    window_info: WindowInfo,
    max_output: u32,
    thinking: bool,
    calibration: f64,
    exact_prompt_tokens: Option<u64>,
) -> BudgetReport {
    let (reserve, safety) = reserve_for_output(window_info.tokens, max_output, thinking);
    let (method, margin, factor) = match exact_prompt_tokens {
        Some(_) => (CountMethod::EngineUsage, 0, 1.0),
        None => (
            CountMethod::Heuristic {
                calibrated: (calibration - 1.0).abs() > f64::EPSILON,
            },
            HEURISTIC_MARGIN_PERCENT,
            calibration,
        ),
    };
    let segments: Vec<BudgetSegment> = raw_segments
        .into_iter()
        .map(|mut s| {
            s.tokens = calibrated(s.tokens, factor);
            s
        })
        .collect();
    let total = segments.iter().map(|s| s.tokens).sum();
    // 有精确值时用它替换估算总额，保证决策基于模型 tokenizer 的真实数字。
    let total = exact_prompt_tokens.unwrap_or(total);
    let ceiling = window_info.tokens.saturating_sub(reserve).saturating_sub(safety);
    BudgetReport {
        window: window_info.tokens,
        window_source: window_info.source.to_string(),
        reserve,
        ceiling,
        safety,
        segments,
        total,
        method,
        margin_percent: margin,
        calibration: factor,
    }
}

/// 根据预算报告做决策。
pub fn decide(report: &BudgetReport) -> BudgetAction {
    if report.window == 0 {
        return BudgetAction::Send; // 后端未上报窗口：降级放行，但日志仍记录分项。
    }
    if report.total <= report.ceiling {
        return BudgetAction::Send;
    }
    if report.irreducible() > report.ceiling {
        return BudgetAction::CannotFit {
            reason: format!(
                "本轮输入 + 系统提示 + 工具定义共 {} tokens，超过可用预算 {} tokens",
                report.irreducible(),
                report.ceiling
            ),
        };
    }
    BudgetAction::Compact {
        reason: format!(
            "请求约 {} tokens，可用预算 {} tokens（窗口 {}，生成预留 {}，安全余量 {}，可压缩历史 {}）",
            report.total,
            report.ceiling,
            report.window,
            report.reserve,
            report.safety,
            report.compressible()
        ),
    }
}

/// 结构化日志：把 53,493 这类数字按来源拆开，便于定位是谁吃满了窗口。
pub fn log_report(report: &BudgetReport, session_id: &str, backend: &str) {
    let parts: Vec<String> = report
        .segments
        .iter()
        .map(|s| format!("{}={}", s.label, s.tokens))
        .collect();
    tracing::info!(
        target: "foru.context_budget",
        stage = "preflight",
        session = %session_id,
        %backend,
        window = report.window,
        window_source = %report.window_source,
        reserve = report.reserve,
        safety = report.safety,
        ceiling = report.ceiling,
        total = report.total,
        method = ?report.method,
        exact = report.method.is_exact(),
        margin_percent = report.margin_percent,
        calibration = report.calibration,
        segments = %parts.join(" | "),
        "上下文预算分项"
    );
}

/// 识别后端返回的「上下文超限」错误。覆盖 llama.cpp / Ollama / OpenAI 兼容 / MLX 常见措辞。
pub fn is_context_overflow_error(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "exceed_context_size_error",
        "exceed context size",
        "exceeds the context",
        "context length exceeded",
        "maximum context length",
        "max context length",
        "prompt is too long",
        "prompt too long",
        "input is too long",
        "requested tokens exceed",
        "token limit exceeded",
        "context window exceeded",
        "n_ctx",
        "num_ctx",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

/// 上下文超限的用户可读提示：给出窗口、估算值、可行动建议，绝不回显裸 HTTP 400。
pub fn friendly_context_error(report: Option<&BudgetReport>, backend: &str) -> String {
    let (window, estimated) = match report {
        Some(r) => (r.window, r.total),
        None => (0, 0),
    };
    let window_text = if window > 0 {
        format!("{}", window)
    } else {
        "当前模型未上报（可在模型加载处查看）".to_string()
    };
    let estimated_text = if estimated > 0 {
        format!("约 {} tokens", estimated)
    } else {
        "超出窗口".to_string()
    };
    format!(
        "上下文已超出当前模型的窗口，请求已被拦截，未发送给引擎。\
         当前后端：{}；模型上下文容量：{} tokens；本轮请求估算：{}。\
         建议：新建会话，或精简本轮输入/减少附带的文件与工具结果；\
         也可以在「上下文智能」面板先压缩早期对话。\
         若需要更长的记忆，请加载支持更大上下文窗口的模型。",
        backend, window_text, estimated_text
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::adapter::ImageData;

    fn status(active: u64, soft: u64) -> EngineStatus {
        let mut s = EngineStatus::default();
        s.active_ctx = active;
        s.ctx_limit = soft;
        s
    }

    #[test]
    fn resolves_window_from_active_ctx_for_all_backends() {
        // GGUF/llama.cpp：active_ctx 是真实窗口，soft=0。
        let w = resolve_window(&status(16_384, 0), 0);
        assert_eq!(w.tokens, 16_384);
        assert_eq!(w.source, "engineActive");
        // MLX：软上限更严格时取软上限。
        let w = resolve_window(&status(32_768, 12_000), 0);
        assert_eq!(w.tokens, 12_000);
        assert_eq!(w.source, "softLimit");
        // Ollama 未上报：回退到配置值。
        let w = resolve_window(&status(0, 0), 8192);
        assert_eq!(w.tokens, 8192);
        assert_eq!(w.source, "configured");
        // 完全未知。
        assert_eq!(resolve_window(&status(0, 0), 0).tokens, 0);
    }

    #[test]
    fn reserve_caps_at_half_window_and_adds_safety() {
        let (reserve, safety) = reserve_for_output(16_384, 100_000, false);
        assert_eq!(reserve, 8_192);
        assert_eq!(safety, 491);
        let (reserve_think, _) = reserve_for_output(16_384, 512, true);
        assert!(reserve_think > 512);
        assert!(reserve_think <= 8_192);
    }

    #[test]
    fn estimation_is_not_raw_char_count() {
        // 中文：保守按 1.25 token/字；英文：4 字符/token，不是 1 字符 = 1 token。
        assert_eq!(estimate_text_tokens("中文测试"), 5);
        assert_eq!(estimate_text_tokens("abcd"), 1);
        assert!(estimate_value_tokens(&serde_json::json!({"a": 1})) >= 1);
    }

    #[test]
    fn message_counting_includes_tools_and_images() {
        let mut m = ChatMessage::text("assistant", "ok");
        m.tool_calls = Some(serde_json::json!([{"function":{"name":"read_file","arguments":"{}"}}]));
        m.images = Some(vec![ImageData::png("data:image/png;base64,xx")]);
        let tokens = count_message_tokens(&m);
        assert!(tokens >= 2);
        assert!(tokens >= IMAGE_TOKENS);
    }

    #[test]
    fn decision_distinguishes_compressible_and_hard_overflow() {
        let raw = |system, history, current| {
            vec![
                BudgetSegment::new(label::SYSTEM, system),
                BudgetSegment::new(label::HISTORY, history),
                BudgetSegment::new(label::CURRENT, current),
            ]
        };
        // 短对话：放行。
        let r = build_report(
            raw(100, 200, 50),
            resolve_window(&status(16_384, 0), 0),
            512,
            false,
            1.0,
            None,
        );
        assert_eq!(decide(&r), BudgetAction::Send);

        // 接近上限：历史可压缩 → Compact。
        let r = build_report(
            raw(1_000, 14_500, 200),
            resolve_window(&status(16_384, 0), 0),
            512,
            false,
            1.0,
            None,
        );
        assert!(matches!(decide(&r), BudgetAction::Compact { .. }));

        // 单条输入本身就超过窗口：CannotFit，压缩救不了。
        let r = build_report(
            raw(500, 0, 40_000),
            resolve_window(&status(16_384, 0), 0),
            512,
            false,
            1.0,
            None,
        );
        assert!(matches!(decide(&r), BudgetAction::CannotFit { .. }));

        // 未上报窗口：降级放行。
        let r = build_report(raw(100, 200, 50), resolve_window(&status(0, 0), 0), 512, false, 1.0, None);
        assert_eq!(decide(&r), BudgetAction::Send);
    }

    #[test]
    fn exact_usage_overrides_estimate() {
        let report = build_report(
            vec![BudgetSegment::new(label::SYSTEM, 100)],
            resolve_window(&status(16_384, 0), 0),
            512,
            false,
            2.0,
            Some(600),
        );
        assert_eq!(report.total, 600);
        assert_eq!(report.method, CountMethod::EngineUsage);
        assert_eq!(report.margin_percent, 0);
    }

    #[test]
    fn calibration_is_clamped_and_smoothed() {
        let store = Mutex::new(HashMap::new());
        let first = observe_calibration(&store, "m1", 100, 1_000);
        assert!((first - 2.5).abs() < f64::EPSILON); // 10x 被钳到 2.5
        let second = observe_calibration(&store, "m1", 100, 1);
        assert!(second < first && second >= CALIBRATION_MIN);
        assert_eq!(observe_calibration(&store, "m1", 0, 100), 1.0);
    }

    #[test]
    fn recognizes_context_overflow_errors() {
        assert!(is_context_overflow_error("HTTP 400: {\"error\":{\"type\":\"exceed_context_size_error\"}}"));
        assert!(is_context_overflow_error("maximum context length is 16384 tokens"));
        assert!(is_context_overflow_error("Ollama 返回 HTTP 400: prompt is too long"));
        assert!(!is_context_overflow_error("HTTP 404: generation thread died"));
    }

    #[test]
    fn safe_trim_preserves_system_current_and_tool_pairs() {
        let mut messages = vec![
            ChatMessage::text("system", "sys"),
            ChatMessage::text("user", "old q1"),
            ChatMessage {
                role: "assistant".into(),
                content: String::new(),
                images: None,
                tool_calls: Some(serde_json::json!([{"id":"1","function":{}}])),
                tool_call_id: None,
            },
            ChatMessage {
                role: "tool".into(),
                content: "result 1".into(),
                images: None,
                tool_calls: None,
                tool_call_id: Some("1".into()),
            },
            ChatMessage::text("user", "recent"),
            ChatMessage::text("assistant", "answer"),
            ChatMessage::text("user", "current question"),
        ];
        let original_len = messages.len();
        let dropped = safe_trim_messages(&mut messages, Some("摘要：做过 A"), 20);
        assert!(dropped > 0);
        // 摘要并入已有的 system，不新增消息：剩余条数 = 原始条数 - 被裁剪条数。
        assert_eq!(messages.len(), original_len - dropped);
        // system 与当前输入都还在。
        assert_eq!(messages.first().unwrap().role, "system");
        assert!(messages.first().unwrap().content.contains("摘要：做过 A"));
        assert_eq!(messages.last().unwrap().content, "current question");
        // 工具轮次要么整体保留、要么整体丢弃，绝不留下孤儿 tool。
        let has_tool = messages.iter().any(|m| m.tool_calls.is_some());
        let has_orphan = messages.iter().any(|m| m.role == "tool"
            && !messages.iter().any(|p| p.tool_calls.is_some()));
        assert!(!has_orphan);
        if has_tool {
            assert!(messages.iter().any(|m| m.role == "tool"));
        }
    }

    #[test]
    fn safe_trim_never_drops_current_even_if_huge() {
        let mut messages = vec![
            ChatMessage::text("system", "s"),
            ChatMessage::text("user", "history"),
            ChatMessage::text("user", &"x".repeat(10_000)),
        ];
        let current = messages.last().unwrap().content.clone();
        safe_trim_messages(&mut messages, None, 10);
        assert_eq!(messages.last().unwrap().content, current);
        assert_eq!(messages.first().unwrap().role, "system");
    }

    #[test]
    fn mid_agent_round_trim_keeps_latest_tool_result_and_pairing() {
        let mut messages = vec![
            ChatMessage::text("system", "任务规则"),
            ChatMessage::text("user", &"最早的需求".repeat(120)),
            ChatMessage {
                role: "assistant".into(),
                content: String::new(),
                images: None,
                tool_calls: Some(serde_json::json!([{"id":"t1","function":{"name":"read_file"}}])),
                tool_call_id: None,
            },
            ChatMessage {
                role: "tool".into(),
                content: "旧工具结果".repeat(120),
                images: None,
                tool_calls: None,
                tool_call_id: Some("t1".into()),
            },
            ChatMessage {
                role: "assistant".into(),
                content: "继续".into(),
                images: None,
                tool_calls: Some(serde_json::json!([{"id":"t2","function":{"name":"write_file"}}])),
                tool_call_id: None,
            },
            ChatMessage {
                role: "tool".into(),
                content: "最新写入成功".into(),
                images: None,
                tool_calls: None,
                tool_call_id: Some("t2".into()),
            },
        ];
        let report = budget_from_assembled(
            &messages,
            None,
            resolve_window(&status(1024, 0), 0),
            256,
            false,
            1.0,
        );
        let dropped = safe_trim_messages(&mut messages, None, report.ceiling);
        assert!(dropped > 0);
        // 最新工具结果（任务当前状态）必须还在，且仍是最后一条。
        let last = messages.last().unwrap();
        assert_eq!(last.role, "tool");
        assert_eq!(last.content, "最新写入成功");
        // 每条 tool 都能找到对应的 assistant(tool_calls)，配对不被拆散。
        for tool in messages.iter().filter(|m| m.role == "tool") {
            let id = tool.tool_call_id.as_deref().unwrap_or_default();
            assert!(messages.iter().any(|m| m
                .tool_calls
                .as_ref()
                .and_then(|v| v.to_string().contains(id).then_some(()))
                .is_some()));
        }
    }

    #[test]
    fn budget_from_assembled_counts_tool_definitions() {
        let messages = vec![ChatMessage::text("user", "hi")];
        let tools = serde_json::json!([{"type":"function","function":{"name":"read_file"}}]);
        let without = budget_from_assembled(
            &messages, None, resolve_window(&status(16_384, 0), 0), 512, false, 1.0,
        );
        let with = budget_from_assembled(
            &messages, Some(&tools), resolve_window(&status(16_384, 0), 0), 512, false, 1.0,
        );
        assert!(with.total > without.total);
        assert!(with.segments.iter().any(|s| s.label == label::TOOLS && s.tokens > 0));
    }

    #[test]
    fn friendly_error_never_leaks_raw_status() {
        let report = build_report(
            vec![BudgetSegment::new(label::CURRENT, 53_493)],
            resolve_window(&status(16_384, 0), 0),
            512,
            false,
            1.0,
            None,
        );
        let msg = friendly_context_error(Some(&report), "llama.cpp");
        assert!(msg.contains("16,384") || msg.contains("16384"));
        assert!(msg.contains("llama.cpp"));
        assert!(!msg.contains("HTTP 400"));
        assert!(msg.contains("新建会话"));
    }
}
