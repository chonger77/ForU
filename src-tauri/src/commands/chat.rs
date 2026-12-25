//! M1.7 流式聊天链路：Channel 推送、16ms 节流、断开即取消、落库。

// P5.3 上下文管理体验验收：真实模型 + 真实 SQLite，跑 production 压缩/预算路径。
#[cfg(test)]
mod p53_acceptance_tests;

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
    ENGINE_READY_POLL_MS, HISTORY_MESSAGES_LIMIT, IPC_THROTTLE_MS, MAX_MESSAGE_CHARS,
    MLX_DEFAULT_MAX_TOKENS, RAG_TOP_K, STREAM_RETRY_BASE_MS, STREAM_RETRY_MAX,
};
use crate::engine::adapter::{
    cancellable, stream_is_corrupted, CancelToken, ChatDone, ChatMessage, ChatReq, Delta,
    EngineAdapter, ImageData,
};
use crate::engine::context_budget::{
    self as context_budget, BudgetAction, BudgetSegment, WindowInfo,
};
use crate::error::{AppError, AppResult};
use crate::infra::db;
use crate::infra::diagnostics::{self, DiagnosticReport};
use crate::infra::fsutil::{now_ms, truncate_chars};
use crate::infra::store;
use crate::infra::workspace::{self, AgentPermission, Workspace};
use crate::state::{AppState, RequestTrace};
use crate::types::{ChatSummaryRecord, MessageRecord};

/// 单个工具的总时限。web_search 内部最多顺序探 5 个来源、每次 15s，
/// 断网时最坏要卡 75 秒；外层必须有硬上限，不能只靠用户手动取消。
const TOOL_TIMEOUT_SECS: u64 = 20;

/// 没有加载模型时发消息的统一提示。持久化的模型选择不是运行状态，
/// 必须用户主动加载，绝不隐式恢复上一次的模型。
const NO_MODEL_LOADED_HINT: &str =
    "尚未加载模型，请先在模型库/右栏主动加载模型后再发送消息";

/// 发消息前的引擎门禁判定：严格区分「已加载」「正在主动加载」「失败」「未加载」。
///
/// 这是 P5.2 隐式恢复修复的核心：**从不读取 active_target**。
/// - ready + adapter 就位 → Ready，正常发；
/// - loading → WaitUserLoading，等待用户主动发起的加载完成（保留早到取消）；
/// - error → Failed；
/// - idle/stopped（含刚启动、空闲卸载、用户卸载、ready 但 adapter 缺失）→
///   NeedManualLoad，要求用户先加载，绝不隐式启动/恢复。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChatLoadGate {
    Ready,
    WaitUserLoading,
    Failed,
    NeedManualLoad,
}

fn chat_load_gate(state: &str, adapter_present: bool) -> ChatLoadGate {
    if state == "ready" && adapter_present {
        ChatLoadGate::Ready
    } else if state == "loading" {
        ChatLoadGate::WaitUserLoading
    } else if state == "error" {
        ChatLoadGate::Failed
    } else {
        // idle / stopped / stopped-like / ready-but-no-adapter：一律要求主动加载。
        ChatLoadGate::NeedManualLoad
    }
}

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

/// P3.2 B1：Task turn 生命周期守卫。覆盖整个 chat_send turn（含加载/排队/工具/落库）。
/// - `terminal` 由三条终态分支（Done/Error/Cancelled）在状态**写库成功后**置位；
/// - Drop 时若仍未达终态（任意早退路径：加载失败、早到取消、排队超时、? 早退），
///   投递一次异步兜底写 failed(early_exit)，避免任务永远卡在 running；
/// - 门闩由独立的 `TaskPermit` 持有并在其 Drop 时释放，本守卫不负责门闩。
///
/// P3.2 B1 最小修复二：Drop 运行在 Tokio poll 线程，禁止在其中同步抢 DB 锁或执行
/// SQL。改为把 owned `Db`（Arc 克隆）+ session_id + turn_id 移入 spawn_blocking，
/// 在阻塞池里完成兜底写入；终态保护与 active_turn_id 校验仍由 `transition` 保证
/// （非 BeginTurn 且目标已终态 / turn 不匹配一律拒绝，故不会覆盖已落库的
/// completed/failed/cancelled）。写入失败记 error 日志，不静默吞掉。
struct TaskTurnGuard {
    db: crate::infra::db::Db,
    session_id: String,
    turn_id: String,
    is_task: bool,
    terminal: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for TaskTurnGuard {
    fn drop(&mut self) {
        if !self.is_task || self.terminal.load(Ordering::SeqCst) {
            return;
        }
        // 取得 owned 数据后交给后台阻塞池；guard 析构不会让这些 Arc/String 失效。
        let db = self.db.clone();
        let session_id = self.session_id.clone();
        let turn_id = self.turn_id.clone();
        // 互斥分支各自 move 一批 owned 数据：正常走 Tokio 阻塞池；若 guard 恰在
        // runtime 之外析构（进程收尾/脱离 runtime），降级为独立 OS 线程，
        // 两种路径都不在 poll 线程同步抢锁或执行 SQL。
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let _ = handle.spawn_blocking(move || {
                    if let Err(err) = Self::write_early_exit_fallback(&db, &session_id, &turn_id) {
                        log::error!(
                            "任务 {session_id} 早退兜底状态写入失败（turn={turn_id}）: {}",
                            err.message()
                        );
                    }
                });
            }
            Err(_no_runtime) => {
                std::thread::spawn(move || {
                    if let Err(err) = Self::write_early_exit_fallback(&db, &session_id, &turn_id) {
                        log::error!(
                            "任务 {session_id} 早退兜底状态写入失败（turn={turn_id}，无 Tokio runtime）: {}",
                            err.message()
                        );
                    }
                });
            }
        }
    }
}

impl TaskTurnGuard {
    /// 在阻塞线程内执行早退兜底写入。复用统一 `transition`，因此天然具备
    /// is_task 校验、终态保护、active_turn_id 归属校验与 affected==0 拒写。
    fn write_early_exit_fallback(
        db: &crate::infra::db::Db,
        session_id: &str,
        turn_id: &str,
    ) -> crate::error::AppResult<()> {
        let conn = db
            .lock()
            .map_err(|_| crate::error::AppError::Db("数据库锁已中毒（早退兜底）".into()))?;
        crate::infra::task::transition(
            &conn,
            session_id,
            &crate::infra::task::Transition::Fail {
                turn_id: turn_id.to_string(),
                reason: Some("early_exit_before_terminal_event".into()),
            },
        )
        .map(|_| ())?;
        // P3.2 B2：早退也是一次真实的任务失败，必须留下记录（这里已在阻塞线程内，
        // 直接同步追加，不再绕一次 spawn_blocking）。
        crate::infra::activity::append(
            &conn,
            session_id,
            Some(turn_id),
            crate::infra::activity::event_type::TASK_FAILED,
            "任务失败",
            "执行提前结束，未收到正常结束事件",
            crate::infra::activity::status::ERROR,
            &serde_json::json!({ "reason": "early_exit_before_terminal_event" }),
        )?;
        Ok(())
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

/// 续跑标记：前端「继续执行」按钮发送的前缀。用零宽字符避免用户误输入命中，
/// 后端剥离后再判空（纯续跑时 content 为空，但历史里已有工具轨迹可续）。
const CONTINUE_MARKER: &str = "\u{200B}foru:continue\u{200B}";
const CONTINUE_HINT: &str = concat!(
    "这是一次续跑。上一段工作因工具轮次上限或手动停止而中断，",
    "上下文里已经保留了此前执行的工具调用与结果（读过的文件、跑过的命令、改过的代码）。",
    "请先基于这些已有结果判断进度：已完成的部分不要重做，不要重复读取同样的文件或重跑同样的命令；",
    "直接从中断处继续未完成的步骤，必要时再调用工具验证。若任务已实际完成，直接总结结果。",
);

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

/// 稳定前缀固定保留的条数：两轮对话（4 条：user/assistant × 2）。
/// 太少则锚点不稳定（首轮结束后立刻被替换），太多则挤占滚动窗口。
const PREFIX_PIN_MESSAGES: usize = 4;

/// 只保留摘要截断点之后的消息（`created_at > cutoff_at`）。
///
/// 摘要覆盖区间里的原始消息不再发给模型：摘要已经替代它们，继续发送会让上下文
/// 再次膨胀。稳定前缀同样要遵守这条——前缀取的是最早的若干条，会话一旦被压缩过，
/// 它们几乎都落在摘要覆盖区间里，原样钉回 prompt 等于把已摘要的内容又发一遍。
fn filter_after_cutoff(messages: Vec<MessageRecord>, cutoff_at: i64) -> Vec<MessageRecord> {
    messages
        .into_iter()
        .filter(|message| message.created_at > cutoff_at)
        .collect()
}

/// 按摘要截断点过滤滚动窗口与稳定前缀。
///
/// 摘要覆盖区间里的原始消息不再发给模型：摘要已经替代它们，继续发送会让上下文
/// 再次膨胀。稳定前缀同样要遵守这条——前缀取的是最早的若干条，会话一旦被压缩过，
/// 它们几乎都落在摘要覆盖区间里，原样钉回 prompt 等于把已摘要的内容又发一遍，
/// 既浪费 token，又会让模型同时看到同一段对话的「摘要版」和「原文版」。
///
/// 抽出成独立函数是为了让「接线」本身可测：光测过滤器，测不到调用点有没有漏接。
fn apply_summary_cutoff(
    pinned_head: Vec<MessageRecord>,
    history: Vec<MessageRecord>,
    summary: Option<&ChatSummaryRecord>,
) -> (Vec<MessageRecord>, Vec<MessageRecord>) {
    match summary {
        Some(summary) if summary.cutoff_at > 0 => (
            filter_after_cutoff(pinned_head, summary.cutoff_at),
            filter_after_cutoff(history, summary.cutoff_at),
        ),
        _ => (pinned_head, history),
    }
}

/// 稳定前缀裁剪：滑动窗口每轮丢掉最旧的一条，导致整段历史前缀逐条左移，
/// llama.cpp 的 KV 缓存（--cache-reuse / prompt cache）几乎每轮都 miss，需要
/// 全量重算 prefill——这就是「热路径首字仍要 5 秒」的根因。
///
/// 做法：把会话**最早**的若干条单独取出来（`list_messages_head`），固定钉在
/// prompt 开头；中间省略，最近的窗口跟着对话前进。前缀一旦稳定，连续多轮的
/// 公共前缀就完全命中缓存，只需为新增尾部做增量 prefill。
///
/// 返回 (钉住的前缀, 滑动窗口)。短会话时前缀本来就落在窗口内 → 前缀为空，
/// 行为与从前完全一致。
fn split_pinned_prefix(
    head: Vec<MessageRecord>,
    tail: Vec<MessageRecord>,
) -> (Vec<MessageRecord>, Vec<MessageRecord>) {
    if head.is_empty() || tail.is_empty() {
        return (Vec::new(), tail);
    }
    let tail_ids: HashSet<&str> = tail.iter().map(|m| m.id.as_str()).collect();
    // 只保留不在窗口里的那些（会话还没超出窗口时重叠部分为 0）。
    let prefix: Vec<MessageRecord> = head
        .into_iter()
        .filter(|m| !tail_ids.contains(m.id.as_str()))
        .collect();
    (prefix, tail)
}

/// 按软上限从最旧的消息开始裁剪，给输出预留空间（不预留稳定前缀的预算）。
///
/// 仅供测试使用：生产路径统一走 [`trim_history_to_soft_limit_with_reserve`]
/// （稳定前缀必须占预算）。标成 `cfg(test)` 免得在 lib 构建里留下死代码告警。
#[cfg(test)]
fn trim_history_to_soft_limit(
    history: Vec<MessageRecord>,
    limit: u64,
    max_output: u32,
    current_content: &str,
) -> Vec<MessageRecord> {
    trim_history_to_soft_limit_with_reserve(history, limit, max_output, current_content, 0)
}

/// 按软上限从最旧的消息开始裁剪，给输出预留空间。
///
/// 软上限是「prompt + 输出」的总预算：先按最大输出扣掉预留，再把剩余预算
/// 从新到旧分配给历史消息，超出部分直接丢弃（数据库记录不受影响）。
///
/// `reserved` 是给「稳定前缀」预留的 token：前缀不参与裁剪（它必须逐轮固定），
/// 但仍要占预算，所以先从总额里扣掉，否则拼起来会超出窗口。
fn trim_history_to_soft_limit_with_reserve(
    history: Vec<MessageRecord>,
    limit: u64,
    max_output: u32,
    current_content: &str,
    reserved: u64,
) -> Vec<MessageRecord> {
    if limit == 0 {
        return history;
    }
    // 输出预留：至少 256，最多一半窗口，避免历史把预算全吃掉。
    let reserve = (max_output as u64).clamp(256, (limit / 2).max(256));
    let budget = limit
        .saturating_sub(reserve)
        .saturating_sub(reserved)
        .max(256);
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

/// 把预算报告的分段转换成前端 `ContextUsage` 事件的分段。
/// 统计口径由 `context_budget` 统一维护，这里只做结构转换，避免两处各写一份中文标签。
fn budget_segments_to_context(segments: &[BudgetSegment]) -> Vec<ContextSegment> {
    segments
        .iter()
        .filter(|s| s.tokens > 0)
        .map(|s| ContextSegment {
            label: s.label.clone(),
            tokens: s.tokens,
        })
        .collect()
}

/// 把 settings 里的可拓展采样参数装配为 ChatReq 的 Option 字段——供 custom 模式使用。
struct ExtraSampling {
    top_k: Option<u32>,
    min_p: Option<f32>,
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
            min_p: settings.min_p,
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
    /// 等待阶段变化：模型加载中 / 首 token 等待中。前端据此在占位气泡里展示
    /// 「正在加载模型… / 等待模型响应…」与耗时，而不是从发送到首字之间只显示
    /// 一个没有解释的「已等待 N 秒」。
    Waiting {
        meta: ChatEventMeta,
        /// loading | waiting
        stage: String,
        message: String,
    },
    /// 工具轮次已用完：前端据此在消息下展示「继续执行」入口，
    /// 让长任务不必由用户重新描述上下文。
    RoundLimit {
        meta: ChatEventMeta,
        message: String,
    },
    /// 工具即将执行：前端先渲染「正在读取 / 正在执行命令」的进行中状态，
    /// 不等整个工具结束才出现卡片。
    ToolCallStart {
        meta: ChatEventMeta,
        calls: Value,
    },
    /// 写文件/执行命令前请求用户确认；前端弹出审批卡并阻塞本轮工具执行。
    ApprovalRequest {
        meta: ChatEventMeta,
        request: Value,
    },
    /// 审批已结束（允许/拒绝/超时），前端据此关闭审批卡。
    ApprovalResolved {
        meta: ChatEventMeta,
        request_id: String,
    },
    ToolCall {
        meta: ChatEventMeta,
        calls: Value,
        results: Value,
    },
    /// 智能体调用 update_plan 更新任务步骤后立即推送，供前端实时任务栏同步。
    PlanUpdate {
        meta: ChatEventMeta,
        steps: Vec<Value>,
    },
    /// 本轮请求的上下文构成（估算 token）：前端用于「预算与引用溯源」提示。
    ContextUsage {
        meta: ChatEventMeta,
        segments: Vec<ContextSegment>,
        total: u64,
        limit: u64,
    },
    /// 写操作后自动诊断的结果：前端诊断面板据此分组展示，并可一键让模型修复。
    Diagnostics {
        meta: ChatEventMeta,
        report: DiagnosticReport,
    },
    /// 工具执行中的增量输出（目前只有 run_command）：前端把日志实时追加到
    /// 对应卡片，不必等命令整体结束。
    ToolProgress {
        meta: ChatEventMeta,
        call_id: String,
        /// stdout / stderr。
        stream: String,
        chunk: String,
    },
    Done {
        meta: ChatEventMeta,
        message: MessageRecord,
        prompt_tokens: Option<i64>,
        completion_tokens: Option<i64>,
        /// 命中提示缓存的 token 数；运行时不上报时为 null。
        cached_tokens: Option<i64>,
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
    ///
    /// 首个非空增量直接放行（last_emit 为 None）：TTFT 不计任何节流窗口。
    /// 之后若增量间隔大于 IPC_THROTTLE_MS，同样即时放行；只有高速输出
    /// （单 token 间隔 < 16ms）才会被合并成批。
    fn take_due(&mut self) -> (String, String) {
        self.take_due_at(Instant::now())
    }

    fn take_due_at(&mut self, now: Instant) -> (String, String) {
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

    /// 距离下次可以放行还需等待多久；没有待发送内容或已到期时返回 None。
    /// 流式期间由看门狗据此定时刷出「尾帧」：模型输出到段落末尾停顿后，
    /// 不会再有下一个 delta 来触发 take_due，内容会卡在 pending 里直到流结束。
    fn next_flush_in(&self) -> Option<Duration> {
        if self.pending_text.is_empty() && self.pending_thinking.is_empty() {
            return None;
        }
        let window = Duration::from_millis(IPC_THROTTLE_MS);
        match self.last_emit {
            None => None,
            Some(last) => {
                let elapsed = last.elapsed();
                if elapsed >= window {
                    None
                } else {
                    Some(window - elapsed)
                }
            }
        }
    }

    fn take_all(&mut self) -> (String, String) {
        (std::mem::take(&mut self.pending_text), std::mem::take(&mut self.pending_thinking))
    }

    /// 是否已收到过任何 token（含思考）。流式重试只允许在未输出时进行：
    /// 一旦推过内容，重复请求会让前端收到两段正文。
    fn has_output(&self) -> bool {
        self.first_delta_at.is_some()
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

/// 与 web_search 配套的正文抓取工具：搜索只给摘要，需要读原文时用本工具。
fn web_fetch_tool_def() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "web_fetch",
            "description": "抓取指定公网网页的正文（去掉脚本和标签，按长度截断），用于阅读搜索结果里的原文、官方文档或用户给出的链接。一次只抓一个 URL；搜索摘要已经够用就不要调用。内网地址、localhost 与非 http 协议会被拒绝。",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "要抓取的完整 http/https 链接" },
                    "max_chars": { "type": "integer", "description": "最多保留多少字正文，默认 12000" }
                },
                "required": ["url"]
            }
        }
    })
}

/// 本地工作区工具定义。仅在会话开启智能体、且模型支持工具调用时注入。
/// 权限决定暴露哪些工具：只读不暴露写入，写入不暴露命令执行。
fn agent_tool_defs(permission: AgentPermission) -> Value {
    let mut tools = vec![
        json!({
            "type": "function",
            "function": {
                "name": "memory_read",
                "description": "读取本项目的长期记忆（.foru/MEMORY.md）。每轮开头已自动注入记忆摘要，通常不必主动调用；只有需要核对某条约定的原文、或确认某件事是否已记录时才调用。返回全部条目。",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "update_plan",
                "description": "维护当前任务的步骤清单，让用户实时看到你做到哪一步。任务超过两步、或需要多次读写文件时，先调用本工具列出计划；每完成一步都要再次调用并更新状态。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "steps": {
                            "type": "array",
                            "description": "按执行顺序排列的步骤；同一时间只应有一个 in_progress",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "title": { "type": "string", "description": "一步要做什么，尽量具体" },
                                    "status": { "type": "string", "enum": ["pending", "in_progress", "completed"], "description": "步骤状态" }
                                },
                                "required": ["title", "status"]
                            }
                        }
                    },
                    "required": ["steps"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "delegate_task",
                "description": "把一项独立的只读调查交给子智能体：它有自己的上下文，只能读文件、搜索和看符号，最后只把结论带回来。适合「要在大量文件里找线索」「一次把几个模块并行捋清楚」这类会占满上下文的工作。任务描述要具体：写清目标、要看的目录或文件、以及要回答的问题。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string", "description": "交给子智能体的具体任务：目标、范围、要回答的问题" },
                        "max_rounds": { "type": "integer", "description": "最多允许它自己调几轮工具，默认 6，上限 12" }
                    },
                    "required": ["task"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_files",
                "description": "列出本地工作区里的目录与文件。开始分析或修改项目时先调用它了解结构；path 为相对工作区的路径，省略表示根目录。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区根目录的路径，例如 src 或 src-tauri/src；省略表示根目录" },
                        "depth": { "type": "integer", "description": "递归深度 1-4，默认 1" }
                    },
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "读取工作区内某个文本文件的内容。需要查看实现、配置或文档时调用；不要臆测文件内容。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区根目录的文件路径" },
                        "offset": { "type": "integer", "description": "起始行号（1-based），省略从第一行开始" },
                        "limit": { "type": "integer", "description": "最多读取的行数" }
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "search_files",
                "description": "在工作区内跨文件搜索文本或正则。返回命中的文件、行号以及附近上下文片段，定位函数、变量、配置项时优先用它。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "要搜索的文本或正则表达式" },
                        "glob": { "type": "string", "description": "可选的文件通配，例如 src/**/*.ts 或 *.md" },
                        "case_sensitive": { "type": "boolean", "description": "是否区分大小写，默认 false" },
                        "context": { "type": "integer", "description": "每条命中附带的前后行数，默认 1，最多 8" }
                    },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "code_index",
                "description": "查看代码结构与符号定义：给 path（文件）返回该文件的符号大纲（函数/类/结构体/接口/常量 + 行号）；给 path（目录）或省略 path 并配合 query，在整个工作区按符号名检索定义位置。比 search_files 更快更聚焦（按文件缓存），需要知道「某个东西定义在哪」时优先用它；要看具体实现再 read_file。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区根目录的文件或目录路径；省略表示整个工作区" },
                        "query": { "type": "string", "description": "按符号名过滤，大小写不敏感的子串匹配" },
                        "limit": { "type": "integer", "description": "最多返回多少个符号，默认 80" }
                    },
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "find_references",
                "description": "查找一个符号（函数/变量/类/常量名）在整个工作区里的所有引用位置，按词边界精确匹配，不会把 foo 匹配成 foobar。返回每处的路径、行号、列号、代码片段，并区分定义与调用点。改函数签名、重命名、删除某个符号前，先用它找全所有调用点，避免漏改——这是 search_files（纯文本子串）做不到的。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "symbol": { "type": "string", "description": "要查找的符号名，只写标识符本身（如 buildManifest），不要带括号、点号或引号" },
                        "path": { "type": "string", "description": "可选：限定在单个文件或目录内查找；省略表示整个工作区" },
                        "glob": { "type": "string", "description": "可选的文件通配，例如 src/**/*.ts 或 *.rs" },
                        "include_definitions": { "type": "boolean", "description": "是否包含定义行，默认 false（只看引用调用点）" },
                        "context": { "type": "integer", "description": "每条命中附带的前后行数，默认 1，最多 8" },
                        "limit": { "type": "integer", "description": "最多返回多少处，默认 80" }
                    },
                    "required": ["symbol"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "read_many_files",
                "description": "一次读取多个文件（最多 16 个）。需要同时对照入口、配置和实现等若干文件时优先用它，省去逐文件读取的多轮推理。每个文件都做工作区沙箱校验，结果会标明是否因预算截断。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "paths": {
                            "type": "array",
                            "description": "相对工作区根目录的文件路径列表，例如 [\"src/main.ts\", \"package.json\"]",
                            "items": { "type": "string" }
                        }
                    },
                    "required": ["paths"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "git_log",
                "description": "查看最近的 Git 提交历史（只读，无需 shell 权限）。追溯某个行为/改动何时引入时用它；传 path 则只看该文件的历史。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "可选：只看某个文件或目录的历史" },
                        "limit": { "type": "integer", "description": "返回多少条，默认 12，最多 30" }
                    },
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "git_status",
                "description": "查看工作区的 Git 分支、未提交改动文件列表与增删行数统计（只读，无需 shell 权限）。做代码审查或准备修改前，先用它确认工作区现状。",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "git_diff",
                "description": "查看工作区或暂存区的 Git Diff（只读，无需 shell 权限）。审查改动或定位回归问题时优先使用。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "可选：只查看某个文件或子目录的 diff，省略表示整个仓库" },
                        "staged": { "type": "boolean", "description": "是否只看已暂存区（--cached），默认 false" }
                    },
                    "required": []
                }
            }
        }),
    ];
    if permission.can_write() {
        // 项目记忆写入属于写操作：只读/规划权限不暴露，也不允许审批弹窗绕过。
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "memory_write",
                "description": "把一条跨会话长期有效的信息写入项目记忆 .foru/MEMORY.md，后续会话会自动参考，用户也能直接编辑这个文件。适合记录项目约定、关键架构决策、反复踩过的坑与正确的构建/验证命令。不要记本次任务的临时进度、用户自己能看到的代码内容或一次性实验。相同内容不会重复写入。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "category": {
                            "type": "string",
                            "enum": ["convention", "decision", "bugfix", "context"],
                            "description": "convention=项目约定 / decision=架构决策 / bugfix=踩坑与修复经验 / context=其它长期背景"
                        },
                        "content": { "type": "string", "description": "一句话写清这条记忆，最多 1200 字；要能被未来会话直接执行或遵守" }
                    },
                    "required": ["content"]
                }
            }
        }));
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "新建文件或整体覆盖工作区内的文件。仅在需要创建新文件时使用；修改已有文件优先用 edit_file，避免覆盖无关内容。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区根目录的文件路径" },
                        "content": { "type": "string", "description": "完整文件内容" }
                    },
                    "required": ["path", "content"]
                }
            }
        }));
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "edit_file",
                "description": "对已有文件做字符串替换，修改代码时优先用它。优先用 edits 一次提交多处修改（减少轮次）；也可只传 old_string/new_string 改一处。old_string 应尽量与原文一致（含缩进），行尾空白或缩进有细微差异时会自动兜底。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区根目录的文件路径" },
                        "edits": {
                            "type": "array",
                            "description": "批量编辑列表，按顺序应用；任一处失败则整个文件不落盘",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "old_string": { "type": "string", "description": "要被替换的原文片段" },
                                    "new_string": { "type": "string", "description": "替换后的新内容" },
                                    "replace_all": { "type": "boolean", "description": "是否替换全部匹配，默认 false" }
                                },
                                "required": ["old_string", "new_string"]
                            }
                        },
                        "old_string": { "type": "string", "description": "单处替换时要被替换的原文片段" },
                        "new_string": { "type": "string", "description": "单处替换后的新内容" },
                        "replace_all": { "type": "boolean", "description": "是否替换全部匹配，默认 false" }
                    },
                    "required": ["path"]
                }
            }
        }));
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "apply_patch",
                "description": "一次提交跨多个文件的修改（事务化）：所有补丁先在内存里全部校验，任一处匹配失败则整个补丁不落盘并返回失败位置，全部成功才统一写入。修改已有文件用 edits，新建文件或整体重写用 content。改多个文件时优先用它，比逐个 edit_file 少很多轮次。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "patches": {
                            "type": "array",
                            "description": "按顺序应用的补丁列表；每个文件最终只落盘一次",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "path": { "type": "string", "description": "相对工作区根目录的文件路径" },
                                    "edits": {
                                        "type": "array",
                                        "description": "对该文件的若干处替换，按顺序应用",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "old_string": { "type": "string", "description": "要被替换的原文片段" },
                                                "new_string": { "type": "string", "description": "替换后的新内容" },
                                                "replace_all": { "type": "boolean", "description": "是否替换全部匹配，默认 false" }
                                            },
                                            "required": ["old_string", "new_string"]
                                        }
                                    },
                                    "content": { "type": "string", "description": "整体写入的完整内容（新建或重写），与 edits 二选一" }
                                },
                                "required": ["path"]
                            }
                        }
                    },
                    "required": ["patches"]
                }
            }
        }));
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "move_file",
                "description": "在工作区内移动或重命名文件/目录；目标位置已有内容时先备份再覆盖，原内容可从备份恢复。调整目录结构时用它，禁止用 run_command 执行 mv。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "from": { "type": "string", "description": "相对工作区根目录的原路径" },
                        "to": { "type": "string", "description": "相对工作区根目录的目标路径" }
                    },
                    "required": ["from", "to"]
                }
            }
        }));
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "copy_file",
                "description": "在工作区内复制文件；目标位置已有内容时先备份再覆盖，原内容可从备份恢复。用它创建同源文件，禁止用 run_command 执行 cp。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "from": { "type": "string", "description": "相对工作区根目录的源文件路径" },
                        "to": { "type": "string", "description": "相对工作区根目录的目标文件路径" }
                    },
                    "required": ["from", "to"]
                }
            }
        }));
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "make_dir",
                "description": "在工作区内创建目录（已存在则直接返回成功）。新建文件所在目录通常会被写入工具自动创建，只有需要先建空目录时才调用。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区根目录的目录路径" }
                    },
                    "required": ["path"]
                }
            }
        }));
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "delete_file",
                "description": "安全删除工作区内的单个文件（删除前会自动备份到应用数据目录，支持一键撤销）。严禁直接用 run_command 执行 rm 删除文件。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "相对工作区根目录的文件路径" }
                    },
                    "required": ["path"]
                }
            }
        }));
    }
    if permission.can_run() {
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "run_command",
                "description": "在工作区根目录执行 shell 命令（构建、测试、git、包管理等），返回退出码与输出。命令有超时与危险命令拦截。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "要执行的命令，例如 pnpm build 或 git status" },
                        "timeout_secs": { "type": "integer", "description": "超时秒数，受设置里的上限约束" }
                    },
                    "required": ["command"]
                }
            }
        }));
    }
    Value::Array(tools)
}

/// 追加「语言服务器 + git worktree」工具。只在会话确实有工作区时加入 worktree 工具，
/// 避免非 Git 项目里模型反复尝试一个必然失败的目录工具。
fn append_integration_tool_defs(
    out: &mut Vec<Value>,
    permission: AgentPermission,
    workspace: Option<&Workspace>,
) {
    out.extend(crate::infra::lsp::tool_definitions());
    if !workspace
        .map(|ws| crate::infra::worktree::is_git_repo(&ws.root))
        .unwrap_or(false)
    {
        return;
    }
    out.push(json!({
        "type": "function",
        "function": {
            "name": "worktree_list",
            "description": "列出本项目的 git 隔离工作目录（任务分支）及各自的改动状态、是否正被本会话使用。需要并行处理多个互不干扰的任务时先调用它。",
            "parameters": { "type": "object", "properties": {}, "required": [] }
        }
    }));
    out.push(json!({
        "type": "function",
        "function": {
            "name": "worktree_status",
            "description": "查看某个隔离目录或全部分支的 git 状态：分支、提交、未提交改动数。合并前先确认没有未提交内容。",
            "parameters": {
                "type": "object",
                "properties": { "name": { "type": "string", "description": "可选：任务名；省略表示全部" } },
                "required": []
            }
        }
    }));
    out.push(json!({
        "type": "function",
        "function": {
            "name": "worktree_diff",
            "description": "查看某个隔离分支相对主线的改动统计，确认任务完成后合并前用它做最后审查。",
            "parameters": {
                "type": "object",
                "properties": { "name": { "type": "string", "description": "任务名" } },
                "required": ["name"]
            }
        }
    }));
    if !permission.can_write() {
        return;
    }
    out.push(json!({
        "type": "function",
        "function": {
            "name": "worktree_create",
            "description": "创建一个隔离的 git worktree 与专属分支，让当前任务在独立目录里工作，不污染主线。name 只含字母数字/下划线/短横线；activate=true 时本会话立即切换到该目录。",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "任务名，例如 refactor_auth" },
                    "base": { "type": "string", "description": "可选：基线分支或提交，默认 HEAD" },
                    "activate": { "type": "boolean", "description": "是否立即让本会话切换到该目录，默认 false" }
                },
                "required": ["name"]
            }
        }
    }));
    out.push(json!({
        "type": "function",
        "function": {
            "name": "worktree_switch",
            "description": "把本会话的读写与命令执行切换到指定隔离目录；之后所有 read_file/edit_file/run_command 都落在该目录，主线不受影响。",
            "parameters": {
                "type": "object",
                "properties": { "name": { "type": "string", "description": "已存在的任务名" } },
                "required": ["name"]
            }
        }
    }));
    out.push(json!({
        "type": "function",
        "function": {
            "name": "worktree_merge",
            "description": "把某个隔离分支合并回当前主线（要求该目录没有未提交改动）。合并前建议先 worktree_diff 审查。",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "任务名" },
                    "deleteBranch": { "type": "boolean", "description": "合并成功后是否删除该分支，默认 false" }
                },
                "required": ["name"]
            }
        }
    }));
    out.push(json!({
        "type": "function",
        "function": {
            "name": "worktree_remove",
            "description": "清理一个隔离工作目录（有未提交改动时会拒绝，避免丢用户内容）。删除当前会话正在使用的目录会自动切回主线。",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "任务名" },
                    "deleteBranch": { "type": "boolean", "description": "是否同时删除分支，默认 false" }
                },
                "required": ["name"]
            }
        }
    }));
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

/// 历史工具结果裁剪上限：多轮编码会话跨轮回灌时，把过长的旧文件预览/diff/输出
/// 压缩成可理解摘要，避免前几轮的 read_file/run_command 迅速撑爆上下文窗口。
const HISTORY_TOOL_RESULT_MAX_CHARS: usize = 3200;

fn clip_str_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push_str("\n…（历史工具输出已折叠）");
    }
    out
}

/// 保留头尾、折叠中间。编译错误 / 测试失败栈总在输出尾部，单纯取头部会把
/// 真正需要修复的信息全部丢掉，导致模型下一轮只能猜测。首尾各留一半预算，
/// 中间用醒目的省略标记说明被折叠的字符数。
fn clip_str_head_tail(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    // 给省略标记留出字符预算，保证结果严格不超过 max_chars。
    const MARKER: &str = "\n…（中间已折叠，尾部是关键错误）…\n";
    let marker_len = MARKER.chars().count();
    let budget = max_chars.saturating_sub(marker_len);
    let head_len = budget / 2;
    let tail_len = budget.saturating_sub(head_len);
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text.chars().skip(total.saturating_sub(tail_len)).collect();
    format!("{head}{MARKER}{tail}")
}

/// 日志 / 诊断类字段：错误栈在尾部，必须保留尾部。
const TAIL_IMPORTANT_KEYS: &[&str] = &["stdout", "stderr", "diff", "error"];
/// 文件内容 / 摘要类字段：关键信息在开头，保留头部即可。
const HEAD_IMPORTANT_KEYS: &[&str] = &["preview", "summary", "content", "result"];

fn compact_tool_result_for_history(result: &Value) -> String {
    let Some(obj) = result.as_object() else {
        return clip_str_chars(&result.to_string(), HISTORY_TOOL_RESULT_MAX_CHARS);
    };
    let mut compact = obj.clone();
    // 字段级预算放宽到 2400：编码闭环里一段完整的编译错误常常超过 600 字，
    // 旧上限等于把错误栈砍掉，模型看不到上一轮的失败原因。
    const FIELD_LIMIT: usize = 2400;
    for key in TAIL_IMPORTANT_KEYS.iter().chain(HEAD_IMPORTANT_KEYS.iter()) {
        if let Some(Value::String(text)) = compact.get(*key) {
            if text.chars().count() > FIELD_LIMIT {
                let clipped = if TAIL_IMPORTANT_KEYS.contains(key) {
                    clip_str_head_tail(text, FIELD_LIMIT)
                } else {
                    clip_str_chars(text, FIELD_LIMIT)
                };
                compact.insert((*key).to_string(), Value::String(clipped));
            }
        }
    }
    // 整体上限也按头尾折叠：JSON 序列化后末尾的字段同样可能含关键结论。
    let serialized = Value::Object(compact).to_string();
    if serialized.chars().count() > HISTORY_TOOL_RESULT_MAX_CHARS {
        return clip_str_head_tail(&serialized, HISTORY_TOOL_RESULT_MAX_CHARS);
    }
    serialized
}

/// 按轮次（round）从落库的 `tool_calls_json` 重建合法的 `assistant(tool_calls) → tool` 序列。
/// 这样跨轮追问时模型仍能看到「先查后改再测试」的真实因果顺序，而不会把所有轮次拍扁成一次并发调用。
fn restore_tool_rounds(raw: Option<&str>, builtin: bool) -> Vec<(Value, Vec<ChatMessage>)> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    // 按 round 升序分组（未标注 round 的旧数据归入 round 0）。
    let mut rounds: std::collections::BTreeMap<u64, Vec<Value>> = std::collections::BTreeMap::new();
    for item in items {
        let round = item.get("round").and_then(|v| v.as_u64()).unwrap_or(0);
        rounds.entry(round).or_default().push(item);
    }
    let mut out = Vec::with_capacity(rounds.len());
    for (_round, round_items) in rounds {
        let mut calls = Vec::new();
        let mut results = Vec::new();
        let mut result_values = Vec::new();
        let mut result_meta: Vec<(String, String, String)> = Vec::new();
        for item in round_items {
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
                result_values.push(item.clone());
                let payload = item
                    .get("result")
                    .map(compact_tool_result_for_history)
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
        if calls.is_empty() {
            for (id, name, args) in result_meta {
                calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": args },
                }));
            }
        }
        if !calls.is_empty() || !results.is_empty() {
            if builtin {
                // 不支持原生 tool 消息的后端收到 role=tool 会直接 400：
                // 历史轮次同样折叠成一条用户消息，模型才能接着上一轮的因果继续。
                let payload = builtin_results_payload(
                    &Value::Array(calls.clone()),
                    &Value::Array(result_values),
                    &[],
                    false,
                    true,
                );
                out.push((Value::Array(calls), vec![ChatMessage::text("user", payload)]));
            } else {
                out.push((Value::Array(calls), results));
            }
        }
    }
    out
}

/// 兼容单轮调用接口（单元测试复用）。
#[cfg_attr(not(test), allow(dead_code))]
fn restore_tool_context(raw: Option<&str>) -> (Option<Value>, Vec<ChatMessage>) {
    let mut rounds = restore_tool_rounds(raw, false);
    if rounds.is_empty() {
        return (None, Vec::new());
    }
    if rounds.len() == 1 {
        let (calls, results) = rounds.remove(0);
        return (Some(calls), results);
    }
    let mut all_calls = Vec::new();
    let mut all_results = Vec::new();
    for (calls, results) in rounds {
        if let Value::Array(items) = calls {
            all_calls.extend(items);
        }
        all_results.extend(results);
    }
    (
        (!all_calls.is_empty()).then_some(Value::Array(all_calls)),
        all_results,
    )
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

/// 审批上下文：把「哪些操作需要用户确认」所需的依赖打包，
/// 避免 execute_tools 的签名继续膨胀。None = 不做审批（测试/后台调用）。
pub struct ApprovalContext<'a> {
    pub approvals: &'a crate::state::ApprovalBroker,
    pub channel: &'a Channel<ChatEvent>,
    pub meta: &'a ChatEventMeta,
    pub session_id: &'a str,
    /// P3.2 B1：任务场景下用于写 waiting_approval / 恢复 running 的数据库连接。
    /// None = 普通会话，不写任务状态。Some = Agent Task。
    pub task_db: Option<crate::infra::db::Db>,
    /// P3.2 B3：审批请求/决策持久化数据库连接（所有会话共用主库）。
    /// 审批是安全关键操作，任何会话的审批都先落库再等待/放行；写入失败一律不放行。
    pub approval_db: crate::infra::db::Db,
    /// P3.2 B2：任务活动记录器。None = 普通会话，不产生 Activity 记录。
    pub activity: Option<&'a crate::infra::activity::ActivityRecorder>,
    /// P3.2 B4：文件变更记录器。None = 普通会话，不产生 file_changes 记录。
    pub file_changes: Option<&'a crate::infra::file_changes::FileChangeRecorder>,
    /// 会话级「自动批准工具操作」开关。
    pub auto_approve: bool,
    pub timeout_secs: u64,
    /// 本轮使用的引擎：子智能体要复用它跑自己的对话循环。
    /// None = 无引擎可委派（测试/后台调用），此时 delegate_task 直接报错。
    pub engine: Option<&'a Arc<dyn EngineAdapter>>,
    /// 子智能体专用引擎（设置里指定了独立服务商模型时存在），否则退回 engine。
    pub subagent_engine: Option<&'a Arc<dyn EngineAdapter>>,
}

/// 工具执行期的进度通道：把 run_command 的 stdout/stderr 增量实时推给前端。
/// 推送失败（通道已关闭）静默忽略——展示不能影响命令本身的执行结果。
#[derive(Clone)]
pub struct ToolProgressSink {
    channel: Channel<ChatEvent>,
    meta: ChatEventMeta,
    call_id: String,
}

impl ToolProgressSink {
    fn new(channel: &Channel<ChatEvent>, meta: &ChatEventMeta, call_id: &str) -> Self {
        Self {
            channel: channel.clone(),
            meta: meta.clone(),
            call_id: call_id.to_string(),
        }
    }

    fn send(&self, stream: &str, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let _ = self.channel.send(ChatEvent::ToolProgress {
            meta: self.meta.clone(),
            call_id: self.call_id.clone(),
            stream: stream.to_string(),
            chunk: chunk.to_string(),
        });
    }
}

/// 一段上下文的体积（估算 token）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSegment {
    pub label: String,
    pub tokens: u64,
}

/// 把本轮 prompt 的完整分段体积推给前端。
///
/// 历史上这里只遍历 messages，漏掉 tools 字段、图片，而且 llama.cpp 传入的
/// soft_ctx_limit 恒为 0，导致面板显示「上限 0 / 占用不全」。现在统一复用
/// 预算管理器的账本：窗口、分项、计数方法与预检闸门完全一致。
fn emit_context_usage(
    channel: &Channel<ChatEvent>,
    meta: &ChatEventMeta,
    messages: &[ChatMessage],
    tools: Option<&Value>,
    window: WindowInfo,
    max_output: u32,
    thinking: bool,
    calibration: f64,
) {
    let report = context_budget::budget_from_assembled(
        messages,
        tools,
        window,
        max_output,
        thinking,
        calibration,
    );
    let _ = channel.send(ChatEvent::ContextUsage {
        meta: meta.clone(),
        segments: budget_segments_to_context(&report.segments),
        total: report.total,
        // 真实窗口，而不是软裁剪上限；未知时保持 0，前端会显示「未上报」。
        limit: report.window,
    });
}

/// 单次请求最多注入几个 @ 引用文件。
const REF_MAX_FILES: usize = 8;
/// 单个引用文件的大小上限：超过就只提示、不注入全文，避免一轮塞爆窗口。
const REF_FILE_BYTES: usize = 48 * 1024;
/// 所有引用文件的总量上限。
const REF_TOTAL_BYTES: usize = 120 * 1024;

/// 解析 `@path:start-end` 或 `@path#Lstart-Lend` 形式的局部行号引用。
fn parse_ref_range(raw: &str) -> (&str, Option<(u32, u32)>) {
    let trimmed = raw.trim();
    if let Some((path, span)) = trimmed.rsplit_once("#L") {
        let mut parts = span.split('-');
        if let (Some(a), b) = (
            parts.next().and_then(|s| s.trim_start_matches('L').parse::<u32>().ok()),
            parts.next().and_then(|s| s.trim_start_matches('L').parse::<u32>().ok()),
        ) {
            if !path.is_empty() && a >= 1 {
                let end = b.unwrap_or(a + 80).max(a);
                return (path, Some((a, end)));
            }
        }
    }
    if let Some((path, span)) = trimmed.rsplit_once(':') {
        let mut parts = span.split('-');
        if let (Some(a), b) = (
            parts.next().and_then(|s| s.parse::<u32>().ok()),
            parts.next().and_then(|s| s.parse::<u32>().ok()),
        ) {
            if !path.is_empty() && a >= 1 {
                let end = b.unwrap_or(a + 80).max(a);
                return (path, Some((a, end)));
            }
        }
    }
    (trimmed, None)
}

/// 引用 token 的终止符：中文句子里 `@src/a.rs，还有` 这种粘连很常见，
/// 只去掉末尾标点不够，必须在第一个中文/西文标点处截断。
/// 注意保留 `.`（文件名）与 `:`（行号 / git:diff 特殊引用）。
fn ref_token(raw: &str) -> &str {
    let head = raw.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '，' | '。' | '；' | '、' | '！' | '？' | '（' | '）' | '【' | '】' | '「' | '」'
                    | '『' | '』' | '《' | '》' | ',' | ';' | '!' | '?' | '(' | ')' | '[' | ']'
                    | '{' | '}' | '<' | '>' | '"' | '\'' | '`'
            )
    })
    .next()
    .unwrap_or("");
    head.trim_end_matches(|c: char| matches!(c, '.' | ':'))
}

/// 从输入文本中兜底提取 `@引用`（与前端 extractWorkspaceRefs 口径一致），并按顺序去重。
fn merge_workspace_refs(explicit: &[String], content: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_ref = |raw: &str| {
        let cleaned = ref_token(raw.trim());
        if cleaned.is_empty() || !seen.insert(cleaned.to_string()) {
            return;
        }
        out.push(cleaned.to_string());
    };
    for item in explicit {
        push_ref(item);
    }
    for token in content.split_whitespace() {
        if let Some(raw) = token.strip_prefix('@') {
            push_ref(raw);
        }
    }
    out
}

/// 把 @ 引用的工作区文件与特殊上下文（`@git:diff` / `@diag`）拼成一段资料。
///
/// 路径非法、不存在、过大或二进制的文件逐个给出说明：模型需要知道
/// 「用户点名了这个文件，但我没看到内容」，才能自己决定要不要再读一次。
fn build_workspace_refs_block(ws: &Workspace, refs: &[String]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut used = 0usize;
    for raw_ref in refs.iter().take(REF_MAX_FILES) {
        let raw_ref = raw_ref.trim();
        if raw_ref.is_empty() {
            continue;
        }
        if raw_ref.eq_ignore_ascii_case("git:diff") || raw_ref.eq_ignore_ascii_case("diff") {
            match workspace::git_diff_text(&ws.root, None, false) {
                Ok(diff) => {
                    let clipped: String = diff.chars().take(16_000).collect();
                    used += clipped.len();
                    parts.push(format!("### @git:diff（工作区未提交变更）\n```diff\n{clipped}\n```"));
                }
                Err(error) => {
                    parts.push(format!("### @git:diff\n（读取失败：{}）", error.message()));
                }
            }
            continue;
        }
        if raw_ref.eq_ignore_ascii_case("git:status") {
            let overview = workspace::git_overview(&ws.root);
            let json_summary = serde_json::to_string_pretty(&overview).unwrap_or_default();
            let clipped: String = json_summary.chars().take(8_000).collect();
            parts.push(format!("### @git:status（工作区 Git 状态）\n```json\n{clipped}\n```"));
            continue;
        }
        let (rel, range) = parse_ref_range(raw_ref);
        let Ok(path) = ws.resolve(rel) else {
            parts.push(format!("### {raw_ref}\n（不在工作区内或路径无效，未注入）"));
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            parts.push(format!("### {raw_ref}\n（文件不存在，未注入）"));
            continue;
        };
        if let Some((start, end)) = range {
            let limit = end.saturating_sub(start).saturating_add(1).min(400);
            match workspace::read_file(ws, rel, Some(start), Some(limit)) {
                Ok(val) => {
                    let body = val["content"].as_str().unwrap_or("");
                    used += body.len();
                    parts.push(format!(
                        "### {rel}（第 {}-{} 行）\n```\n{}\n```",
                        val["startLine"].as_u64().unwrap_or(start as u64),
                        val["endLine"].as_u64().unwrap_or(end as u64),
                        body.trim_end()
                    ));
                }
                Err(error) => {
                    parts.push(format!("### {raw_ref}\n（读取失败：{}）", error.message()));
                }
            }
            continue;
        }
        if meta.len() as usize > REF_FILE_BYTES {
            parts.push(format!(
                "### {rel}\n（超过 {} KB，未注入全文；可用 `read_file` 或 `@{rel}:1-120` 读取片段）",
                REF_FILE_BYTES / 1024
            ));
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            parts.push(format!("### {rel}\n（读取失败，未注入）"));
            continue;
        };
        if used + bytes.len() > REF_TOTAL_BYTES {
            parts.push("（引用总量已达上限，其余文件未注入）".to_string());
            break;
        }
        used += bytes.len();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains('\u{0}') {
            parts.push(format!("### {rel}\n（二进制文件，未注入）"));
            continue;
        }
        parts.push(format!("### {rel}\n```\n{}\n```", text.trim_end()));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "用户显式引用了以下工作区上下文，请优先基于这些内容回答（被点名不代表一定与问题相关）：\n\n{}",
        parts.join("\n\n")
    ))
}

/// 输出协议层体检：清理模板控制标记，并把异常以 Notice 形式提示用户。
///
/// 清理发生在整轮生成之后，此时前端已经按 delta 显示过原文，
/// 所以必须再发一次 Replace 把整段正文替换成干净版本，否则用户看到的仍是旧的。
fn protocol_sanitize(
    mut done: ChatDone,
    on_event: &Channel<ChatEvent>,
    meta: &ChatEventMeta,
) -> ChatDone {
    let anomalies = crate::engine::protocol::inspect(&done);
    let mut replaced = false;
    // 出口再拆一次内嵌思考标签：不同适配器的流式实现不会都覆盖到，
    // 统一在这里兜底，保证「标签绝不出现在正文里」这条约束对每个模型成立。
    let (content, inline_thinking) = crate::engine::protocol::split_reasoning(&done.content);
    if let Some(inline) = inline_thinking {
        done.content = content;
        done.thinking = Some(match done.thinking.take() {
            Some(existing) => format!("{existing}{inline}"),
            None => inline,
        });
        replaced = true;
    }
    let (cleaned, touched) = crate::engine::protocol::strip_control_markers(&done.content);
    if touched {
        done.content = cleaned;
        replaced = true;
    }
    if replaced {
        let _ = on_event.send(ChatEvent::Replace {
            meta: meta.clone(),
            text: done.content.clone(),
            thinking: done.thinking.clone().unwrap_or_default(),
        });
    }
    for anomaly in anomalies {
        let _ = on_event.send(ChatEvent::Notice {
            meta: meta.clone(),
            message: anomaly.detail,
        });
    }
    done
}

/// 判断该工具是否需要审批，以及属于哪一类操作。
/// 本轮工具调用里是否含「会改动工作区」的操作，用于决定是否自动建检查点。
/// run_command / 写能力的 MCP 工具也算：它们可能在结果里没有可撤销的 backup。
fn calls_mutate_workspace(calls: &Value) -> bool {
    let Some(array) = calls.as_array() else {
        return false;
    };
    array.iter().any(|call| {
        let name = call
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        matches!(
            approval_category(name),
            Some("write") | Some("run")
        ) || (name.starts_with("mcp__") && !crate::infra::mcp::is_read_only_tool(name))
    })
}

fn approval_category(tool: &str) -> Option<&'static str> {
    // 第三方 MCP 工具一律按有副作用处理；只读工具会在预检阶段被跳过。
    // 动态工具绝不能因「不在注册表里」而被默认当成安全。
    if tool.starts_with("mcp__") {
        return (!crate::infra::mcp::is_read_only_tool(tool)).then_some("write");
    }
    match crate::infra::tool_metadata::get(tool).map(|meta| meta.category) {
        Some(crate::infra::tool_metadata::ToolCategory::Write) => Some("write"),
        Some(crate::infra::tool_metadata::ToolCategory::Run) => Some("run"),
        _ => None,
    }
}

/// 从写工具参数里取出会改动的工作区相对路径，供外部编辑冲突检查与写入后重新记指纹。
fn write_targets(name: &str, args: &Value) -> Vec<String> {
    let single = |key: &str| -> Vec<String> {
        args.get(key)
            .and_then(|value| value.as_str())
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .into_iter()
            .collect()
    };
    match name {
        "write_file" | "edit_file" | "delete_file" | "make_dir" => single("path"),
        "move_file" | "copy_file" => [single("from"), single("to")].concat(),
        "apply_patch" => args
            .get("patches")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        item.get("path")
                            .and_then(|value| value.as_str())
                            .filter(|text| !text.trim().is_empty())
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default(),
        // 项目记忆由专门模块原子替换，用户也在面板里直接编辑，不参与指纹比对。
        _ => Vec::new(),
    }
}

/// 构造审批请求载荷：包含前端渲染确认卡所需的全部信息。
fn approval_payload(id: &str, tool: &str, category: &str, args: &Value) -> Value {
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
    let preview = match tool {
        "write_file" => args
            .get("content")
            .and_then(|v| v.as_str())
            .map(|content| content.chars().take(4000).collect::<String>())
            .unwrap_or_default(),
        "delete_file" => format!("将删除工作区文件：{path}（删除前自动备份，可一键撤销）"),
        "move_file" | "copy_file" => {
            let from = args.get("from").and_then(|v| v.as_str()).unwrap_or("");
            let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("");
            format!(
                "将{}：{from} → {to}（目标已存在时会先备份）",
                if tool == "move_file" { "移动/重命名" } else { "复制" }
            )
        }
        "make_dir" => format!("将创建目录：{path}"),
        "edit_file" => {
            if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                edits
                    .iter()
                    .take(8)
                    .map(|item| {
                        let old = item.get("old_string").and_then(|v| v.as_str()).unwrap_or("");
                        let new = item.get("new_string").and_then(|v| v.as_str()).unwrap_or("");
                        let cut = |text: &str| -> String { text.chars().take(600).collect() };
                        format!("- {}\n+ {}", cut(old), cut(new))
                    })
                    .collect::<Vec<_>>()
                    .join("\n---\n")
            } else {
                let old = args.get("old_string").and_then(|v| v.as_str()).unwrap_or("");
                let new = args.get("new_string").and_then(|v| v.as_str()).unwrap_or("");
                let cut = |text: &str| -> String { text.chars().take(1200).collect() };
                format!("- {}\n+ {}", cut(old), cut(new))
            }
        }
        "run_command" => command.to_string(),
        "worktree_create" => format!(
            "将创建隔离工作目录 {}（基线 {}），用于把本任务与主线隔开",
            args.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            args.get("base").and_then(|v| v.as_str()).filter(|v| !v.is_empty()).unwrap_or("HEAD")
        ),
        "worktree_switch" => format!(
            "本会话将切换到隔离目录 {}，之后的读写与命令都在该目录执行",
            args.get("name").and_then(|v| v.as_str()).unwrap_or("")
        ),
        "worktree_merge" => format!(
            "将隔离分支 {} 合并回主线（要求该目录没有未提交改动）",
            args.get("name").and_then(|v| v.as_str()).unwrap_or("")
        ),
        "worktree_remove" => format!(
            "将删除隔离工作目录 {}（有未提交改动时会被拒绝）",
            args.get("name").and_then(|v| v.as_str()).unwrap_or("")
        ),
        // 补丁涉及多个文件：审批卡直接列出「写入/修改 + 路径」，比单个 path 更有用。
        "apply_patch" => args
            .get("patches")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let path = item.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        let kind = if item.get("content").is_some() {
                            "写入"
                        } else {
                            "修改"
                        };
                        format!("{kind} {path}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
        // 第三方 MCP 工具：把调用参数原样展示，用户能看清即将发生什么。
        _ if tool.starts_with("mcp__") => serde_json::to_string_pretty(args)
            .unwrap_or_else(|_| args.to_string())
            .chars()
            .take(2000)
            .collect(),
        _ => String::new(),
    };
    json!({
        "id": id,
        "category": category,
        "tool": tool,
        "path": path,
        "command": command,
        "preview": preview,
        "args": args,
        // 审批卡展示元数据：内置工具取统一注册表，MCP / 未知工具返回 null。
        // 只补充展示信息，不参与审批授权 / 会话放行 / auto_approve 的既有判断。
        "meta": crate::infra::tool_metadata::tool_metadata_json(tool),
    })
}

/// 等待用户确认一次写文件/执行命令。
///
/// 返回 Some(原因) = 拒绝（把原因回灌给模型，让它换方案）；
/// 返回 None = 允许；Err = 本轮被用户停止。
async fn await_approval(
    ctx: &ApprovalContext<'_>,
    tool: &str,
    args: &Value,
    cancel: &CancelToken,
) -> AppResult<Option<String>> {
    use crate::infra::approval as approval_repo;
    use crate::types::ApprovalStatus;

    let category = approval_category(tool).unwrap_or("write");
    let id = uuid::Uuid::new_v4().to_string();
    let limit = ctx.timeout_secs.clamp(30, 900);
    let requested_at = now_ms();
    let expires_at = requested_at.saturating_add((limit as i64).saturating_mul(1000));
    let payload = approval_payload(&id, tool, category, args);

    // P3.2 B3 ①：先持久化审批请求，落库成功后才登记 waiter 并通知前端。
    // 任何会话的审批都落库（安全关键操作留痕），写入失败一律不放行、不等待。
    {
        let db = ctx.approval_db.clone();
        let sid = ctx.session_id.to_string();
        let tid = ctx.meta.turn_id.clone();
        let tool_name = tool.to_string();
        let scope = category.to_string();
        let aid = id.clone();
        let payload_snapshot = payload.clone();
        if let Err(err) = db::call(&db, move |conn| {
            approval_repo::request(
                conn,
                &aid,
                &sid,
                Some(&tid),
                &tool_name,
                &payload_snapshot,
                &scope,
                requested_at,
                expires_at,
            )
        })
        .await
        {
            log::error!("审批请求持久化失败（id={id} tool={tool}）：{}", err.message());
            return Err(err);
        }
    }

    // P3.2 B1：发出审批请求前写 waiting_approval（仅任务场景）。
    // 使用 metadata 中的 session_id / turn_id 精确定位，状态写入失败不假装成功。
    if let Some(db) = ctx.task_db.clone() {
        let sid = ctx.session_id.to_string();
        let tid = ctx.meta.turn_id.clone();
        if let Err(err) = crate::infra::db::call(&db, move |conn| {
            crate::infra::task::transition(
                conn,
                &sid,
                &crate::infra::task::Transition::WaitingApproval { turn_id: tid },
            )
            .map(|_| ())
        })
        .await
        {
            // 状态写入失败则审批守卫不可靠：把已落库的请求标记为 cancelled，
            // 清理登记并返回错误，绝不继续。
            let db2 = ctx.approval_db.clone();
            let aid = id.clone();
            let _ = db::call(&db2, move |conn| approval_repo::decide(
                conn,
                &aid,
                ApprovalStatus::Cancelled,
                approval_repo::decision::CANCEL,
                Some("任务状态写入失败"),
                now_ms(),
            ))
            .await;
            ctx.approvals.forget(&id);
            return Err(err);
        }
    }

    // 持久化成功后才登记内存 waiter：保证前端看到的审批卡一定能被回应。
    let rx = ctx.approvals.register(&id)?;
    let _ = ctx.channel.send(ChatEvent::ApprovalRequest {
        meta: ctx.meta.clone(),
        request: payload,
    });
    // P3.2 B2 / B3：记录「审批请求已发出」。这是真实等待用户决策的时刻。
    // 用 approval_requested 事件并把 approvalId 写入 metadata，与持久化记录一一对应。
    if let Some(activity) = ctx.activity {
        activity
            .record(
                crate::infra::activity::event_type::APPROVAL_REQUESTED,
                &format!("等待审批：{}", tool_display_label(tool)),
                &tool_call_target(tool, args),
                crate::infra::activity::status::PENDING,
                json!({
                    "tool": tool,
                    "category": category,
                    "approvalId": id,
                    "requestId": id,
                    "timeoutSecs": ctx.timeout_secs.clamp(30, 900),
                }),
            )
            .await;
    }
    let mut timed_out = false;
    let outcome = match tokio::time::timeout(
        Duration::from_secs(limit),
        cancellable(cancel, rx),
    )
    .await
    {
        Ok(Ok(Ok(decision))) => Ok(decision),
        // 发送端被丢弃（登记被清理/任务取消）：按拒绝处理，绝不默认放行。
        Ok(Ok(Err(_))) => Ok(crate::state::ApprovalDecision::Deny(None)),
        Ok(Err(error)) => Err(error),
        Err(_) => {
            timed_out = true;
            Ok(crate::state::ApprovalDecision::Deny(None))
        }
    };
    // 无论结果如何都要清理登记并关闭前端审批卡，避免残留弹窗。
    ctx.approvals.forget(&id);

    // P3.2 B3 ②：决策完成后先持久化终态，再向等待中的 Agent 返回。
    // 用户主动决策时 IPC 层已原子写入（此处 decide 返回 false 是正常的幂等）；
    // 超时 / 取消 / 通道丢弃由本层兜底写入。DB 写入失败一律按拒绝处理，绝不放行。
    let (resolved_status, resolved_decision, resolved_reason): (
        ApprovalStatus,
        &str,
        Option<String>,
    ) = match &outcome {
        Ok(crate::state::ApprovalDecision::Allow) => (
            ApprovalStatus::Approved,
            approval_repo::decision::ALLOW,
            None,
        ),
        Ok(crate::state::ApprovalDecision::AllowSession) => (
            ApprovalStatus::Approved,
            approval_repo::decision::ALLOW_SESSION,
            None,
        ),
        Ok(crate::state::ApprovalDecision::Deny(_)) if timed_out => (
            ApprovalStatus::Expired,
            approval_repo::decision::TIMEOUT,
            Some(format!("等待用户确认超时（{limit} 秒）")),
        ),
        Ok(crate::state::ApprovalDecision::Deny(reason)) => (
            ApprovalStatus::Rejected,
            approval_repo::decision::DENY,
            reason.clone(),
        ),
        Err(_) => (
            ApprovalStatus::Cancelled,
            approval_repo::decision::CANCEL,
            Some("任务已取消或通道关闭".to_string()),
        ),
    };
    let decided_at = now_ms();
    let resolved_ok = {
        let db = ctx.approval_db.clone();
        let aid = id.clone();
        let reason = resolved_reason.clone();
        let status = resolved_status;
        let decision_s = resolved_decision.to_string();
        match db::call(&db, move |conn| {
            approval_repo::decide(
                conn,
                &aid,
                status,
                &decision_s,
                reason.as_deref(),
                decided_at,
            )
        })
        .await
        {
            Ok(_) => true,
            Err(err) => {
                log::error!("审批决策持久化失败（id={id}）：{}", err.message());
                false
            }
        }
    };

    // P3.2 B2 / B3：记录审批终态事件（通过 / 拒绝 / 超时 / 取消），与审批表状态对应。
    if let Some(activity) = ctx.activity {
        let event_type = match resolved_status {
            ApprovalStatus::Approved => crate::infra::activity::event_type::APPROVAL_APPROVED,
            ApprovalStatus::Rejected => crate::infra::activity::event_type::APPROVAL_REJECTED,
            ApprovalStatus::Expired => crate::infra::activity::event_type::APPROVAL_EXPIRED,
            ApprovalStatus::Cancelled => crate::infra::activity::event_type::APPROVAL_CANCELLED,
            ApprovalStatus::Pending => crate::infra::activity::event_type::APPROVAL_REJECTED,
        };
        let (decision_label, decision_status) = match resolved_status {
            ApprovalStatus::Approved => (
                "审批通过",
                crate::infra::activity::status::SUCCESS,
            ),
            ApprovalStatus::Rejected => (
                "审批未通过",
                crate::infra::activity::status::ERROR,
            ),
            ApprovalStatus::Expired => (
                "审批等待超时",
                crate::infra::activity::status::ERROR,
            ),
            ApprovalStatus::Cancelled => (
                "审批已取消",
                crate::infra::activity::status::INFO,
            ),
            ApprovalStatus::Pending => (
                "审批中断",
                crate::infra::activity::status::ERROR,
            ),
        };
        activity
            .record(
                event_type,
                &format!("{decision_label}：{}", tool_display_label(tool)),
                resolved_reason.as_deref().unwrap_or(""),
                decision_status,
                json!({
                    "tool": tool,
                    "category": category,
                    "approvalId": id,
                    "requestId": id,
                    "status": resolved_status.as_str(),
                    "timedOut": timed_out,
                }),
            )
            .await;
    }
    // P3.2 B1：审批决策完成、继续执行前写回 running（仅任务场景）。
    // Deny / 超时也是"回灌模型换方案、继续本轮"，同样回 running（B1 §4.1）。
    if let Some(db) = ctx.task_db.clone() {
        let sid = ctx.session_id.to_string();
        let tid = ctx.meta.turn_id.clone();
        if let Err(err) = crate::infra::db::call(&db, move |conn| {
            crate::infra::task::transition(
                conn,
                &sid,
                &crate::infra::task::Transition::ResumeAfterApproval { turn_id: tid },
            )
            .map(|_| ())
        })
        .await
        {
            return Err(err);
        }
    }
    let _ = ctx.channel.send(ChatEvent::ApprovalResolved {
        meta: ctx.meta.clone(),
        request_id: id,
    });
    // 持久化失败：即便内存决策是"允许"，也绝不放行工具执行。
    if !resolved_ok && matches!(outcome, Ok(crate::state::ApprovalDecision::Allow | crate::state::ApprovalDecision::AllowSession)) {
        return Ok(Some(
            "审批结果持久化失败，为安全起见已拒绝该操作，请重试".to_string(),
        ));
    }
    match outcome {
        Ok(crate::state::ApprovalDecision::Allow) => Ok(None),
        Ok(crate::state::ApprovalDecision::AllowSession) => {
            ctx.approvals.allow_session(ctx.session_id, category);
            Ok(None)
        }
        Ok(crate::state::ApprovalDecision::Deny(reason)) => Ok(Some(if timed_out {
            format!("等待用户确认超时（{limit} 秒），已跳过该操作")
        } else if let Some(feedback) = reason {
            format!(
                "用户拒绝了该操作，并给出明确修改指导：「{feedback}」。请先严格按照用户要求调整方案后再继续。"
            )
        } else {
            "用户拒绝了该操作。请先向用户说明为什么需要这样做，或换一种不需要执行该操作的方案".to_string()
        })),
        Err(error) => Err(error),
    }
}

/// 当前后端已知的全部工具名。由统一元数据注册表派生，不再单独维护名单。
/// 用于把模型偶发的 camelCase / kebab-case / 前后缀偏差纠正回工具定义里的名字。
fn known_tool_names() -> impl Iterator<Item = &'static str> {
    crate::infra::tool_metadata::TOOLS.iter().map(|tool| tool.name)
}

/// 把模型返回的近似工具名归一化为真实工具名。
///
/// 本地小模型常见三类偏差：`readFile`（camelCase）、`read-file`（kebab）、
/// `tool_read_file`（带前缀）。先做 snake_case 归一，再按「包含关系 → 编辑距离」
/// 逐级兜底；全部落空时原样返回，由调用方按「未提供该工具」报错。
fn normalize_tool_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut snake = String::with_capacity(trimmed.len() + 4);
    let mut prev_lower = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_lower && !snake.ends_with('_') {
                snake.push('_');
            }
            snake.push(ch.to_ascii_lowercase());
            prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        } else if !snake.is_empty() && !snake.ends_with('_') {
            snake.push('_');
            prev_lower = false;
        }
    }
    let snake = snake.trim_matches('_').to_string();
    if snake.is_empty() {
        return trimmed.to_string();
    }
    // MCP 工具名是 `mcp__server__tool`，绝不能参与内置工具的模糊匹配，
    // 否则 `mcp__files__read_file` 会被「纠正」成内置的 read_file。
    if trimmed.starts_with("mcp__") {
        return if crate::infra::mcp::is_known_tool(&snake) {
            snake
        } else {
            trimmed.to_string()
        };
    }
    if known_tool_names().any(|name| name == snake) {
        return snake;
    }
    // 包含关系：tool_read_file / read_file_tool / readfile。取最长匹配，避免
    // `read` 这种短词抢走 read_file 与 read_file 之外的名字。
    let mut best: Option<&str> = None;
    for known in known_tool_names() {
        let compact = known.replace('_', "");
        if (snake.contains(known) || snake.contains(&compact))
            && best.map(|current| known.len() > current.len()).unwrap_or(true)
        {
            best = Some(known);
        }
    }
    if let Some(name) = best {
        return name.to_string();
    }
    // 编辑距离兜底：容忍 1-2 个字符的拼写偏差（read_fil / serach_files）。
    let mut closest: Option<(usize, &str)> = None;
    for known in known_tool_names() {
        let distance = edit_distance(&snake, known);
        let limit = if known.len() >= 8 { 2 } else { 1 };
        if distance <= limit && closest.map(|(best, _)| distance < best).unwrap_or(true) {
            closest = Some((distance, known));
        }
    }
    match closest {
        Some((_, name)) => name.to_string(),
        None => snake,
    }
}

/// 标准 Levenshtein 距离，用来做工具名模糊匹配。字符串都很短，无需优化。
fn edit_distance(a: &str, b: &str) -> usize {
    let left: Vec<char> = a.chars().collect();
    let right: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0usize; right.len() + 1];
    for (i, lc) in left.iter().enumerate() {
        current[0] = i + 1;
        for (j, rc) in right.iter().enumerate() {
            let cost = usize::from(lc != rc);
            current[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut prev, &mut current);
    }
    prev[right.len()]
}

/// 宽容修复模型给出的非标准 JSON：
/// ```json 围栏、前后闲话、智能引号、全角标点、尾逗号、单引号伪 JSON。
///
/// 这些偏差在本地小模型里非常常见，能修就修比整轮失败代价低得多；
/// 修不出来时返回 None，由调用方回灌一条可行动的报错让模型重试。
fn repair_json_loose(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(json!({}));
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    // 掐掉围栏与前后说明文字，只保留最外层对象。
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    let body = &trimmed[start..=end];
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        return Some(value);
    }
    // 智能引号与全角标点。
    let mut step = String::with_capacity(body.len());
    for ch in body.chars() {
        step.push(match ch {
            '“' | '”' | '„' | '‟' => '"',
            '‘' | '’' => '\'',
            '：' => ':',
            '，' => ',',
            other => other,
        });
    }
    if let Ok(value) = serde_json::from_str::<Value>(&step) {
        return Some(value);
    }
    // 尾逗号：`{"a":1,}` / `[1,2,]`。
    let chars: Vec<char> = step.chars().collect();
    let mut cleaned = String::with_capacity(step.len());
    for (index, ch) in chars.iter().enumerate() {
        if *ch == ',' {
            let next = chars[index + 1..].iter().find(|c| !c.is_whitespace()).copied();
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        cleaned.push(*ch);
    }
    if let Ok(value) = serde_json::from_str::<Value>(&cleaned) {
        return Some(value);
    }
    // 单引号伪 JSON：整体没有双引号时才敢统一替换，否则会破坏字符串内容。
    if !cleaned.contains('"') {
        let single = cleaned.replace('\'', "\"");
        if let Ok(value) = serde_json::from_str::<Value>(&single) {
            return Some(value);
        }
    }
    None
}

/// 解析一条工具调用的参数。
///
/// 返回 Ok((参数对象, 修复说明)) 或 Err(错误原因)。会先修再解析，
/// 绝不静默把坏参数当 `{}` 执行——那会让 write_file 写出空文件、
/// run_command 跑空命令，比直接报错更难排查。
fn parse_tool_arguments(raw: Option<&Value>) -> Result<(Value, Option<String>), String> {
    let Some(value) = raw else {
        return Ok((json!({}), None));
    };
    match value {
        Value::Object(_) => Ok((value.clone(), None)),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok((json!({}), None));
            }
            match serde_json::from_str::<Value>(trimmed) {
                // 双重编码：`"{\"path\":\"a\"}"` 解析后还是字符串，继续往下解。
                Ok(Value::String(inner)) => parse_tool_arguments(Some(&Value::String(inner))),
                Ok(Value::Object(map)) => Ok((Value::Object(map), None)),
                Ok(other) => Err(format!("参数不是 JSON 对象，而是 {}", type_name(&other))),
                Err(_) => match repair_json_loose(trimmed) {
                    Some(Value::Object(map)) => Ok((
                        Value::Object(map),
                        Some("参数 JSON 已自动修复（围栏/尾逗号/引号）".into()),
                    )),
                    Some(other) => Err(format!("参数不是 JSON 对象，而是 {}", type_name(&other))),
                    None => Err("参数不是合法 JSON，无法解析".into()),
                },
            }
        }
        other => Err(format!("参数不是 JSON 对象，而是 {}", type_name(other))),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "布尔值",
        Value::Number(_) => "数字",
        Value::String(_) => "字符串",
        Value::Array(_) => "数组",
        Value::Object(_) => "对象",
    }
}

/// 每个工具的必填参数（参数名与 `agent_tool_defs` 保持一致）。
fn required_tool_params(name: &str) -> &'static [&'static str] {
    match name {
        "update_plan" => &["steps"],
        "read_file" => &["path"],
        "search_files" => &["query"],
        "find_references" => &["symbol"],
        "read_many_files" => &["paths"],
        "memory_write" => &["content"],
        "git_log" => &[],
        "web_fetch" => &["url"],
        "move_file" => &["from", "to"],
        "copy_file" => &["from", "to"],
        "make_dir" => &["path"],
        "write_file" => &["path", "content"],
        "edit_file" => &["path"],
        "apply_patch" => &["patches"],
        "delete_file" => &["path"],
        "run_command" => &["command"],
        "delegate_task" => &["task"],
        "web_search" => &["query"],
        "calculate" => &["expression"],
        "lsp_definition" | "lsp_references" | "lsp_hover" => &["path", "line", "character"],
        "lsp_document_symbols" => &["path"],
        "lsp_workspace_symbols" => &["query"],
        "lsp_diagnostics" => &[],
        "worktree_list" | "worktree_status" => &[],
        "worktree_diff" | "worktree_switch" | "worktree_merge" | "worktree_remove" => &["name"],
        "worktree_create" => &["name"],
        _ => &[],
    }
}

/// 参数缺失时给模型看的示例，照着抄就能重试成功。
fn tool_args_example(name: &str) -> &'static str {
    match name {
        "read_file" => r#"{"path":"src/main.ts"}"#,
        "search_files" => r#"{"query":"TODO","glob":"src/**/*.ts"}"#,
        "find_references" => r#"{"symbol":"buildManifest"}"#,
        "read_many_files" => r#"{"paths":["src/main.ts","package.json"]}"#,
        "memory_write" => r#"{"category":"decision","content":"构建产物统一输出到 dist，不要提交到仓库"}"#,
        "memory_read" => r#"{}"#,
        "git_log" => r#"{"path":"src/main.ts","limit":10}"#,
        "web_fetch" => r#"{"url":"https://example.com/docs","max_chars":12000}"#,
        "move_file" => r#"{"from":"src/old.ts","to":"src/new.ts"}"#,
        "copy_file" => r#"{"from":"src/a.ts","to":"src/b.ts"}"#,
        "make_dir" => r#"{"path":"src/new-dir"}"#,
        "git_status" => r#"{}"#,
        "git_diff" => r#"{"path":"src/main.ts","staged":false}"#,
        "write_file" => r#"{"path":"src/a.ts","content":"完整文件内容"}"#,
        "edit_file" => r#"{"path":"src/a.ts","edits":[{"old_string":"旧片段","new_string":"新片段"}]}"#,
        "apply_patch" => r#"{"patches":[{"path":"src/a.ts","edits":[{"old_string":"旧片段","new_string":"新片段"}]},{"path":"src/b.ts","content":"新文件内容"}]}"#,
        "delete_file" => r#"{"path":"src/obsolete.ts"}"#,
        "run_command" => r#"{"command":"pnpm build"}"#,
        "delegate_task" => r#"{"task":"梳理 src/infra 下所有模块的职责与对外入口，列出每个文件的导出函数"}"#,
        "update_plan" => r#"{"steps":[{"title":"读取入口","status":"in_progress"}]}"#,
        "web_search" => r#"{"query":"关键词"}"#,
        "calculate" => r#"{"expression":"1+2*3"}"#,
        "lsp_definition" => r#"{"path":"src/main.rs","line":12,"character":7}"#,
        "lsp_references" => r#"{"path":"src/main.rs","line":12,"character":7,"include_declaration":true}"#,
        "lsp_hover" => r#"{"path":"src/main.rs","line":12,"character":7}"#,
        "lsp_document_symbols" => r#"{"path":"src/main.rs"}"#,
        "lsp_workspace_symbols" => r#"{"query":"ChatService"}"#,
        "lsp_diagnostics" => r#"{"path":"src/main.rs"}"#,
        "worktree_list" => r#"{}"#,
        "worktree_status" => r#"{"name":"refactor-auth"}"#,
        "worktree_diff" => r#"{"name":"refactor-auth"}"#,
        "worktree_create" => r#"{"name":"refactor-auth","base":"HEAD","activate":true}"#,
        "worktree_switch" => r#"{"name":"refactor-auth"}"#,
        "worktree_merge" => r#"{"name":"refactor-auth","deleteBranch":false}"#,
        "worktree_remove" => r#"{"name":"refactor-auth","deleteBranch":false}"#,
        _ => "{}",
    }
}

/// 按工具的必填参数做预检。缺失时返回可行动的中文提示，
/// 让模型下一轮补齐参数，而不是让空路径/空命令白白跑一轮。
fn validate_tool_args(name: &str, args: &Value) -> Option<String> {
    // MCP 工具的参数由服务端 schema 定义；这里只确保是 JSON 对象，
    // 具体字段错误交给服务端返回，再由模型按错误信息自行修正。
    if name.starts_with("mcp__") {
        return if args.is_object() {
            None
        } else {
            Some(format!(
                "「{name}」的参数必须是 JSON 对象，例如 {{\"text\":\"内容\"}}"
            ))
        };
    }
    let object = args.as_object()?;
    let missing: Vec<&str> = required_tool_params(name)
        .iter()
        .copied()
        .filter(|key| match object.get(*key) {
            None | Some(Value::Null) => true,
            // content 允许空字符串（写空文件是合法需求），其余空串视为缺失。
            Some(Value::String(text)) => *key != "content" && text.trim().is_empty(),
            _ => false,
        })
        .collect();
    if !missing.is_empty() {
        return Some(format!(
            "「{name}」缺少必填参数 {}。请重新调用，参数示例：{}",
            missing.join("、"),
            tool_args_example(name)
        ));
    }
    if name == "edit_file" {
        let has_edits = args
            .get("edits")
            .and_then(|v| v.as_array())
            .map(|items| !items.is_empty())
            .unwrap_or(false);
        let has_single = args
            .get("old_string")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        if !has_edits && !has_single {
            return Some(format!(
                "「edit_file」需要 edits 数组（或 old_string/new_string）。参数示例：{}",
                tool_args_example(name)
            ));
        }
    }
    if name == "apply_patch" {
        let items = args.get("patches").and_then(|v| v.as_array());
        let Some(items) = items else {
            return Some(format!(
                "「apply_patch」的 patches 必须是数组。参数示例：{}",
                tool_args_example(name)
            ));
        };
        if items.is_empty() {
            return Some("「apply_patch」的 patches 为空，没有任何要修改的文件".into());
        }
        for (index, item) in items.iter().enumerate() {
            let path = item
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if path.is_empty() {
                return Some(format!(
                    "第 {} 条补丁缺少 path。参数示例：{}",
                    index + 1,
                    tool_args_example(name)
                ));
            }
            let has_edits = item
                .get("edits")
                .and_then(|v| v.as_array())
                .map(|ops| !ops.is_empty())
                .unwrap_or(false);
            let has_content = item.get("content").and_then(|v| v.as_str()).is_some();
            if !has_edits && !has_content {
                return Some(format!(
                    "第 {} 条补丁（{path}）需要 edits 数组或 content 字段。参数示例：{}",
                    index + 1,
                    tool_args_example(name)
                ));
            }
        }
    }
    if name == "read_many_files" {
        let invalid = args
            .get("paths")
            .and_then(|value| value.as_array())
            .map(|items| {
                items.is_empty()
                    || items
                        .iter()
                        .any(|item| item.as_str().map(str::trim).unwrap_or("").is_empty())
            })
            .unwrap_or(true);
        if invalid {
            return Some(format!(
                "「read_many_files」需要 paths 非空字符串数组。参数示例：{}",
                tool_args_example(name)
            ));
        }
    }
    if matches!(name, "move_file" | "copy_file") {
        let from = args.get("from").and_then(|v| v.as_str()).unwrap_or("").trim();
        let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("").trim();
        if !from.is_empty() && from == to {
            return Some(format!(
                "「{name}」的原路径与目标路径相同。参数示例：{}",
                tool_args_example(name)
            ));
        }
    }
    None
}

/// 只读工具是否值得重试一次：只针对瞬时故障（IO 抖动、超时、连接重置），
/// 参数类错误（路径不存在、越界）重试毫无意义，直接回灌让模型改参数。
fn is_transient_tool_error(result: &Value) -> bool {
    let Some(message) = result.get("error").and_then(|v| v.as_str()) else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "超时",
        "timed out",
        "timeout",
        "busy",
        "temporarily",
        "resource temporarily unavailable",
        "connection reset",
        "connection aborted",
        "would block",
        "os error 35",
    ];
    NEEDLES.iter().any(|needle| lower.contains(needle))
}

/// 流式推理失败是否值得自动重试一次：只针对「未输出任何 token」时的瞬时故障
/// （连接被拒绝、HTTP 5xx、超时），参数类错误（400 / 上下文超限 / 模型不存在）
/// 重试毫无意义。取消与 TaskBusy 绝不重试。
///
/// 适配器层把 reqwest / 状态码错误翻译成中文 `AppError::Engine(String)`，
/// 这里只能按消息特征判定；消息里保留了 HTTP 状态码与连接类关键词，
/// 判定与 `is_transient_tool_error` 同风格。
fn is_retryable_engine_error(err: &AppError) -> bool {
    let AppError::Engine(message) = err else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    // 明确的瞬时故障信号。
    const TRANSIENT: &[&str] = &[
        "连接失败",
        "连接超时",
        "connection refused",
        "tcp connect error",
        "connection reset",
        "connection aborted",
        "timed out",
        "timeout",
        "流式响应超时",
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "http 429",
        "服务不可用",
        "too many requests",
    ];
    if TRANSIENT.iter().any(|needle| lower.contains(needle)) {
        return true;
    }
    // 5xx 状态码兜底：`返回 5xx` / `HTTP 5xx` / `状态 5xx` 等表述。
    // 400/404/422 等客户端错误不重试。
    for code in ["500", "502", "503", "504"] {
        if lower.contains(&format!("http {code}")) || lower.contains(&format!("返回 {code}")) {
            return true;
        }
    }
    false
}

/// 递归归一化 JSON：对象按键排序、数组保序，确保语义相同的参数得到相同签名。
/// 参数 key 顺序抖动（模型常见）不应被误判成「不同调用」。
fn normalize_json_for_signature(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(k, v)| (k.clone(), normalize_json_for_signature(v)))
                    .collect(),
            )
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(normalize_json_for_signature).collect())
        }
        other => other.clone(),
    }
}

/// 一轮工具调用的「空转签名」：把只读检索类调用的名字 + 归一化参数排序拼接。
/// 只有只读检索工具参与——这类工具纯查信息，连续多轮完全相同结果必然是在空转；
/// 写文件/执行命令即便参数相同也可能是有意的幂等推进，不纳入检测以免误伤。
fn tool_round_signature(calls: &Value) -> Option<String> {
    let array = calls.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    for call in array {
        let name = call
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !is_read_only_tool(name) || name == "update_plan" || name == "get_time" {
            continue;
        }
        let args = call.pointer("/function/arguments").cloned().unwrap_or(json!({}));
        // arguments 有两形态：JSON 对象，或转义后的 JSON 字符串。
        let args = match args {
            Value::String(raw) => repair_json_loose(&raw).unwrap_or(json!({})),
            other => other,
        };
        parts.push(format!(
            "{}:{}",
            name,
            normalize_json_for_signature(&args).to_string()
        ));
    }
    if parts.is_empty() {
        return None;
    }
    parts.sort();
    Some(parts.join("|"))
}

/// 连续空转阈值：同一签名连续出现这么多次就注入「换策略」提示。
/// 取 3 是因为本地小模型常在第 2 轮自我纠正，3 次才真正确认卡住。
const STALL_SIGNATURE_LIMIT: usize = 3;

/// 检测工具循环空转。`history` 是按时间顺序的最近若干轮签名（含当前轮），
/// 返回 `Some((级别, 提示文本))`：级别 1 温和提醒换策略，级别 2 要求停止工具直接回答；
/// 未达阈值或非空转返回 None。
///
/// 判定：最近 `STALL_SIGNATURE_LIMIT` 轮签名全部相同且非空。
fn detect_tool_stall(history: &[String]) -> Option<(u8, String)> {
    let n = STALL_SIGNATURE_LIMIT;
    if history.len() < n {
        return None;
    }
    let tail = &history[history.len() - n..];
    if tail.iter().any(String::is_empty) || !tail.windows(2).all(|w| w[0] == w[1]) {
        return None;
    }
    let streak = history
        .iter()
        .rev()
        .take_while(|s| *s == &tail[0])
        .count();
    if streak == n {
        Some((
            1,
            "检测到你连续多轮执行完全相同的只读搜索，没有获得新信息。请换一种方式：\
             改用不同的关键词/工具，或直接基于已读到的内容给出结论与下一步。"
                .to_string(),
        ))
    } else {
        // streak > n：已经提醒过仍在重复，升级为强制收尾。
        Some((
            2,
            "你仍在重复相同的搜索。现在请停止调用工具，直接给出当前结论：\
             已确认的事实、尚未解决的问题、以及建议的下一步。"
                .to_string(),
        ))
    }
}

/// 连续失败降级阈值：累计失败达到该值注入「先核对再换方案」提示。
const FAILURE_STREAK_LIMIT: usize = 3;
/// 超过该值直接升级强制收尾：继续重试只会反复烧轮次。
const FAILURE_STREAK_HARD_LIMIT: usize = 6;

/// 统计一轮工具结果里的失败数：`result.error` 为字符串即失败。
/// 审批拒绝也带 error 文案，同样计入——用户反复拒绝说明当前方案不对，该换。
fn count_round_failures(results: &Value) -> usize {
    results
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| item["result"]["error"].is_string())
                .count()
        })
        .unwrap_or(0)
}

/// 连续失败降级提示：级别 1 要求先核对状态再换方案，级别 2 强制收尾。
/// 与 detect_tool_stall 互补：空转检测只抓「相同签名重复调用」，
/// 这里抓「参数一直在变但每次都失败」——小模型换着法子撞墙同样会耗尽轮次。
fn failure_streak_hint(total: usize) -> (u8, String) {
    if total >= FAILURE_STREAK_HARD_LIMIT {
        (
            2,
            "工具已连续多次失败。现在请停止调用工具，直接向用户说明：\
             已完成的修改、每个失败的具体报错、以及建议用户手动处理或调整环境后重试的步骤。"
                .to_string(),
        )
    } else {
        (
            1,
            format!(
                "工具已连续失败 {total} 次。停止原样重试：先用 read_file / list_files 核对真实状态，\
                 逐项检查参数（路径是否存在、old_string 是否与原文完全一致、命令是否可用），\
                 然后换一种更稳妥的方案；找不到可行方案就向用户说明情况并给出建议。"
            ),
        )
    }
}

/// 用户确实要求「动手做」的措辞。纯咨询（怎么/如何/为什么）不算。
const AGENT_ACTION_MARKERS: &[&str] = &[
    "帮我", "改一下", "修改", "修复", "重构", "实现", "新建", "创建", "添加", "加上",
    "删除", "移除", "移动", "重命名", "复制", "运行", "执行", "跑一下", "测试", "看一下",
    "读一下", "查一下", "找一下", "搜索", "检查一下", "看看",
];
/// 模型只给操作建议、没有真正调用工具时最常见的措辞。
const AGENT_ADVICE_MARKERS: &[&str] = &[
    "你可以", "请运行", "请执行", "建议你", "你需要", "在终端", "运行以下", "按以下",
    "可以通过", "试试", "打开终端",
];
/// 已经动过手的痕迹：出现这些就不再催促，避免把正常回答误判成空谈。
const AGENT_DONE_MARKERS: &[&str] = &[
    "已修改", "已创建", "已删除", "已运行", "已完成", "已修复", "已写入", "已添加",
];

/// 判断「用户要求实际操作，但模型只回了文字建议」。
/// 仅用于 Agent 首轮的一次性纠偏，宁可漏判也不要反复打断正常回答。
fn needs_tool_intent_nudge(user_text: &str, assistant_text: &str) -> bool {
    let user = user_text.trim();
    let answer = assistant_text.trim();
    if user.is_empty() || answer.is_empty() || answer.chars().count() > 2000 {
        return false;
    }
    let asks_action = AGENT_ACTION_MARKERS.iter().any(|marker| user.contains(marker));
    if !asks_action {
        return false;
    }
    let is_question = ["怎么", "如何", "为什么", "能不能", "可以吗", "是否", "?", "？"]
        .iter()
        .any(|marker| user.contains(marker));
    if is_question && !user.contains("帮我") {
        return false;
    }
    let only_advice = AGENT_ADVICE_MARKERS.iter().any(|marker| answer.contains(marker));
    let already_done = AGENT_DONE_MARKERS.iter().any(|marker| answer.contains(marker));
    only_advice && !already_done
}

const AGENT_NUDGE_PROMPT: &str = "【系统提示 · 工具调用】你刚才只给出了操作建议，还没有真正执行。用户要的是直接完成：\
需要看文件就调用 read_file / read_many_files，找代码优先用 lsp_definition / lsp_references / lsp_hover（没有 LSP 时用 search_files / code_index / find_references），\
改写用 edit_file / apply_patch，建目录或调整文件用 make_dir / move_file / copy_file，多任务隔离用 worktree_create / worktree_switch，验证用 run_command。\
多步骤任务先调用 update_plan 列出计划。现在请立即调用合适的工具继续执行，不要再把命令贴在回答里让用户自己跑。";

/// 内置文本工具协议：没有原生 tool calling 的本地模型也能跑完整 Agent 循环。
///
/// 为什么放在应用层而不是让模型提供 tools 字段：本机 MLX / GGUF 模型大多
/// 没有工具训练或没有 chat template 工具分支，发 `tools` 只会被忽略甚至报 400。
/// 这里把工具目录写进 system，要求模型输出 `<tool_call>{json}</tool_call>`，
/// 由应用本地解析成与原生完全相同的 calls 结构，再复用审批、诊断、回灌链路。
const BUILTIN_TOOL_OPEN: &str = "<tool_call>";
const BUILTIN_TOOL_CLOSE: &str = "</tool_call>";

fn builtin_tool_prompt(defs: &[Value]) -> String {
    let mut lines = Vec::with_capacity(defs.len() + 8);
    lines.push(
        "【工具调用 · 内置协议】你当前使用的模型没有原生工具调用能力，但本应用已在本地为你执行工具。\
         需要动手（看文件、找代码、改代码、建目录、跑命令、联网查资料）时，必须输出工具调用块，\
         不要只给操作建议，也不要把命令贴在回答里让用户自己跑。"
            .to_string(),
    );
    lines.push("每次调用输出一个块，可连续输出多个块；JSON 必须是合法对象：".to_string());
    lines.push(format!(
        "示例：{} {{\"name\":\"get_time\",\"arguments\":{{}}}} {}",
        BUILTIN_TOOL_OPEN, BUILTIN_TOOL_CLOSE
    ));
    lines.push("把 name 换成上表中的工具名，arguments 换成该工具的参数对象（无参数用 {}）。".to_string());
    lines.push("可用工具（只准使用下面列出的名字，参数键名必须一致）：".to_string());
    for def in defs {
        let Some(name) = def.pointer("/function/name").and_then(|v| v.as_str()) else {
            continue;
        };
        let description = def
            .pointer("/function/description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .replace('\n', " ");
        let description: String = description.chars().take(90).collect();
        let params = def.pointer("/function/parameters/properties").and_then(|v| v.as_object());
        let required: Vec<&str> = def
            .pointer("/function/parameters/required")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let signature = match params {
            Some(map) if !map.is_empty() => {
                let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
                keys.sort_unstable();
                keys.join(", ")
            }
            _ => "无参数".to_string(),
        };
        let required_note = if required.is_empty() {
            String::new()
        } else {
            format!("（必填：{}）", required.join(", "))
        };
        lines.push(format!(
            "- {name}({signature}){required_note}：{description}"
        ));
    }
    lines.push(
        "工具执行结果会以 `<tool_results>` 用户消息回灌。收到后继续输出下一个工具调用块；\
         任务完成或无需再调用时，直接给出最终回答，不要在正文里复述工具 JSON。"
            .to_string(),
    );
    lines.join("\n")
}

fn builtin_allowed_names(defs: &[Value]) -> HashSet<String> {
    defs.iter()
        .filter_map(|def| {
            def.pointer("/function/name")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect()
}

fn trim_code_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") {
        return trimmed;
    }
    let after_fence = trimmed.trim_start_matches('`').trim_start();
    // 允许 ```json / ```JSON 这类语言标记；只处理到首个换行。
    let body = match after_fence.find('\n') {
        Some(pos) => &after_fence[pos + 1..],
        None => return "",
    };
    body.trim_end()
        .strip_suffix("```")
        .unwrap_or(body.trim_end())
        .trim()
}

/// 从一段可能夹带说明文字的输出里取出第一个完整 JSON 对象。
/// 本地小模型常漏写 `</tool_call>`，或在 JSON 后补一句解释；只做 `from_str`
/// 会把整段判为失败，导致工具调用凭空丢失。
fn extract_json_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|b| *b == b'{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, byte) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match *byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..start + offset + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

fn builtin_single_call(tag: &str, inner: &str, index: usize) -> Option<Value> {
    let name_attr = ["name=\"", "name='"]
        .iter()
        .find_map(|prefix| {
            let pos = tag.find(prefix)? + prefix.len();
            let quote = prefix.as_bytes().last().copied()? as char;
            let rest = &tag[pos..];
            let end = rest.find(quote)?;
            Some(rest[..end].to_string())
        });
    let body = trim_code_fence(inner);
    if body.is_empty() {
        return None;
    }
    let json_body = extract_json_object(body).unwrap_or(body);
    let parsed = serde_json::from_str::<Value>(json_body)
        .ok()
        .or_else(|| repair_json_loose(json_body));
    let object = match parsed {
        Some(Value::Object(map)) => map,
        Some(Value::String(text)) => {
            // 模型偶尔把整个调用再包一层 JSON 字符串（`"<redacted>"`），
            // 按同样的宽容口径解开再解析一次。
            match serde_json::from_str::<Value>(&text).ok() {
                Some(Value::Object(map)) => map,
                _ => return None,
            }
        }
        _ => return None,
    };
    let name = name_attr
        .or_else(|| {
            object
                .get("name")
                .or_else(|| object.get("tool"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .map(|raw| normalize_tool_name(&raw))
        .filter(|name| !name.is_empty())?;
    let arguments = object
        .get("arguments")
        .or_else(|| object.get("args"))
        .or_else(|| object.get("params"))
        .cloned()
        .unwrap_or_else(|| {
            // 没有显式 arguments 时，把除身份键以外的对象整体当参数。
            let mut rest = object.clone();
            for key in ["name", "tool", "function", "arguments", "args", "params"] {
                rest.remove(key);
            }
            Value::Object(rest)
        });
    Some(json!({
        "id": format!("call_{index}"),
        "type": "function",
        "function": { "name": name, "arguments": arguments },
    }))
}

/// 从模型正文里提取内置协议工具调用，并返回**不含调用块**的干净正文。
/// 未知工具也会返回——`execute_tools` 会用白名单拦下并把可用工具列表回灌，
/// 让模型下一轮自我纠正，比静默丢弃更利于小模型收敛。
fn parse_builtin_tool_calls(text: &str) -> (Value, String) {
    let lower = text.to_ascii_lowercase();
    let close = BUILTIN_TOOL_CLOSE.to_ascii_lowercase();
    let mut calls = Vec::new();
    let mut cleaned = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find("tool_call") {
        let open_start = cursor + rel;
        // find 定位到的是 `tool_call` 本身，真实标签起点是前一个字符。
        // 必须是 `<tool_call...>`，避免正文里提到 tool_call 这个词就误触发。
        if open_start == 0 || text.as_bytes()[open_start - 1] != b'<' {
            cleaned.push_str(&text[cursor..open_start + "tool_call".len()]);
            cursor = open_start + "tool_call".len();
            continue;
        }
        let open_start = open_start - 1;
        let Some(gt_rel) = text[open_start..].find('>') else {
            break;
        };
        let tag_end = open_start + gt_rel + 1;
        let tag = &text[open_start..tag_end];
        if tag.to_ascii_lowercase().starts_with("</") {
            cleaned.push_str(&text[cursor..tag_end]);
            cursor = tag_end;
            continue;
        }
        // 小模型常常漏写闭合标签；把剩余正文当调用内容，靠 JSON 对象提取兜底。
        let (close_start, close_end) = match lower[tag_end..].find(&close) {
            Some(rel) => (tag_end + rel, tag_end + rel + close.len()),
            None => (text.len(), text.len()),
        };
        if let Some(call) = builtin_single_call(tag, &text[tag_end..close_start], calls.len()) {
            calls.push(call);
        }
        cleaned.push_str(&text[cursor..open_start]);
        cursor = close_end;
    }
    cleaned.push_str(&text[cursor..]);
    (Value::Array(calls), cleaned)
}

/// 把工具结果拼成无原生工具能力的模型也能读懂的用户消息。
fn builtin_results_payload(
    calls: &Value,
    results: &Value,
    extras: &[String],
    finish_hint: bool,
    compact: bool,
) -> String {
    let mut out = String::from("<tool_results>\n");
    if let (Some(call_list), Some(result_list)) = (calls.as_array(), results.as_array()) {
        for (index, (call, result)) in call_list.iter().zip(result_list.iter()).enumerate() {
            let name = call
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = call
                .pointer("/function/arguments")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "{}".to_string());
            let raw = result
                .get("context")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    result
                        .get("result")
                        .cloned()
                        .unwrap_or(Value::Null)
                        .to_string()
                });
            let value = if compact {
                compact_tool_result_for_history(result)
            } else {
                clip_str_chars(&raw, 12_000)
            };
            out.push_str(&format!(
                "{}. {name} {args} -> {value}\n",
                index + 1
            ));
        }
    }
    out.push_str("</tool_results>");
    for block in extras {
        if !block.trim().is_empty() {
            out.push_str("\n\n");
            out.push_str(block.trim());
        }
    }
    out.push_str("\n\n");
    out.push_str(if finish_hint {
        "工具结果已齐。不要再调用工具，直接基于结果给出最终回答。"
    } else {
        "继续下一步：还需要操作就输出 <tool_call> 块，任务完成就直接给出最终回答。\
         不要把工具 JSON 或结果原文复述给用户。"
    });
    out
}

/// 把参数修复提示挂到工具卡片（前端展示）与结果对象（回灌给模型）上。
fn attach_params_note(mut entry: Value, note: &Option<String>) -> Value {
    let Some(note) = note else {
        return entry;
    };
    if let Some(result) = entry.get_mut("result").and_then(|v| v.as_object_mut()) {
        result.insert("paramsNote".to_string(), json!(note));
    }
    if let Some(object) = entry.as_object_mut() {
        object.insert("note".to_string(), json!(note));
    }
    entry
}

/// 只读工具：不写盘、不需要审批，可以并发执行。
/// 内置工具的只读属性来自统一元数据；MCP 工具单独判定，未知工具一律视为可写。
fn is_read_only_tool(name: &str) -> bool {
    if name.starts_with("mcp__") {
        return crate::infra::mcp::is_read_only_tool(name);
    }
    crate::infra::tool_metadata::get(name)
        .is_some_and(|tool| !tool.mutates)
}

/// 组装一条工具结果卡片（UI 展示 + 落库结构共用）。
/// 本轮真正写成功的文件：只在写工具返回成功结果时计数，
/// 被拒绝（denied）或报错（error）的调用不算改动。
fn written_files(results: &Value) -> Vec<String> {
    let mut files = Vec::new();
    let Some(items) = results.as_array() else {
        return files;
    };
    for item in items {
        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let Some(result) = item.get("result") else {
            continue;
        };
        if result.get("error").is_some()
            || result.get("denied").and_then(|v| v.as_bool()) == Some(true)
        {
            continue;
        }
        match name {
            "write_file" | "edit_file" | "delete_file" => {
                if let Some(path) = result.get("path").and_then(|v| v.as_str()) {
                    if !path.is_empty() {
                        files.push(path.to_string());
                    }
                }
            }
            "move_file" | "copy_file" => {
                if let Some(path) = result.get("path").and_then(|v| v.as_str()) {
                    if !path.is_empty() {
                        files.push(path.to_string());
                    }
                }
            }
            "apply_patch" => {
                if let Some(list) = result.get("files").and_then(|v| v.as_array()) {
                    for file in list {
                        if let Some(path) = file.get("path").and_then(|v| v.as_str()) {
                            if !path.is_empty() {
                                files.push(path.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    files
}

/// 同一条诊断命令连续失败这么多次就停止自动复验：继续跑只会重复烧时间，
/// 交给模型在回答里说明剩余问题，由用户决定下一步。
const MAX_AUTO_DIAG_ATTEMPTS: u32 = 3;

/// 写操作后的自动诊断：跑一条项目检查命令，把新增/未修复的错误整理成注入块。
///
/// 复用「提交前检查」的 agent_checks 状态机（按会话 + 命令累计次数），
/// 因此自动复验和用户手动点的检查共享同一份「第几次」计数，不会各算各的。
async fn run_round_diagnostics(
    state: &AppState,
    ws: &Workspace,
    changed: &[String],
    session_id: &str,
    settings: &crate::types::AppSettings,
) -> AppResult<Option<(DiagnosticReport, String)>> {
    let configured = settings.agent_diagnose_command.trim().to_string();
    let detected = {
        let root = ws.root.clone();
        tokio::task::spawn_blocking(move || diagnostics::detect_command(&root))
            .await
            .ok()
            .flatten()
    };
    let Some(found) = (if configured.is_empty() {
        detected
    } else {
        Some(diagnostics::DiagnosticCommand {
            label: diagnostics::command_label(&configured),
            command: configured,
        })
    }) else {
        return Ok(None);
    };
    let (command, label) = (found.command, found.label);
    let db = state.db.clone();
    let sid = session_id.to_string();
    let cmd = command.clone();
    let previous_checks =
        db::call(&db, move |conn| store::list_agent_checks(conn, &sid)).await?;
    let attempts = previous_checks
        .iter()
        .find(|item| item.command == cmd)
        .filter(|item| item.status != "passed")
        .map(|item| item.attempts)
        .unwrap_or(0)
        + 1;
    if attempts > MAX_AUTO_DIAG_ATTEMPTS {
        let mut report = diagnostics::empty_report(&command, &label);
        report.parser = "exhausted".to_string();
        let block = format!(
            "## 自动诊断（{label}）\n已连续 {MAX_AUTO_DIAG_ATTEMPTS} 次检查未通过，自动复验已停止。请在回答里说明仍未解决的问题，并建议用户手动处理；不要继续尝试运行检查命令。"
        );
        return Ok(Some((report, block)));
    }
    let value =
        workspace::run_check(ws, &command, Some(settings.agent_shell_timeout_secs)).await?;
    let mut report = diagnostics::report_from_output(&ws.root, &command, &label, &value);
    let current = diagnostics::keys(&report.diagnostics);
    let previous = state
        .diagnostics
        .get(session_id)
        .filter(|snapshot| snapshot.command == command)
        .map(|snapshot| snapshot.keys)
        .unwrap_or_default();
    report.new_count = current.difference(&previous).count() as u32;
    report.fixed_count = previous.difference(&current).count() as u32;
    state
        .diagnostics
        .remember(session_id, &command, current);
    // 共用 agent_checks 状态机：跨轮、跨重启都能看到「这条命令试了几次」。
    let passed = report.ok && report.counts.error == 0;
    let status = if passed {
        "passed"
    } else if attempts >= MAX_AUTO_DIAG_ATTEMPTS {
        "exhausted"
    } else {
        "failed"
    };
    let kind = if passed {
        "unknown".to_string()
    } else {
        let messages = report
            .diagnostics
            .iter()
            .map(|item| item.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        workspace::classify_failure(&command, &format!("{}\n{messages}", report.raw_excerpt))
            .to_string()
    };
    let record = store::AgentCheckRecord {
        session_id: session_id.to_string(),
        command: command.clone(),
        kind,
        status: status.to_string(),
        attempts,
        exit_code: report.exit_code,
        failure_summary: diagnostics::summary_line(&report)
            .chars()
            .take(1000)
            .collect(),
        updated_at: crate::infra::fsutil::now_ms(),
    };
    let db = state.db.clone();
    db::call(&db, move |conn| store::upsert_agent_check(conn, &record)).await?;
    let mut block = String::new();
    if !changed.is_empty() {
        let shown: Vec<&str> = changed.iter().take(8).map(|item| item.as_str()).collect();
        block.push_str(&format!(
            "本轮修改：{}{}（第 {attempts} 次自动验证）\n",
            shown.join("、"),
            if changed.len() > shown.len() { " 等" } else { "" }
        ));
    }
    block.push_str(
        &diagnostics::diagnostics_block(&report, &previous)
            .unwrap_or_else(|| format!("## 自动诊断（{label}）\n未解析出结构化诊断条目。")),
    );
    Ok(Some((report, block)))
}

/// P3.2 B2：工具的展示名。内置工具用统一注册表的中文名，MCP/未知工具回退原始名。
fn tool_display_label(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return "未知工具".to_string();
    }
    crate::infra::tool_metadata::get(name)
        .map(|meta| meta.display_name.to_string())
        .unwrap_or_else(|| name.to_string())
}

/// P3.2 B2：记录一次工具调用开始。
///
/// 只记「工具名 + 目标 + 类别」，不记参数原文：参数可能包含凭据或大段内容。
async fn record_tool_started(
    activity: Option<&crate::infra::activity::ActivityRecorder>,
    name: &str,
    call_id: &str,
    args: &Value,
) {
    let Some(activity) = activity else { return };
    let target = tool_call_target(name, args);
    let title = if target.is_empty() {
        format!("调用工具：{}", tool_display_label(name))
    } else {
        format!("调用工具：{} {}", tool_display_label(name), target)
    };
    activity
        .record(
            crate::infra::activity::event_type::TOOL_STARTED,
            &title,
            "",
            crate::infra::activity::status::RUNNING,
            json!({
                "tool": name,
                "callId": call_id,
                "category": approval_category(name),
                "target": target,
            }),
        )
        .await;
}

/// P3.2 B2：记录一次工具调用的结束（成功 / 失败）。
///
/// 摘要取自真实执行结果，控制在几百字以内，不搬运完整输出。
async fn record_tool_finished(
    activity: Option<&crate::infra::activity::ActivityRecorder>,
    name: &str,
    call_id: &str,
    result: &Value,
    duration_ms: u64,
) {
    let Some(activity) = activity else { return };
    let failed = crate::infra::activity::tool_result_failed(result);
    let summary = crate::infra::activity::summarize_tool_result(result);
    let (event_type, status, title) = if failed {
        (
            crate::infra::activity::event_type::TOOL_FAILED,
            crate::infra::activity::status::ERROR,
            format!("工具失败：{}", tool_display_label(name)),
        )
    } else {
        (
            crate::infra::activity::event_type::TOOL_SUCCEEDED,
            crate::infra::activity::status::SUCCESS,
            format!("工具完成：{}", tool_display_label(name)),
        )
    };
    activity
        .record(
            event_type,
            &title,
            &summary,
            status,
            json!({
                "tool": name,
                "callId": call_id,
                "durationMs": duration_ms,
                "summary": summary,
                "failed": failed,
            }),
        )
        .await;
}

// ── P3.2 B4：文件变更采集 ──────────────────────────────────────────────
//
// 精确采集：文件工具执行前后对目标文件做内容 hash，生成 exact 记录；
// 推断采集：shell / MCP 工具执行前后对工作区文本文件做快照差异，生成 inferred 记录。
// 两类记录都只追加到 file_changes 表，Activity 只记时间线事件，职责分离。

use crate::infra::file_changes as fc;
use crate::infra::file_diff as fd;

/// 精确采集计划：一个写工具目标文件的前/后采样路径与操作类型。
#[derive(Debug, Clone)]
struct PreciseTarget {
    /// 变更后落库的文件路径（move/copy 用 to）。
    file_path: String,
    /// 源路径（move/copy 用 from）。
    old_path: Option<String>,
    /// 操作前采样路径（move 用 from，其余用目标）。
    before_path: String,
    /// 操作后采样路径（move/copy 用 to，其余用目标）。
    after_path: String,
    /// 固定操作类型；None 表示按「操作前是否存在」推断 created/modified。
    operation: Option<&'static str>,
}

fn single_path_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 从工具名与参数解析精确采集目标。仅文件写工具返回非空。
fn precise_targets(name: &str, args: &Value) -> Vec<PreciseTarget> {
    let path = |key| single_path_arg(args, key);
    match name {
        "write_file" | "edit_file" => path("path")
            .map(|p| PreciseTarget {
                file_path: p.clone(),
                old_path: None,
                before_path: p.clone(),
                after_path: p,
                operation: None, // 由操作前是否存在决定 created / modified
            })
            .into_iter()
            .collect(),
        "delete_file" => path("path")
            .map(|p| PreciseTarget {
                file_path: p.clone(),
                old_path: None,
                before_path: p.clone(),
                after_path: p,
                operation: Some(fc::operation::DELETED),
            })
            .into_iter()
            .collect(),
        "move_file" | "copy_file" => match (path("from"), path("to")) {
            (Some(from), Some(to)) => {
                let op = if name == "move_file" {
                    fc::operation::MOVED
                } else {
                    fc::operation::COPIED
                };
                vec![PreciseTarget {
                    file_path: to.clone(),
                    old_path: Some(from.clone()),
                    // 移动/复制的「操作前」看源文件内容；「操作后」看目标文件。
                    before_path: if name == "move_file" { from } else { to.clone() },
                    after_path: to,
                    operation: Some(op),
                }]
            }
            _ => Vec::new(),
        },
        "apply_patch" => args
            .get("patches")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let p = item
                            .get("path")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())?
                            .to_string();
                        Some(PreciseTarget {
                            file_path: p.clone(),
                            old_path: None,
                            before_path: p.clone(),
                            after_path: p,
                            operation: None,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// 是否需要 shell / MCP 工作区快照推断。
fn needs_inference(name: &str) -> bool {
    name == "run_command" || name.starts_with("mcp__")
}

/// 在操作前同步采集一组目标路径的内容状态。
/// 在阻塞线程池调用，避免 hash 阻塞 Tokio poll 线程。
fn capture_states_sync(workspace: Option<&Workspace>, paths: &[String]) -> Vec<fc::FileHashState> {
    paths
        .iter()
        .map(|rel| match workspace {
            None => fc::FileHashState::Missing,
            Some(ws) => match ws.resolve(rel) {
                Ok(abs) => fc::FileHashState::from_path(&abs),
                Err(error) => fc::FileHashState::ReadError(format!("路径解析失败: {}", error.message())),
            },
        })
        .collect()
}

/// P3.2 B5：从文件变更记录器取会话 id（差异落库与 file_changes 对齐）。
fn recorder_session(approval: Option<&ApprovalContext<'_>>) -> String {
    approval
        .and_then(|ctx| ctx.file_changes)
        .map(|rec| rec.session_id().to_string())
        .unwrap_or_default()
}

/// P3.2 B5：从文件变更记录器取 turn id。
fn recorder_turn(approval: Option<&ApprovalContext<'_>>) -> Option<String> {
    approval
        .and_then(|ctx| ctx.file_changes)
        .map(|rec| rec.turn_id().to_string())
}

/// P3.2 B5：在操作前同步采集一组目标路径的「受限文本」用于差异计算。
/// 与 hash 采集同一时刻、同一路径，保证 before/after 文本与 hash 一一对应。
/// 读取在阻塞线程池完成，且受体积/行数/二进制保护。
fn capture_texts_sync(workspace: Option<&Workspace>, paths: &[String]) -> Vec<fd::TextSnapshot> {
    use crate::infra::file_diff::TextSnapshot;
    paths
        .iter()
        .map(|rel| match workspace {
            None => TextSnapshot::ReadError("无工作区，无法读取文本".into()),
            Some(ws) => match ws.resolve(rel) {
                Ok(abs) => TextSnapshot::from_path(&abs),
                Err(error) => TextSnapshot::ReadError(format!("路径解析失败: {}", error.message())),
            },
        })
        .collect()
}

/// 把文件变更事实写入 file_changes 表，并在 Activity 时间线记一条对应事件。
/// 二者职责分离：表存完整 hash 事实，Activity 只做展示且不重复制造事件。
/// P3.2 B5：同时把对应的差异载荷写入 file_diffs（仅精确记录有真实内容）。
async fn commit_file_changes(
    approval: Option<&ApprovalContext<'_>>,
    records: Vec<fc::RecordInput>,
    diffs: Vec<fd::DiffInput>,
) {
    let Some(approval) = approval else { return };
    let Some(recorder) = approval.file_changes else { return };
    if records.is_empty() {
        return;
    }
    // 构造 Activity 事件所需的轻量信息（hash 视为元数据，不是文件内容）。
    let events: Vec<(&'static str, String, String, String)> = records
        .iter()
        .map(|r| {
            (
                file_activity_event(r.operation),
                r.file_path.clone(),
                r.source_name.clone(),
                r.confidence.to_string(),
            )
        })
        .collect();

    let written = recorder.commit(records).await;
    if written == 0 {
        return;
    }
    // B5：差异与 file_changes 同批次落库，失败只记日志，不影响主流程。
    recorder.commit_diffs(diffs).await;
    if let Some(activity) = approval.activity {
        for (event_type, path, source, confidence) in events {
            let op_label = match event_type {
                x if x == fc_activity::CREATED => "新建",
                x if x == fc_activity::MODIFIED => "修改",
                x if x == fc_activity::DELETED => "删除",
                x if x == fc_activity::MOVED => "移动",
                x if x == fc_activity::COPIED => "复制",
                _ => "变更",
            };
            activity
                .record(
                    event_type,
                    &format!("文件{op_label}：{path}"),
                    &format!("来源 {source} · {confidence}"),
                    crate::infra::activity::status::INFO,
                    json!({
                        "filePath": path,
                        "sourceName": source,
                        "confidence": confidence,
                    }),
                )
                .await;
        }
    }
}

/// file_activity_event 使用的事件字符串常量别名（与 activity::event_type 同源）。
mod fc_activity {
    pub const CREATED: &str = "file_created";
    pub const MODIFIED: &str = "file_modified";
    pub const DELETED: &str = "file_deleted";
    pub const MOVED: &str = "file_moved";
    pub const COPIED: &str = "file_copied";
}

fn file_activity_event(operation: &str) -> &'static str {
    match operation {
        fc::operation::CREATED => crate::infra::activity::event_type::FILE_CREATED,
        fc::operation::MODIFIED => crate::infra::activity::event_type::FILE_MODIFIED,
        fc::operation::DELETED => crate::infra::activity::event_type::FILE_DELETED,
        fc::operation::MOVED => crate::infra::activity::event_type::FILE_MOVED,
        fc::operation::COPIED => crate::infra::activity::event_type::FILE_COPIED,
        _ => crate::infra::activity::event_type::AGENT_PHASE,
    }
}

/// 由精确采集的前后状态构造一条 file_changes 记录输入。
/// before / after 的 hash_error 合并进 hash_error 字段，hash 取有值者。
fn build_precise_record(
    target: &PreciseTarget,
    before: fc::FileHashState,
    after: fc::FileHashState,
    tool: &str,
    now: i64,
) -> Option<fc::RecordInput> {
    let operation = match target.operation {
        Some(op) => op,
        None => {
            // 写文件：操作前不存在 → created，否则 modified。
            if before.is_present() {
                fc::operation::MODIFIED
            } else {
                fc::operation::CREATED
            }
        }
    };
    let (before_hash, before_error) = before.into_columns();
    let (after_hash, after_error) = after.into_columns();
    let hash_error = before_error.or(after_error);
    // 操作后文件必须存在（删除除外）：否则视为工具未真正产生变更，不伪造记录。
    if operation != fc::operation::DELETED && after_hash.is_none() && hash_error.is_none() {
        return None;
    }
    Some(fc::RecordInput {
        change_id: fc::new_change_id(),
        session_id: String::new(),
        turn_id: None,
        activity_id: None,
        file_path: target.file_path.clone(),
        old_path: target.old_path.clone(),
        operation,
        source_type: fc::source_type::TOOL,
        source_name: tool.to_string(),
        before_hash,
        after_hash,
        confidence: fc::confidence::EXACT,
        hash_error,
        created_at: now,
    })
}

/// 由工作区快照差异构造推断记录输入（shell / MCP）。
fn build_inferred_records(
    changes: Vec<fc::InferredChange>,
    tool: &str,
    now: i64,
) -> Vec<fc::RecordInput> {
    let source_type = fc::source_type_for_tool(tool);
    changes
        .into_iter()
        .map(|change| fc::RecordInput {
            change_id: fc::new_change_id(),
            session_id: String::new(),
            turn_id: None,
            activity_id: None,
            file_path: change.file_path,
            old_path: None,
            operation: change.operation,
            source_type,
            source_name: tool.to_string(),
            before_hash: change.before_hash,
            after_hash: change.after_hash,
            confidence: fc::confidence::INFERRED,
            hash_error: None,
            created_at: now,
        })
        .collect()
}

/// P3.2 B2：从工具参数里取出「这条记录最值得展示的目标」。
/// 只取路径/命令/查询等定位信息，不取全文内容；URL 去掉查询串（可能带令牌）。
fn tool_call_target(name: &str, args: &Value) -> String {
    let text = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string()
    };
    let raw = match name {
        "run_command" => text("command"),
        "web_fetch" | "web_search" => {
            let url = text("url");
            // 查询串可能带令牌，只保留 origin + path。
            url.split('?').next().unwrap_or("").to_string()
        }
        "read_many_files" => {
            let count = args.get("paths").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
            if count > 0 {
                format!("{count} 个文件")
            } else {
                String::new()
            }
        }
        "apply_patch" => {
            let count = args
                .get("patches")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if count > 0 {
                format!("{count} 个文件")
            } else {
                String::new()
            }
        }
        "move_file" | "copy_file" => {
            let from = text("from");
            let to = text("to");
            if from.is_empty() && to.is_empty() {
                String::new()
            } else {
                format!("{from} → {to}")
            }
        }
        _ => {
            let path = text("path");
            if !path.is_empty() {
                path
            } else {
                let query = text("query");
                if !query.is_empty() {
                    query.chars().take(60).collect()
                } else {
                    String::new()
                }
            }
        }
    };
    // 目标同样要脱敏：命令尾巴里可能带 KEY=value 形式的凭据。
    crate::infra::activity::scrub(&raw, 160)
}

/// 组装一条工具结果卡片（UI 展示 + 落库结构共用）。
fn tool_entry(
    call: &(String, String, Value),
    result: Value,
    context: Option<String>,
    duration_ms: u64,
) -> Value {    let (id, name, args) = call;
    let mut entry = json!({
        "id": id,
        "name": name,
        "arguments": args,
        "result": result,
        "durationMs": duration_ms,
        // 现有事件链路/toolCallsJson 直接携带展示元数据：前端无需独立维护工具名清单。
        // MCP 等动态工具不在注册表内，返回 null，前端按 mcp__ 前缀单独处理。
        "meta": crate::infra::tool_metadata::tool_metadata_json(name),
    });
    if let Some(context) = context {
        entry["context"] = json!(context);
    }
    entry
}

/// 执行模型请求的工具。联网搜索需要网络 IO，因此是异步的。
/// 返回的数组同时用于 UI 工具卡片展示（result）与回灌模型的上下文（context）。
///
/// 分两阶段：只读工具（读文件 / 搜索 / 联网）先并发跑完，写文件与执行命令
/// 再串行逐次审批。编码任务常在一轮里同时读多个文件，串行同步读盘会把
/// 耗时叠加成 N 倍。
#[cfg(test)]
async fn execute_tools(
    calls: &Value,
    http: &reqwest::Client,
    settings: &crate::types::AppSettings,
    allowed: &HashSet<String>,
    workspace: Option<&Workspace>,
    cancel: &CancelToken,
    approval: Option<&ApprovalContext<'_>>,
) -> AppResult<Value> {
    execute_tools_with_context(
        calls,
        http,
        settings,
        allowed,
        workspace,
        cancel,
        approval,
        None,
        None,
    )
    .await
}

/// 与 execute_tools 相同，但额外携带 AppState / session_id，
/// 供 worktree 工具读写会话配置。测试走上面的薄包装，不必构造完整 AppState。
async fn execute_tools_with_context(
    calls: &Value,
    http: &reqwest::Client,
    settings: &crate::types::AppSettings,
    allowed: &HashSet<String>,
    workspace: Option<&Workspace>,
    cancel: &CancelToken,
    approval: Option<&ApprovalContext<'_>>,
    state: Option<&AppState>,
    session_id: Option<&str>,
) -> AppResult<Value> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    let Some(array) = calls.as_array() else {
        return Ok(json!([]));
    };
    // arguments 有两形态：OpenAI 兼容后端给转义 JSON 字符串，Ollama 原生给
    // JSON 对象。只按字符串解析会让 Ollama 的所有带参工具拿到 {}。
    let mut parsed: Vec<(String, String, Value)> = Vec::with_capacity(array.len());
    // 预检未通过的调用（工具名未知、参数解析失败、必填参数缺失）直接产出错误
    // 卡片：错误文本回灌给模型，让它下一轮自己改对，而不是静默按空参数执行。
    let mut blocked: Vec<Option<Value>> = Vec::with_capacity(array.len());
    let mut notes: Vec<Option<String>> = Vec::with_capacity(array.len());
    for call in array {
        let raw_name = call
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let id = call
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = normalize_tool_name(raw_name);
        let (args, note, reason) = match parse_tool_arguments(
            call.pointer("/function/arguments"),
        ) {
            Ok((args, mut note)) => {
                // 名称被纠正时也记一笔：用户与模型都该知道实际执行的是哪个工具。
                if !raw_name.trim().is_empty()
                    && !name.is_empty()
                    && !name.eq_ignore_ascii_case(raw_name.trim())
                {
                    let extra = format!(
                        "工具名「{}」已纠正为「{name}」",
                        raw_name.trim()
                    );
                    note = Some(match note {
                        Some(existing) => format!("{existing}；{extra}"),
                        None => extra,
                    });
                }
                (args, note, None)
            }
            Err(reason) => (json!({}), None, Some(reason)),
        };
        let denial = if name.is_empty() {
            Some("模型没有给出工具名，已忽略该调用".to_string())
        } else if !allowed.contains(&name) {
            let mut available: Vec<&str> = allowed.iter().map(|s| s.as_str()).collect();
            available.sort_unstable();
            Some(format!(
                "本轮没有向模型提供工具「{name}」，已忽略。可用工具：{}",
                available.join("、")
            ))
        } else if let Some(reason) = reason {
            Some(format!(
                "「{name}」参数无法使用：{reason}。请重新调用并把参数写成合法的 JSON 对象。"
            ))
        } else {
            validate_tool_args(&name, &args).map(|missing| format!("{missing}"))
        };
        // P3.2 B2：预检未通过的调用（工具名未知 / 参数非法）从未真正执行，
        // 只记一条失败，不伪造「工具开始」。
        if let Some(message) = denial.as_ref() {
            record_tool_finished(
                approval.and_then(|ctx| ctx.activity),
                &name,
                &id,
                &json!({ "error": message }),
                0,
            )
            .await;
        }
        let blocked_entry = denial.map(|message| {
            tool_entry(
                &(id.clone(), name.clone(), args.clone()),
                json!({ "error": message }),
                None,
                0,
            )
        });
        blocked.push(blocked_entry);
        notes.push(note);
        parsed.push((id, name, args));
    }
    let mut results: Vec<Option<Value>> = vec![None; parsed.len()];
    for (index, entry) in blocked.into_iter().enumerate() {
        if entry.is_some() {
            results[index] = entry;
        }
    }

    // 第一阶段：只读工具并发。保持原始顺序回填，前端卡片顺序与模型请求一致。
    // 文件类工具是同步 IO，必须丢进阻塞线程池才是真并行（join_all 只能交错等待，
    // 同步读盘依旧会一个接一个跑完）；联网搜索本身是异步的，直接 join_all。
    let mut fs_handles = Vec::new();
    let mut parallel = Vec::new();
    for (index, (_, name, args)) in parsed.iter().enumerate() {
        // 预检阶段已经产出错误卡片（名称未知 / 参数非法）的调用不再执行。
        if results[index].is_some() {
            continue;
        }
        if !is_read_only_tool(name) {
            continue;
        }
        // 文件类只读工具：交给阻塞线程池，多个 read_file/search_files 才是真并发。
        if is_fs_tool(name) {
            if let Some(ws) = workspace.cloned() {
                let name = name.clone();
                let args = args.clone();
                let started = Instant::now();
                // P3.2 B2：记录工具开始（真实派发时刻，不是模型声称的时刻）。
                record_tool_started(
                    approval.and_then(|ctx| ctx.activity),
                    &name,
                    &parsed[index].0,
                    &args,
                )
                .await;
                fs_handles.push((
                    index,
                    tokio::task::spawn_blocking(move || {
                        // 瞬时故障（IO 抖动/超时）重试一次；参数类错误不重试。
                        let first = exec_fs_tool(&name, &args, &ws);
                        if is_transient_tool_error(&first.0) {
                            std::thread::sleep(Duration::from_millis(120));
                            return exec_fs_tool(&name, &args, &ws);
                        }
                        first
                    }),
                    started,
                ));
                continue;
            }
        }
        let name = name.clone();
        let args = args.clone();
        let call_id = parsed[index].0.clone();
        let ws = workspace.cloned();
        parallel.push(async move {
            let started = Instant::now();
            // P3.2 B2：记录工具开始。
            record_tool_started(approval.and_then(|ctx| ctx.activity), &name, &call_id, &args).await;
            let (mut result, mut context) =
                exec_tool(
                    &name,
                    &args,
                    ws.as_ref(),
                    http,
                    settings,
                    cancel,
                    None,
                    None,
                    state,
                    session_id,
                )
                .await;
            if is_transient_tool_error(&result) {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let (retry_result, retry_context) =
                    exec_tool(
                    &name,
                    &args,
                    ws.as_ref(),
                    http,
                    settings,
                    cancel,
                    None,
                    None,
                    state,
                    session_id,
                )
                .await;
                if !is_transient_tool_error(&retry_result) {
                    result = retry_result;
                    context = retry_context;
                }
            }
            (index, result, context, started.elapsed().as_millis() as u64)
        });
    }
    // 先 await 异步工具（联网搜索）：阻塞线程池里的文件读取从 spawn 起就在并行跑，
    // 因此两组任务的实际执行是重叠的，不存在「先读完文件再联网」。
    for (index, result, context, duration_ms) in futures_util::future::join_all(parallel).await {
        // P3.2 B2：记录工具结束（成功 / 失败）。
        record_tool_finished(
            approval.and_then(|ctx| ctx.activity),
            &parsed[index].1,
            &parsed[index].0,
            &result,
            duration_ms,
        )
        .await;
        let entry = tool_entry(&parsed[index], result, context, duration_ms);
        results[index] = Some(attach_params_note(entry, &notes[index]));
    }
    for (index, handle, started) in fs_handles {
        let (result, context) = match handle.await {
            Ok(pair) => pair,
            Err(error) => (
                json!({ "error": format!("读取文件失败：{error}") }),
                None,
            ),
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        // P3.2 B2：记录工具结束（成功 / 失败）。
        record_tool_finished(
            approval.and_then(|ctx| ctx.activity),
            &parsed[index].1,
            &parsed[index].0,
            &result,
            duration_ms,
        )
        .await;
        let entry = tool_entry(&parsed[index], result, context, duration_ms);
        results[index] = Some(attach_params_note(entry, &notes[index]));
    }
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    // 第二阶段之前：同一轮里派出的多个子智能体调查彼此独立，先并发跑掉。
    // 上限 SUBAGENT_PARALLEL_LIMIT：本地推理的对话槽位有限，再多只会互相排队。
    let delegate_indexes: Vec<usize> = parsed
        .iter()
        .enumerate()
        .filter(|(index, (_, name, _))| results[*index].is_none() && name == "delegate_task")
        .map(|(index, _)| index)
        .collect();
    for chunk in delegate_indexes.chunks(SUBAGENT_PARALLEL_LIMIT) {
        let tasks = chunk.iter().map(|index| {
            // 先在同步闭包里借出这一条调用，async 块只持有引用，
            // 否则 async move 会把整个 parsed 移进第一个 future。
            let call = &parsed[*index];
            async move {
                let (call_id, name, args) = call;
                let started = Instant::now();
                // P3.2 B2：记录工具开始。
                record_tool_started(approval.and_then(|ctx| ctx.activity), name, call_id, args).await;
                // 子智能体优先用独立配置的模型，未配置时跟主对话共用引擎。
                let engine = approval.and_then(|ctx| ctx.subagent_engine.or(ctx.engine));
                let progress =
                    approval.map(|ctx| ToolProgressSink::new(ctx.channel, ctx.meta, call_id));
                let (result, context) = exec_tool(
                    name,
                    args,
                    workspace,
                    http,
                    settings,
                    cancel,
                    engine,
                    progress.as_ref(),
                    state,
                    session_id,
                )
                .await;
                (*index, result, context, started.elapsed().as_millis() as u64)
            }
        });
        for (index, result, context, duration_ms) in futures_util::future::join_all(tasks).await {
            // P3.2 B2：记录工具结束（成功 / 失败）。
            record_tool_finished(
                approval.and_then(|ctx| ctx.activity),
                &parsed[index].1,
                &parsed[index].0,
                &result,
                duration_ms,
            )
            .await;
            results[index] = Some(attach_params_note(
                tool_entry(&parsed[index], result, context, duration_ms),
                &notes[index],
            ));
        }
    }

    // 第二阶段：写文件/执行命令串行，每次都要先征得用户同意。
    // 没有工作区时不弹审批（工具本身会返回「未设置工作区」的错误）。
    for (index, (_, name, args)) in parsed.iter().enumerate() {
        if results[index].is_some() {
            continue;
        }
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let tool_started = Instant::now();
        // 外部编辑保护先于审批：目标文件若在该 Agent 上次读取之后被外部改动，
        // 直接拒绝，不弹一个注定不会执行的确认框。提示里包含「重新读取」，
        // 模型下一轮就能基于最新版本继续，不会丢用户改动。
        let mut guard_denial: Option<String> = None;
        if matches!(approval_category(name), Some("write")) {
            if let Some(ws) = workspace {
                for rel in write_targets(name, args) {
                    if let Ok(abs) = ws.resolve(&rel) {
                        if let Err(message) = crate::infra::file_guard::check(&abs) {
                            guard_denial = Some(message);
                            break;
                        }
                    }
                }
            }
        }
        let denial = if guard_denial.is_some() {
            guard_denial
        } else {
            match (approval, approval_category(name)) {
                (Some(ctx), Some(category))
                    if workspace.is_some()
                        && !ctx.auto_approve
                        && !ctx.approvals.take_allowed(ctx.session_id, category) =>
                {
                    await_approval(ctx, name, args, cancel).await?
                }
                _ => None,
            }
        };
        let executed = denial.is_none();
        let (result, context) = match denial {
            Some(reason) => (
                json!({ "error": reason, "denied": true }),
                None,
            ),
            None => {
                // P3.2 B2：审批通过后才记录工具开始——真实执行时刻，不含等待审批的时间。
                record_tool_started(
                    approval.and_then(|ctx| ctx.activity),
                    name,
                    &parsed[index].0,
                    args,
                )
                .await;

                // P3.2 B4：执行前采集。精确文件工具记录目标文件前置状态；
                // shell / MCP 记录工作区前置快照（受文件数/大小上限与排除规则约束）。
                let capture_enabled = approval
                    .and_then(|ctx| ctx.file_changes)
                    .map(|rec| rec.enabled())
                    .unwrap_or(false);
                let targets = if capture_enabled { precise_targets(name, args) } else { Vec::new() };
                let want_inference = capture_enabled && needs_inference(name);
                let before_paths: Vec<String> =
                    targets.iter().map(|t| t.before_path.clone()).collect();
                let before_len = before_paths.len();
                let ws_before = workspace.cloned();
                let before_text_paths = before_paths.clone();
                let (before_states, before_texts, snapshot_before) =
                    tokio::task::spawn_blocking(move || {
                        let states = capture_states_sync(ws_before.as_ref(), &before_paths);
                        // P3.2 B5：精确文件工具同时采集受限文本，供差异计算。
                        let texts = if want_inference {
                            Vec::new()
                        } else {
                            capture_texts_sync(ws_before.as_ref(), &before_text_paths)
                        };
                        let snapshot = if want_inference {
                            ws_before.as_ref().map(|ws| fc::snapshot_workspace(&ws.root, &ws.extra_excludes).0)
                        } else {
                            None
                        };
                        (states, texts, snapshot)
                    })
                    .await
                    .unwrap_or_else(|_| {
                        (
                            vec![fc::FileHashState::ReadError("采集任务失败".into()); before_len],
                            vec![fd::TextSnapshot::ReadError("采集任务失败".into()); before_len],
                            None,
                        )
                    });

                // 子智能体优先用独立配置的模型，未配置时跟主对话共用引擎。
                let engine = approval.and_then(|ctx| ctx.subagent_engine.or(ctx.engine));
                let progress = approval.map(|ctx| {
                    ToolProgressSink::new(ctx.channel, ctx.meta, &parsed[index].0)
                });
                let exec_result = exec_tool(
                    name,
                    args,
                    workspace,
                    http,
                    settings,
                    cancel,
                    engine,
                    progress.as_ref(),
                    state,
                    session_id,
                )
                .await;

                // P3.2 B4：执行后采集 + 落库。
                // - 精确工具：仅工具成功（无 error）才落事实，失败不伪造记录。
                // - shell / MCP：即使命令失败也做最终差异采集（安全边界内）。
                if capture_enabled {
                    let succeeded = exec_result.0.get("error").is_none();
                    let after_paths: Vec<String> =
                        targets.iter().map(|t| t.after_path.clone()).collect();
                    let after_len = after_paths.len();
                    let ws_after = workspace.cloned();
                    let after_text_paths = after_paths.clone();
                    let (after_states, after_texts, snapshot_after) =
                        tokio::task::spawn_blocking(move || {
                            let states = capture_states_sync(ws_after.as_ref(), &after_paths);
                            let texts = if want_inference {
                                Vec::new()
                            } else {
                                capture_texts_sync(ws_after.as_ref(), &after_text_paths)
                            };
                            let snapshot = if want_inference {
                                ws_after.as_ref().map(|ws| fc::snapshot_workspace(&ws.root, &ws.extra_excludes).0)
                            } else {
                                None
                            };
                            (states, texts, snapshot)
                        })
                        .await
                        .unwrap_or_else(|_| {
                            (
                                vec![fc::FileHashState::ReadError("采集任务失败".into()); after_len],
                                vec![fd::TextSnapshot::ReadError("采集任务失败".into()); after_len],
                                None,
                            )
                        });

                    let now = crate::infra::fsutil::now_ms();
                    let mut records: Vec<fc::RecordInput> = Vec::new();
                    let mut diffs: Vec<fd::DiffInput> = Vec::new();
                    if succeeded {
                        for (index, target) in targets.iter().enumerate() {
                            let before = before_states.get(index).cloned().unwrap_or_else(|| {
                                fc::FileHashState::ReadError("采集缺失".into())
                            });
                            let after = after_states.get(index).cloned().unwrap_or_else(|| {
                                fc::FileHashState::ReadError("采集缺失".into())
                            });
                            if let Some(record) =
                                build_precise_record(target, before, after, name, now)
                            {
                                // P3.2 B5：精确记录携带真实前后文本 → 计算并校验差异。
                                let before_text = before_texts.get(index).cloned();
                                let after_text = after_texts.get(index).cloned();
                                let session = recorder_session(approval);
                                let turn = recorder_turn(approval);
                                let diff = match (before_text, after_text) {
                                    (Some(bt), Some(at)) => fd::precise_input(
                                        record.change_id.clone(),
                                        session,
                                        turn,
                                        &record,
                                        &bt,
                                        &at,
                                    ),
                                    _ => fd::no_snapshot_input(
                                        record.change_id.clone(),
                                        session,
                                        turn,
                                        &record,
                                    ),
                                };
                                diffs.push(diff);
                                records.push(record);
                            }
                        }
                    }
                    if let (Some(before_snap), Some(after_snap)) =
                        (snapshot_before, snapshot_after)
                    {
                        let changes = fc::diff_snapshots(&before_snap, &after_snap);
                        let session = recorder_session(approval);
                        let turn = recorder_turn(approval);
                        // 推断记录没有历史文本，逐条标记 no_snapshot 以与精确记录区分。
                        for record in build_inferred_records(changes, name, now) {
                            diffs.push(fd::no_snapshot_input(
                                record.change_id.clone(),
                                session.clone(),
                                turn.clone(),
                                &record,
                            ));
                            records.push(record);
                        }
                    }
                    commit_file_changes(approval, records, diffs).await;
                }

                exec_result
            }
        };
        let tool_duration_ms = tool_started.elapsed().as_millis() as u64;
        // P3.2 B2：记录工具结束（成功 / 失败；被拒绝也算失败并带上原因）。
        record_tool_finished(
            approval.and_then(|ctx| ctx.activity),
            name,
            &parsed[index].0,
            &result,
            tool_duration_ms,
        )
        .await;
        // 写入成功后重新记指纹：同轮后续补丁与下一轮写入都可正常继续。
        if executed && result.get("error").is_none() {
            if let Some(ws) = workspace {
                for rel in write_targets(name, args) {
                    if let Ok(abs) = ws.resolve(&rel) {
                        crate::infra::file_guard::observe(&abs);
                    }
                }
            }
        }
        results[index] = Some(attach_params_note(
            tool_entry(
                &parsed[index],
                result,
                context,
                tool_duration_ms,
            ),
            &notes[index],
        ));
    }
    // 写工具改过文件后让 LSP 下次用磁盘全文重新同步，避免它继续按旧快照回答。
    if let Some(ws) = workspace {
        let flattened: Vec<Value> = results.iter().flatten().cloned().collect();
        let changed = written_files(&Value::Array(flattened));
        if !changed.is_empty() {
            crate::infra::lsp::invalidate_workspace(&ws.root);
        }
    }
    Ok(Value::Array(results.into_iter().flatten().collect()))
}

/// 文件类只读工具：走同步文件 IO，单独抽出来以便放进阻塞线程池并发执行。
fn is_fs_tool(name: &str) -> bool {
    matches!(
        name,
        "list_files"
            | "read_file"
            | "read_many_files"
            | "search_files"
            | "code_index"
            | "find_references"
            | "memory_read"
            | "git_status"
            | "git_diff"
            | "git_log"
    )
}

/// 执行 list_files / read_file / search_files。返回（UI 结果卡片, 回灌上下文）。
fn exec_fs_tool(name: &str, args: &Value, ws: &Workspace) -> (Value, Option<String>) {
    match name {
        "memory_read" => {
            let content = crate::infra::project_memory::read(ws);
            let items = crate::infra::project_memory::entries(&content);
            let context = if items.is_empty() {
                "项目记忆为空：没有跨会话沉淀的约定或决策。".to_string()
            } else {
                format!(
                    "项目记忆（共 {} 条）：\n{}",
                    items.len(),
                    items.iter().map(|item| format!("- {item}")).collect::<Vec<_>>().join("\n")
                )
            };
            (
                json!({
                    "path": crate::infra::project_memory::MEMORY_REL,
                    "count": items.len(),
                    "entries": items,
                }),
                Some(context),
            )
        }
        "read_many_files" => {
            let paths: Vec<String> = args
                .get("paths")
                .and_then(|value| value.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            match workspace::read_many_files(ws, &paths) {
                Ok(mut value) => {
                    for rel in &paths {
                        if let Ok(abs) = ws.resolve(rel) {
                            crate::infra::file_guard::observe(&abs);
                        }
                    }
                    let context = value
                        .get("context")
                        .and_then(|item| item.as_str())
                        .unwrap_or("")
                        .to_string();
                    // context 只回灌给模型，不塞进 UI 卡片/落库结果，避免重复占空间。
                    if let Some(object) = value.as_object_mut() {
                        object.remove("context");
                    }
                    let failed = value["errors"].as_array().map(Vec::len).unwrap_or(0);
                    let count = value["count"].as_u64().unwrap_or(0);
                    let note = if failed > 0 {
                        format!("，{failed} 个读取失败")
                    } else {
                        String::new()
                    };
                    (
                        value,
                        Some(format!("已读取 {count} 个文件{note}：\n{context}")),
                    )
                }
                Err(error) => (json!({ "error": error.message() }), None),
            }
        }
        "git_log" => {
            let path = args
                .get("path")
                .and_then(|value| value.as_str())
                .filter(|item| !item.trim().is_empty());
            let limit = args
                .get("limit")
                .and_then(|value| value.as_u64())
                .unwrap_or(12) as usize;
            match workspace::git_log(ws, path, limit) {
                Ok(value) => {
                    let commits = value["commits"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.as_str())
                                .map(|line| format!("- {line}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    (
                        value,
                        Some(format!(
                            "最近的 Git 提交（{}）：\n{}",
                            path.unwrap_or("全仓库"),
                            commits
                        )),
                    )
                }
                Err(error) => (json!({ "error": error.message() }), None),
            }
        }
        "list_files" => {
            let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let depth = args.get("depth").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
            match workspace::list_dir(ws, rel, depth) {
                Ok(value) => {
                    let mut lines = vec![format!(
                        "目录 {}（{} 项{}）：",
                        if rel.trim().is_empty() { "." } else { rel },
                        value["count"].as_u64().unwrap_or(0),
                        if value["truncated"].as_bool().unwrap_or(false) { "，已截断" } else { "" }
                    )];
                    if let Some(items) = value["entries"].as_array() {
                        for item in items {
                            let path = item["path"].as_str().unwrap_or("");
                            let kind = item["type"].as_str().unwrap_or("file");
                            if kind == "dir" {
                                lines.push(format!("- {path}/"));
                            } else {
                                lines.push(format!(
                                    "- {path} · {}",
                                    crate::infra::workspace::human_size_bytes(
                                        item["sizeBytes"].as_u64().unwrap_or(0)
                                    )
                                ));
                            }
                        }
                    }
                    (value, Some(lines.join("\n")))
                }
                Err(error) => (json!({ "path": rel, "error": error.message() }), None),
            }
        }
        "read_file" => {
            let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let offset = args.get("offset").and_then(|v| v.as_u64()).map(|v| v as u32);
            let limit = args.get("limit").and_then(|v| v.as_u64()).map(|v| v as u32);
            match workspace::read_file(ws, rel, offset, limit) {
                Ok(value) => {
                    // 记录读取时的指纹：写入前若发现文件被外部改动，就拒绝覆盖。
                    if let Ok(abs) = ws.resolve(rel) {
                        crate::infra::file_guard::observe(&abs);
                    }
                    let content = value["content"].as_str().unwrap_or("");
                    let context = format!(
                        "# {rel}（第 {}-{} 行 / 共 {} 行）\n{}",
                        value["startLine"].as_u64().unwrap_or(1),
                        value["endLine"].as_u64().unwrap_or(1),
                        value["totalLines"].as_u64().unwrap_or(0),
                        content
                    );
                    let preview: String = content.chars().take(4000).collect();
                    (
                        json!({
                            "path": rel,
                            "startLine": value["startLine"],
                            "endLine": value["endLine"],
                            "totalLines": value["totalLines"],
                            "sizeBytes": value["sizeBytes"],
                            "truncated": value["truncated"],
                            "preview": preview,
                        }),
                        Some(context),
                    )
                }
                Err(error) => (json!({ "path": rel, "error": error.message() }), None),
            }
        }
        "search_files" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let glob = args.get("glob").and_then(|v| v.as_str());
            let case_sensitive = args
                .get("case_sensitive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let context_lines = args
                .get("context")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32);
            match workspace::search_files(ws, query, glob, case_sensitive, None, context_lines) {
                Ok(value) => {
                    let mut lines = vec![format!(
                        "搜索「{query}」命中 {} 处（扫描 {} 个文件）：",
                        value["count"].as_u64().unwrap_or(0),
                        value["scannedFiles"].as_u64().unwrap_or(0)
                    )];
                    if let Some(items) = value["matches"].as_array() {
                        for item in items {
                            // 带上下文时直接给「行号 | 代码」片段，模型无需再读整文件。
                            match item["snippet"].as_str() {
                                Some(snippet) if !snippet.trim().is_empty() => {
                                    lines.push(format!(
                                        "{}:{}\n{}",
                                        item["path"].as_str().unwrap_or(""),
                                        item["line"].as_u64().unwrap_or(0),
                                        snippet
                                    ));
                                }
                                _ => lines.push(format!(
                                    "{}:{}: {}",
                                    item["path"].as_str().unwrap_or(""),
                                    item["line"].as_u64().unwrap_or(0),
                                    item["text"].as_str().unwrap_or("")
                                )),
                            }
                        }
                    }
                    (value, Some(lines.join("\n")))
                }
                Err(error) => (json!({ "query": query, "error": error.message() }), None),
            }
        }
        "code_index" => {
            let path = args.get("path").and_then(|v| v.as_str());
            let query = args.get("query").and_then(|v| v.as_str());
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(80) as usize;
            match workspace::code_index(ws, path, query, limit) {
                Ok(value) => {
                    let mut lines = vec![format!(
                        "符号索引（{}，命中 {} 个 / 扫描 {} 个文件{}）：",
                        match value["mode"].as_str() {
                            Some("outline") => "文件大纲",
                            _ => "符号检索",
                        },
                        value["count"].as_u64().unwrap_or(0),
                        value["scannedFiles"].as_u64().unwrap_or(0),
                        if value["truncated"].as_bool().unwrap_or(false) {
                            "，已截断"
                        } else {
                            ""
                        }
                    )];
                    if let Some(items) = value["symbols"].as_array() {
                        for item in items {
                            lines.push(format!(
                                "- {}:{}  {} {}",
                                item["path"].as_str().unwrap_or(""),
                                item["line"].as_u64().unwrap_or(0),
                                item["kind"].as_str().unwrap_or(""),
                                item["name"].as_str().unwrap_or("")
                            ));
                        }
                    }
                    if value["count"].as_u64().unwrap_or(0) == 0 {
                        lines.push(
                            "没有匹配的符号。可以换个关键词，或改用 search_files 搜索文本（如调用点、字符串）。"
                                .into(),
                        );
                    }
                    (value, Some(lines.join("\n")))
                }
                Err(error) => (json!({ "error": error.message() }), None),
            }
        }
        "find_references" => {
            let symbol = args.get("symbol").and_then(|v| v.as_str()).unwrap_or("");
            let path = args.get("path").and_then(|v| v.as_str());
            let glob = args.get("glob").and_then(|v| v.as_str());
            let include_definitions = args
                .get("include_definitions")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let context = args
                .get("context")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32);
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(80) as usize;
            match workspace::find_references(
                ws,
                symbol,
                path,
                glob,
                include_definitions,
                context,
                limit,
            ) {
                Ok(value) => {
                    let mut lines = vec![format!(
                        "符号「{symbol}」引用 {} 处（定义 {} / 调用 {}，扫描 {} 个文件{}）：",
                        value["count"].as_u64().unwrap_or(0),
                        value["definitions"].as_u64().unwrap_or(0),
                        value["references"].as_u64().unwrap_or(0),
                        value["scannedFiles"].as_u64().unwrap_or(0),
                        if value["truncated"].as_bool().unwrap_or(false) {
                            "，已截断"
                        } else {
                            ""
                        }
                    )];
                    if let Some(items) = value["matches"].as_array() {
                        for item in items {
                            let kind = match item["kind"].as_str() {
                                Some("definition") => "定义",
                                _ => "引用",
                            };
                            lines.push(format!(
                                "[{kind}] {}:{}:{}  {}",
                                item["path"].as_str().unwrap_or(""),
                                item["line"].as_u64().unwrap_or(0),
                                item["column"].as_u64().unwrap_or(0),
                                item["text"].as_str().unwrap_or("").trim()
                            ));
                        }
                    }
                    if value["count"].as_u64().unwrap_or(0) == 0 {
                        lines.push(
                            "没有找到该符号的引用。确认符号名拼写（只写标识符本身），或改用 search_files 搜索文本。".into(),
                        );
                    }
                    (value, Some(lines.join("\n")))
                }
                Err(error) => (json!({ "symbol": symbol, "error": error.message() }), None),
            }
        }
        "git_status" => {
            let overview = workspace::git_overview(&ws.root);
            let mut lines = vec![format!(
                "Git 分支：{}（{}，{} 个改动，+{} -{}）",
                if overview.branch.is_empty() { "未知" } else { &overview.branch },
                if overview.is_repo { "Git 仓库" } else { &overview.message },
                overview.changes.len(),
                overview.added,
                overview.removed,
            )];
            for change in overview.changes.iter().take(60) {
                lines.push(format!(
                    "- [{}] {}{} (+{} -{})",
                    change.code,
                    change.path,
                    if change.staged { " [staged]" } else { "" },
                    change.added,
                    change.removed,
                ));
            }
            let value = json!({
                "isRepo": overview.is_repo,
                "branch": overview.branch,
                "count": overview.changes.len(),
                "added": overview.added,
                "removed": overview.removed,
                "changes": overview.changes,
                "message": overview.message,
                "truncated": overview.truncated,
            });
            (value, Some(lines.join("\n")))
        }
        "git_diff" => {
            let path = args.get("path").and_then(|v| v.as_str());
            let staged = args.get("staged").and_then(|v| v.as_bool()).unwrap_or(false);
            match workspace::git_diff_text(&ws.root, path, staged) {
                Ok(diff) => {
                    let truncated = diff.chars().count() > 24_000;
                    let clipped: String = diff.chars().take(24_000).collect();
                    let preview: String = diff.chars().take(4_000).collect();
                    (
                        json!({
                            "path": path.unwrap_or(""),
                            "staged": staged,
                            "truncated": truncated,
                            "diff": preview,
                        }),
                        Some(format!(
                            "Git Diff（{}）：\n```diff\n{clipped}\n```",
                            path.unwrap_or(if staged { "已暂存区" } else { "工作区" })
                        )),
                    )
                }
                Err(error) => (json!({ "path": path, "error": error.message() }), None),
            }
        }
        other => (json!({ "error": format!("未知文件工具: {other}") }), None),
    }
}

// ---------------------------------------------------------------------------
// 子智能体：主智能体把一项只读调查整体委派出去，只把结论带回来
// ---------------------------------------------------------------------------

/// 子智能体自己最多能调几轮工具（再多的循环没有信息增益）。
const SUBAGENT_MAX_ROUNDS: u32 = 12;
/// 子智能体整体硬超时：一个任务挂住时不能拖死整轮对话。
const SUBAGENT_TIMEOUT_SECS: u64 = 120;
/// 回灌主模型的结论长度上限（字符）。
const SUBAGENT_SUMMARY_LIMIT: usize = 6000;
/// 同一轮里最多同时跑几个子智能体。
const SUBAGENT_PARALLEL_LIMIT: usize = 2;

/// 子智能体的运行结果。
struct SubAgentOutcome {
    summary: String,
    rounds: u32,
    files: Vec<String>,
    truncated: bool,
}

/// 子智能体可用的工具定义：只保留只读调查类，写文件/执行命令一律不给。
fn subagent_tool_defs() -> Value {
    let allowed = [
        "list_files",
        "read_file",
        "read_many_files",
        "search_files",
        "code_index",
        "find_references",
        "git_status",
        "git_diff",
        "git_log",
    ];
    let kept: Vec<Value> = agent_tool_defs(AgentPermission::Read)
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.pointer("/function/name")
                        .and_then(|value| value.as_str())
                        .map(|name| allowed.contains(&name))
                        .unwrap_or(false)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    // 子智能体的执行分派只支持 is_fs_tool 文件类工具，LSP 工具无法真实执行；
    // 暴露必然失败的工具会浪费本地模型预算并误导用户，本阶段不扩展子 Agent 执行引擎。
    // 主 Agent 的 LSP 能力不受影响（见 append_integration_tool_defs / exec_tool）。
    Value::Array(kept)
}

fn subagent_system_prompt(ws: &Workspace) -> String {
    format!(
        "你是主智能体派出的调查子智能体，上下文与主对话隔离，只负责完成被指派的只读调查。\n\
         规则：\n\
         - 只能用 list_files / read_file / search_files / code_index / find_references 查看工作区，不能写文件、不能执行命令。\n\
         - 工作区根目录：{}\n\
         - 先定位再精读：用 code_index 找定义、find_references 找调用点、search_files 找文本，再 read_file 看实现，不要盲目遍历目录。\n\
         - 结论必须来自你实际读到的内容，不要臆测文件里有什么。\n\
         - 完成后直接给出结论（中文、结构化、带文件路径与行号），不要复述任务、不要客套。",
        ws.root.to_string_lossy()
    )
}

/// 跑一个子智能体：独立上下文 + 只读工具 + 轮次上限，返回结论文本。
async fn run_subagent(
    task: &str,
    max_rounds: u32,
    ws: &Workspace,
    adapter: &Arc<dyn EngineAdapter>,
    settings: &crate::types::AppSettings,
    cancel: &CancelToken,
    progress: Option<&ToolProgressSink>,
) -> AppResult<SubAgentOutcome> {
    let tools = subagent_tool_defs();
    let mut messages = vec![
        ChatMessage::text("system", subagent_system_prompt(ws)),
        ChatMessage::text("user", task),
    ];
    let mut files: Vec<String> = Vec::new();
    let mut rounds = 0u32;
    let mut summary = String::new();
    let limit = max_rounds.clamp(1, SUBAGENT_MAX_ROUNDS);

    for round in 0..=limit {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        rounds = round;
        // 子智能体跑得久，把进度同步到卡片上，避免用户以为卡死。
        if let Some(sink) = progress {
            sink.send(
                "stdout",
                &format!("第 {} 轮调查 · 已查阅 {} 个文件\n", round + 1, files.len()),
            );
        }
        // 最后一轮收回工具，逼它用已有结果给结论，避免无限查下去。
        let last = round >= limit;
        let request = ChatReq {
            model: String::new(),
            messages: &messages,
            tools: if last { None } else { Some(&tools) },
            max_tokens: (settings.max_tokens > 0).then_some(settings.max_tokens),
            temperature: Some(settings.temperature),
            top_p: Some(settings.top_p),
            ..Default::default()
        };
        // 子智能体与主对话共用全局推理槽位：本地引擎一次只能服务一个请求。
        // 只在真正推理的瞬间占槽，工具执行期间释放。
        let done = {
            let _infer_guard = crate::engine::adapter::acquire_inference_slot().await;
            adapter.chat_once(&request, cancel).await?
        };
        let calls: Vec<Value> = done
            .tool_calls
            .as_ref()
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        if calls.is_empty() {
            summary = done.content.trim().to_string();
            break;
        }
        messages.push(ChatMessage {
            role: "assistant".into(),
            content: done.content.clone(),
            images: None,
            tool_calls: done.tool_calls.clone(),
            tool_call_id: None,
        });
        for (index, call) in calls.iter().enumerate() {
            let name = normalize_tool_name(
                call.pointer("/function/name")
                    .and_then(|value| value.as_str())
                    .unwrap_or(""),
            );
            // 严格后端要求 tool 消息的 id 与 assistant 侧一致；模型没给就补一个。
            let call_id = call
                .get("id")
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("sub_call_{round}_{index}"));
            let (payload, context) =
                match parse_tool_arguments(call.pointer("/function/arguments")) {
                    Ok((args, _note)) => {
                        if is_fs_tool(&name) {
                            if name == "read_file" {
                                if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                                    let path = path.trim();
                                    if !path.is_empty() && !files.iter().any(|item| item == path) {
                                        files.push(path.to_string());
                                    }
                                }
                            }
                            exec_fs_tool(&name, &args, ws)
                        } else {
                            (
                                json!({ "error": format!("子智能体只能使用只读工具，{name} 不可用") }),
                                None,
                            )
                        }
                    }
                    Err(reason) => (
                        json!({ "error": format!("参数无法解析：{reason}") }),
                        None,
                    ),
                };
            messages.push(ChatMessage {
                role: "tool".into(),
                // context 更适合模型阅读；没有 context 时退回结构化结果。
                content: context.unwrap_or_else(|| payload.to_string()),
                images: None,
                tool_calls: None,
                tool_call_id: Some(call_id),
            });
        }
    }

    if summary.is_empty() {
        // 轮次用尽仍未给结论：退回最后一条正文，别让主模型收到空结果。
        summary = messages
            .iter()
            .rev()
            .find(|message| message.role == "assistant" && !message.content.trim().is_empty())
            .map(|message| message.content.trim().to_string())
            .unwrap_or_else(|| "子智能体没有给出结论（可能一直在调工具或提前结束）。".to_string());
    }
    let truncated = summary.chars().count() > SUBAGENT_SUMMARY_LIMIT;
    if truncated {
        summary = summary.chars().take(SUBAGENT_SUMMARY_LIMIT).collect::<String>();
        summary.push_str("\n…（结论过长，已截断）");
    }
    Ok(SubAgentOutcome {
        summary,
        rounds,
        files,
        truncated,
    })
}

/// 单个工具的实际执行：返回（UI 结果卡片, 回灌模型的上下文文本）。
/// progress：执行期实时输出通道，None 表示不推送（测试/后台调用）。
/// engine：子智能体复用本轮引擎跑自己的循环，None 时 delegate_task 不可用。
async fn exec_tool(
    name: &str,
    args: &Value,
    workspace: Option<&Workspace>,
    http: &reqwest::Client,
    settings: &crate::types::AppSettings,
    cancel: &CancelToken,
    engine: Option<&Arc<dyn EngineAdapter>>,
    progress: Option<&ToolProgressSink>,
    state: Option<&AppState>,
    session_id: Option<&str>,
) -> (Value, Option<String>) {
    // 第三方 MCP 工具：走独立 stdio 客户端，结果正文同时回灌给模型与前端卡片。
    if name.starts_with("mcp__") {
        return match crate::infra::mcp::call_tool(name, args).await {
            Ok((text, is_error)) => {
                let value = json!({
                    "server": name.split("__").nth(1).unwrap_or(""),
                    "tool": name.split("__").nth(2).unwrap_or(""),
                    "content": text,
                    "isError": is_error,
                });
                let context = if is_error {
                    format!("MCP 工具 {name} 报告失败：{text}")
                } else {
                    format!("MCP 工具 {name} 返回：{text}")
                };
                (value, Some(context))
            }
            Err(error) => {
                let message = error.message();
                (
                    json!({ "tool": name, "error": message }),
                    Some(format!("MCP 工具 {name} 调用失败：{message}")),
                )
            }
        };
    }
    // 文件类工具在这里直接返回，匹配分支里不再重复实现。
    if is_fs_tool(name) {
        return match workspace {
            Some(ws) => exec_fs_tool(name, args, ws),
            None => (
                json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" }),
                None,
            ),
        };
    }
    // 后端权限是最终防线：即使调用方传入了被污染的白名单、或用户点了「自动批准」，
    // 只读/规划权限也绝不允许任何项目记忆写入。这里不依赖审批弹窗。
    if name == "memory_write"
        && workspace
            .is_some_and(|ws| !ws.permission.can_write())
    {
        return (
            json!({
                "error": "当前工作区为只读/规划权限，不能写入项目记忆；请切换到「可改写文件」或「可执行」权限后再试",
                "denied": true,
            }),
            None,
        );
    }
            let mut context: Option<String> = None;
            let result = match name {
                "memory_write" => {
                    let category = args
                        .get("category")
                        .and_then(|value| value.as_str())
                        .unwrap_or("context");
                    let content = args
                        .get("content")
                        .and_then(|value| value.as_str())
                        .unwrap_or("");
                    match workspace {
                        Some(ws) => {
                            match crate::infra::project_memory::append(ws, category, content) {
                                Ok(value) => {
                                    let skipped = value["skipped"].as_bool().unwrap_or(false);
                                    context = Some(if skipped {
                                        "项目记忆里已有相同内容，未重复写入。".to_string()
                                    } else {
                                        format!(
                                            "已写入项目记忆 .foru/MEMORY.md（{}）。此文件会在后续会话自动注入，用户可以随时查看和修改。",
                                            category
                                        )
                                    });
                                    value
                                }
                                Err(error) => json!({ "error": error.message() }),
                            }
                        }
                        None => json!({ "error": "当前会话没有设置工作区，无法写入项目记忆" }),
                    }
                }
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
                            // 扁平化两层 Result：cancellable 包了一层，搜索本身还是一层。
                            // 取消由上层的 cancel 检查统一上抛，这里只把失败转成错误卡片。
                            Ok(result) => result.and_then(|items| items),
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
                "web_fetch" => {
                    let url = args
                        .get("url")
                        .and_then(|value| value.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let max_chars = args
                        .get("max_chars")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(12_000) as usize;
                    let timeout_secs = TOOL_TIMEOUT_SECS + 5;
                    let fetched = match tokio::time::timeout(
                        Duration::from_secs(timeout_secs),
                        cancellable(
                            cancel,
                            crate::infra::web_search::fetch_page(&url, max_chars),
                        ),
                    )
                    .await
                    {
                        Ok(result) => result.and_then(|pair| pair),
                        Err(_) => Err(AppError::Engine(format!(
                            "抓取页面超过 {timeout_secs} 秒，已跳过"
                        ))),
                    };
                    match fetched {
                        Ok((final_url, text)) => {
                            let chars = text.chars().count();
                            context = Some(format!(
                                "网页正文（{final_url}）：\n{text}\n\n阅读完成后直接回答，不要重复抓取同一页面。"
                            ));
                            json!({
                                "url": url,
                                "finalUrl": final_url,
                                "chars": chars,
                                "preview": text.chars().take(2000).collect::<String>(),
                            })
                        }
                        Err(error) => json!({ "url": url, "error": error.message() }),
                    }
                }
                "update_plan" => {
                    let raw_steps = args
                        .get("steps")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut steps = Vec::new();
                    for item in raw_steps.iter().take(20) {
                        let title = item
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim();
                        if title.is_empty() {
                            continue;
                        }
                        let status = match item.get("status").and_then(|v| v.as_str()) {
                            Some("completed") => "completed",
                            Some("in_progress") => "in_progress",
                            _ => "pending",
                        };
                        steps.push(json!({ "title": title, "status": status }));
                    }
                    let completed = steps
                        .iter()
                        .filter(|s| s["status"].as_str() == Some("completed"))
                        .count();
                    let total = steps.len();
                    let mut lines = vec![format!("当前计划（{completed}/{total} 已完成）：")];
                    for (index, step) in steps.iter().enumerate() {
                        let mark = match step["status"].as_str() {
                            Some("completed") => "✓",
                            Some("in_progress") => "▶",
                            _ => "○",
                        };
                        lines.push(format!(
                            "{mark} {}. {}",
                            index + 1,
                            step["title"].as_str().unwrap_or("")
                        ));
                    }
                    context = Some(lines.join("\n"));
                    json!({ "steps": steps, "total": total, "completed": completed })
                }
                "write_file" => {
                    let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                    match workspace {
                        Some(ws) => match workspace::write_file(ws, rel, content) {
                            Ok(value) => {
                                context = Some(format!(
                                    "已{}文件 {rel}（{} 字节）{}",
                                    if value["action"].as_str() == Some("created") { "创建" } else { "覆盖" },
                                    value["bytes"].as_u64().unwrap_or(0),
                                    value["backup"]
                                        .as_str()
                                        .map(|p| format!("；原文件备份：{p}"))
                                        .unwrap_or_default()
                                ));
                                value
                            }
                            Err(error) => json!({ "path": rel, "error": error.message() }),
                        },
                        None => json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" }),
                    }
                }
                "edit_file" => {
                    let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    // 优先使用 edits 批量编辑；老式单处参数保持兼容。
                    let ops: Vec<workspace::EditOp> = match args
                        .get("edits")
                        .and_then(|v| v.as_array())
                        .filter(|items| !items.is_empty())
                    {
                        Some(items) => items
                            .iter()
                            .filter_map(|item| {
                                let old = item.get("old_string").and_then(|v| v.as_str())?;
                                if old.is_empty() {
                                    return None;
                                }
                                Some(workspace::EditOp {
                                    old: old.to_string(),
                                    new: item
                                        .get("new_string")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    replace_all: item
                                        .get("replace_all")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false),
                                })
                            })
                            .collect(),
                        None => vec![workspace::EditOp {
                            old: args
                                .get("old_string")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            new: args
                                .get("new_string")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            replace_all: args
                                .get("replace_all")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                        }],
                    };
                    match workspace {
                        Some(ws) => match workspace::edit_file_ops(ws, rel, &ops) {
                            Ok(value) => {
                                let note = value["fallback"]
                                    .as_str()
                                    .map(|reason| format!("；{reason}"))
                                    .unwrap_or_default();
                                context = Some(format!(
                                    "已修改 {rel}（{} 处替换，{} 组编辑）{note}\n{}",
                                    value["replacements"].as_u64().unwrap_or(1),
                                    ops.len(),
                                    value["diff"].as_str().unwrap_or("")
                                ));
                                value
                            }
                            Err(error) => json!({ "path": rel, "error": error.message() }),
                        },
                        None => json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" }),
                    }
                }
                "apply_patch" => {
                    let patches: Vec<workspace::PatchOp> = args
                        .get("patches")
                        .and_then(|v| v.as_array())
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| {
                                    let path = item
                                        .get("path")
                                        .and_then(|v| v.as_str())
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())?
                                        .to_string();
                                    let edits: Vec<workspace::EditOp> = item
                                        .get("edits")
                                        .and_then(|v| v.as_array())
                                        .map(|ops| {
                                            ops.iter()
                                                .filter_map(|op| {
                                                    let old = op
                                                        .get("old_string")
                                                        .and_then(|v| v.as_str())?;
                                                    if old.is_empty() {
                                                        return None;
                                                    }
                                                    Some(workspace::EditOp {
                                                        old: old.to_string(),
                                                        new: op
                                                            .get("new_string")
                                                            .and_then(|v| v.as_str())
                                                            .unwrap_or("")
                                                            .to_string(),
                                                        replace_all: op
                                                            .get("replace_all")
                                                            .and_then(|v| v.as_bool())
                                                            .unwrap_or(false),
                                                    })
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    if !edits.is_empty() {
                                        return Some(workspace::PatchOp::Edits { path, edits });
                                    }
                                    item.get("content")
                                        .and_then(|v| v.as_str())
                                        .map(|content| workspace::PatchOp::Write {
                                            path,
                                            content: content.to_string(),
                                        })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if patches.is_empty() {
                        json!({ "error": "patches 为空或格式不对：每项需要 path，并给出 edits 或 content" })
                    } else {
                        match workspace {
                            Some(ws) => match workspace::apply_patch(ws, &patches) {
                                Ok(value) => {
                                    let mut lines = vec![format!(
                                        "已应用 {} 个文件的补丁（+{} -{}）：",
                                        value["total"].as_u64().unwrap_or(0),
                                        value["added"].as_u64().unwrap_or(0),
                                        value["removed"].as_u64().unwrap_or(0)
                                    )];
                                    if let Some(files) = value["files"].as_array() {
                                        for file in files {
                                            lines.push(format!(
                                                "- {}（{}，+{} -{}）",
                                                file["path"].as_str().unwrap_or(""),
                                                match file["action"].as_str() {
                                                    Some("created") => "新建",
                                                    Some("overwritten") => "覆盖",
                                                    _ => "修改",
                                                },
                                                file["added"].as_u64().unwrap_or(0),
                                                file["removed"].as_u64().unwrap_or(0)
                                            ));
                                        }
                                    }
                                    let diff = value["diff"].as_str().unwrap_or("");
                                    if !diff.trim().is_empty() {
                                        lines.push(diff.to_string());
                                    }
                                    context = Some(lines.join("\n"));
                                    value
                                }
                                Err(error) => json!({ "error": error.message() }),
                            },
                            None => json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" }),
                        }
                    }
                }
                "delete_file" => {
                    let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    match workspace {
                        Some(ws) => match workspace::delete_file(ws, rel) {
                            Ok(value) => {
                                context = Some(format!(
                                    "已删除文件 {rel}（原文件已备份：{}）",
                                    value["backup"].as_str().unwrap_or("无")
                                ));
                                value
                            }
                            Err(error) => json!({ "path": rel, "error": error.message() }),
                        },
                        None => json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" }),
                    }
                }
                "move_file" | "copy_file" => {
                    let from = args
                        .get("from")
                        .and_then(|value| value.as_str())
                        .unwrap_or("")
                        .trim();
                    let to = args
                        .get("to")
                        .and_then(|value| value.as_str())
                        .unwrap_or("")
                        .trim();
                    match workspace {
                        Some(ws) => {
                            let outcome = if name == "move_file" {
                                workspace::move_file(ws, from, to)
                            } else {
                                workspace::copy_file(ws, from, to)
                            };
                            match outcome {
                                Ok(value) => {
                                    let note = value["backup"]
                                        .as_str()
                                        .map(|path| format!("；目标原内容已备份：{path}"))
                                        .unwrap_or_default();
                                    context = Some(format!(
                                        "已{} {from} → {to}{note}",
                                        if name == "move_file" { "移动" } else { "复制" }
                                    ));
                                    value
                                }
                                Err(error) => {
                                    json!({ "from": from, "path": to, "error": error.message() })
                                }
                            }
                        }
                        None => json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" }),
                    }
                }
                "make_dir" => {
                    let rel = args.get("path").and_then(|v| v.as_str()).unwrap_or("").trim();
                    match workspace {
                        Some(ws) => match workspace::make_dir(ws, rel) {
                            Ok(value) => {
                                context = Some(format!(
                                    "{}目录 {rel}",
                                    if value["action"].as_str() == Some("created") {
                                        "已创建"
                                    } else {
                                        "目录已存在："
                                    }
                                ));
                                value
                            }
                            Err(error) => json!({ "path": rel, "error": error.message() }),
                        },
                        None => json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" }),
                    }
                }
                "delegate_task" => {
                    let task = args
                        .get("task")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let max_rounds = args
                        .get("max_rounds")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(6)
                        .min(SUBAGENT_MAX_ROUNDS as u64) as u32;
                    if task.is_empty() {
                        json!({ "error": "任务描述为空，请写清要调查什么" })
                    } else {
                        match (workspace, engine) {
                            (None, _) => {
                                json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" })
                            }
                            (_, None) => json!({ "error": "当前引擎未就绪，无法委派子智能体" }),
                            (Some(ws), Some(engine)) => {
                                let started = Instant::now();
                                // 外层硬超时：子智能体内部的循环再多，也不能卡死整轮对话。
                                let outcome = tokio::time::timeout(
                                    Duration::from_secs(SUBAGENT_TIMEOUT_SECS),
                                    run_subagent(
                                        &task,
                                        max_rounds,
                                        ws,
                                        engine,
                                        settings,
                                        cancel,
                                        progress,
                                    ),
                                )
                                .await;
                                match outcome {
                                    Ok(Ok(done)) => {
                                        let mut text = format!(
                                            "# 子智能体结论（任务：{task}）\n轮次：{} · 查阅文件：{} 个",
                                            done.rounds,
                                            done.files.len()
                                        );
                                        if !done.files.is_empty() {
                                            text.push_str(&format!("（{}）", done.files.join("、")));
                                        }
                                        text.push('\n');
                                        text.push_str(&done.summary);
                                        context = Some(text);
                                        json!({
                                            "task": task,
                                            "rounds": done.rounds,
                                            // 与 apply_patch 的 files（对象数组）区分开，这里是读过路径的字符串数组。
                                            "filesRead": done.files,
                                            "summary": done.summary,
                                            "truncated": done.truncated,
                                            "durationMs": started.elapsed().as_millis() as u64,
                                        })
                                    }
                                    Ok(Err(error)) => {
                                        json!({ "task": task, "error": error.message() })
                                    }
                                    Err(_) => json!({
                                        "task": task,
                                        "error": format!(
                                            "子智能体超时（{SUBAGENT_TIMEOUT_SECS} 秒）已终止；可缩小任务范围后重试"
                                        ),
                                    }),
                                }
                            }
                        }
                    }
                }
                "run_command" => {
                    let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                    let timeout = args
                        .get("timeout_secs")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as u32);
                    match workspace {
                        Some(ws) => {
                            // 取消时立即丢下 run_command future；子进程设置了
                            // kill_on_drop，Stop 能真正杀掉正在跑的命令。
                            // 有进度通道时边走边推 stdout/stderr，卡片实时滚动。
                            let sink = progress.cloned();
                            let outcome = crate::engine::adapter::cancellable(cancel, async {
                                match sink.as_ref() {
                                    Some(sink) => {
                                        workspace::run_command_stream(
                                            ws,
                                            command,
                                            timeout,
                                            |stream, chunk| sink.send(stream, chunk),
                                        )
                                        .await
                                    }
                                    None => workspace::run_command(ws, command, timeout).await,
                                }
                            })
                            .await;
                            match outcome {
                                Ok(Ok(value)) => {
                                    let mut text = format!(
                                        "$ {command}\n退出码：{}  用时：{} ms{}\n",
                                        value["exitCode"].as_i64().map(|v| v.to_string()).unwrap_or_else(|| "无".into()),
                                        value["durationMs"].as_u64().unwrap_or(0),
                                        if value["timedOut"].as_bool().unwrap_or(false) { "（已超时终止）" } else { "" }
                                    );
                                    if let Some(stdout) = value["stdout"].as_str() {
                                        if !stdout.trim().is_empty() {
                                            text.push_str("\n[stdout]\n");
                                            text.push_str(stdout);
                                        }
                                    }
                                    if let Some(stderr) = value["stderr"].as_str() {
                                        if !stderr.trim().is_empty() {
                                            text.push_str("\n[stderr]\n");
                                            text.push_str(stderr);
                                        }
                                    }
                                    context = Some(text);
                                    value
                                }
                                Ok(Err(error)) => {
                                    json!({ "command": command, "error": error.message() })
                                }
                                Err(error) => {
                                    json!({ "command": command, "error": error.message() })
                                }
                            }
                        }
                        None => json!({ "error": "当前会话没有设置工作区，请先在右栏选择文件夹" }),
                    }
                }
                "lsp_definition" | "lsp_references" | "lsp_hover" | "lsp_document_symbols"
                | "lsp_workspace_symbols" | "lsp_diagnostics" => {
                    match workspace {
                        Some(ws) => {
                            match crate::infra::lsp::call_tool(name, args, ws).await {
                                Ok((value, text)) => {
                                    context = Some(text);
                                    value
                                }
                                Err(error) => json!({ "tool": name, "error": error.message() }),
                            }
                        }
                        None => json!({ "error": "当前会话没有设置工作区，LSP 无法定位文件" }),
                    }
                }
                "worktree_list" | "worktree_status" | "worktree_diff" | "worktree_create"
                | "worktree_switch" | "worktree_merge" | "worktree_remove" => {
                    match (state, session_id) {
                        (Some(state), Some(session_id)) => {
                            match crate::commands::worktree::agent_call(state, session_id, name, args).await {
                                Ok((value, text)) => {
                                    context = Some(text);
                                    value
                                }
                                Err(error) => json!({ "tool": name, "error": error.message() }),
                            }
                        }
                        _ => json!({ "error": "当前上下文没有会话信息，无法操作 git worktree" }),
                    }
                }
                other => json!({ "error": format!("本地未实现工具: {other}") }),
            };
    (result, context)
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

/// 计划持久化键前缀：每个会话一份，重启后模型仍知道走到哪一步。
const PLAN_KEY_PREFIX: &str = "agent_plan:";

fn plan_key(session_id: &str) -> String {
    format!("{PLAN_KEY_PREFIX}{session_id}")
}

/// 把本轮 update_plan 的结果写入 kv。
/// 同一轮可能多次更新计划，取最后一次；写入失败不影响对话，只丢一份进度。
async fn persist_plan(state: &AppState, session_id: &str, results: &Value) -> AppResult<()> {
    let Some(items) = results.as_array() else {
        return Ok(());
    };
    let mut steps: Option<Value> = None;
    for item in items {
        if item.get("name").and_then(|v| v.as_str()) != Some("update_plan") {
            continue;
        }
        if let Some(value) = item.pointer("/result/steps") {
            if value.as_array().map(|list| !list.is_empty()).unwrap_or(false) {
                steps = Some(value.clone());
            }
        }
    }
    let Some(steps) = steps else {
        return Ok(());
    };
    let payload = json!({
        "steps": steps,
        "updatedAt": crate::infra::fsutil::now_ms(),
    })
    .to_string();
    let key = plan_key(session_id);
    let db = state.db.clone();
    db::call(&db, move |conn| db::kv_set(conn, &key, &payload)).await
}

/// 读取上次保存的计划步骤。
async fn load_plan(state: &AppState, session_id: &str) -> Option<Vec<Value>> {
    let key = plan_key(session_id);
    let db = state.db.clone();
    let raw = db::call(&db, move |conn| db::kv_get(conn, &key))
        .await
        .ok()??;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let steps = value.get("steps")?.as_array()?.clone();
    if steps.is_empty() {
        None
    } else {
        Some(steps)
    }
}

/// 计划段落：告诉模型上次的进度，避免每轮重建计划或重做已完成步骤。
fn plan_block(steps: &[Value]) -> Option<String> {
    if steps.is_empty() {
        return None;
    }
    let mut lines = vec![String::from(
        "## 当前任务计划（上次保存的进度；已完成的不重做，未完成的继续推进，状态变化后调用 update_plan 更新）",
    )];
    for (index, step) in steps.iter().take(20).enumerate() {
        let title = step.get("title").and_then(|v| v.as_str()).unwrap_or("");
        if title.is_empty() {
            continue;
        }
        let mark = match step.get("status").and_then(|v| v.as_str()) {
            Some("completed") => "[x]",
            Some("in_progress") => "[>]",
            _ => "[ ]",
        };
        lines.push(format!("{mark} {}. {title}", index + 1));
    }
    if lines.len() == 1 {
        return None;
    }
    Some(lines.join("\n"))
}

#[tauri::command]
pub async fn chat_send(
    app: AppHandle,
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
    // 用户用 @ 显式点名的文件（工作区相对路径）：内容随本轮请求一起注入。
    workspace_refs: Option<Vec<String>>,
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
    let turn_started = Instant::now();

    let content = content.trim().to_string();
    // 「继续执行」续跑标记：前端续跑按钮发送这个前缀，后端据此注入明确的
    // 续跑指令，让模型从已有工具结果继续，而不是把上一段工作重做一遍。
    // 用不可见前缀而非纯文本匹配，避免用户正常说「继续执行」被误判。
    let is_resume = content.starts_with(CONTINUE_MARKER);
    let content = if is_resume {
        content[CONTINUE_MARKER.len()..].trim().to_string()
    } else {
        content
    };
    // 允许「只有图片、没有文字」的消息（视觉提问）与纯续跑（无文字但有历史轨迹）；
    // 但两者不能同时为空。
    let images = images.unwrap_or_default();
    if content.is_empty() && images.is_empty() && !is_resume {
        return Err(AppError::Config("请输入消息或添加图片".into()));
    }
    // 纯续跑没有可见正文，落库时用占位文案，保证消息 bubble 有内容。
    let stored_content = if content.is_empty() {
        "继续执行未完成的任务".to_string()
    } else {
        content.clone()
    };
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

    // ---- P3.2 B1：Agent Task 生命周期接入（会话即任务）----
    // 1. 判定本会话是否为 Agent Task（轻量同步读，仅一条索引查询）。
    let is_task = {
        let conn = state.db.lock().map_err(|_| AppError::Db("数据库锁异常".into()))?;
        crate::infra::task::task_state(&conn, &session_id)?
            .map(|s| s.is_task)
            .unwrap_or(false)
    };
    // 2. per-session 执行门闩：同一任务最多一个活动 turn，覆盖整个 turn 生命周期。
    //    门闩是 Option<TaskPermit>，其 Drop 在 normal/cancel/error/早退时统一释放。
    //    注意声明顺序：permit 在 guard 之前声明 → 函数结束时 guard 先 Drop（先写兜底
    //    状态），permit 后 Drop（再释放门闩），避免"门闩已放但状态仍 running"的窗口。
    let _task_permit: Option<crate::infra::task::TaskPermit<'_>> = if is_task {
        match state.task_latches.try_acquire(&session_id, &turn_id) {
            Ok(permit) => Some(permit),
            Err(busy) => {
                return Err(AppError::TaskBusy { turn_id: busy.active_turn_id });
            }
        }
    } else {
        None
    };
    // 3. 生命周期守卫：覆盖整个 turn；任何早退由 Drop 兜底写 failed。
    let task_terminal = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _task_guard = TaskTurnGuard {
        db: state.db.clone(),
        session_id: session_id.clone(),
        turn_id: turn_id.clone(),
        is_task,
        terminal: task_terminal.clone(),
    };
    // 4. 状态 → running：入口校验成功、获得门闩后写入（BeginTurn 同时绑定 turn_id）。
    //    DB 写入失败不假装成功：直接返回，守卫 Drop 会尝试兜底（此时仍未 BeginTurn，
    //    Fail 转换因非 running 被合法拒绝，状态保持 pending，不会被误标）。
    if is_task {
        let db = state.db.clone();
        let sid = session_id.clone();
        let tid = turn_id.clone();
        crate::infra::db::call(&db, move |conn| {
            crate::infra::task::transition(
                conn,
                &sid,
                &crate::infra::task::Transition::BeginTurn { turn_id: tid },
            )
            .map(|_| ())
        })
        .await?;
    }
    // P3.2 B2：活动记录器。只有 Agent Task 会产生活动；普通会话全程空操作，
    // 因此普通会话与任务的数据天然隔离。
    let activity = crate::infra::activity::ActivityRecorder::new(
        if is_task { Some(state.db.clone()) } else { None },
        session_id.clone(),
        turn_id.clone(),
        Some(app.clone()),
    );
    // P3.2 B4：文件变更记录器。与 Activity 同款语义：仅任务落库，普通会话空操作。
    let file_changes_recorder = crate::infra::file_changes::FileChangeRecorder::new(
        if is_task { Some(state.db.clone()) } else { None },
        session_id.clone(),
        turn_id.clone(),
        Some(app.clone()),
    );
    // P3.2 B2：任务开始。记录在 BeginTurn 成功之后——状态没进 running 就不算开始。
    if is_task {
        let goal_line = content.lines().find(|line| !line.trim().is_empty()).unwrap_or("");
        activity
            .record(
                crate::infra::activity::event_type::TASK_STARTED,
                "任务开始执行",
                goal_line,
                crate::infra::activity::status::RUNNING,
                json!({ "turnId": turn_id }),
            )
            .await;
    }

    // 发送前的引擎门禁：只有「用户已主动加载、当前确实就绪」才放行。
    // P5.2 补充修复：旧实现在 idle/stopped 且无 adapter 时会调用 ensure_ready()，
    // 后者读取持久化的 active_target 并 switch()——于是「重启后界面显示未加载，
    // 发一条消息却自动把上次的模型拉起来」，属于把「上次选择」误当成「已加载」。
    // 现在严格区分：
    // - ready + adapter：用户已加载，直接发；
    // - loading：用户正在主动加载（加载中发消息应排队等待，保留早到取消）；
    // - error：加载失败，报真实原因；
    // - idle/stopped（含刚启动、空闲卸载、用户卸载）：无模型，明确要求先加载，
    //   绝不隐式启动/恢复上一次的模型。
    // 事件元信息与诊断记录共用同一个 requestId，便于把 UI 现象和后端 trace 对齐。
    // 必须在加载等待之前构造：等待窗口也要推 Waiting 事件，否则「加载 → 首字」
    // 之间界面上没有任何反馈，用户只看到一个无解释的计时。
    let event_meta = ChatEventMeta {
        request_id: uuid::Uuid::new_v4().to_string(),
        session_id: session_id.clone(),
        turn_id: turn_id.clone(),
    };
    const LOAD_WAIT: Duration = Duration::from_secs(180);
    let load_deadline = Instant::now() + LOAD_WAIT;
    // 绝对上限：引擎真的卡死时的最后一道保险。冷加载（下载权重 + 装 runtime）
    // 合法地可以超过 180s，所以这里给得宽裕得多。
    const LOAD_HARD_WAIT: Duration = Duration::from_secs(600);
    let load_hard_deadline = Instant::now() + LOAD_HARD_WAIT;
    let mut waiting_marker = String::new();
    // 订阅引擎状态变化：加载中时状态一变就立刻复查，不必固定轮询空等。
    let mut engine_state_rx = state.engine.state_watch();
    loop {
        let status = state.engine.status();
        let adapter_present = state.engine.adapter().await.is_some();
        match chat_load_gate(&status.state, adapter_present) {
            ChatLoadGate::Ready => break,
            ChatLoadGate::Failed => {
                return Err(AppError::Engine(
                    status
                        .message
                        .unwrap_or_else(|| "模型加载失败，请重新选择模型".into()),
                ));
            }
            ChatLoadGate::NeedManualLoad => {
                // 绝不隐式加载：持久化选择不是运行状态，必须用户主动点加载。
                return Err(AppError::Engine(NO_MODEL_LOADED_HINT.into()));
            }
            // loading：用户正在主动加载，落到下方等待/取消/超时逻辑。
            ChatLoadGate::WaitUserLoading => {}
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
            // P3.2 B1：加载窗口的早到取消是用户主动取消，应落 cancelled 而非
            // 由守卫兜底成 failed；显式写状态并置位 terminal。
            let _ = write_task_terminal(
                is_task,
                &state.db,
                &session_id,
                &turn_id,
                crate::infra::task::Transition::Cancel {
                    turn_id: turn_id.clone(),
                    reason: Some("user_cancelled_during_load".into()),
                },
                &task_terminal,
            )
            .await;
            // P3.2 B2：加载窗口被取消也要留下活动记录。
            activity
                .record(
                    crate::infra::activity::event_type::TASK_CANCELLED,
                    "任务已取消",
                    "模型加载期间被用户停止",
                    crate::infra::activity::status::INFO,
                    json!({ "turnId": turn_id, "reason": "user_cancelled_during_load" }),
                )
                .await;
            return Err(AppError::Cancelled);
        }
        // 加载超时只在引擎**不再推进**时才算数。
        // 此前用固定的 180s 绝对上限：MLX 视觉模型的权重加载本身就要 180s
        // （MLX_VLM_LOAD_TIMEOUT_SECS），首次安装 runtime 还要几分钟，冷加载
        // 完全可能超过 180s——于是用户收到「模型加载超时」，而后台的加载
        // 其实还在跑、马上就要就绪，这条消息白白丢掉。
        //
        // 改成：引擎仍在 loading 就继续等（引擎对自己的加载有独立超时，
        // 失败会切到 error 状态被上面的分支接住）；只有引擎已经不在
        // loading（卡死或恢复任务没起来）才用短上限判定超时。
        let load_timed_out = Instant::now() >= load_deadline && status.state != "loading";
        let load_hard_timed_out = Instant::now() >= load_hard_deadline;
        if load_timed_out || load_hard_timed_out {
            return Err(AppError::Engine(
                "模型加载超时，请检查模型文件与推理日志".into(),
            ));
        }
        // 阶段/文案变化时才推事件：每 60ms 轮询一次，不能让前端平白收一堆重复帧。
        let loading_message = status
            .message
            .clone()
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "模型加载中…".to_string());
        if loading_message != waiting_marker {
            waiting_marker = loading_message.clone();
            let _ = on_event.send(ChatEvent::Waiting {
                meta: event_meta.clone(),
                stage: "loading".into(),
                message: loading_message,
            });
        }
        // 等引擎状态变化：状态一变就立刻回到循环顶部复查（模型就绪 → 立刻发请求）。
        // watch 的 changed() 不会漏通知：若状态在「复查」与「等待」之间变化，
        // 版本号已变，changed() 会立即返回而不是挂住。
        let _ = tokio::time::timeout(
            Duration::from_millis(ENGINE_READY_POLL_MS),
            engine_state_rx.changed(),
        )
        .await;
    }
    // 引擎已就绪：首字前还要做历史组装与 prefill，给用户一个明确的等待阶段。
    let _ = on_event.send(ChatEvent::Waiting {
        meta: event_meta.clone(),
        stage: "waiting".into(),
        message: "模型已就绪，正在生成回复…".into(),
    });
    // 到这里引擎必定 ready 且 adapter 已就位（见上方门禁 + 等待循环）。
    // 不再调用 ensure_ready()：那会把持久化的 active_target 隐式加载回来。
    let adapter = state
        .engine
        .adapter()
        .await
        .ok_or_else(|| AppError::Engine("尚未选择模型，请先在右栏选择模型".into()))?;

    // 引擎状态快照：历史裁剪、token 预算与诊断信息都基于同一份快照。
    let engine_status = state.engine.status();

    // P3.2 B1 最小修复一：任务进入实际执行阶段时，以本轮真实执行模型
    // （engine_status.model_id）为准同步 sessions.model_id（语义=「最近执行模型」）。
    // 仅 is_task 会话生效；record_exec_model 内部校验 is_task=1 + active_turn_id，
    // 普通会话与旧 turn 都不会被写入。持久化失败只记日志，不影响生成本身。
    if is_task {
        let exec_model = engine_status.model_id.clone().unwrap_or_default();
        if !exec_model.trim().is_empty() {
            let db = state.db.clone();
            let sid = session_id.clone();
            let tid = turn_id.clone();
            let em = exec_model.clone();
            match crate::infra::db::call(&db, move |conn| {
                crate::infra::task::record_exec_model(conn, &sid, &tid, &em)
            })
            .await
            {
                Ok(true) => log::debug!("任务 {session_id} 最近执行模型已同步为 {exec_model}"),
                Ok(false) => log::debug!("任务 {session_id} 执行模型未写入（旧 turn 或空模型）"),
                Err(err) => log::warn!("任务 {session_id} 执行模型持久化失败: {}", err.message()),
            }
        }
    }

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
            // 对话只需采样参数，不需要 API Key 明文（provider 鉴权在引擎侧单独取）。
            let s = crate::commands::settings::load_config(conn);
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
        if session_cfg.min_p.is_some() {
            settings.min_p = session_cfg.min_p;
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
    let user_content = stored_content.clone();
    let user_images_json = images_json.clone();
    let user_attachment_ids_json = attachment_ids_json.clone();
    // 稳定前缀（KV 缓存锚点）需要窗口里有富余：前缀固定占 PREFIX_PIN_MESSAGES 条，
    // 剩下的留给滚动窗口。窗口本来就装不下这么多时不钉前缀，否则会把历史挤没。
    let pin_prefix = history_limit > PREFIX_PIN_MESSAGES;
    let tail_limit = if pin_prefix {
        history_limit - PREFIX_PIN_MESSAGES
    } else {
        history_limit
    };
    let (history, pinned_head, stored_summary) = db::call(&db, move |conn| {
        let session = store::get_session(conn, &sid)?
            .ok_or_else(|| AppError::Config("会话不存在".into()))?;
        // 只取最近 N 条上下文：裁剪在 SQL 层完成，避免把整个会话（含 base64 图片）
        // 读进内存再丢掉前面的部分。
        let history = store::list_messages_tail(conn, &sid, tail_limit)?;
        // 稳定前缀（KV 缓存锚点）：最早的 PREFIX_PIN_MESSAGES 条单独取出来。
        // 滑窗每轮丢掉最旧的一条，整段 prompt 前缀就逐条左移，引擎的 KV 缓存
        // 几乎每轮都 miss → 每轮全量 prefill → 「热路径首字仍要 5 秒」。
        let pinned_head = if pin_prefix {
            store::list_messages_head(conn, &sid, PREFIX_PIN_MESSAGES)?
        } else {
            Vec::new()
        };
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
            elapsed_ms: None,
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
        Ok((history, pinned_head, summary))
    })
    .await?;
    // 已压缩区间内的消息不再回传：摘要已经替代它们，继续发送会让上下文再次膨胀。
    // 稳定前缀同样要遵守这条：前缀取的是最早的若干条，会话一旦被压缩过，它们几乎
    // 都落在摘要覆盖区间里——原样钉回 prompt 开头等于把已摘要的内容又发一遍，
    // 既浪费 token，又会让模型同时看到同一段对话的「摘要版」和「原文版」。
    let (pinned_head, history) = apply_summary_cutoff(pinned_head, history, stored_summary.as_ref());
    // 稳定前缀：从最早的若干条里挑出**不在**滑动窗口里的那些，固定钉在
    // prompt 开头。连续多轮它们的字节完全一致 → 引擎的 KV 缓存整段命中，
    // 只需为新增尾部做增量 prefill。
    let (mut pinned_prefix, tail) = split_pinned_prefix(pinned_head, history);
    // 前缀同样占 token 预算：软上限裁剪时必须把它算进去，否则拼起来会超窗。
    let mut pinned_cost: u64 = pinned_prefix
        .iter()
        .map(|message| {
            // 计量口径必须和裁剪函数一致（那边也算 tool_calls_json），
            // 否则预留的预算会偏小，拼装后仍可能超窗。
            let mut cost = estimate_text_tokens(&message.content) as u64 + 8;
            if let Some(calls) = message.tool_calls_json.as_deref() {
                cost += estimate_text_tokens(calls) as u64;
            }
            cost
        })
        .sum();
    // 前缀是「钉住」的，不参与裁剪——但钉住的是 4 条消息，不是无限大。
    // 它们本身就占了窗口的大头时，继续钉着只会让拼装后的 prompt 直接超窗
    // （裁剪预算有 256 的下限兜底，兜不住这种情况）。这时放弃钉前缀，退回纯滑窗。
    if soft_ctx_limit > 0 && pinned_cost > soft_ctx_limit / 4 {
        tracing::info!(
            stage = "pinned_prefix_dropped",
            pinned_cost,
            soft_ctx_limit,
            "稳定前缀过大，放弃钉住以免超出上下文窗口"
        );
        pinned_prefix.clear();
        pinned_cost = 0;
    }
    // MLX 软上限：从最旧的消息开始裁剪，确保 prompt 不超出用户设定的预算。
    let mut history = if soft_ctx_limit > 0 {
        trim_history_to_soft_limit_with_reserve(
            tail,
            soft_ctx_limit,
            settings.max_tokens,
            &content,
            pinned_cost,
        )
    } else {
        tail
    };
    // 前缀放回最前面：prompt 的公共前缀必须逐轮一致，顺序不能变。
    if !pinned_prefix.is_empty() {
        let mut merged = pinned_prefix;
        merged.append(&mut history);
        history = merged;
    }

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

    // ---- 本地工作区 / Agent 模式 ----
    // 工作区属于会话级控制，不受「跟随全局」影响：用户选了文件夹就应该一直生效。
    // 若会话切换到了隔离 worktree，实际根目录在构造 Workspace 时替换。
    let workspace_root = session_cfg.workspace_path.trim().to_string();
    let agent_permission = AgentPermission::parse(&session_cfg.agent_permission);
    let agent_enabled = session_cfg.agent_mode && !workspace_root.is_empty();
    let workspace = if workspace_root.is_empty() {
        None
    } else {
        let configured = std::path::PathBuf::from(&workspace_root);
        if configured.is_dir() {
            match crate::infra::worktree::resolve_workspace_root(
                &configured,
                &session_cfg.active_worktree,
                &state.paths.data_dir,
            ) {
                Ok(root) => Some(Workspace {
                    root,
                    permission: agent_permission,
                    max_files: settings.agent_max_index_files.clamp(20, 5000) as usize,
                    max_read_bytes: settings.agent_max_read_kb.clamp(8, 2048) as usize * 1024,
                    max_shell_secs: settings.agent_shell_timeout_secs.clamp(1, 600) as u64,
                    extra_excludes: settings.agent_excluded_dirs.clone(),
                    backup_dir: state
                        .paths
                        .data_dir
                        .join("workspace-backups")
                        .join(&session_id),
                }),
                Err(error) => {
                    log::warn!("会话 {session_id} 的隔离工作区不可用：{}", error.message());
                    None
                }
            }
        } else {
            None
        }
    };
    // 内置文本工具协议：只在「开了智能体 + 模型没有原生 tools + 用户没关」时接管。
    // 工具目录提前构造，system 提示与实际白名单共用同一份定义，避免提示里有、
    // 执行时却没有（或反过来）导致小模型反复幻觉工具名。
    let builtin_tools = agent_enabled && !capabilities.tools && settings.agent_builtin_tools;
    let builtin_tool_values: Vec<Value> = if builtin_tools {
        let mut values = Vec::new();
        if settings.search_enabled {
            values.push(web_search_tool_def());
            values.push(web_fetch_tool_def());
        }
        if let Some(array) = agent_tool_defs(agent_permission).as_array() {
            values.extend(array.iter().cloned());
        }
        if agent_enabled {
            append_integration_tool_defs(&mut values, agent_permission, workspace.as_ref());
        }
        values.extend(crate::infra::mcp::tool_definitions(agent_permission.can_write()));
        values
    } else {
        Vec::new()
    };
    // 清单生成要遍历目录，放到 blocking 线程，避免卡住 async 运行时。
    let workspace_manifest = match workspace.as_ref() {
        Some(ws) => {
            let root = ws.root.clone();
            let max_files = ws.max_files;
            let extra = ws.extra_excludes.clone();
            let permission = ws.permission;
            // 内置协议下模型虽然没原生 tools，但工具链是真实可用的，
            // 工作区说明必须按「可用」来写，否则会告诉模型不能改文件。
            let tools_supported = capabilities.tools || builtin_tools;
            let enabled = agent_enabled;
            tokio::task::spawn_blocking(move || {
                workspace::build_manifest(
                    &root,
                    max_files,
                    &extra,
                    permission,
                    tools_supported,
                    enabled,
                )
            })
            .await
            .ok()
        }
        None => None,
    };

    // 项目规则文件（AGENTS.md / .foru/rules 等）：与清单一起注入 system，
    // 让模型遵守仓库约定，而不是每轮靠用户口头交代。
    let project_rules = match workspace.as_ref() {
        Some(ws) => {
            let root = ws.root.clone();
            tokio::task::spawn_blocking(move || workspace::project_rules(&root))
                .await
                .unwrap_or_default()
        }
        None => Vec::new(),
    };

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
    if settings.search_enabled && (capabilities.tools || builtin_tools) {
        system_parts.push(crate::constants::SEARCH_SYSTEM_HINT.to_string());
    }
    // 工作区信息注入 system：每轮内容稳定，不会破坏历史前缀缓存；
    // 即使 RAG 没命中，模型也能看到真实文件清单，不会再让用户粘贴代码。
    if let Some(manifest) = workspace_manifest.as_deref() {
        system_parts.push(workspace::system_block(
            manifest,
            agent_permission,
            capabilities.tools || builtin_tools,
            agent_enabled,
        ));
    }
    // 防幻觉硬约束：本地小模型经常「口嗨」——没调工具就说文件已创建，甚至生成
    // 假的本地预览链接。无论是否启用智能体，都必须让模型清楚自己的真实能力边界，
    // 并且只有在真实写入后才允许声称完成。这与实际暴露的工具集合保持一致：
    // 有写入工具时强调「先写再说完成」，没有写入工具时直接封死所有文件操作话术。
    if agent_enabled && workspace.is_some() && (capabilities.tools || builtin_tools) {
        system_parts.push(
            "诚实规则：只有真实调用了写入工具（write_file / edit_file / apply_patch）并成功返回后，\
才能向用户声称文件已创建或修改；没有执行任何写入工具时，绝不能声称已完成任何文件操作。\
不要编造指向本地文件的链接或「点击预览」地址——本应用没有本地网页预览能力，\
用户点击一个不存在的链接会直接损害信任。如需展示结果，直接引用已写入的文件路径即可。"
                .to_string(),
        );
    } else {
        system_parts.push(
            "能力边界（必须严格遵守）：本会话当前没有可用的文件工具，你不能创建、修改或删除任何文件，\
也不能执行任何命令。绝不要声称已创建、已修改或已保存任何文件；\
不要输出指向本地文件的链接、预览地址或「点击打开」类文字。\
如果用户要求写文件或改代码，请说明需要先在应用右栏选择工作区文件夹并开启智能体，\
然后直接在回复正文里给出完整内容或代码。"
                .to_string(),
        );
    }
    // 项目规则：仓库作者写下的约定（AGENTS.md / .foru/rules 等）。
    // 放在工作区说明之后、验证要求之前——先立规矩，再给流程要求。
    if let Some(block) = workspace::rules_block(&project_rules) {
        system_parts.push(block);
    }
    // 项目记忆：此前会话沉淀的长期约定与决策，跨会话、跨重启自动生效。
    // 读盘放阻塞线程池，且只取最近 40 条，避免拖慢首字。
    if agent_enabled {
        let memory_ws = workspace.clone();
        let memory_query = content.clone();
        let memory = match memory_ws {
            Some(ws) => tokio::task::spawn_blocking(move || {
                // 按当前任务筛选相关记忆，而不是每轮全量注入 40 条。
                crate::infra::project_memory::block_for(&ws, &memory_query)
            })
            .await
            .ok()
            .flatten(),
            None => None,
        };
        if let Some(block) = memory {
            system_parts.push(block);
        }
    }
    // 验证要求：用户配置了测试命令且允许执行命令时，强制「改完必须验证」，
    // 避免模型只声称修好、实际没跑过测试。
    if agent_enabled && agent_permission.can_run() {
        let check_command = settings.agent_test_command.trim();
        if !check_command.is_empty() {
            system_parts.push(format!(
                "验证要求：每次修改代码后都必须调用 run_command 执行 `{check_command}` 验证；失败就继续修复并重跑（最多 3 轮），不要只声称改好了。"
            ));
        }
    }
    // 子智能体使用时机：不写进工具描述就很难被小模型想起，这里给一条明确规则。
    // 只有模型真的拿到了 delegate_task（支持工具调用 + 有工作区）才提示。
    if agent_enabled && (capabilities.tools || builtin_tools) && workspace.is_some() {
        // 计划锚定：多步骤任务先立清单再动手，后续每轮 system 都会带上上次保存
        // 的计划（见 plan_block），模型不会因为轮次间丢失上下文而重做已完成步骤。
        system_parts.push(
            "计划规则：预计需要两步以上（多次读写、改多个文件、改完还要验证）的任务，\
先调用 update_plan 列出步骤清单，然后逐项执行；每完成一步立即更新状态，\
全部完成后把所有步骤标记为 completed。执行中发现计划不符合实际就调整计划，不要硬按过时计划走。"
                .to_string(),
        );
        // 记忆沉淀：只有具备写权限时才引导模型写记忆；只读/规划权限下禁止提 memory_write。
        if agent_permission.can_write() {
            system_parts.push(
                "记忆规则：完成任务后，如果发现了跨会话仍有用的项目约定、架构决策或反复踩过的坑，用 memory_write 记一条；不要记录本次任务的临时进度或用户自己能看到的代码内容。"
                    .to_string(),
            );
        }
        if !crate::infra::lsp::tool_definitions().is_empty() {
            system_parts.push(
                "语义定位规则：需要找定义、引用、类型或实时错误时，优先用 lsp_* 工具（行/列从 0 开始）；文本搜索只作为没有语言服务器时的兜底。"
                    .to_string(),
            );
        }
        if workspace
            .as_ref()
            .map(|ws| crate::infra::worktree::is_git_repo(&ws.root))
            .unwrap_or(false)
        {
            system_parts.push(
                "任务隔离规则：改动大、可能反复试错或与其他任务并行时，先 worktree_create 建独立目录并 activate=true，完成后 worktree_diff 审查再 worktree_merge；不要在主线里试错。"
                    .to_string(),
            );
        }
        if builtin_tools {
            system_parts.push(builtin_tool_prompt(&builtin_tool_values));
        }
        system_parts.push(
            "委派规则：当一项调查需要读很多文件、或会占满上下文（例如「把某个模块的实现捋清楚」「在大量文件里找某功能的入口」），先用 delegate_task 把这项只读调查交给子智能体，它只带回结论；需要写文件或执行命令的步骤必须留在你自己的轮次里做。"
                .to_string(),
        );
        system_parts.push(
            "工具优先：用户要求直接完成的事（看文件、找代码、改代码、建目录、跑测试），必须调用工具实际执行。\
             不要把命令贴在回答里让用户自己跑，也不要只说「你可以这样做」就结束；\
             完成后简要说明改了什么、验证结果如何。"
                .to_string(),
        );
        if !crate::infra::mcp::cached_tools().is_empty() {
            system_parts.push(
                "本会话还挂载了第三方 MCP 工具（名字以 mcp__ 开头）。它们与内置工具等价：\
                 需要外部数据或第三方系统操作时应优先使用；把服务端返回的错误原文当作诊断依据，\
                 不要凭空编造调用结果。写能力的 MCP 工具会弹出确认，用户拒绝后请换方案。"
                    .to_string(),
            );
        }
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
    // 上次保存的计划：跨轮、跨重启都保留进度，避免模型每轮重建计划。
    if let Some(steps) = load_plan(&state, &session_id).await {
        if let Some(block) = plan_block(&steps) {
            system_parts.push(block);
        }
    }
    // 续跑：明确告诉模型这是接着上次的工具轨迹继续，而不是重做一遍。
    if is_resume {
        system_parts.push(CONTINUE_HINT.to_string());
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
        // 按 round 顺序重建合法的 `assistant(tool_calls) → tool(...)` 因果链。
        let restored_rounds = if message.role == "assistant" {
            restore_tool_rounds(message.tool_calls_json.as_deref(), builtin_tools)
        } else {
            Vec::new()
        };
        let has_tool_context = !restored_rounds.is_empty();
        // 文本与图片都为空的消息没有意义，跳过（例如纯图片消息占位符被清洗后）。
        if text.trim().is_empty() && history_images.is_empty() && !has_tool_context {
            continue;
        }
        // 合法顺序：每轮 assistant(tool_calls) → tool(result)，最后一条是 assistant(最终正文)。
        for (calls, results) in restored_rounds {
            // 内置协议下历史工具轮的结果已经是 user 消息；再插一条带 tool_calls
            // 的空 assistant 会让不支持工具字段的本地后端直接报 400。
            if !builtin_tools {
                messages.push(ChatMessage {
                    role: "assistant".into(),
                    content: String::new(),
                    images: None,
                    tool_calls: Some(calls),
                    tool_call_id: None,
                });
            }
            messages.extend(results);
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
    let mut user_message = ChatMessage::text("user", stored_content.clone());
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
    let search_without_tools = settings.search_enabled && !capabilities.tools && !builtin_tools;
    let mut tool_values: Vec<Value> = Vec::new();
    if !builtin_tools {
        if settings.search_enabled && capabilities.tools {
            tool_values.push(web_search_tool_def());
            tool_values.push(web_fetch_tool_def());
        }
        if !native && capabilities.tools {
            if let Some(array) = tool_defs().as_array().cloned() {
                tool_values.extend(array);
            }
        }
        // 智能体工具：仅当会话开启 Agent、模型支持工具调用且工作区存在时注入。
        if agent_enabled && capabilities.tools {
            if let Some(array) = agent_tool_defs(agent_permission).as_array().cloned() {
                tool_values.extend(array);
            }
            append_integration_tool_defs(&mut tool_values, agent_permission, workspace.as_ref());
            // 用户配置的 MCP 工具与内置工具同一轮暴露；只读档不会看到写能力的 MCP 工具。
            tool_values.extend(crate::infra::mcp::tool_definitions(
                agent_permission.can_write(),
            ));
        }
    }
    // 内置协议下绝不发送 tools 字段（后端会忽略或报 400），但仍要有白名单，
    // 否则模型幻觉出的工具名会被当成"本轮未提供"全部拦下。
    let allowed_names = if builtin_tools {
        builtin_allowed_names(&builtin_tool_values)
    } else {
        allowed_tool_names(&Some(Value::Array(tool_values.clone())))
    };
    let tools = if tool_values.is_empty() {
        None
    } else {
        Some(Value::Array(tool_values))
    };
    // Agent 工具轮次从设置读取；普通搜索仍用固定上限，避免行为变化。
    let max_tool_rounds = if agent_enabled {
        settings.agent_max_rounds.clamp(2, 24) as usize
    } else {
        crate::constants::MAX_TOOL_ROUNDS
    };

    // 推理槽位不在整轮持有：本地引擎一次只能服务一个请求，但文件 IO / shell /
    // 网络检索 / 子智能体等待期间不该占着它，否则一个慢任务会把所有会话堵死。
    // 下面每处 adapter.chat_* 调用各自 acquire 一次，调用结束即释放。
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
        id: event_meta.request_id.clone(),
        session_id: session_id.clone(),
        model_id: model_id.clone(),
        // 预算闸门后续还要用 backend 生成友好提示与结构化日志，这里不能移走。
        backend: backend.clone(),
        behavior_mode: settings.behavior_mode.clone(),
        options_summary,
        has_system: messages.iter().any(|m| m.role == "system"),
        has_tools: tools.is_some(),
        message_count: messages.len(),
        started_at_ms: now_ms(),
        ttft_ms: None,
        ttft_total_ms: None,
        duration_ms: 0,
        prompt_tokens: None,
        completion_tokens: None,
        thinking_chars: 0,
        finished: "done".to_string(),
        error: None,
    };
    // 审批上下文：本轮写文件/执行命令都会先在这里等待用户确认。
    // 子智能体模型：设置里指定了服务商 + 模型就单独构造适配器，
    // 主对话继续用当前引擎；构造失败只提示并回退，不能拦住整轮对话。
    let subagent_engine = match (
        settings.agent_subagent_provider.trim(),
        settings.agent_subagent_model.trim(),
    ) {
        ("", _) | (_, "") => None,
        (provider, model) => match state.engine.adapter_for_provider(provider, model).await {
            Ok(adapter) => Some(adapter),
            Err(error) => {
                let _ = on_event.send(ChatEvent::Notice {
                    meta: event_meta.clone(),
                    message: format!(
                        "子智能体模型不可用（{}），本轮回退到主对话模型",
                        error.message()
                    ),
                });
                None
            }
        },
    };
    let approval_ctx = ApprovalContext {
        approvals: &state.approvals,
        channel: &on_event,
        meta: &event_meta,
        session_id: &session_id,
        task_db: if is_task { Some(state.db.clone()) } else { None },
        approval_db: state.db.clone(),
        activity: if is_task { Some(&activity) } else { None },
        file_changes: if is_task { Some(&file_changes_recorder) } else { None },
        auto_approve: session_cfg.agent_auto_approve,
        timeout_secs: settings.agent_approval_timeout_secs.clamp(30, 900) as u64,
        engine: Some(&adapter),
        subagent_engine: subagent_engine.as_ref(),
    };
    if search_without_tools {
        let _ = on_event.send(ChatEvent::Notice {
            meta: event_meta.clone(),
            message: "当前模型不支持工具调用，联网搜索无法自动触发；可换用支持工具调用的模型。".into(),
        });
    }
    if agent_enabled && !capabilities.tools && !builtin_tools {
        let _ = on_event.send(ChatEvent::Notice {
            meta: event_meta.clone(),
            message: "当前模型不支持工具调用，且内置文本工具协议已关闭：智能体只能读取文件清单，无法直接改写代码。可在设置中开启「内置工具调用」。".into(),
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
    // 首个 thinking 增量到达就即时回填思考能力，让 UI 标签在「当前轮」就纠正，
    // 而不是等到整轮结束才翻成支持（用户截图里正是边思考边显示「不支持」的矛盾态）。
    let reasoning_confirmed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flush_pending: Arc<dyn Fn(bool) -> AppResult<()> + Send + Sync> = {
        let sink = sink.clone();
        let channel = on_event.clone();
        let meta = event_meta.clone();
        let cancel = cancel_token.clone();
        let engine = state.engine.clone();
        let model_id = model_id.clone();
        let confirmed = reasoning_confirmed.clone();
        Arc::new(move |take_due: bool| -> AppResult<()> {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            // 取内容与发送必须在同一把锁内完成。
            // 看门狗任务与适配器的 delta 回调是两个并发生产者：先取后发会让
            // 「先取到内容的一方」后发出去，前端看到的正文顺序就乱了。
            // Tauri 通道的序号在 send 时才分配，事后无法纠正，所以必须在这里
            // 串行化。channel.send 只是把消息排进 webview 事件队列，不会阻塞。
            let mut state = sink
                .lock()
                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
            let (text, thinking) = if take_due { state.take_due() } else { state.take_all() };
            if text.is_empty() && thinking.is_empty() {
                return Ok(());
            }
            let has_thinking = !thinking.is_empty();
            if !text.is_empty() {
                channel
                    .send(ChatEvent::Delta { meta: meta.clone(), text })
                    .map_err(|_| AppError::Cancelled)?;
            }
            if has_thinking {
                channel
                    .send(ChatEvent::Thinking { meta: meta.clone(), text: thinking })
                    .map_err(|_| AppError::Cancelled)?;
            }
            drop(state);
            // 实测到思考输出 → 即时把该模型的 reasoning 能力翻正（一次性）。
            // 放在锁外：confirm_reasoning_runtime 要读引擎状态，锁内调用会把
            // 流式关键路径上的临界区拉长到一次完整的 IPC 派发之后。
            if has_thinking && !confirmed.load(std::sync::atomic::Ordering::Relaxed) {
                confirmed.store(true, std::sync::atomic::Ordering::Relaxed);
                let (generation, current_model) = engine.probe_token();
                if current_model.as_deref() == Some(model_id.as_str()) {
                    engine.confirm_reasoning_runtime(&model_id, generation);
                }
            }
            Ok(())
        })
    };
    // 流式期间的尾部刷出门铃：高速输出被 16ms 窗口挡下的增量，若后面没有
    // 新的 delta 来触发 take_due（模型到段落末尾停顿），会一直卡在 pending 里
    // 直到整段流结束——界面表现为「一大段文字突然整块出现」而不是逐段流出。
    // 这里按窗口到期时间唤醒一次再刷；只在有 pending 且未到期时等，零忙等。
    let flush_wake = Arc::new(tokio::sync::Notify::new());
    let flush_done = Arc::new(tokio::sync::Notify::new());
    let flush_task = {
        let wake = flush_wake.clone();
        let done = flush_done.clone();
        let flush = flush_pending.clone();
        let sink = sink.clone();
        tokio::spawn(async move {
            loop {
                // 计算下一次唤醒时间：没有 pending 就挂起等下一条 delta 通知。
                let wait = match sink.lock() {
                    Ok(state) => state.next_flush_in(),
                    Err(_) => break,
                };
                let sleep_for = match wait {
                    Some(d) => d,
                    None => {
                        // 没有 pending：等写路径发来的唤醒信号或本轮结束。
                        tokio::select! {
                            _ = done.notified() => break,
                            _ = wake.notified() => continue,
                        }
                    }
                };
                tokio::select! {
                    // 多等 1ms：避免定时器提前唤醒时 elapsed 仍差几微秒，
                    // take_due 判定未到期、内容再空转一轮才发出。
                    _ = tokio::time::sleep(sleep_for + Duration::from_millis(1)) => {
                        if flush(true).is_err() {
                            break;
                        }
                    }
                    _ = wake.notified() => {}
                    _ = done.notified() => break,
                }
            }
        })
    };
    let sink_cancel_for_delta = cancel_token.clone();
    let sink_engine_for_delta = state.engine.clone();
    let sink_for_delta = sink.clone();
    let mut delta_sink = move |delta: Delta| -> AppResult<()> {
        if sink_cancel_for_delta.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        // 长生成期间持续刷新活跃时间：空闲卸载不能把正在推理的引擎当成闲置。
        sink_engine_for_delta.touch();
        {
            let mut state = sink_for_delta
                .lock()
                .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
            state.push(delta);
        }
        // 释放锁后再发送；到期就发出，否则交给刷出任务等窗口。
        let result = flush_pending(true);
        flush_wake.notify_one();
        result
    };


    let mut tool_calls_record: Option<Value> = None;
    // 多轮工具调用时每一轮都要落库；UI 会把卡片拼接展示，数据库不能只留最后一轮。
    let mut tool_calls_accumulated: Vec<Value> = Vec::new();
    let mut final_done = ChatDone::default();
    // 多轮工具调用时每轮都会重新推理并重新计费；只取最后一轮的 usage 会让
    // token 面板、诊断 trace 与 TPS 严重偏低。这里按轮累加，溢出时饱和。
    let mut total_prompt_tokens: Option<i64> = None;
    let mut total_completion_tokens: Option<i64> = None;
    // 提示缓存命中的 token 同样按轮累加；运行时不上报则保持 None。
    let mut total_cached_tokens: Option<i64> = None;

    // @ 引用必须先注入再预算：@文件会把最多 120KB 代码/文本拼进当前输入，
    // 若在预算闸门之后注入，这部分真实开销就会漏统计（正是 53,493 token 的常见来源）。
    let mut current_messages = messages;
    let merged_refs = merge_workspace_refs(workspace_refs.as_deref().unwrap_or(&[]), &content);
    let mut ref_blocks: Vec<String> = Vec::new();
    if let Some(ws) = workspace.as_ref() {
        let file_refs: Vec<String> = merged_refs
            .iter()
            .filter(|r| !r.eq_ignore_ascii_case("diag"))
            .cloned()
            .collect();
        // @ 引用会把被点名文件读进内存（单文件 48KB、总量 120KB），必须丢进
        // 阻塞线程池；在 async 运行时内同步读盘会占住 worker，拖慢同时到达的
        // 其它命令（包括本轮的流式事件与取消响应）。
        let ws_clone = ws.clone();
        if let Ok(Some(block)) = tokio::task::spawn_blocking(move || {
            build_workspace_refs_block(&ws_clone, &file_refs)
        })
        .await
        {
            ref_blocks.push(block);
        }
    }
    if merged_refs.iter().any(|r| r.eq_ignore_ascii_case("diag")) {
        let db = state.db.clone();
        let sid = session_id.clone();
        if let Ok(checks) = db::call(&db, move |conn| store::list_agent_checks(conn, &sid)).await {
            if !checks.is_empty() {
                let lines: Vec<String> = checks
                    .into_iter()
                    .map(|c| {
                        format!(
                            "- `{}`：状态 {}（第 {} 次）{}",
                            c.command,
                            c.status,
                            c.attempts,
                            if c.failure_summary.is_empty() {
                                String::new()
                            } else {
                                format!("\n  {}", c.failure_summary)
                            }
                        )
                    })
                    .collect();
                ref_blocks.push(format!("### @diag（最近检查与诊断状态）\n{}", lines.join("\n")));
            }
        }
    }
    if !ref_blocks.is_empty() {
        if let Some(last_user) = current_messages
            .iter_mut()
            .rev()
            .find(|message| message.role == "user")
        {
            last_user.content = format!("{}\n\n{}", ref_blocks.join("\n\n"), last_user.content);
        }
    }

    // ================= P1 上下文预算闸门 =================
    // 请求进入引擎之前的最后一道检查：统计完整请求 token（含工具定义、工具结果、
    // 图片、system、当前输入），超预算就先压缩/安全裁剪，绝不让引擎收到超限请求。
    let budget_window = context_budget::resolve_window(&engine_status, settings.num_ctx);
    let budget_model_id = engine_status.model_id.clone().unwrap_or_default();
    let budget_calibration =
        context_budget::calibration_for(&state.token_calibration, &budget_model_id);
    let thinking_for_budget = {
        let effort = settings.reasoning_effort.trim();
        settings.thinking_enabled
            && !effort.is_empty()
            && effort != "off"
            && effort != "auto"
    };
    let mut budget_report = context_budget::budget_from_assembled(
        &current_messages,
        tools.as_ref(),
        budget_window,
        settings.max_tokens,
        thinking_for_budget,
        budget_calibration,
    );
    context_budget::log_report(&budget_report, &session_id, &backend);
    // 预检分段推给前端：让「窗口构成」显示工具定义等请求后才可见的来源。
    emit_context_usage(
        &on_event,
        &event_meta,
        &current_messages,
        tools.as_ref(),
        budget_window,
        settings.max_tokens,
        thinking_for_budget,
        budget_calibration,
    );
    let mut preflight_total_estimate = budget_report.total;

    let budget_action = context_budget::decide(&budget_report);
    match budget_action {
        BudgetAction::Send => {}
        BudgetAction::Compact { reason } => {
            let _ = on_event.send(ChatEvent::Notice {
                meta: event_meta.clone(),
                message: format!("{reason}，正在自动整理历史上下文…"),
            });
            // 压缩作用于「请求上下文视图」：DB 原始消息不删，摘要落 kv（P3）。
            // 前台执行（background=false）：本轮还没进入推理，拿得到槽位。
            let compacted = compact_session_context(&state, &session_id, 8, false).await;
            let summary_text = match compacted {
                Ok(Some(record)) => Some(record.summary),
                Ok(None) => None,
                Err(error) => {
                    log::warn!(
                        "预检压缩失败，启用安全裁剪兜底：session={session_id} error={}",
                        error.message()
                    );
                    None
                }
            };
            let dropped = context_budget::safe_trim_messages(
                &mut current_messages,
                summary_text.as_deref(),
                budget_report.ceiling,
            );
            budget_report = context_budget::budget_from_assembled(
                &current_messages,
                tools.as_ref(),
                budget_window,
                settings.max_tokens,
                thinking_for_budget,
                budget_calibration,
            );
            // 校准基准必须是实际发出去的请求，不能用裁剪前的旧估值。
            preflight_total_estimate = budget_report.total;
            let _ = on_event.send(ChatEvent::Notice {
                meta: event_meta.clone(),
                message: if dropped > 0 {
                    format!("已整理上下文：本轮少发送 {dropped} 条早期消息，继续生成。")
                } else {
                    "已完成上下文整理，继续生成。".to_string()
                },
            });
            // 安全裁剪后仍超限：说明不可压缩部分本身就塞不下，友好拒绝，绝不发送。
            if matches!(context_budget::decide(&budget_report), BudgetAction::CannotFit { .. })
                || budget_report.total > budget_report.ceiling
            {
                let friendly = context_budget::friendly_context_error(
                    Some(&budget_report),
                    &backend,
                );
                let _ = on_event.send(ChatEvent::Error {
                    meta: event_meta.clone(),
                    message: friendly.clone(),
                    partial: String::new(),
                });
                let _ = write_task_terminal(
                    is_task,
                    &state.db,
                    &session_id,
                    &turn_id,
                    crate::infra::task::Transition::Fail {
                        turn_id: turn_id.clone(),
                        reason: Some("context_budget_cannot_fit".into()),
                    },
                    &task_terminal,
                )
                .await;
                activity
                    .record(
                        crate::infra::activity::event_type::TASK_FAILED,
                        "上下文超出预算",
                        &friendly,
                        crate::infra::activity::status::ERROR,
                        json!({ "turnId": turn_id, "estimatedTokens": budget_report.total, "window": budget_report.window }),
                    )
                    .await;
                let mut trace = trace_base.clone();
                trace.finished = "error".into();
                trace.error = Some("context_budget_cannot_fit".into());
                state.traces.push(trace);
                return Ok(());
            }
        }
        BudgetAction::CannotFit { reason } => {
            // 单条输入/系统提示本身就超过窗口——删历史救不了，直接给可理解提示。
            let friendly = context_budget::friendly_context_error(Some(&budget_report), &backend);
            log::warn!(
                "请求超出上下文预算，已拦截：session={session_id} reason={reason} \
                 estimated={} window={}",
                budget_report.total,
                budget_report.window
            );
            let _ = on_event.send(ChatEvent::Error {
                meta: event_meta.clone(),
                message: friendly.clone(),
                partial: String::new(),
            });
            let _ = write_task_terminal(
                is_task,
                &state.db,
                &session_id,
                &turn_id,
                crate::infra::task::Transition::Fail {
                    turn_id: turn_id.clone(),
                    reason: Some("context_budget_cannot_fit".into()),
                },
                &task_terminal,
            )
            .await;
            activity
                .record(
                    crate::infra::activity::event_type::TASK_FAILED,
                    "上下文超出预算",
                    &friendly,
                    crate::infra::activity::status::ERROR,
                    json!({ "turnId": turn_id, "estimatedTokens": budget_report.total, "window": budget_report.window }),
                )
                .await;
            let mut trace = trace_base.clone();
            trace.finished = "error".into();
            trace.error = Some("context_budget_cannot_fit".into());
            state.traces.push(trace);
            return Ok(());
        }
    }
    // ================= /P1 上下文预算闸门 =================

    // 工作区检查点：本回合第一次出现写操作时，先对整个工作区做一次快照，
    // 覆盖 shell / MCP 等拿不到单文件 backup 的写入。一个回合只建一次。
    let mut checkpoint_created = false;
    let auto_checkpoint = agent_enabled
        && workspace.as_ref().map(|ws| ws.permission.can_write()).unwrap_or(false)
        && settings.agent_auto_checkpoint;
    // 一旦执行过工具，后续轮次不再发送工具定义：模型拿到结果后必须直接回答。
    // 这是防止「反复搜索 → 轮次耗尽 → 空回答」的关键闸门。
    let mut tools_delivered = false;
    // 「只说不做」纠偏只用一次：本地模型偶尔把「帮我改」回答成操作建议，
    // 这时补一条明确的执行要求再给一轮机会，避免用户再重复一遍需求。
    let mut nudge_used = false;
    // Agent 循环空转检测：记录每轮只读检索调用的签名。本地小模型常卡在
    // 「反复用相同参数搜同样的东西」，这里在确认空转时注入换策略提示，
    // 让它在耗尽轮次前自己跳出来（见 detect_tool_stall）。
    let mut signature_history: Vec<String> = Vec::new();
    // 空转升级到级别 2 后置位：下一轮收回工具，强制模型直接作答。
    let mut force_finish = false;
    // 连续失败计数：任意工具成功即清零；累计到阈值注入换方案提示，再翻倍强制收尾。
    let mut failure_streak = 0usize;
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
        for round in 0..=max_tool_rounds {
            // 最后一轮收回工具，强制模型基于已有结果输出正文；Agent 模式在
            // 中间的每一轮都保留工具，支持「读 → 搜 → 改 → 验证」的连续操作。
            let last_round = round >= max_tool_rounds;
            // 空转升级到强制收尾时收回工具：不给工具模型就只能输出正文。
            let active_tools = if tools_delivered || last_round || force_finish {
                None
            } else {
                tools.as_ref()
            };
            // 每轮请求前刷新占用账本：工具轮次会往 messages 追加结果，
            // 同时工具定义在首轮后会被收回，只有按实际请求重算才不会误导用户。
            // Agent 多轮执行时，工具结果会不断回灌进 current_messages。
            // 单轮预检只能覆盖发送前，必须在每一轮推理前再查一次；
            // 裁剪只丢最旧的完整工具轮次，不碰 system/最新工具结果/在途调用。
            let round_max_tokens = runtime_max_tokens.unwrap_or(settings.max_tokens);
            let mut round_report = context_budget::budget_from_assembled(
                &current_messages,
                active_tools,
                budget_window,
                round_max_tokens,
                thinking_for_budget,
                budget_calibration,
            );
            if budget_window.tokens > 0 && round_report.total > round_report.ceiling {
                let dropped = context_budget::safe_trim_messages(
                    &mut current_messages,
                    None,
                    round_report.ceiling,
                );
                if dropped > 0 {
                    log::warn!(
                        "Agent 第 {} 轮上下文超限，裁剪 {} 条早期消息：session={session_id}",
                        round + 1,
                        dropped
                    );
                    let _ = on_event.send(ChatEvent::Notice {
                        meta: event_meta.clone(),
                        message: format!(
                            "工具结果使上下文接近窗口，已自动整理 {dropped} 条早期记录，任务继续。"
                        ),
                    });
                    round_report = context_budget::budget_from_assembled(
                        &current_messages,
                        active_tools,
                        budget_window,
                        round_max_tokens,
                        thinking_for_budget,
                        budget_calibration,
                    );
                }
            }
            if budget_window.tokens > 0 && round_report.total > round_report.ceiling {
                // 最新一轮工具结果本身就装不下：不能靠删历史掩盖，也不能发裸 400。
                return Err(AppError::Engine(context_budget::friendly_context_error(
                    Some(&round_report),
                    &backend,
                )));
            }
            emit_context_usage(
                &on_event,
                &event_meta,
                &current_messages,
                active_tools,
                budget_window,
                round_max_tokens,
                thinking_for_budget,
                budget_calibration,
            );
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
                    min_p: extra_sampling.min_p,
                    presence_penalty: extra_sampling.presence_penalty,
                    frequency_penalty: extra_sampling.frequency_penalty,
                    repeat_penalty: extra_sampling.repeat_penalty,
                    seed: extra_sampling.seed,
                    stop: extra_sampling.stop.clone(),
                    extra_body: extra_sampling.extra_body.clone(),
                    tool_choice: None,
                }
            };
            let streamed = {
                // P3.2 B2：记录 Agent 执行阶段（模型推理）。
                activity
                    .record(
                        crate::infra::activity::event_type::AGENT_PHASE,
                        if round == 0 { "开始推理" } else { "继续推理" },
                        &format!("第 {} 轮", round + 1),
                        crate::infra::activity::status::RUNNING,
                        json!({ "phase": "reasoning", "round": round + 1 }),
                    )
                    .await;
                // 全流程反馈补全：引擎已就绪但唯一推理槽被占用（另一会话生成、
                // 后台标题归纳等）时，acquire_chat() 会在此挂起等待。此前界面仍
                // 停留在「模型已就绪，正在生成回复…」，与真实状态不符。检测到
                // 占用就先推一条排队提示；拿到槽位后首个 delta/thinking 到达会
                // 清空等待态，提示自然切换为正文。chat_busy() 只是提示用途，
                // 真正的串行化仍由下面的 semaphore 保证，不改变并发语义。
                if state.engine.chat_busy() {
                    let _ = on_event.send(ChatEvent::Waiting {
                        meta: event_meta.clone(),
                        stage: "queued".into(),
                        message: "前面的回复仍在生成，正在排队…".into(),
                    });
                }
                // 瞬时故障自动重试：引擎偶发连接拒绝 / 5xx / 超时时，未输出任何
                // token 的轮次可以安全重发（前端尚未看到内容，不会重复正文）。
                // 已输出过 token、用户取消、参数类错误一律不重试，直接上抛。
                let mut attempt: u32 = 0;
                loop {
                    let _infer_guard = state.engine.acquire_chat().await;
                    match adapter
                        .chat_stream(&request, &mut delta_sink, &cancel_token)
                        .await
                    {
                        Ok(done) => break done,
                        Err(err) => {
                            let produced = sink
                                .lock()
                                .map(|state| state.has_output())
                                .unwrap_or(true);
                            if produced
                                || attempt >= STREAM_RETRY_MAX
                                || !is_retryable_engine_error(&err)
                                || cancel_token.is_cancelled()
                            {
                                return Err(err);
                            }
                            attempt += 1;
                            let backoff_ms = STREAM_RETRY_BASE_MS << (attempt - 1);
                            log::warn!(
                                "流式推理瞬时失败，{}ms 后第 {}/{} 次重试: {err}",
                                backoff_ms,
                                attempt,
                                STREAM_RETRY_MAX
                            );
                            let _ = on_event.send(ChatEvent::Notice {
                                meta: event_meta.clone(),
                                message: format!("连接波动，正在自动重试（{attempt}/{STREAM_RETRY_MAX}）…"),
                            });
                            // 退避期间响应取消：用户点停止不应再等满退避时长。
                            let mut cancel_rx = cancel_token.subscribe();
                            tokio::select! {
                                _ = cancel_rx.changed() => {
                                    return Err(AppError::Cancelled);
                                }
                                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                            }
                        }
                    }
                }
            };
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
                let corrupted_retry = {
                    let _infer_guard = state.engine.acquire_chat().await;
                    adapter.chat_once(&request, &cancel_token).await
                };
                match corrupted_retry {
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
                    min_p: extra_sampling.min_p,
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
                let retry_result = {
                    let _infer_guard = state.engine.acquire_chat().await;
                    adapter.chat_once(&retry_req, &cancel_token).await
                };
                match retry_result {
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
            // 先把缓冲区里未提交的尾部增量刷出去，再做协议层体检。
            // 顺序不能反：protocol_sanitize 在需要清理控制标记时会发一条
            // Replace（内容是完整正文，已包含这段尾部），若此时尾部还留在
            // pending 里，随后的 send_pending 会再发一遍 Delta，前端把
            // 同一段尾巴追加到已完整替换的正文后面 → 尾巴重复。
            {
                let mut state = sink
                    .lock()
                    .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
                send_pending(&on_event, &mut state, &event_meta)?;
            }
            // 输出协议层体检：清掉模板控制标记、把异常（循环、只有思考等）提示给用户。
            // 放在重试之后、落库与工具循环之前，流式/非流式/重试三条路径都能覆盖。
            let mut done = protocol_sanitize(done, &on_event, &event_meta);
            // 内置协议解析：把正文里的 <tool_call> 块转成与原生 tool_calls 完全相同的结构。
            // 解析后正文必须清掉这些块，否则用户会看到裸 JSON，下一轮回灌也会重复触发。
            if builtin_tools && !has_tool_calls(&done.tool_calls) {
                let (parsed, cleaned) = parse_builtin_tool_calls(&done.content);
                if parsed.as_array().is_some_and(|a| !a.is_empty()) {
                    done.tool_calls = Some(parsed);
                    done.content = cleaned;
                    if let Some(thinking) = done.thinking.as_mut() {
                        let (_, clean) = parse_builtin_tool_calls(thinking);
                        *thinking = clean;
                    }
                }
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
            // 首轮拿到模型 tokenizer 的精确 prompt_tokens 后回填校准系数：
            // 后续请求用「实测/估算」比值修正启发式，避免长期低估导致漏拦截。
            if round == 0 {
                if let Some(actual) = done.prompt_tokens.filter(|n| *n > 0) {
                    context_budget::observe_calibration(
                        &state.token_calibration,
                        &budget_model_id,
                        preflight_total_estimate,
                        actual as u64,
                    );
                }
            }
            total_prompt_tokens = add_usage(total_prompt_tokens, done.prompt_tokens);
            total_completion_tokens = add_usage(total_completion_tokens, done.completion_tokens);
            total_cached_tokens = add_usage(total_cached_tokens, done.cached_tokens);
            final_done = done.clone();
            final_done.thinking = merged_thinking;

            let calls = done
                .tool_calls
                .clone()
                .filter(|value| value.as_array().map(|a| !a.is_empty()).unwrap_or(false));
            let Some(calls) = calls else {
                if agent_enabled
                    && (capabilities.tools || builtin_tools)
                    && round == 0
                    && !nudge_used
                    && needs_tool_intent_nudge(&content, &done.content)
                {
                    nudge_used = true;
                    let _ = on_event.send(ChatEvent::Notice {
                        meta: event_meta.clone(),
                        message: "检测到只给了操作建议、尚未实际执行，正在让模型继续调用工具完成".into(),
                    });
                    // 保留模型本轮文本作为上下文，再附一条明确的执行要求；
                    // 下一轮仍带工具定义，模型可以直接动手。
                    current_messages.push(ChatMessage::text("assistant", done.content.clone()));
                    let nudge = if builtin_tools {
                        format!(
                            "{AGENT_NUDGE_PROMPT}\n\n{}",
                            "本轮请使用内置协议：输出 \
                             <tool_call>{\"name\":\"工具名\",\"arguments\":{...}}</tool_call> \
                             块来调用工具，不要只说要做什么。"
                        )
                    } else {
                        AGENT_NUDGE_PROMPT.to_string()
                    };
                    current_messages.push(ChatMessage::text("user", nudge));
                    continue;
                }
                break;
            };

            // Agent 循环空转检测：只统计 Agent 多轮检索。把本轮只读调用的签名
            // 追加进历史，连续多轮完全相同就注入「换策略」提示，避免本地小模型
            // 反复搜同样的东西直到轮次耗尽、最后空手而归。
            let mut stall_block: Option<String> = None;
            if agent_enabled && !last_round {
                if let Some(signature) = tool_round_signature(&calls) {
                    // 签名与上一轮不同 = 有新进展，连击从头计；相同才累加。
                    if signature_history.last().map(String::as_str) != Some(signature.as_str()) {
                        signature_history.clear();
                    }
                    signature_history.push(signature);
                    if let Some((level, hint)) = detect_tool_stall(&signature_history) {
                        let banner = if level >= 2 {
                            "⚠️ 已连续重复相同检索，正在强制收尾"
                        } else {
                            "提示：检测到重复检索，已要求模型换策略"
                        };
                        let _ = on_event.send(ChatEvent::Notice {
                            meta: event_meta.clone(),
                            message: banner.to_string(),
                        });
                        stall_block = Some(format!("【系统提示 · 工具循环】{hint}"));
                        if level >= 2 {
                            // 强制下一轮不再给工具，基于已有信息直接回答。
                            force_finish = true;
                        }
                    }
                } else {
                    // 本轮含写操作或有实质进展：不是空转，清空检索签名历史。
                    signature_history.clear();
                }
            }

            if tools_delivered || last_round || force_finish {
                // 工具结果已经给过（或已到最后一轮），模型却还在尝试调用工具：
                // 不再执行，直接用非流式请求强制它基于已有上下文输出正文。
                let _ = on_event.send(ChatEvent::Notice {
                    meta: event_meta.clone(),
                    message: if agent_enabled {
                        "工具调用轮次已用完，正在基于已读取的文件整理回答".into()
                    } else {
                        "已获取搜索结果，正在基于结果生成回答".into()
                    },
                });
                // Agent 任务常常一轮读改不完：明确告诉前端「还能继续」，
                // 由用户一键续跑，而不是让他重新描述一遍需求。
                if agent_enabled {
                    let _ = on_event.send(ChatEvent::RoundLimit {
                        meta: event_meta.clone(),
                        message: format!(
                            "已达到本轮工具调用上限（{max_tool_rounds} 轮），任务可能还没做完"
                        ),
                    });
                }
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
                        min_p: extra_sampling.min_p,
                        presence_penalty: extra_sampling.presence_penalty,
                        frequency_penalty: extra_sampling.frequency_penalty,
                        repeat_penalty: extra_sampling.repeat_penalty,
                        seed: extra_sampling.seed,
                        stop: extra_sampling.stop.clone(),
                        extra_body: extra_sampling.extra_body.clone(),
                        tool_choice: None,
                    }
                };
                let forced_result = {
                    let _infer_guard = state.engine.acquire_chat().await;
                    adapter.chat_once(&forced, &cancel_token).await
                };
                match forced_result {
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
                        total_cached_tokens = add_usage(total_cached_tokens, once.cached_tokens);
                        final_done = once;
                        final_done.thinking = Some(thinking);
                    }
                    Err(err) if matches!(err, AppError::Cancelled) => return Err(err),
                    _ => {
                        let fallback = if agent_enabled {
                            "（工具调用已完成，但模型未能生成最终回答。可以让我继续下一步，或缩小任务范围。）"
                                .to_string()
                        } else {
                            "（已获取搜索结果，但模型未能生成最终回答，请重试或简化问题。）".to_string()
                        };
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
            let allowed = allowed_names.clone();
            // 本回合首次写操作前建立检查点：在后台线程做快照，不阻塞异步运行时。
            // 失败只提示、不影响执行——检查点是便利功能，绝不能让写操作因此中断。
            if auto_checkpoint
                && !checkpoint_created
                && calls_mutate_workspace(&calls)
            {
                checkpoint_created = true;
                if let Some(ws) = workspace.as_ref() {
                    let data_dir = state.paths.data_dir.clone();
                    let sid = session_id.clone();
                    let root = ws.root.clone();
                    let excludes = ws.extra_excludes.clone();
                    let label = content.clone();
                    match tokio::task::spawn_blocking(move || {
                        crate::infra::checkpoint::create(
                            &data_dir, &sid, &root, &excludes, &label,
                        )
                    })
                    .await
                    {
                        Ok(Ok(Some(cp))) => {
                            let _ = on_event.send(ChatEvent::Notice {
                                meta: event_meta.clone(),
                                message: format!(
                                    "已建立检查点（{} 个文件）：回退时间线里可一键还原本回合前的整个工作区",
                                    cp.meta.file_count
                                ),
                            });
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => {
                            let _ = on_event.send(ChatEvent::Notice {
                                meta: event_meta.clone(),
                                message: format!("检查点建立失败（不影响修改）：{}", error.message()),
                            });
                        }
                        Err(error) => {
                            let _ = on_event.send(ChatEvent::Notice {
                                meta: event_meta.clone(),
                                message: format!("检查点建立失败（不影响修改）：{error}"),
                            });
                        }
                    }
                }
            }
            // 先通知前端「开始执行」，让工具卡片立即出现并显示进行中状态。
            let _ = on_event.send(ChatEvent::ToolCallStart {
                meta: event_meta.clone(),
                calls: calls.clone(),
            });
            // P3.2 B2：记录 Agent 执行阶段（工具执行）。
            {
                let tool_count = calls.as_array().map(|items| items.len()).unwrap_or(0);
                activity
                    .record(
                        crate::infra::activity::event_type::AGENT_PHASE,
                        "执行工具",
                        &format!("本轮 {tool_count} 个工具"),
                        crate::infra::activity::status::RUNNING,
                        json!({ "phase": "tools", "round": round + 1, "toolCount": tool_count }),
                    )
                    .await;
            }
            let mut results = execute_tools_with_context(
                &calls,
                &state.http,
                &settings,
                &allowed,
                workspace.as_ref(),
                &cancel_token,
                Some(&approval_ctx),
                Some(&state),
                Some(&session_id),
            )
            .await?;            // 每步成本透明：把本轮推理的 usage 附在工具结果里，
            // 前端步骤卡片因此能显示「这一步花了多少 token」，而不是只有整轮汇总。
            {
                let round_usage = json!({
                    "promptTokens": done.prompt_tokens,
                    "completionTokens": done.completion_tokens,
                    "cachedTokens": done.cached_tokens,
                });
                if let Value::Array(items) = results.clone() {
                    let tagged = items
                        .into_iter()
                        .map(|mut item| {
                            if let Value::Object(ref mut map) = item {
                                map.insert("usage".to_string(), round_usage.clone());
                            }
                            item
                        })
                        .collect();
                    results = Value::Array(tagged);
                }
            }
            let _ = on_event.send(ChatEvent::ToolCall {
                meta: event_meta.clone(),
                calls: calls.clone(),
                results: results.clone(),
            });
            // 连续失败降级：累计失败达到阈值就要求模型先核对状态再换方案；
            // 到硬上限直接升级强制收尾（与空转级别 2 同语义，下一轮收回工具）。
            let mut failure_block: Option<String> = None;
            if agent_enabled && !last_round {
                let round_failures = count_round_failures(&results);
                if round_failures > 0 {
                    failure_streak += round_failures;
                } else if calls.as_array().map(|list| !list.is_empty()).unwrap_or(false) {
                    // 本轮全部成功：连击清零（审批拒绝也计入，成功则重置）。
                    failure_streak = 0;
                }
                if failure_streak >= FAILURE_STREAK_LIMIT {
                    let (level, hint) = failure_streak_hint(failure_streak);
                    let banner = if level >= 2 {
                        "⚠️ 工具连续多次失败，正在强制收尾"
                    } else {
                        "提示：工具连续失败，已要求模型先核对状态再换方案"
                    };
                    let _ = on_event.send(ChatEvent::Notice {
                        meta: event_meta.clone(),
                        message: banner.to_string(),
                    });
                    failure_block = Some(format!("【系统提示 · 连续失败】{hint}"));
                    if level >= 2 {
                        force_finish = true;
                    }
                }
            }
            // 写操作后的自动诊断：编码任务最常见的问题不是「不会写」，而是
            // 「改完没验证」。本轮只要真的改了文件，就按项目类型跑一次结构化检查，
            // 把新增/未修复的错误拼到下一轮的工具结果里，模型下一轮直接看到
            // 「哪一行还错」，而不是靠自己想起来再跑一次。
            let mut diag_block: Option<String> = None;
            if agent_enabled && settings.agent_auto_diagnose {
                if let Some(ws) = workspace.as_ref().filter(|ws| ws.permission.can_run()) {
                    let changed = written_files(&results);
                    if !changed.is_empty() {
                        let _ = on_event.send(ChatEvent::Notice {
                            meta: event_meta.clone(),
                            message: format!("已修改 {} 个文件，正在运行项目诊断…", changed.len()),
                        });
                        match run_round_diagnostics(
                            &state,
                            ws,
                            &changed,
                            &session_id,
                            &settings,
                        )
                        .await
                        {
                            Ok(Some((report, block))) => {
                                // 触顶不再推送报告：空诊断的「通过」标签会误导用户，
                                // 用一条明确提示告诉用户自动复验已停止。
                                if report.parser == "exhausted" {
                                    let _ = on_event.send(ChatEvent::Notice {
                                        meta: event_meta.clone(),
                                        message: format!(
                                            "自动诊断已连续 {MAX_AUTO_DIAG_ATTEMPTS} 次未通过，已停止自动复验；可手动排查后继续"
                                        ),
                                    });
                                } else {
                                    let _ = on_event.send(ChatEvent::Diagnostics {
                                        meta: event_meta.clone(),
                                        report: report.clone(),
                                    });
                                }
                                diag_block = Some(block);
                            }
                            Ok(None) => {}
                            // 用户点了停止：必须原样上抛，不能把取消吞成一条提示。
                            Err(error) if matches!(error, AppError::Cancelled) => return Err(error),
                            Err(error) => {
                                let _ = on_event.send(ChatEvent::Notice {
                                    meta: event_meta.clone(),
                                    message: format!(
                                        "自动诊断未完成（不影响本轮修改）：{}",
                                        error.message()
                                    ),
                                });
                            }
                        }
                    }
                }
            }
            if let Some(array) = results.as_array() {
                if let Some(steps) = array
                    .iter()
                    .rev()
                    .filter(|item| item["name"].as_str() == Some("update_plan"))
                    .find_map(|item| item["result"]["steps"].as_array().cloned())
                {
                    let _ = on_event.send(ChatEvent::PlanUpdate {
                        meta: event_meta.clone(),
                        steps,
                    });
                }
            }
            if let Err(error) = persist_plan(&state, &session_id, &results).await {
                let _ = on_event.send(ChatEvent::Notice {
                    meta: event_meta.clone(),
                    message: format!("计划进度保存失败（不影响本轮执行）：{}", error.message()),
                });
            }
            // 入库保存「执行结果」而不是模型原始 calls：原始 calls 的字段是
            // function.arguments 字符串，前端 parseStoredCalls 读取 name/arguments/result，
            // 会话结束后卡片会变成「tool / — / —」且搜索来源无法点击。
            // results 是 execute_tools 的统一结构，与实时事件完全一致。
            let round_records = tool_results_for_storage(&results);
            if let Some(array) = round_records.as_array() {
                // round 用于跨轮恢复消息序列：同一轮的工具结果必须跟在同一条
                // assistant(tool_calls) 后面，否则严格后端会因顺序非法返回 400。
                for entry in array {
                    let mut entry = entry.clone();
                    entry["round"] = json!(round);
                    // 多轮工具调用共用 call_0 这类合成 id 时，入库必须带轮次前缀，
                    // 否则历史回灌会出现重复 tool_call_id，严格后端直接 400。
                    if let Some(id) = entry.get("id").and_then(|v| v.as_str()) {
                        entry["id"] = json!(format!("r{round}_{id}"));
                    }
                    tool_calls_accumulated.push(entry);
                }
            }
            tool_calls_record = Some(Value::Array(tool_calls_accumulated.clone()));
            // 内置协议下模型往往只输出工具块，正文为空；空 assistant 消息
            // 对部分本地后端是非法序列，直接跳过，工具结果仍由 user 消息承载。
            if !builtin_tools || !done.content.trim().is_empty() {
                current_messages.push(ChatMessage {
                    role: "assistant".into(),
                    content: done.content.clone(),
                    images: None,
                    // 内置协议下模型没声明过 tool_calls，回灌时不能凭空补这个字段。
                    tool_calls: (!builtin_tools).then(|| calls.clone()),
                    tool_call_id: None,
                });
            }
            if builtin_tools {
                let extras: Vec<String> = [diag_block.as_deref(), stall_block.as_deref(), failure_block.as_deref()]
                    .into_iter()
                    .flatten()
                    .map(str::to_string)
                    .collect();
                current_messages.push(ChatMessage::text(
                    "user",
                    builtin_results_payload(
                        &calls,
                        &results,
                        &extras,
                        force_finish || last_round,
                        false,
                    ),
                ));
            } else if let (Some(call_list), Some(result_list)) = (calls.as_array(), results.as_array()) {
                let call_count = call_list.len();
                for (index, (call, result)) in call_list.iter().zip(result_list.iter()).enumerate() {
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
                    let mut payload = result
                        .get("context")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| {
                            result.get("result").cloned().unwrap_or(Value::Null).to_string()
                        });
                    // 自动诊断结果附在最后一条工具消息上：位置与「写操作的工具输出」
                    // 连续，模型下一轮一定会读到，也不会破坏 tool_calls 的消息顺序。
                    if index + 1 == call_count {
                        if let Some(block) = diag_block.as_deref() {
                            payload.push_str("\n\n");
                            payload.push_str(block);
                        }
                        // 空转换策略提示附在最后一条工具消息上：和诊断块同一位置，
                        // 模型下一轮必读到，且不破坏 tool_calls→tool 的消息顺序。
                        if let Some(block) = stall_block.as_deref() {
                            payload.push_str("\n\n");
                            payload.push_str(block);
                        }
                        // 连续失败降级提示：同样只附最后一条，模型下一轮必读到。
                        if let Some(block) = failure_block.as_deref() {
                            payload.push_str("\n\n");
                            payload.push_str(block);
                        }
                    }
                    current_messages.push(ChatMessage {
                        role: "tool".into(),
                        content: payload,
                        images: None,
                        tool_calls: None,
                        tool_call_id: Some(call_id),
                    });
                }
            }
            // 结果已回灌：普通搜索只给一轮工具；Agent 模式保留工具，
            // 让模型可以继续读文件、改代码、跑命令验证。
            tools_delivered = !agent_enabled;
        }
        final_done.prompt_tokens = total_prompt_tokens;
        final_done.completion_tokens = total_completion_tokens;
        final_done.cached_tokens = total_cached_tokens;
        Ok::<ChatDone, AppError>(final_done)
    }
    .await;
    // 本轮生成已结束：停掉尾部刷出任务，再排空剩余 pending。顺序很重要——
    // 若让任务继续跑，它可能与我们下面的 take_all 争抢 pending，导致最后几个
    // token 被拆成两条事件或在 Done 之后才发出。先停任务，再一次性取走全部。
    flush_done.notify_one();
    let _ = flush_task.await;

    let (produced, produced_thinking, pending_text, pending_thinking, ttft_ms, ttft_total_ms, duration_ms) = {
        let mut state = sink
            .lock()
            .map_err(|_| AppError::Engine("流式状态锁异常".into()))?;
        let (pending_text, pending_thinking) = state.take_all();
        // 引擎侧首字：锚点在「引擎就绪 + 提示词组装完毕」之后，只含 prefill 与首字。
        let ttft = state.first_delta_at.and_then(|first| {
            state.created_at.map(|created| first.duration_since(created).as_millis() as i64)
        });
        // 端到端首字：从「用户按下发送」算起，含模型冷加载与提示词组装。
        // 这才是用户实际等的那段时间，也是与终端基准可比的口径。
        let ttft_total = state
            .first_delta_at
            .map(|first| first.duration_since(turn_started).as_millis() as i64);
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
            ttft_total,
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
        t.ttft_total_ms = ttft_total_ms;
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
                Some(turn_started.elapsed().as_millis() as i64),
            )
            .await
            {
                Ok(record) => record,
                Err(err) => {
                    let message = format!(
                        "回答已生成，但保存失败：{}。请刷新会话查看。",
                        err.message()
                    );
                    // P3.2 B1：持久化失败 → failed（仅任务场景）。
                    let _ = write_task_terminal(
                        is_task,
                        &state.db,
                        &session_id,
                        &turn_id,
                        crate::infra::task::Transition::Fail {
                            turn_id: turn_id.clone(),
                            reason: Some("assistant_persist_failed".into()),
                        },
                        &task_terminal,
                    )
                    .await;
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
            // P3.2 B1：save_assistant 成功后、Done 事件前写 completed（仅任务场景）。
            // completed 仅代表本 turn 正常完成，不代表任务目标永久完成。
            if let Err(err) = write_task_terminal(
                is_task,
                &state.db,
                &session_id,
                &turn_id,
                crate::infra::task::Transition::Complete { turn_id: turn_id.clone() },
                &task_terminal,
            )
            .await
            {
                // 状态落库失败不假装成功：改发 Error 事件，让前端不进入完成态。
                let msg = format!("回复已生成但任务状态保存失败：{}", err.message());
                let _ = on_event.send(ChatEvent::Error {
                    meta: event_meta.clone(),
                    message: msg.clone(),
                    partial: final_content,
                });
                record_trace(
                    trace_base.clone(),
                    done.prompt_tokens,
                    done.completion_tokens,
                    thinking_chars,
                    "error",
                    Some(msg),
                );
                return Ok(());
            }
            // P3.2 B2：任务完成事件（状态已落库为 completed）。
            activity
                .record(
                    crate::infra::activity::event_type::TASK_COMPLETED,
                    "任务已完成",
                    "",
                    crate::infra::activity::status::SUCCESS,
                    json!({
                        "turnId": turn_id,
                        "durationMs": turn_started.elapsed().as_millis() as i64,
                        "promptTokens": done.prompt_tokens,
                        "completionTokens": done.completion_tokens,
                    }),
                )
                .await;
            let _ = on_event.send(ChatEvent::Done {
                meta: event_meta.clone(),
                message: record,
                prompt_tokens: done.prompt_tokens,
                completion_tokens: done.completion_tokens,
                cached_tokens: done.cached_tokens,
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
            // 即使正文为空，只要本轮已经执行过工具就必须落库：工具轨迹保存在
            // tool_calls_json 里，丢掉它意味着「继续执行」无法从已读的文件续跑。
            let has_tool_trail = tool_calls_record
                .as_ref()
                .and_then(|v| v.as_array())
                .is_some_and(|items| !items.is_empty());
            let record = if produced.trim().is_empty() && !has_tool_trail {
                None
            } else {
                // 落库失败不能静默吞掉：这段回答只在当前气泡里可见，刷新会话后
                // 整段消失，用户会以为白跑了。至少要写进日志供排查。
                match save_assistant(
                    &state,
                    &session_id,
                    produced,
                    (!produced_thinking.is_empty()).then_some(produced_thinking),
                    tool_calls_record,
                    None,
                    None,
                    reply_model.clone(),
                    Some(turn_started.elapsed().as_millis() as i64),
                )
                .await
                {
                    Ok(record) => Some(record),
                    Err(save_err) => {
                        log::warn!("取消轮次的助手消息落库失败: {}", save_err.message());
                        None
                    }
                }
            };
            // P3.2 B1：Cancelled 事件前写 cancelled（仅任务场景）。
            let _ = write_task_terminal(
                is_task,
                &state.db,
                &session_id,
                &turn_id,
                crate::infra::task::Transition::Cancel {
                    turn_id: turn_id.clone(),
                    reason: Some("user_cancelled".into()),
                },
                &task_terminal,
            )
            .await;
            // P3.2 B2：任务取消事件。
            activity
                .record(
                    crate::infra::activity::event_type::TASK_CANCELLED,
                    "任务已取消",
                    "",
                    crate::infra::activity::status::INFO,
                    json!({
                        "turnId": turn_id,
                        "durationMs": turn_started.elapsed().as_millis() as i64,
                    }),
                )
                .await;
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
            let has_tool_trail = tool_calls_record
                .as_ref()
                .and_then(|v| v.as_array())
                .is_some_and(|items| !items.is_empty());
            // 落库失败必须让用户看到：Error 事件带着 partial，界面上这段回答
            // 还在，但刷新会话后整段消失。没有提示的话用户会以为模型白答了。
            let mut save_failed: Option<String> = None;
            if !produced.trim().is_empty() || has_tool_trail {
                if let Err(save_err) = save_assistant(
                    &state,
                    &session_id,
                    produced.clone(),
                    (!produced_thinking.is_empty()).then_some(produced_thinking),
                    tool_calls_record,
                    None,
                    None,
                    reply_model.clone(),
                    Some(turn_started.elapsed().as_millis() as i64),
                )
                .await
                {
                    log::warn!("错误轮次的助手消息落库失败: {}", save_err.message());
                    save_failed = Some(save_err.message());
                }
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
            // 兜底：预检估算可能低估某些后端的 tokenizer，错误仍穿透到引擎时
            // 必须翻译成可行动提示，绝不能把 llama.cpp 的裸 HTTP 400 展示给用户。
            let display_message = if context_budget::is_context_overflow_error(&error_message) {
                log::warn!(
                    "引擎回报上下文超限（预检未拦住）：session={session_id} backend={backend} error={}",
                    error_message.chars().take(300).collect::<String>()
                );
                context_budget::friendly_context_error(Some(&budget_report), &backend)
            } else {
                display_message
            };
            let display_message = match save_failed {
                Some(reason) => format!("{display_message}\n\n（回答未保存：{reason}，刷新会话后可能丢失）"),
                None => display_message,
            };
            // P3.2 B1：Error 事件前写 failed（仅任务场景）。
            let _ = write_task_terminal(
                is_task,
                &state.db,
                &session_id,
                &turn_id,
                crate::infra::task::Transition::Fail {
                    turn_id: turn_id.clone(),
                    reason: Some(error_message.clone()),
                },
                &task_terminal,
            )
            .await;
            // P3.2 B2：任务失败事件（带可理解的错误摘要）。
            activity
                .record(
                    crate::infra::activity::event_type::TASK_FAILED,
                    "任务失败",
                    &display_message,
                    crate::infra::activity::status::ERROR,
                    json!({
                        "turnId": turn_id,
                        "durationMs": turn_started.elapsed().as_millis() as i64,
                        "error": error_message,
                    }),
                )
                .await;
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
const SUMMARY_PROMPT: &str = "你负责把一段对话历史压缩成可供后续对话继续使用的结构化摘要。

严格按以下六个小节输出，每节用 `- ` 列条目，没有内容就写 `- 无`：
【目标】用户要达成的最终目标与验收标准。
【关键事实】已确认的事实、用户偏好、技术选型与约束。
【已改动】改过哪些文件、关键函数、做了什么（保留具体路径与符号名）。
【已验证】跑过哪些检查/测试，结果如何；失败的错误原文保留一行。
【未决问题】尚未解决的问题、待办、下次应从哪里继续。
【关键路径】后续最可能用到的文件路径、命令、配置项。

要求：
1. 优先保留具体信息（路径、符号名、错误文本、命令），不要泛化为「修复了问题」；
2. 删除寒暄与重复表述，但不要删掉看似琐碎却可能影响后续判断的细节；
3. 只输出这六节摘要正文，不要添加额外解释。";

/// 单条消息进摘要前保留的最大字符数。放宽到 2000：编译错误与 diff 在尾部，
/// 旧值 600 会把关键错误信息挡在摘要之外。
const SUMMARY_MESSAGE_CHARS: usize = 2000;
/// 单次参与摘要的消息条数上限（优先最近的旧消息）。
const SUMMARY_MESSAGE_LIMIT: usize = 40;
/// 摘要输出上限：结构化六节需要更多预算，1024 token 常常装不下路径与错误原文。
const SUMMARY_MAX_TOKENS: u32 = 2048;

/// 把待压缩的旧消息拼成摘要转录。
///
/// 从新到旧填充预算：窗口吃紧时优先保住最近发生过的事（Agent 当前进度、
/// 最近一次工具结果与错误原文），再按时间正序拼回，保证摘要读起来连贯。
/// 工具轮次会额外写成 `[工具:名称 → 结果摘要]`，让六节摘要能记录「做过什么」。
fn build_compression_transcript(older: &[MessageRecord], budget: u64) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut used_tokens = 0u64;
    for message in older.iter().rev() {
        let text = sanitize_history_text(&message.content);
        let text = text.trim();
        let role = if message.role == "user" { "用户" } else { "助手" };
        let mut line = if text.is_empty() {
            String::new()
        } else {
            format!("{role}：{}\n\n", truncate_chars(text, SUMMARY_MESSAGE_CHARS))
        };
        if let Some(raw) = message.tool_calls_json.as_deref() {
            if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) {
                for item in items {
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            item.get("function").and_then(|f| f.get("name")).and_then(|v| v.as_str())
                        })
                        .unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    let result = item.get("result").and_then(|v| v.as_str()).unwrap_or("");
                    let detail = if result.is_empty() {
                        String::new()
                    } else {
                        format!(" → {}", truncate_chars(result, 200))
                    };
                    line.push_str(&format!("[工具:{name}{detail}]\n"));
                }
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        let cost = context_budget::estimate_text_tokens(&line);
        if used_tokens.saturating_add(cost) > budget {
            break;
        }
        used_tokens += cost;
        lines.push(line);
    }
    lines.reverse();
    lines.concat()
}

/// 压缩会话上下文的核心实现，供手动压缩命令与「请求前自动压缩」共用。
///
/// 非破坏性：原始消息完整保留在数据库；摘要写入 kv（session.summary:<id>），
/// 由 chat_send 在组装上下文时用它替换 cutoff 之前的消息。
///
/// P1 加固：
/// - 转录按当前模型窗口预留输出与安全余量后截断，避免「压缩请求本身」再次溢出；
/// - 转录纳入工具轮次（调用名 + 结果摘要），保住 Agent 执行状态；
/// - 转录从新到旧填充、再按时间正序拼回，窗口紧张时保留最近的旧消息。
/// 返回 None 表示消息太少或没有新增可压缩内容（不是错误）。
async fn compact_session_context(
    state: &AppState,
    session_id: &str,
    keep_recent: usize,
    background: bool,
) -> AppResult<Option<ChatSummaryRecord>> {
    let keep = keep_recent.clamp(4, 200);
    let sid = session_id.to_string();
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

    // 转录预算：窗口 - 摘要输出预留 - 安全余量 - 提示词自身 - 少量余量。
    // 窗口未知时退化为旧的固定上限（40 条 × 2000 字符）。
    let status = state.engine.status();
    let window = context_budget::resolve_window(&status, 0);
    let (reserve, safety) =
        context_budget::reserve_for_output(window.tokens, SUMMARY_MAX_TOKENS, false);
    let prompt_overhead = context_budget::estimate_text_tokens(SUMMARY_PROMPT) + 256;
    let transcript_budget = if window.tokens > 0 {
        window
            .tokens
            .saturating_sub(reserve)
            .saturating_sub(safety)
            .saturating_sub(prompt_overhead)
            .min(SUMMARY_MESSAGE_LIMIT as u64 * SUMMARY_MESSAGE_CHARS as u64)
    } else {
        SUMMARY_MESSAGE_LIMIT as u64 * SUMMARY_MESSAGE_CHARS as u64
    };

    let transcript = build_compression_transcript(&input.older, transcript_budget);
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
        .filter(|text| !text.is_empty())
        .map(|text| truncate_chars(text, SUMMARY_MESSAGE_CHARS));
    let prompt = match previous_summary {
        Some(prev) => format!(
            "{SUMMARY_PROMPT}\n\n此前摘要：\n{prev}\n\n需要合并压缩的新对话：\n{transcript}"
        ),
        None => format!("{SUMMARY_PROMPT}\n\n需要压缩的对话：\n{transcript}"),
    };

    // 后台自动压缩绝不能排在下一条用户消息前面抢推理槽：拿不到就跳过，
    // 下次水位检查再试。用户手动点压缩（background=false）才排队等待。
    let _guard = if background {
        match state.engine.acquire_chat_try() {
            Some(guard) => guard,
            None => {
                log::debug!("跳过后台压缩：推理槽位正忙（用户消息优先）");
                return Ok(None);
            }
        }
    } else {
        state.engine.acquire_chat().await
    };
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
        version: crate::types::CHAT_SUMMARY_VERSION,
    };
    let record_for_db = record.clone();
    // session_id 是 &str，clone() 仍是借用；闭环必须拥有 String 才能穿过 'static 边界。
    let sid = session_id.to_string();
    let db = state.db.clone();
    db::call(&db, move |conn| store::set_chat_summary(conn, &sid, &record_for_db)).await?;
    Ok(Some(record))
}

/// 压缩会话上下文（手动入口）：把「最近 keep_recent 条」之前的消息交给当前模型生成摘要。
///
/// 非破坏性：原始消息完整保留在数据库；摘要写入 kv（session.summary:<id>），
/// 由 chat_send 在组装上下文时用它替换 cutoff 之前的消息。
/// 返回 None 表示消息太少或没有新增可压缩内容（不是错误）。
#[tauri::command]
pub async fn chat_compress(
    state: State<'_, AppState>,
    session_id: String,
    keep_recent: Option<u32>,
    background: Option<bool>,
) -> AppResult<Option<ChatSummaryRecord>> {
    // 至少保留最近 4 条，避免把正在进行的问答也摘要掉。
    let keep = keep_recent.unwrap_or(12).clamp(4, 200) as usize;
    compact_session_context(&state, &session_id, keep, background.unwrap_or(false)).await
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

/// 读取会话持久化的 Agent 任务计划步骤（切换会话/刷新页面后实时任务栏可恢复）。
#[tauri::command]
pub async fn chat_plan_get(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Vec<Value>> {
    Ok(load_plan(&state, &session_id).await.unwrap_or_default())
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

/// P3.2 B1：在终态分支写任务状态并置位守卫的 terminal 标志。
/// 只在 is_task 时生效；写库失败返回 Err（不假装成功），由调用方决定如何回灌。
async fn write_task_terminal(
    is_task: bool,
    db: &crate::infra::db::Db,
    session_id: &str,
    turn_id: &str,
    tr: crate::infra::task::Transition,
    terminal: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> AppResult<()> {
    if !is_task {
        return Ok(());
    }
    let sid = session_id.to_string();
    crate::infra::db::call(db, move |conn| {
        crate::infra::task::transition(conn, &sid, &tr).map(|_| ())
    })
    .await?;
    // 仅在状态真正落库成功后置位，守卫 Drop 才不会误写 failed。
    terminal.store(true, Ordering::SeqCst);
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
    elapsed_ms: Option<i64>,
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
        elapsed_ms,
    };
    let db = state.db.clone();
    let insert = record.clone();
    db::call(&db, move |conn| store::insert_message(conn, &insert)).await?;
    let _ = prompt_tokens;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::{add_usage, agent_tool_defs, build_compression_transcript, calls_mutate_workspace, allowed_tool_names, approval_category, approval_payload, builtin_allowed_names, builtin_results_payload, builtin_tool_prompt, build_rag_block, build_system_prompt, build_workspace_refs_block, clean_generated_title, count_round_failures, detect_tool_stall, eval_arithmetic, exec_tool, execute_tools, failure_streak_hint, format_number, has_tool_calls, history_images_for_message, is_fs_tool, is_read_only_tool, is_retryable_engine_error, merge_workspace_refs,
    build_inferred_records, build_precise_record, capture_states_sync, needs_inference, precise_targets, PreciseTarget, needs_tool_intent_nudge, normalize_json_for_signature, normalize_tool_name, parse_builtin_tool_calls, parse_ref_range, parse_tool_arguments, plan_block, record_tool_finished, record_tool_started, repair_json_loose, response_is_corrupted, restore_tool_context, restore_tool_rounds, sanitize_history_text, select_history_images, subagent_tool_defs, tool_call_target, tool_defs, tool_args_example, tool_display_label, tool_results_for_storage, tool_round_signature, trim_history_to_soft_limit, validate_tool_args, vision_input_error, web_search_tool_def, AgentPermission, ChatEvent, ChatEventMeta, FAILURE_STREAK_HARD_LIMIT, FAILURE_STREAK_LIMIT, HistoryImageBudget, Workspace, HISTORY_IMAGE_MAX_BYTES};
    use crate::engine::adapter::{CancelToken, ChatDone, ChatMessage, ChatReq, EngineAdapter};
    use crate::engine::context_budget::{self, BudgetAction, WindowInfo};
    use crate::error::AppError;
    use crate::infra::file_changes as fc;
    use crate::types::{ChatSummaryRecord, MessageRecord};
    use serde_json::json;

    /// 流式重试判定：连接类与 5xx 可重试；4xx、上下文超限、取消不可重试。
    #[test]
    fn retryable_engine_error_classifies_transient_failures() {
        let transient = [
            "本地模型 连接失败：本地推理服务未响应。原始错误: Connection refused",
            "本地模型 连接超时：本地推理服务响应过慢。原始错误: timed out",
            "OpenAI Compatible 返回 HTTP 503 Service Unavailable",
            "Ollama 流式响应超时（60秒未收到数据），已中止",
            "HTTP 502 Bad Gateway",
        ];
        for message in transient {
            assert!(
                is_retryable_engine_error(&AppError::Engine(message.into())),
                "应判定为可重试: {message}"
            );
        }
        let permanent = [
            "HTTP 400: context length exceeded",
            "HTTP 404 Not Found: model not found",
            "HTTP 422 Unprocessable Entity",
            "上下文超限，请压缩或新建会话",
            "引擎错误: 尚未选择模型，请先加载模型",
        ];
        for message in permanent {
            assert!(
                !is_retryable_engine_error(&AppError::Engine(message.into())),
                "不应判定为可重试: {message}"
            );
        }
        assert!(!is_retryable_engine_error(&AppError::Cancelled));
        assert!(!is_retryable_engine_error(&AppError::Db("x".into())));
    }

    // ===== P3.2 B2：Activity 事件采集 =====

    /// 造一个已迁移的内存库 + 一个任务会话，返回 (Db, session_id)。
    fn activity_env() -> (crate::infra::db::Db, String) {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::infra::migrations::run(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json, is_task, goal, status, \
             status_updated_at) VALUES('task-1','任务',1,1,'{}',1,'做点什么','pending',1)",
            [],
        )
        .unwrap();
        (std::sync::Arc::new(std::sync::Mutex::new(conn)), "task-1".to_string())
    }

    fn recorder(db: &crate::infra::db::Db) -> crate::infra::activity::ActivityRecorder {
        crate::infra::activity::ActivityRecorder::new(
            Some(db.clone()),
            "task-1".to_string(),
            "turn-1".to_string(),
            None,
        )
    }

    fn file_recorder(db: &crate::infra::db::Db) -> crate::infra::file_changes::FileChangeRecorder {
        crate::infra::file_changes::FileChangeRecorder::new(
            Some(db.clone()),
            "task-1".to_string(),
            "turn-1".to_string(),
            None,
        )
    }

    fn file_change_rows(db: &crate::infra::db::Db) -> Vec<(String, String, String, Option<String>, Option<String>, String)> {
        let conn = db.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT file_path, operation, confidence, before_hash, after_hash, source_name \
                      FROM file_changes WHERE session_id='task-1' ORDER BY rowid")
            .unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    fn read_events(db: &crate::infra::db::Db) -> Vec<(String, String, String)> {
        let conn = db.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT event_type, title, status FROM task_activities WHERE session_id='task-1' ORDER BY rowid")
            .unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    /// 构造一个带自动批准关闭的审批上下文，用于测试 await_approval 的持久化行为。
    fn approval_ctx<'a>(
        db: &'a crate::infra::db::Db,
        approvals: &'a crate::state::ApprovalBroker,
        channel: &'a tauri::ipc::Channel<ChatEvent>,
        meta: &'a ChatEventMeta,
        activity: &'a crate::infra::activity::ActivityRecorder,
        timeout_secs: u64,
    ) -> super::ApprovalContext<'a> {
        super::ApprovalContext {
            approvals,
            channel,
            meta,
            session_id: "task-1",
            // 审批持久化测试不耦合 B1 任务状态机（状态写入需 active_turn_id）。
            task_db: None,
            approval_db: db.clone(),
            activity: Some(activity),
            file_changes: None,
            auto_approve: false,
            timeout_secs,
            engine: None,
            subagent_engine: None,
        }
    }

    fn approval_rows(db: &crate::infra::db::Db) -> Vec<(String, String, Option<String>)> {
        let conn = db.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT tool_name, status, decision FROM approvals ORDER BY rowid")
            .unwrap();
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    }

    #[tokio::test]
    async fn approval_request_is_persisted_before_waiting_and_decision_after() {
        let (db, _session) = activity_env();
        let activity = recorder(&db);
        let approvals = crate::state::ApprovalBroker::new();
        let meta = ChatEventMeta {
            request_id: "req-1".into(),
            session_id: "task-1".into(),
            turn_id: "turn-1".into(),
        };
        let channel: tauri::ipc::Channel<ChatEvent> =
            tauri::ipc::Channel::new(|_| Ok(()));
        let args = json!({ "path": "src/main.rs", "content": "x" });
        let ctx = approval_ctx(&db, &approvals, &channel, &meta, &activity, 30);

        // 一边等待审批，一边轮询审批请求是否已落库（证明"先持久化再等待"），
        // 落库后模拟用户批准（IPC 会先持久化决策再 respond）。
        let cancel = CancelToken::new();
        let waiting = super::await_approval(&ctx, "write_file", &args, &cancel);
        let responder = async {
            let mut found = false;
            for _ in 0..100 {
                let rows = approval_rows(&db);
                if rows.iter().any(|r| r.0 == "write_file" && r.1 == "pending") {
                    found = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert!(found, "等待期间审批请求必须先持久化");

            let aid: String = {
                let conn = db.lock().unwrap();
                conn.query_row("SELECT approval_id FROM approvals WHERE status='pending'", [], |r| r.get(0))
                    .unwrap()
            };
            {
                let conn = db.lock().unwrap();
                assert!(crate::infra::approval::decide(
                    &conn,
                    &aid,
                    crate::types::ApprovalStatus::Approved,
                    crate::infra::approval::decision::ALLOW,
                    None,
                    crate::infra::fsutil::now_ms(),
                )
                .unwrap());
            }
            assert!(approvals.respond(&aid, crate::state::ApprovalDecision::Allow));
        };
        let (outcome, ()) = tokio::join!(waiting, responder);
        let outcome = outcome.unwrap();
        assert!(outcome.is_none(), "批准应放行工具");

        // 决策后终态落库：approved + allow。
        let rows = approval_rows(&db);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, "approved");
        assert_eq!(rows[0].2.as_deref(), Some("allow"));
    }

    #[tokio::test]
    async fn approval_cancel_is_persisted_as_cancelled_and_denies() {
        let (db, _session) = activity_env();
        let activity = recorder(&db);
        let approvals = crate::state::ApprovalBroker::new();
        let meta = ChatEventMeta {
            request_id: "req-2".into(),
            session_id: "task-1".into(),
            turn_id: "turn-2".into(),
        };
        let channel: tauri::ipc::Channel<ChatEvent> =
            tauri::ipc::Channel::new(|_| Ok(()));
        let ctx = approval_ctx(&db, &approvals, &channel, &meta, &activity, 30);
        // timeout_secs clamp 下限 30，无法在测试里等 30 秒；直接用已取消的 token 模拟"结束等待"。
        let cancel = CancelToken::new();
        cancel.cancel();
        let result = super::await_approval(&ctx, "run_command", &json!({"command":"ls"}), &cancel).await;
        assert!(result.is_err(), "任务取消应返回 Cancelled，绝不放行");
        let rows = approval_rows(&db);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, "cancelled", "取消的审批应落库为 cancelled");
        assert_eq!(rows[0].2.as_deref(), Some("cancel"));
    }

    #[tokio::test]
    async fn approval_request_persist_failure_never_allows() {
        // approval_db 指向一个 approvals 表被删除的库 → 持久化必然失败。
        let (db, _session) = activity_env();
        {
            let conn = db.lock().unwrap();
            conn.execute("DROP TABLE approvals", []).unwrap();
        }
        let activity = recorder(&db);
        let approvals = crate::state::ApprovalBroker::new();
        let meta = ChatEventMeta {
            request_id: "req-3".into(),
            session_id: "task-1".into(),
            turn_id: "turn-3".into(),
        };
        let channel: tauri::ipc::Channel<ChatEvent> =
            tauri::ipc::Channel::new(|_| Ok(()));
        let ctx = approval_ctx(&db, &approvals, &channel, &meta, &activity, 30);
        let cancel = CancelToken::new();
        let result = super::await_approval(&ctx, "write_file", &json!({"path":"a"}), &cancel).await;
        assert!(result.is_err(), "审批请求持久化失败必须返回错误，绝不放行");
    }

    #[test]
    fn precise_targets_cover_all_file_write_tools() {
        // 覆盖 write/edit/delete/move/copy/apply_patch 的路径语义。
        let targets = precise_targets("write_file", &json!({"path": "a.rs"}));
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].file_path, "a.rs");
        assert_eq!(targets[0].operation, None); // created/modified 由前置状态决定

        let targets = precise_targets("delete_file", &json!({"path": "a.rs"}));
        assert_eq!(targets[0].operation, Some(fc::operation::DELETED));

        let mv = precise_targets("move_file", &json!({"from": "a.rs", "to": "b.rs"}));
        assert_eq!(mv[0].file_path, "b.rs");
        assert_eq!(mv[0].old_path.as_deref(), Some("a.rs"));
        assert_eq!(mv[0].before_path, "a.rs"); // 移动前看源
        assert_eq!(mv[0].operation, Some(fc::operation::MOVED));

        let cp = precise_targets("copy_file", &json!({"from": "a.rs", "to": "b.rs"}));
        assert_eq!(cp[0].before_path, "b.rs"); // 复制前看目标
        assert_eq!(cp[0].operation, Some(fc::operation::COPIED));

        let patch = precise_targets(
            "apply_patch",
            &json!({"patches": [
                {"path": "x.rs", "edits": []},
                {"path": "y.rs", "content": "new"}
            ]}),
        );
        assert_eq!(patch.len(), 2);
        assert_eq!(patch[0].file_path, "x.rs");
        assert_eq!(patch[1].file_path, "y.rs");

        assert!(precise_targets("read_file", &json!({"path": "a.rs"})).is_empty());
        assert!(needs_inference("run_command"));
        assert!(needs_inference("mcp__fs__write"));
        assert!(!needs_inference("write_file"));
    }

    #[test]
    fn precise_record_distinguishes_created_modified_and_failed_ops() {
        let dir = std::env::temp_dir().join(format!("b4-precise-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = PreciseTarget {
            file_path: "a.txt".into(),
            old_path: None,
            before_path: "a.txt".into(),
            after_path: "a.txt".into(),
            operation: None,
        };
        let before = capture_states_sync(None, &[target.before_path.clone()]);
        assert_eq!(before[0], fc::FileHashState::Missing);
        let created = build_precise_record(&target, before[0].clone(), fc::FileHashState::Hashed("h1".into()), "write_file", 1).unwrap();
        assert_eq!(created.operation, fc::operation::CREATED);
        assert!(created.before_hash.is_none());
        assert_eq!(created.after_hash.as_deref(), Some("h1"));

        let modified = build_precise_record(&target, fc::FileHashState::Hashed("h1".into()), fc::FileHashState::Hashed("h2".into()), "write_file", 2).unwrap();
        assert_eq!(modified.operation, fc::operation::MODIFIED);
        assert_eq!(modified.before_hash.as_deref(), Some("h1"));
        assert_eq!(modified.after_hash.as_deref(), Some("h2"));

        // 操作后不存在且无读取错误 → 不伪造记录（操作失败）。
        let failed = build_precise_record(&target, fc::FileHashState::Missing, fc::FileHashState::Missing, "write_file", 3);
        assert!(failed.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_file_precise_change_is_persisted_with_real_content_hash() {
        let (db, _session) = activity_env();
        let dir = std::env::temp_dir().join(format!("b4-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let ws = test_workspace(&dir, AgentPermission::Full);
        let channel: tauri::ipc::Channel<ChatEvent> = tauri::ipc::Channel::new(|_| Ok(()));
        let approvals = crate::state::ApprovalBroker::new();
        let activity = recorder(&db);
        let file_rec = file_recorder(&db);
        let meta = ChatEventMeta {
            request_id: "r1".into(),
            session_id: "task-1".into(),
            turn_id: "turn-1".into(),
        };
        let ctx = super::ApprovalContext {
            approvals: &approvals,
            channel: &channel,
            meta: &meta,
            session_id: "task-1",
            task_db: None,
            approval_db: db.clone(),
            activity: Some(&activity),
            file_changes: Some(&file_rec),
            auto_approve: true,
            timeout_secs: 30,
            engine: None,
            subagent_engine: None,
        };
        let calls = json!([{
            "id": "w1",
            "function": { "name": "write_file", "arguments": "{\"path\":\"a.txt\",\"content\":\"hello\"}" }
        }]);
        let allowed = allowed_tool_names(&Some(json!([{"function":{"name":"write_file"}}])));
        let results = super::execute_tools_with_context(
            &calls, &reqwest::Client::new(), &crate::types::AppSettings::default(),
            &allowed, Some(&ws), &CancelToken::new(), Some(&ctx), None, Some("task-1"),
        ).await.unwrap();
        assert!(results[0]["result"]["error"].is_null(), "写入应成功: {}", results[0]);

        let rows = file_change_rows(&db);
        assert_eq!(rows.len(), 1, "应落一条精确变更");
        assert_eq!(rows[0].0, "a.txt");
        assert_eq!(rows[0].1, fc::operation::CREATED);
        assert_eq!(rows[0].2, fc::confidence::EXACT);
        assert!(rows[0].3.is_none(), "创建前文件不存在");
        // hello 的内容 hash
        assert_eq!(rows[0].4.as_deref(), Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"));

        // Activity 时间线也应有 file_created 事件，且不重复制造。
        let events = read_events(&db);
        assert_eq!(events.iter().filter(|e| e.0 == "file_created").count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failed_file_tool_produces_no_fake_change_record() {
        let (db, _session) = activity_env();
        let dir = std::env::temp_dir().join(format!("b4-fail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let ws = test_workspace(&dir, AgentPermission::Full);
        let channel: tauri::ipc::Channel<ChatEvent> = tauri::ipc::Channel::new(|_| Ok(()));
        let approvals = crate::state::ApprovalBroker::new();
        let activity = recorder(&db);
        let file_rec = file_recorder(&db);
        let meta = ChatEventMeta { request_id: "r2".into(), session_id: "task-1".into(), turn_id: "turn-1".into() };
        let ctx = super::ApprovalContext {
            approvals: &approvals, channel: &channel, meta: &meta, session_id: "task-1",
            task_db: None, approval_db: db.clone(), activity: Some(&activity), file_changes: Some(&file_rec),
            auto_approve: true, timeout_secs: 30, engine: None, subagent_engine: None,
        };
        // 越界路径 .. → workspace.resolve 失败 → write_file 返回 error，不应落变更记录。
        let calls = json!([{
            "id": "w1", "function": { "name": "write_file", "arguments": "{\"path\":\"../escape.txt\",\"content\":\"x\"}" }
        }]);
        let allowed = allowed_tool_names(&Some(json!([{"function":{"name":"write_file"}}])));
        let results = super::execute_tools_with_context(
            &calls, &reqwest::Client::new(), &crate::types::AppSettings::default(),
            &allowed, Some(&ws), &CancelToken::new(), Some(&ctx), None, Some("task-1"),
        ).await.unwrap();
        assert!(!results[0]["result"]["error"].is_null(), "越界写入应失败");
        let rows = file_change_rows(&db);
        assert!(rows.is_empty(), "失败操作不得伪造成功变更记录，实际 {} 条", rows.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tool_start_and_finish_events_are_paired() {
        let (db, _session) = activity_env();
        let activity = recorder(&db);
        let args = json!({ "path": "src/main.rs" });
        record_tool_started(Some(&activity), "read_file", "call-1", &args).await;
        record_tool_finished(
            Some(&activity),
            "read_file",
            "call-1",
            &json!({ "path": "src/main.rs" }),
            12,
        )
        .await;

        let events = read_events(&db);
        assert_eq!(events.len(), 2, "工具开始与结束必须成对出现");
        assert_eq!(events[0].0, "tool_call_started");
        assert_eq!(events[1].0, "tool_call_succeeded");
        assert!(events[0].1.contains("读取文件"), "标题应使用工具显示名：{}", events[0].1);

        // callId 必须一致，配对关系可被校验。
        let conn = db.lock().unwrap();
        let ids: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT metadata_json FROM task_activities ORDER BY rowid")
                .unwrap();
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap();
            rows.map(|r| {
                let value: serde_json::Value = serde_json::from_str(&r.unwrap()).unwrap();
                value["callId"].as_str().unwrap_or_default().to_string()
            })
            .collect()
        };
        assert_eq!(ids, vec!["call-1".to_string(), "call-1".to_string()]);
    }

    #[tokio::test]
    async fn tool_failure_event_is_recorded_with_error_summary() {
        let (db, _session) = activity_env();
        let activity = recorder(&db);
        record_tool_started(Some(&activity), "write_file", "call-2", &json!({})).await;
        record_tool_finished(
            Some(&activity),
            "write_file",
            "call-2",
            &json!({ "error": "工作区未设置" }),
            3,
        )
        .await;

        let events = read_events(&db);
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].0, "tool_call_failed");
        assert_eq!(events[1].2, "error");

        let conn = db.lock().unwrap();
        let detail: String = conn
            .query_row(
                "SELECT detail FROM task_activities WHERE event_type='tool_call_failed'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(detail.contains("工作区未设置"), "失败事件必须带可读错误摘要：{detail}");
    }

    #[tokio::test]
    async fn task_terminal_events_are_recorded_for_all_three_outcomes() {
        for (event_type, status) in [
            ("task_completed", "success"),
            ("task_failed", "error"),
            ("task_cancelled", "info"),
        ] {
            let (db, _session) = activity_env();
            let activity = recorder(&db);
            activity
                .record(
                    event_type,
                    "终态",
                    "",
                    status,
                    json!({ "turnId": "turn-1" }),
                )
                .await;
            let events = read_events(&db);
            assert_eq!(events.len(), 1, "{event_type} 必须被记录");
            assert_eq!(events[0].0, event_type);
            assert_eq!(events[0].2, status);

            // turn_id 必须关联到正确的执行轮次。
            let conn = db.lock().unwrap();
            let turn: Option<String> = conn
                .query_row(
                    "SELECT turn_id FROM task_activities WHERE event_type=?1",
                    [event_type],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(turn.as_deref(), Some("turn-1"));
        }
    }

    #[tokio::test]
    async fn activity_is_not_written_for_normal_session() {
        let (db, _session) = activity_env();
        // 普通会话：记录器没有 db —— 写入全程空操作。
        let activity = crate::infra::activity::ActivityRecorder::new(
            None,
            "normal-session".to_string(),
            "turn-1".to_string(),
            None,
        );
        assert!(!activity.enabled());
        activity
            .record("task_started", "任务开始执行", "", "running", json!({}))
            .await;
        let conn = db.lock().unwrap();
        let count: i64 = conn
            .query_row("SELECT count(*) FROM task_activities", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "普通会话不得产生 Activity 记录");
    }

    #[tokio::test]
    async fn real_tool_execution_records_start_and_finish_activity() {
        let (db, _session) = activity_env();
        let activity = recorder(&db);
        let meta = ChatEventMeta {
            request_id: "req-1".into(),
            session_id: "task-1".into(),
            turn_id: "turn-1".into(),
        };
        // 真实执行链路需要一个事件通道；测试里用空实现即可（不关心前端推送）。
        let channel: tauri::ipc::Channel<ChatEvent> = tauri::ipc::Channel::new(|_| Ok(()));
        let approvals = crate::state::ApprovalBroker::new();
        let ctx = super::ApprovalContext {
            approvals: &approvals,
            channel: &channel,
            meta: &meta,
            session_id: "task-1",
            task_db: Some(db.clone()),
            approval_db: db.clone(),
            activity: Some(&activity),
            file_changes: None,
            auto_approve: true,
            timeout_secs: 30,
            engine: None,
            subagent_engine: None,
        };

        // 一次成功（get_time）+ 一次失败（calculate 表达式非法）。
        let calls = json!([
            { "id": "ok", "function": { "name": "get_time", "arguments": "{}" } },
            { "id": "bad", "function": { "name": "calculate", "arguments": "{\"expression\":\"1+\"}" } },
        ]);
        let allowed = allowed_tool_names(&Some(json!([
            { "function": { "name": "get_time" } },
            { "function": { "name": "calculate" } },
        ])));
        let results = super::execute_tools_with_context(
            &calls,
            &reqwest::Client::new(),
            &crate::types::AppSettings::default(),
            &allowed,
            None,
            &CancelToken::new(),
            Some(&ctx),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(results.as_array().unwrap().len(), 2);

        let events = read_events(&db);
        // 成功的工具：开始 + 成功结束；失败的工具：开始 + 失败结束。
        // 只读工具是并发执行的，因此开始事件会先成批出现，断言按类型配对而非固定顺序。
        assert_eq!(events.len(), 4, "两个工具各应有一对开始/结束事件：{events:?}");
        assert_eq!(
            events.iter().filter(|e| e.0 == "tool_call_started").count(),
            2,
            "每个工具都应有开始事件"
        );
        assert_eq!(
            events.iter().filter(|e| e.0 == "tool_call_succeeded").count(),
            1,
            "成功工具应有成功结束事件"
        );
        assert_eq!(
            events.iter().filter(|e| e.0 == "tool_call_failed").count(),
            1,
            "失败工具应有失败结束事件"
        );
        let failed = events.iter().find(|e| e.0 == "tool_call_failed").unwrap();
        assert_eq!(failed.2, "error");

        // 配对关系：每个 callId 恰好一个开始 + 一个结束。
        let conn = db.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT event_type, metadata_json FROM task_activities ORDER BY rowid")
            .unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap();
        let mut pairs: std::collections::HashMap<String, (u32, u32)> = Default::default();
        for row in rows {
            let (event_type, metadata_json) = row.unwrap();
            let value: serde_json::Value = serde_json::from_str(&metadata_json).unwrap();
            let call_id = value["callId"].as_str().unwrap_or_default().to_string();
            let entry = pairs.entry(call_id).or_insert((0, 0));
            if event_type == "tool_call_started" {
                entry.0 += 1;
            } else {
                entry.1 += 1;
            }
        }
        assert_eq!(pairs.len(), 2, "两个工具各有一个 callId：{pairs:?}");
        for (call_id, (starts, ends)) in &pairs {
            assert_eq!(*starts, 1, "callId {call_id} 应恰好有一个开始事件");
            assert_eq!(*ends, 1, "callId {call_id} 应恰好有一个结束事件");
        }
    }

    #[test]
    fn tool_target_summary_only_shows_locator_info() {
        assert_eq!(tool_call_target("read_file", &json!({ "path": "a.rs" })), "a.rs");
        assert_eq!(
            tool_call_target("run_command", &json!({ "command": "cargo test" })),
            "cargo test"
        );
        assert_eq!(
            tool_call_target("read_many_files", &json!({ "paths": ["a", "b"] })),
            "2 个文件"
        );
        assert_eq!(tool_call_target("read_file", &json!({})), "");
        assert_eq!(tool_display_label(""), "未知工具");
        assert_eq!(tool_display_label("read_file"), "读取文件");
        assert_eq!(tool_display_label("mcp__x__y"), "mcp__x__y");
    }

    #[test]
    fn tool_target_drops_url_query_and_scrubs_credentials() {
        // URL 查询串可能带令牌：只保留 origin + path。
        let target = tool_call_target(
            "web_fetch",
            &json!({ "url": "https://example.com/docs?token=secret123" }),
        );
        assert_eq!(target, "https://example.com/docs");
        assert!(!target.contains("secret123"));
        // 命令里的 KEY=value 形式的凭据必须被抹掉。
        let cmd = tool_call_target(
            "run_command",
            &json!({ "command": "export API_TOKEN=sk-live-abcdef123456" }),
        );
        assert!(!cmd.contains("sk-live-abcdef123456"), "命令目标不得保留凭据：{cmd}");
    }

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
            elapsed_ms: None,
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
            elapsed_ms: None,
        };
        let value = serde_json::to_value(ChatEvent::Done {
            meta,
            message,
            prompt_tokens: Some(12),
            completion_tokens: Some(34),
            cached_tokens: Some(8),
        })
        .unwrap();
        assert_eq!(value["event"], "done");
        assert_eq!(value["data"]["promptTokens"], serde_json::json!(12));
        assert_eq!(value["data"]["completionTokens"], serde_json::json!(34));
        assert_eq!(value["data"]["cachedTokens"], serde_json::json!(8));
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

    #[test]
    fn restore_tool_rounds_preserves_round_sequence_and_compacts_large_results() {
        let huge = "x".repeat(3000);
        let raw = serde_json::json!([
            {"round": 1, "id": "r1_c1", "name": "edit_file", "arguments": {"path": "a.rs"}, "result": {"path": "a.rs", "diff": huge}},
            {"round": 0, "id": "r0_c1", "name": "read_file", "arguments": {"path": "a.rs"}, "result": {"path": "a.rs", "preview": "hello"}}
        ])
        .to_string();
        let rounds = restore_tool_rounds(Some(&raw), false);
        assert_eq!(rounds.len(), 2);
        // round 0 在前，round 1 在后
        assert_eq!(rounds[0].0[0]["id"], "r0_c1");
        assert_eq!(rounds[1].0[0]["id"], "r1_c1");
        assert!(rounds[1].1[0].content.chars().count() <= 3300);
    }

    #[test]
    fn history_tool_output_preserves_error_tail() {
        // 模拟一次失败的 cargo test：头部是大量无关日志，真正的错误在最后。
        let mut stderr = String::new();
        for i in 0..400 {
            stderr.push_str(&format!("Compiling crate_{i} ...\n"));
        }
        let error_tail = "error[E0308]: mismatched types --> src/main.rs:42:5";
        stderr.push_str(error_tail);

        let compacted = super::compact_tool_result_for_history(&serde_json::json!({
            "name": "run_command",
            "stderr": stderr,
        }));
        assert!(
            compacted.contains(error_tail),
            "历史工具结果必须保留尾部的编译错误，实际得到: {}",
            &compacted[compacted.chars().count().saturating_sub(300)..]
        );
        assert!(compacted.contains("已折叠"), "应标明中段被折叠");
        assert!(compacted.chars().count() <= 3200 + 200);

        // 直接验证头尾裁剪工具：两端都在、中间被折叠、长度受控。
        let long_text = "A".repeat(100) + "MIDDLE" + &"Z".repeat(100);
        let clipped = super::clip_str_head_tail(&long_text, 120);
        assert!(clipped.starts_with("AAAA"));
        assert!(clipped.ends_with("ZZZZ"));
        assert!(clipped.contains("已折叠"));
        assert!(clipped.chars().count() <= 120);
    }

    #[test]
    fn parse_ref_range_and_merge_workspace_refs_work() {
        assert_eq!(parse_ref_range("src/main.rs:10-25"), ("src/main.rs", Some((10, 25))));
        assert_eq!(parse_ref_range("src/main.rs#L5-L20"), ("src/main.rs", Some((5, 20))));
        assert_eq!(parse_ref_range("src/main.rs"), ("src/main.rs", None));
        let merged = merge_workspace_refs(
            &["src/a.rs".into()],
            "请看 @src/a.rs，还有 @src/b.rs:1-20 和 @git:diff，以及 @notes.md。",
        );
        assert_eq!(
            merged,
            vec!["src/a.rs", "src/b.rs:1-20", "git:diff", "notes.md"]
        );
    }

    #[test]
    fn plan_permission_is_strictly_read_only() {
        let plan = AgentPermission::parse("plan");
        assert!(plan.is_plan());
        assert!(!plan.can_write());
        assert!(!plan.can_run());
        let names: Vec<String> = agent_tool_defs(plan)
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"git_status".to_string()));
        assert!(names.contains(&"git_diff".to_string()));
        assert!(!names.contains(&"write_file".to_string()));
        assert!(!names.contains(&"delete_file".to_string()));
    }

    fn test_workspace(root: &std::path::Path, permission: AgentPermission) -> Workspace {
        Workspace {
            root: root.to_path_buf(),
            permission,
            max_files: 50,
            max_read_bytes: 64 * 1024,
            max_shell_secs: 5,
            extra_excludes: String::new(),
            backup_dir: root.join(".bak"),
        }
    }

    fn test_tools() -> std::collections::HashSet<String> {
        allowed_tool_names(&Some(serde_json::json!([
            { "function": { "name": "get_time" } },
            { "function": { "name": "calculate" } },
            { "function": { "name": "web_search" } },
        ])))
    }

    #[test]
    fn agent_tool_defs_follow_workspace_permission() {
        let names = |permission| {
            agent_tool_defs(permission)
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["function"]["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let read = names(AgentPermission::Read);
        assert!(read.contains(&"read_file".to_string()));
        assert!(read.contains(&"update_plan".to_string()));
        assert!(!read.contains(&"edit_file".to_string()));
        assert!(!read.contains(&"apply_patch".to_string()));
        assert!(!read.contains(&"run_command".to_string()));

        let edit = names(AgentPermission::Edit);
        assert!(edit.contains(&"write_file".to_string()));
        assert!(edit.contains(&"edit_file".to_string()));
        assert!(edit.contains(&"apply_patch".to_string()));
        assert!(!edit.contains(&"run_command".to_string()));

        let full = names(AgentPermission::Full);
        assert!(full.contains(&"run_command".to_string()));
    }

    #[test]
    fn memory_write_hidden_for_read_and_plan_permission() {
        let names = |permission| {
            agent_tool_defs(permission)
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["function"]["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        for permission in [AgentPermission::Read, AgentPermission::Plan] {
            assert!(
                !names(permission).contains(&"memory_write".to_string()),
                "{permission:?} 不应暴露 memory_write"
            );
        }
        for permission in [AgentPermission::Edit, AgentPermission::Full] {
            assert!(
                names(permission).contains(&"memory_write".to_string()),
                "{permission:?} 应暴露 memory_write"
            );
        }
    }

    #[tokio::test]
    async fn memory_write_denied_for_read_and_plan_and_allowed_for_writable() {
        let dir = std::env::temp_dir().join(format!("foru-mem-perm-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let args = serde_json::json!({ "category": "decision", "content": "定向权限测试记忆" });
        let http = reqwest::Client::new();
        let settings = crate::types::AppSettings::default();
        let cancel = CancelToken::new();
        for permission in [AgentPermission::Read, AgentPermission::Plan] {
            let ws = test_workspace(&dir, permission);
            let (result, _) = exec_tool(
                "memory_write", &args, Some(&ws), &http, &settings, &cancel,
                None, None, None, None,
            ).await;
            assert!(result["error"].as_str().is_some(), "只读档不应写入：{result}");
            assert_eq!(result["denied"], serde_json::json!(true));
            assert!(!dir.join(".foru").join("MEMORY.md").exists());
        }
        for permission in [AgentPermission::Edit, AgentPermission::Full] {
            let ws = test_workspace(&dir, permission);
            let (result, _) = exec_tool(
                "memory_write", &args, Some(&ws), &http, &settings, &cancel,
                None, None, None, None,
            ).await;
            assert!(result["error"].is_null(), "可写档应成功：{result}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_block_marks_status_and_skips_empty() {
        assert!(plan_block(&[]).is_none());
        let steps = serde_json::json!([
            { "title": "读入口", "status": "completed" },
            { "title": "改实现", "status": "in_progress" },
            { "title": "跑测试", "status": "pending" }
        ]);
        let block = plan_block(steps.as_array().unwrap()).unwrap();
        assert!(block.contains("[x] 1. 读入口"), "{block}");
        assert!(block.contains("[>] 2. 改实现"), "{block}");
        assert!(block.contains("[ ] 3. 跑测试"), "{block}");
        // 没有标题的步骤会被跳过；全是空步骤时不注入
        let empty = serde_json::json!([{ "status": "pending" }]);
        assert!(plan_block(empty.as_array().unwrap()).is_none());
    }

    #[test]
    fn repair_json_loose_handles_common_model_mistakes() {
        // 代码围栏 + 前后闲话
        let fenced = repair_json_loose("好的，参数如下：\n```json\n{\"path\":\"src/a.ts\"}\n```").unwrap();
        assert_eq!(fenced["path"], serde_json::json!("src/a.ts"));
        // 尾逗号
        let trailing = repair_json_loose("{\"a\":1,\"b\":[1,2,],}").unwrap();
        assert_eq!(trailing["b"], serde_json::json!([1, 2]));
        // 智能引号 + 全角标点
        let smart = repair_json_loose("{“a”：1，“b”：2，}").unwrap();
        assert_eq!(smart["b"], serde_json::json!(2));
        // 单引号伪 JSON
        let single = repair_json_loose("{'query':'AI agent'}").unwrap();
        assert_eq!(single["query"], serde_json::json!("AI agent"));
        // 实在修不出来要返回 None，不能假装成了空对象
        assert!(repair_json_loose("{\"steps\": [oops").is_none());
    }

    #[test]
    fn parse_tool_arguments_accepts_object_and_double_encoded_string() {
        let object = serde_json::json!({ "path": "a.ts" });
        assert_eq!(parse_tool_arguments(Some(&object)).unwrap().0["path"], serde_json::json!("a.ts"));

        let text = serde_json::json!("{\"path\":\"b.ts\"}");
        assert_eq!(parse_tool_arguments(Some(&text)).unwrap().0["path"], serde_json::json!("b.ts"));

        // 双重编码：字符串里还是一条 JSON 字符串
        let nested = serde_json::json!(serde_json::to_string("{\"path\":\"c.ts\"}").unwrap());
        assert_eq!(parse_tool_arguments(Some(&nested)).unwrap().0["path"], serde_json::json!("c.ts"));

        // 修复成功时必须带说明，前端与模型都能看到参数被纠正过
        let repaired = parse_tool_arguments(Some(&serde_json::json!("```json\n{\"path\":\"d.ts\",}\n```"))).unwrap();
        assert_eq!(repaired.0["path"], serde_json::json!("d.ts"));
        assert!(repaired.1.is_some());

        // 数组/数字不是合法参数形态
        assert!(parse_tool_arguments(Some(&serde_json::json!([1, 2]))).is_err());
    }

    #[test]
    fn normalize_tool_name_recovers_common_spelling_variants() {
        assert_eq!(normalize_tool_name("read_file"), "read_file");
        assert_eq!(normalize_tool_name("readFile"), "read_file");
        assert_eq!(normalize_tool_name("read-file"), "read_file");
        assert_eq!(normalize_tool_name("ReadFile"), "read_file");
        assert_eq!(normalize_tool_name("tool_read_file"), "read_file");
        assert_eq!(normalize_tool_name("serach_files"), "search_files");
        assert_eq!(normalize_tool_name("GET_TIME"), "get_time");
        // 完全不认识的名字原样返回，由上层报「未提供该工具」
        assert_eq!(normalize_tool_name("shell_exec"), "shell_exec");
        assert_eq!(normalize_tool_name(""), "");
    }

    #[test]
    fn workspace_refs_block_injects_content_and_explains_failures() {
        let dir = std::env::temp_dir().join(format!("llm-refs-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("a.txt"), "hello refs").unwrap();
        let ws = Workspace::sandbox(dir.clone(), dir.join("backup"));
        let refs = vec!["a.txt".to_string(), "missing.txt".to_string()];
        let block = build_workspace_refs_block(&ws, &refs).expect("应生成资料块");
        // 正常文件要带内容；不存在的文件要留下说明，模型才知道它没看到内容。
        assert!(block.contains("hello refs"));
        assert!(block.contains("missing.txt"));
        assert!(block.contains("未注入"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subagent_tools_are_read_only_and_delegate_always_available() {
        let names_of = |value: serde_json::Value| -> Vec<String> {
            value
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            item.pointer("/function/name")
                                .and_then(|name| name.as_str())
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        // 委派调查不写盘，所以任何权限档位都该暴露 delegate_task。
        for permission in [AgentPermission::Read, AgentPermission::Edit, AgentPermission::Full] {
            assert!(
                names_of(agent_tool_defs(permission)).contains(&"delegate_task".to_string()),
                "{permission:?} 应能委派子智能体"
            );
        }
        let sub = names_of(subagent_tool_defs());
        assert_eq!(
            sub,
            vec![
                "list_files", "read_file", "search_files", "code_index", "find_references",
                "read_many_files", "git_log", "git_status", "git_diff",
            ]
        );
        // 子智能体不能再写盘、执行命令或继续向下委派：否则绕过主链路的审批。
        for banned in [
            "write_file", "edit_file", "apply_patch", "delete_file", "run_command", "delegate_task",
            "memory_write", "lsp_definition", "lsp_references", "lsp_hover",
            "lsp_document_symbols", "lsp_workspace_symbols", "lsp_diagnostics",
        ] {
            assert!(!sub.contains(&banned.to_string()), "子智能体不应暴露 {banned}");
        }
        assert!(validate_tool_args("delegate_task", &serde_json::json!({})).is_some());
        assert!(validate_tool_args("delegate_task", &serde_json::json!({ "task": "  " })).is_some());
        assert!(
            validate_tool_args("delegate_task", &serde_json::json!({ "task": "梳理 src" }))
                .is_none()
        );
    }

    #[test]
    fn validate_tool_args_requires_mandatory_fields() {
        // 缺 path：给出可行动提示，并附带参数示例
        let hint = validate_tool_args("read_file", &serde_json::json!({})).unwrap();
        assert!(hint.contains("path"), "{hint}");
        assert!(hint.contains("\"path\""), "{hint}");
        // 空串等同于缺失
        assert!(validate_tool_args("run_command", &serde_json::json!({ "command": "  " })).is_some());
        // write_file 的空内容合法（允许写空文件）
        assert!(validate_tool_args(
            "write_file",
            &serde_json::json!({ "path": "a.txt", "content": "" })
        )
        .is_none());
        // edit_file 必须给出 edits 或 old_string
        assert!(validate_tool_args("edit_file", &serde_json::json!({ "path": "a.ts" })).is_some());
        assert!(validate_tool_args(
            "edit_file",
            &serde_json::json!({
                "path": "a.ts",
                "edits": [{ "old_string": "a", "new_string": "b" }]
            })
        )
        .is_none());
    }

    #[tokio::test]
    async fn invalid_tool_arguments_return_error_instead_of_running() {
        let calls = serde_json::json!([{
            "id": "call_bad",
            "function": { "name": "update_plan", "arguments": "{\"steps\": [oops" }
        }]);
        let allowed = allowed_tool_names(&Some(serde_json::json!([
            { "function": { "name": "update_plan" } }
        ])));
        let results = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &AppSettings::default(),
            &allowed,
            None,
            &CancelToken::new(),
            None,
        )
        .await
        .unwrap();
        let error = results[0]["result"]["error"].as_str().unwrap();
        assert!(error.contains("参数无法使用"), "{error}");
    }

    #[tokio::test]
    async fn tool_name_typo_and_repaired_args_are_visible_in_result() {
        let calls = serde_json::json!([
            { "id": "call_a", "function": { "name": "readFile", "arguments": "{}" } },
            {
                "id": "call_b",
                "function": {
                    "name": "read_file",
                    "arguments": "```json\n{\"path\":\"a.ts\",}\n```"
                }
            }
        ]);
        let allowed = allowed_tool_names(&Some(serde_json::json!([
            { "function": { "name": "read_file" } }
        ])));
        let results = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &AppSettings::default(),
            &allowed,
            None,
            &CancelToken::new(),
            None,
        )
        .await
        .unwrap();
        // 名称已纠正，缺少 path 时按真实工具名报错
        assert_eq!(results[0]["name"], "read_file");
        assert!(results[0]["result"]["error"]
            .as_str()
            .unwrap()
            .contains("path"));
        // 参数修复成功：说明挂在卡片与结果里，且确实执行到了工具（无工作区提示）
        assert!(results[1]["note"].as_str().unwrap().contains("自动修复"));
        assert!(results[1]["result"]["error"]
            .as_str()
            .unwrap()
            .contains("工作区"));
    }

    #[tokio::test]
    async fn apply_patch_tool_writes_multiple_files() {
        let root = std::env::temp_dir().join(format!(
            "foru_patch_tool_{}_{}",
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.join("src/b.rs"), "fn b() {}\n").unwrap();
        let ws = crate::infra::workspace::Workspace {
            root: root.clone(),
            permission: AgentPermission::Edit,
            max_files: 100,
            max_read_bytes: 64 * 1024,
            max_shell_secs: 10,
            extra_excludes: String::new(),
            backup_dir: root.join(".backups"),
        };
        let arguments = serde_json::json!({
            "patches": [
                { "path": "src/a.rs", "edits": [{ "old_string": "fn a() {}", "new_string": "fn a() { /*x*/ }" }] },
                { "path": "src/b.rs", "content": "fn b() { println!(\"b\"); }\n" }
            ]
        })
        .to_string();
        let calls = serde_json::json!([{
            "id": "call_patch",
            "function": { "name": "apply_patch", "arguments": arguments }
        }]);
        let allowed = allowed_tool_names(&Some(serde_json::json!([
            { "function": { "name": "apply_patch" } }
        ])));
        let results = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &AppSettings::default(),
            &allowed,
            Some(&ws),
            &CancelToken::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(results[0]["result"]["total"], 2);
        assert!(std::fs::read_to_string(root.join("src/a.rs"))
            .unwrap()
            .contains("/*x*/"));
        assert!(std::fs::read_to_string(root.join("src/b.rs"))
            .unwrap()
            .contains("println"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn update_plan_tool_returns_checklist() {
        let calls = serde_json::json!([{
            "id": "call_plan",
            "type": "function",
            "function": {
                "name": "update_plan",
                "arguments": "{\"steps\":[{\"title\":\"读取入口\",\"status\":\"completed\"},{\"title\":\"修改实现\",\"status\":\"in_progress\"}]}"
            }
        }]);
        let allowed = allowed_tool_names(&Some(serde_json::json!([
            { "function": { "name": "update_plan" } }
        ])));
        let results = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &AppSettings::default(),
            &allowed,
            None,
            &CancelToken::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(results[0]["result"]["total"], 2);
        assert_eq!(results[0]["result"]["completed"], 1);
        assert!(results[0]["result"]["steps"][1]["title"]
            .as_str()
            .unwrap()
            .contains("修改实现"));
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
            elapsed_ms: None,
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
        let results = execute_tools(&calls, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), None, &CancelToken::new(), None).await.unwrap();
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
        let results = execute_tools(&calls, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), None, &CancelToken::new(), None).await.unwrap();
        assert_eq!(results[0]["result"]["result"].as_str().unwrap(), "14");
        let bad = serde_json::json!([{
            "id": "c2",
            "function": { "name": "calculate", "arguments": "{\"expression\":\"__import__('os')\"}" }
        }]);
        let results = execute_tools(&bad, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), None, &CancelToken::new(), None).await.unwrap();
        assert!(results[0]["result"]["error"].is_string());
    }

    #[tokio::test]
    async fn calculate_tool_accepts_object_arguments_from_ollama() {
        // Ollama 原生把 arguments 给成 JSON 对象而非转义字符串，必须同样能执行。
        let calls = serde_json::json!([{
            "id": "c1",
            "function": { "name": "calculate", "arguments": {"expression": "6*7"} }
        }]);
        let results = execute_tools(&calls, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), None, &CancelToken::new(), None).await.unwrap();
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
            None,
            &CancelToken::new(),
            None,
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
            None,
            &token,
            None,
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
        let results = execute_tools(&calls, &reqwest::Client::new(), &AppSettings::default(), &test_tools(), None, &CancelToken::new(), None).await.unwrap();
        assert!(results[0]["result"]["error"].is_string());
    }

    #[test]
    fn normalize_json_for_signature_ignores_key_order() {
        let a = serde_json::json!({"query":"foo","glob":"*.rs","context":2});
        let b = serde_json::json!({"context":2,"query":"foo","glob":"*.rs"});
        assert_eq!(
            normalize_json_for_signature(&a).to_string(),
            normalize_json_for_signature(&b).to_string()
        );
    }

    #[test]
    fn tool_round_signature_counts_only_readonly_search_calls() {
        // 两次同签名只读调用 + 一次写调用：签名只含只读部分，不受 key 顺序影响。
        let calls = serde_json::json!([
            {"function": {"name": "search_files", "arguments": {"query":"foo","glob":"*.rs"}}},
            {"function": {"name": "write_file", "arguments": {"path":"a.rs","content":"x"}}},
            {"function": {"name": "read_file", "arguments": {"path":"src/a.rs"}}}
        ]);
        let sig = tool_round_signature(&calls).unwrap();
        assert!(sig.contains("search_files:"));
        assert!(sig.contains("read_file:"));
        assert!(!sig.contains("write_file"), "写工具不应计入空转签名");

        // 转义 JSON 字符串形态的参数也能解析（OpenAI 兼容后端）。
        let escaped = serde_json::json!([
            {"function": {"name": "search_files", "arguments": "{\"query\":\"foo\"}"}}
        ]);
        assert!(tool_round_signature(&escaped).unwrap().contains("\"query\":\"foo\""));

        // 全是写工具时无签名（不检测空转）。
        let writes_only = serde_json::json!([
            {"function": {"name": "edit_file", "arguments": {"path":"a.rs","edits":[]}}}
        ]);
        assert!(tool_round_signature(&writes_only).is_none());
    }

    #[test]
    fn detect_tool_stall_requires_consecutive_identical_signatures() {
        // 不足 3 轮：不触发。
        assert!(detect_tool_stall(&["s".into(), "s".into()]).is_none());
        // 连续 3 轮相同：级别 1。
        let level1 = detect_tool_stall(&["s".into(), "s".into(), "s".into()]).unwrap();
        assert_eq!(level1.0, 1);
        assert!(level1.1.contains("换一种方式"));
        // 连续 4 轮相同：升级到级别 2（强制收尾）。
        let level2 = detect_tool_stall(&["s".into(), "s".into(), "s".into(), "s".into()]).unwrap();
        assert_eq!(level2.0, 2);
        assert!(level2.1.contains("停止调用工具"));
        // 中间有变化：不触发（detect 只看最近连续段，传入未去重的原始历史时
        // 由调用方保证清空；这里验证「最近 3 轮不全相同」不触发）。
        assert!(detect_tool_stall(&["s".into(), "s".into(), "different".into()]).is_none());
        // 空签名不算空转。
        assert!(detect_tool_stall(&["".into(), "".into(), "".into()]).is_none());
    }

    #[test]
    fn count_round_failures_only_counts_error_results() {
        let results = json!([
            { "name": "edit_file", "result": { "path": "a.rs", "added": 1 } },
            { "name": "edit_file", "result": { "error": "old_string 没有匹配" } },
            { "name": "run_command", "result": { "error": "命令超时" } }
        ]);
        assert_eq!(count_round_failures(&results), 2);
        // 全部成功：0。
        let ok = json!([
            { "name": "read_file", "result": { "content": "..." } }
        ]);
        assert_eq!(count_round_failures(&ok), 0);
        // 非数组结构：0，不能 panic。
        assert_eq!(count_round_failures(&json!({"result": {}})), 0);
    }

    #[test]
    fn failure_streak_hint_escalates_at_hard_limit() {
        // 未达软阈值：无提示。
        let (level, _) = failure_streak_hint(FAILURE_STREAK_LIMIT - 1);
        assert_eq!(level, 1);
        // 达到软阈值：级别 1，提示先核对状态再换方案。
        let (level, hint) = failure_streak_hint(FAILURE_STREAK_LIMIT);
        assert_eq!(level, 1);
        assert!(hint.contains("核对真实状态"));
        // 达到硬上限：级别 2，强制收尾。
        let (level, hint) = failure_streak_hint(FAILURE_STREAK_HARD_LIMIT);
        assert_eq!(level, 2);
        assert!(hint.contains("停止调用工具"));
    }

    #[test]
    fn tool_intent_nudge_only_fires_for_unexecuted_actions() {
        // 要求动手 + 只给建议：触发纠偏。
        assert!(needs_tool_intent_nudge(
            "帮我修一下 login.rs 的报错",
            "你可以运行 cargo test 查看具体错误"
        ));
        assert!(needs_tool_intent_nudge(
            "修复这个 bug",
            "建议你在终端执行 pnpm build 后再看输出"
        ));
        // 纯咨询不触发。
        assert!(!needs_tool_intent_nudge(
            "怎么实现登录？",
            "你可以先写一个登录函数"
        ));
        // 已经动过手不触发。
        assert!(!needs_tool_intent_nudge(
            "帮我新建组件",
            "已创建 src/Button.tsx，并补充了类型定义"
        ));
        // 没有操作意图不触发；长回答不触发。
        assert!(!needs_tool_intent_nudge(
            "解释一下所有权",
            "你可以把它理解成..."
        ));
        assert!(!needs_tool_intent_nudge(
            "帮我改一下",
            &"你可以运行测试 ".repeat(300)
        ));
    }

    #[test]
    fn new_tools_are_validated_classified_and_exposed_by_permission() {
        for name in ["read_many_files", "web_fetch", "move_file", "copy_file", "make_dir"] {
            assert!(
                validate_tool_args(name, &serde_json::json!({})).is_some(),
                "{name} 应校验必填参数"
            );
            assert_ne!(tool_args_example(name), "{}", "{name} 应给出可抄的示例");
        }
        assert!(validate_tool_args("read_many_files", &serde_json::json!({"paths": []})).is_some());
        assert!(
            validate_tool_args("move_file", &serde_json::json!({"from": "a", "to": "a"})).is_some()
        );
        assert!(
            validate_tool_args("move_file", &serde_json::json!({"from": "a", "to": "b"})).is_none()
        );

        assert!(is_read_only_tool("read_many_files"));
        assert!(is_read_only_tool("git_log"));
        assert!(is_read_only_tool("web_fetch"));
        assert!(is_fs_tool("read_many_files"));
        assert!(!is_fs_tool("web_fetch"));
        assert_eq!(approval_category("move_file"), Some("write"));
        assert_eq!(approval_category("copy_file"), Some("write"));
        assert_eq!(approval_category("make_dir"), Some("write"));

        let full: Vec<String> = agent_tool_defs(AgentPermission::Full)
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
            .collect();
        for name in [
            "read_many_files",
            "git_log",
            "move_file",
            "copy_file",
            "make_dir",
        ] {
            assert!(full.iter().any(|item| item == name), "完整权限应暴露 {name}");
        }
    }

    #[test]
    fn approval_payload_embeds_tool_metadata_without_changing_legacy_fields() {
        let args = serde_json::json!({ "path": "src/a.ts", "content": "x" });
        let payload = approval_payload("req-1", "write_file", "write", &args);

        // 旧字段保持原样，审批按钮/授权逻辑依赖的 category/tool/path/args 不变。
        assert_eq!(payload["id"], serde_json::json!("req-1"));
        assert_eq!(payload["category"], serde_json::json!("write"));
        assert_eq!(payload["tool"], serde_json::json!("write_file"));
        assert_eq!(payload["path"], serde_json::json!("src/a.ts"));
        assert_eq!(payload["args"], args);
        assert!(payload["preview"].as_str().is_some());

        let meta = &payload["meta"];
        assert_eq!(meta["name"], serde_json::json!("write_file"));
        assert_eq!(meta["displayName"], serde_json::json!("写入文件"));
        assert_eq!(meta["category"], serde_json::json!("write"));
        assert_eq!(meta["mutates"], serde_json::json!(true));
        assert_eq!(meta["requiresApproval"], serde_json::json!(true));
        assert_eq!(meta["inActivity"], serde_json::json!(true));

        // 动态 MCP 工具与未知工具：注册表未登记，明确返回 null，不得被当成安全工具。
        for tool in ["mcp__server__tool", "future_tool"] {
            let dynamic = approval_payload("req-2", tool, "write", &args);
            assert!(dynamic["meta"].is_null(), "{tool} 的 meta 应为 null");
            assert_eq!(dynamic["tool"], serde_json::json!(tool));
            assert_eq!(dynamic["category"], serde_json::json!("write"));
        }

        // 旧数据兼容：历史载荷没有 meta 字段时，旧字段仍完整可读，
        // 前端 parseToolMeta(undefined) 的回退路径因此仍然成立。
        let legacy: serde_json::Value = serde_json::from_str(
            r#"{"id":"req-old","category":"write","tool":"write_file","path":"a.ts","command":"","preview":"","args":{}}"#,
        )
        .unwrap();
        assert!(legacy.get("meta").is_none());
        assert_eq!(legacy["tool"], serde_json::json!("write_file"));
        assert_eq!(legacy["category"], serde_json::json!("write"));
    }

    // ---------- 工具链实测脚手架 ----------
    // 用 `FORU_SMOKE_NETWORK=1 cargo test --lib smoke_ -- --nocapture` 跑完整链路；
    // 设置 FORU_SMOKE_BASE_URL / FORU_SMOKE_API_KEY / FORU_SMOKE_MODEL 后，
    // smoke_real_model_native_tool_call 会直接打真实模型端点（需支持原生 tool calling）。

    fn smoke_temp_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "foru_smoke_{tag}_{}_{}",
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        root
    }

    fn smoke_workspace(root: &std::path::Path) -> Workspace {
        Workspace {
            root: root.to_path_buf(),
            permission: AgentPermission::Full,
            max_files: 200,
            max_read_bytes: 256 * 1024,
            max_shell_secs: 10,
            extra_excludes: String::new(),
            backup_dir: root.join(".backups"),
        }
    }

    /// 完整走一遍原生 tool calling：模型发 tool_calls → 校验 → 真实执行 →
    /// tool 结果回灌 → 模型给出最终答复。默认用本地脚本化模型，便于 CI 复现。
    #[tokio::test]
    async fn smoke_native_tool_call_roundtrip() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let root = smoke_temp_root("native");
        std::fs::write(root.join("src/main.ts"), "export const answer = 42;\n").unwrap();
        let ws = smoke_workspace(&root);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut saw_tools = false;
            for round in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let mut data = Vec::new();
                loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..pos]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if data.len() >= pos + 4 + len {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&data).to_string();
                if request.contains("\"tools\":[") {
                    saw_tools = true;
                }
                let payload = if round == 0 {
                    serde_json::json!({
                        "choices": [{"message": {"role": "assistant", "content": null,
                            "tool_calls": [{"id": "call_smoke", "type": "function",
                                "function": {"name": "read_many_files",
                                    "arguments": "{\"paths\":[\"src/main.ts\"]}"}}]}}],
                        "usage": {"prompt_tokens": 12_000, "completion_tokens": 40}
                    })
                    .to_string()
                } else {
                    serde_json::json!({
                        "choices": [{"message": {"role": "assistant", "content": "已读取并完成核对。"}}],
                        "usage": {"prompt_tokens": 12_400, "completion_tokens": 20}
                    })
                    .to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            assert!(saw_tools, "请求里必须携带原生 tools 定义");
        });

        let adapter = crate::engine::openai_compat::OpenAiCompat::new(
            reqwest::Client::new(),
            format!("http://{addr}"),
            None,
            "smoke-model",
            "smoke",
        );
        let tools = agent_tool_defs(AgentPermission::Full);
        let first_round = [ChatMessage::text("user", "读一下 src/main.ts")];
        let done = adapter
            .chat_once(
                &ChatReq {
                    model: "smoke-model".into(),
                    messages: &first_round,
                    tools: Some(&tools),
                    tool_choice: Some(serde_json::json!("auto")),
                    ..Default::default()
                },
                &CancelToken::new(),
            )
            .await
            .unwrap();
        let calls = done.tool_calls.expect("模型应返回原生 tool_calls");
        assert_eq!(calls[0]["function"]["name"], "read_many_files");
        let (args, _) =
            parse_tool_arguments(calls[0]["function"].get("arguments")).expect("参数应可解析");
        assert!(validate_tool_args("read_many_files", &args).is_none());

        let allowed: std::collections::HashSet<String> = ["read_many_files"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let results = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &crate::types::AppSettings::default(),
            &allowed,
            Some(&ws),
            &CancelToken::new(),
            None,
        )
        .await
        .expect("工具应成功执行");
        assert!(
            serde_json::to_string(&results)
                .unwrap()
                .contains("answer = 42"),
            "工具结果应带回真实文件内容"
        );

        let second_round = [
            ChatMessage::text("user", "读一下 src/main.ts"),
            ChatMessage {
                role: "assistant".into(),
                content: String::new(),
                images: None,
                tool_calls: Some(calls),
                tool_call_id: None,
            },
            ChatMessage {
                role: "tool".into(),
                content: results.to_string(),
                images: None,
                tool_calls: None,
                tool_call_id: Some("call_smoke".into()),
            },
        ];
        let final_done = adapter
            .chat_once(
                &ChatReq {
                    model: "smoke-model".into(),
                    messages: &second_round,
                    tools: Some(&tools),
                    ..Default::default()
                },
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(final_done.content, "已读取并完成核对。");
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 跨文件 apply_patch → 结构化诊断注入 → 第二轮修复 → 诊断清零。
    #[tokio::test]
    async fn smoke_apply_patch_diagnose_repair_loop() {
        use crate::infra::diagnostics;

        let root = smoke_temp_root("repair");
        let ws = smoke_workspace(&root);
        std::fs::write(
            root.join("src/math.ts"),
            "export function add(a: number, b: number) {\n  return a + b;\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/index.ts"),
            "import { add } from './math';\nexport const total = add(1, 2);\n",
        )
        .unwrap();
        let allowed: std::collections::HashSet<String> = ["apply_patch"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let http = reqwest::Client::new();
        async fn run_patch(
            patches: serde_json::Value,
            http: &reqwest::Client,
            allowed: &std::collections::HashSet<String>,
            ws: &Workspace,
        ) -> serde_json::Value {
            let calls = serde_json::json!([{
                "id": "call_patch", "type": "function",
                "function": {"name": "apply_patch", "arguments": patches.to_string()}
            }]);
            execute_tools(
                &calls,
                http,
                &crate::types::AppSettings::default(),
                allowed,
                Some(ws),
                &CancelToken::new(),
                None,
            )
            .await
            .unwrap()
        }

        // 第 1 轮：一次补丁同时改两个文件，故意留下语法错误。
        run_patch(
            serde_json::json!({"patches": [
                {"path": "src/math.ts", "edits": [{"old_string": "return a + b;", "new_string": "return a + b"}]},
                {"path": "src/index.ts", "edits": [{"old_string": "add(1, 2)", "new_string": "add(1, 3)"}]}
            ]}),
            &http,
            &allowed,
            &ws,
        )
        .await;
        assert!(std::fs::read_to_string(root.join("src/math.ts"))
            .unwrap()
            .contains("return a + b\n"));
        assert!(std::fs::read_to_string(root.join("src/index.ts"))
            .unwrap()
            .contains("add(1, 3)"));

        let failing = diagnostics::report_from_output(
            &root,
            "pnpm build",
            "TypeScript 检查",
            &serde_json::json!({
                "stdout": "src/math.ts(2,10): error TS1005: ';' expected.\n",
                "stderr": "", "exitCode": 2, "durationMs": 120
            }),
        );
        assert_eq!(failing.counts.error, 1);
        let before = diagnostics::keys(&failing.diagnostics);
        let injected = diagnostics::diagnostics_block(&failing, &std::collections::HashSet::new())
            .expect("新增错误必须注入下一轮");
        assert!(injected.contains("TS1005"), "诊断块应带错误码供模型定位");

        // 第 2 轮：按诊断块修复两处，再跑一次诊断应清零。
        run_patch(
            serde_json::json!({"patches": [
                {"path": "src/math.ts", "edits": [{"old_string": "return a + b", "new_string": "return a + b;"}]},
                {"path": "src/index.ts", "edits": [{"old_string": "add(1, 3)", "new_string": "add(1, 2)"}]}
            ]}),
            &http,
            &allowed,
            &ws,
        )
        .await;
        let clean = diagnostics::report_from_output(
            &root,
            "pnpm build",
            "TypeScript 检查",
            &serde_json::json!({
                "stdout": "", "stderr": "", "exitCode": 0, "durationMs": 95
            }),
        );
        assert!(clean.diagnostics.is_empty());
        let clean_block = diagnostics::diagnostics_block(&clean, &before).unwrap_or_default();
        assert!(
            clean_block.contains("没有错误或警告"),
            "干净检查应给模型明确的成功确认：{clean_block}"
        );
        assert!(
            !clean_block.contains("TS1005"),
            "已修复的错误不应再次回灌：{clean_block}"
        );
        assert!(
            std::fs::read_dir(root.join(".backups")).unwrap().next().is_some(),
            "每轮改写都应留下备份"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 真实网页抓取 + SSRF 防护。默认跳过网络，避免 CI 依赖外网。
    #[tokio::test]
    async fn smoke_web_fetch_live_page_and_ssrf_guard() {
        for blocked in [
            "http://127.0.0.1:8080/a",
            "http://localhost/a",
            "http://169.254.169.254/latest/meta-data/",
            "file:///etc/passwd",
        ] {
            assert!(
                crate::infra::web_search::fetch_page(blocked, 1000).await.is_err(),
                "必须拒绝内网/元数据/非 http 地址：{blocked}"
            );
        }
        if std::env::var("FORU_SMOKE_NETWORK").ok().as_deref() != Some("1") {
            eprintln!("[smoke] 跳过真实网页抓取：设置 FORU_SMOKE_NETWORK=1 开启");
            return;
        }
        let fetched = tokio::time::timeout(
            std::time::Duration::from_secs(25),
            crate::infra::web_search::fetch_page("https://example.com", 4000),
        )
        .await
        .expect("抓取不应超时");
        let (url, text) = fetched.expect("真实网页应抓取成功");
        assert!(url.contains("example.com"));
        assert!(
            text.to_ascii_lowercase().contains("example domain"),
            "应提取到网页正文，实际前 300 字：{}",
            text.chars().take(300).collect::<String>()
        );
        println!("[smoke] web_fetch 实抓成功：{url}，正文 {} 字", text.chars().count());
    }

    /// 配置真实模型端点后，验证其对原生 tools 的响应能被完整解析、执行与回灌。
    #[tokio::test]
    async fn smoke_real_model_native_tool_call() {
        let Ok(base_url) = std::env::var("FORU_SMOKE_BASE_URL") else {
            eprintln!("[smoke] 跳过真实模型：未设置 FORU_SMOKE_BASE_URL");
            return;
        };
        let api_key = std::env::var("FORU_SMOKE_API_KEY").unwrap_or_default();
        let model = std::env::var("FORU_SMOKE_MODEL").unwrap_or_else(|_| "smoke-model".into());
        let adapter = crate::engine::openai_compat::OpenAiCompat::new(
            reqwest::Client::new(),
            base_url.trim_end_matches('/'),
            if api_key.is_empty() { None } else { Some(api_key) },
            &model,
            "smoke-real-model",
        );
        let tools = agent_tool_defs(AgentPermission::Read);
        let messages = [ChatMessage::text(
            "user",
            "请使用 read_file 工具读取 README.md 的第一行，并只回答那一行内容。必须调用工具。",
        )];
        let done = adapter
            .chat_once(
                &ChatReq {
                    model: model.clone(),
                    messages: &messages,
                    tools: Some(&tools),
                    tool_choice: Some(serde_json::json!("required")),
                    max_tokens: Some(512),
                    ..Default::default()
                },
                &CancelToken::new(),
            )
            .await
            .expect("真实模型请求失败");
        let calls = done.tool_calls.expect("模型未返回 tool_calls（不支持原生工具调用？）");
        assert!(!calls.as_array().map(Vec::is_empty).unwrap_or(true));
        println!("[smoke] 真实模型 tool_calls：{calls}");
    }

    /// MCP 工具与内置调度链的接线：名称归一化、校验、只读分类、审批与执行。
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_tools_are_wired_into_agent_loop() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = crate::infra::mcp::test_lock();
        let dir = std::env::temp_dir().join(format!(
            "foru_mcp_wire_{}_{}",
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        crate::infra::mcp::set_data_dir_for_test(&dir);
        let script = dir.join("mcp-wire.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"wire","version":"1"}}}'
      ;;
    *'"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read_note","description":"读取笔记","inputSchema":{"type":"object","properties":{"id":{"type":"string"}}},"annotations":{"readOnlyHint":true}}]}}'
      ;;
    *'"tools/call"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"note-content"}],"isError":false}}'
      ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = crate::infra::mcp::McpServerConfig {
            name: "wire".into(),
            command: script.to_string_lossy().to_string(),
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled: true,
        };
        crate::infra::mcp::save_config(&[config]).unwrap();
        crate::infra::mcp::refresh().await.unwrap();

        let full = "mcp__wire__read_note";
        assert_eq!(normalize_tool_name("mcp__wire__read_note"), full);
        // 未知的 MCP 工具不能被模糊匹配成内置工具。
        assert_eq!(normalize_tool_name("mcp__wire__read_flie"), "mcp__wire__read_flie");
        assert!(validate_tool_args(full, &serde_json::json!({"id":"1"})).is_none());
        assert!(validate_tool_args(full, &serde_json::json!(["bad"])).is_some());
        assert!(is_read_only_tool(full));
        assert_eq!(approval_category(full), None);

        let allowed: std::collections::HashSet<String> = [full.to_string()].into_iter().collect();
        let calls = serde_json::json!([{
            "id": "call_mcp", "type": "function",
            "function": {"name": full, "arguments": "{\"id\":\"1\"}"}
        }]);
        let results = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &crate::types::AppSettings::default(),
            &allowed,
            None,
            &CancelToken::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(results[0]["name"], full);
        assert_eq!(results[0]["result"]["content"], "note-content");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builtin_protocol_parses_calls_and_strips_raw_blocks() {
        let raw = "我先看一下。\n<tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"src/a.rs\"}}</tool_call>\n\
                   <tool_call name=\"search_files\">{\"query\":\"foo\"}</tool_call>\n结束";
        let (calls, clean) = parse_builtin_tool_calls(raw);
        let array = calls.as_array().unwrap();
        assert_eq!(array.len(), 2);
        assert_eq!(array[0]["function"]["name"], "read_file");
        assert_eq!(array[0]["function"]["arguments"]["path"], "src/a.rs");
        assert_eq!(array[1]["function"]["name"], "search_files");
        assert_eq!(array[1]["function"]["arguments"]["query"], "foo");
        assert!(!clean.contains("tool_call"));
        assert!(clean.contains("我先看一下"));
        assert!(clean.contains("结束"));
    }

    #[test]
    fn builtin_protocol_ignores_prose_but_accepts_unclosed_blocks() {
        let prose = "文中提到 tool_call 但不是标签。\n```json\n{\"name\":\"get_time\"}\n```";
        let (calls, clean) = parse_builtin_tool_calls(prose);
        assert!(calls.as_array().unwrap().is_empty());
        assert_eq!(clean, prose);

        // 真实 1.5B 模型实测会漏写 `</tool_call>`，必须在 JSON 对象处截断并照常执行。
        let raw = "<tool_call>{\"name\":\"get_time\",\"arguments\":{}} 顺便说一句";
        let (calls, clean) = parse_builtin_tool_calls(raw);
        assert_eq!(calls.as_array().unwrap().len(), 1);
        assert_eq!(calls[0]["function"]["name"], "get_time");
        assert!(!clean.contains("tool_call"));
    }

    #[test]
    fn builtin_protocol_prompt_and_whitelist_share_definitions() {
        let defs = agent_tool_defs(AgentPermission::Read);
        let array = defs.as_array().unwrap();
        let prompt = builtin_tool_prompt(array);
        assert!(prompt.contains("<tool_call>"));
        assert!(prompt.contains("read_file"));
        let names = builtin_allowed_names(array);
        assert!(names.contains("read_file"));
        assert!(!names.contains("write_file"), "只读档不应暴露写工具");
    }

    #[test]
    fn builtin_results_payload_is_readable_and_honors_finish_hint() {
        let calls = serde_json::json!([{
            "id": "call_0", "type": "function",
            "function": {"name": "read_file", "arguments": {"path": "a.txt"}}
        }]);
        let results = serde_json::json!([{
            "name": "read_file", "result": {"path": "a.txt", "content": "hello"}
        }]);
        let payload = builtin_results_payload(&calls, &results, &[], false, false);
        assert!(payload.starts_with("<tool_results>"));
        assert!(payload.contains("read_file"));
        assert!(payload.contains("继续下一步"));
        let finished = builtin_results_payload(
            &calls,
            &results,
            &["诊断通过".to_string()],
            true,
            false,
        );
        assert!(finished.contains("诊断通过"));
        assert!(finished.contains("不要再调用工具"));
    }

    #[tokio::test]
    async fn builtin_tool_calls_execute_through_allowlist() {
        let dir = std::env::temp_dir().join(format!("foru-builtin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        let ws = Workspace {
            root: dir.clone(),
            permission: AgentPermission::Read,
            max_files: 50,
            max_read_bytes: 64 * 1024,
            max_shell_secs: 5,
            extra_excludes: String::new(),
            backup_dir: dir.join(".bak"),
        };
        let defs = agent_tool_defs(AgentPermission::Read);
        let allowed = builtin_allowed_names(defs.as_array().unwrap());

        let (calls, _) = parse_builtin_tool_calls(
            "<tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"a.txt\"}}</tool_call>",
        );
        let results = execute_tools(
            &calls,
            &reqwest::Client::new(),
            &crate::types::AppSettings::default(),
            &allowed,
            Some(&ws),
            &CancelToken::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(results[0]["name"], "read_file", "results={results}");
        assert_eq!(results[0]["result"]["preview"], "hello", "results={results}");

        // 模型幻觉出未提供的写工具：必须被白名单拦下，不能真的删文件。
        let (bad, _) = parse_builtin_tool_calls(
            "<tool_call>{\"name\":\"delete_file\",\"arguments\":{\"path\":\"a.txt\"}}</tool_call>",
        );
        let blocked = execute_tools(
            &bad,
            &reqwest::Client::new(),
            &crate::types::AppSettings::default(),
            &allowed,
            Some(&ws),
            &CancelToken::new(),
            None,
        )
        .await
        .unwrap();
        assert!(blocked[0]["result"]["error"]
            .as_str()
            .unwrap()
            .contains("本轮没有向模型提供"));
        assert!(dir.join("a.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn calls_mutate_workspace_detects_writes_but_not_reads() {
        let write = serde_json::json!([{
            "id": "1", "type": "function",
            "function": {"name": "edit_file", "arguments": "{}"}
        }]);
        assert!(calls_mutate_workspace(&write));

        let shell = serde_json::json!([{
            "id": "1", "type": "function",
            "function": {"name": "run_command", "arguments": "{}"}
        }]);
        assert!(calls_mutate_workspace(&shell));

        let mcp_write = serde_json::json!([{
            "id": "1", "type": "function",
            "function": {"name": "mcp__fs__write_file", "arguments": "{}"}
        }]);
        assert!(calls_mutate_workspace(&mcp_write));

        let reads = serde_json::json!([
            {"id": "1", "type": "function", "function": {"name": "read_file", "arguments": "{}"}},
            {"id": "2", "type": "function", "function": {"name": "code_index", "arguments": "{}"}},
            {"id": "3", "type": "function", "function": {"name": "git_status", "arguments": "{}"}}
        ]);
        assert!(!calls_mutate_workspace(&reads));
    }

    #[test]
    fn split_pinned_prefix_keeps_first_turns_stable() {
        let msg = |i: usize| MessageRecord {
            id: format!("m{i}"),
            session_id: "s".into(),
            role: if i % 2 == 0 { "user".into() } else { "assistant".into() },
            content: format!("c{i}"),
            token_count: None,
            created_at: i as i64,
            tool_calls_json: None,
            thinking: None,
            images_json: None,
            attachment_ids_json: None,
            model: None,
            elapsed_ms: None,
        };
        // 短会话：最早的 4 条本来就落在滑动窗口里 → 不重复钉前缀，行为不变。
        let short: Vec<_> = (0..6).map(msg).collect();
        let head: Vec<_> = (0..4).map(msg).collect();
        let (prefix, tail) = super::split_pinned_prefix(head, short.clone());
        assert!(prefix.is_empty(), "窗口装得下时不该重复前缀");
        assert_eq!(tail.len(), 6);
        assert_eq!(tail.first().unwrap().id, "m0");

        // 长会话：最早的 4 条被钉住，窗口滚动到最近的消息。
        let tail: Vec<_> = (14..20).map(msg).collect();
        let head: Vec<_> = (0..4).map(msg).collect();
        let (prefix, tail) = super::split_pinned_prefix(head, tail);
        let mut ids: Vec<_> = prefix.iter().map(|m| m.id.clone()).collect();
        ids.extend(tail.iter().map(|m| m.id.clone()));
        assert_eq!(ids, vec!["m0", "m1", "m2", "m3", "m14", "m15", "m16", "m17", "m18", "m19"]);

        // 下一轮追加两条后，前缀仍以同样的 4 条开头：KV 缓存前缀可命中。
        let next_tail: Vec<_> = (16..22).map(msg).collect();
        let head: Vec<_> = (0..4).map(msg).collect();
        let (prefix2, tail2) = super::split_pinned_prefix(head, next_tail);
        let ids2: Vec<_> = prefix2.iter().map(|m| m.id.clone()).collect();
        assert_eq!(&ids2[..], &ids[..4], "前缀必须逐轮完全一致");
        assert_eq!(tail2.first().unwrap().id, "m16");
    }

    /// 稳定前缀不能绕过摘要截断：会话被压缩后，最早的几条已经被摘要替代，
    /// 再钉回 prompt 等于把同一段对话的「原文版」和「摘要版」一起发给模型。
    #[test]
    fn pinned_prefix_respects_summary_cutoff() {
        let msg = |i: usize| MessageRecord {
            id: format!("m{i}"),
            session_id: "s".into(),
            role: if i % 2 == 0 { "user".into() } else { "assistant".into() },
            content: format!("c{i}"),
            token_count: None,
            created_at: i as i64 * 100,
            tool_calls_json: None,
            thinking: None,
            images_json: None,
            attachment_ids_json: None,
            model: None,
            elapsed_ms: None,
        };
        // 摘要覆盖到 created_at <= 500：最早的 4 条（0..4）全在覆盖区间内。
        let head: Vec<_> = (0..4).map(msg).collect();
        let kept = super::filter_after_cutoff(head, 500);
        assert!(
            kept.is_empty(),
            "已摘要的消息不能再被钉回 prompt，否则摘要被部分抵消"
        );
        // 截断点之后的消息原样保留，边界值（= 截断点）算已覆盖。
        let head: Vec<_> = (0..8).map(msg).collect();
        let kept = super::filter_after_cutoff(head, 500);
        let ids: Vec<_> = kept.iter().map(|m| m.id.clone()).collect();
        assert_eq!(ids, vec!["m6", "m7"]);
    }

    /// 接线本身：摘要存在时，前缀与窗口都要被过滤；没有摘要时原样保留。
    #[test]
    fn apply_summary_cutoff_filters_both_head_and_window() {
        let msg = |i: usize| MessageRecord {
            id: format!("m{i}"),
            session_id: "s".into(),
            role: if i % 2 == 0 { "user".into() } else { "assistant".into() },
            content: format!("c{i}"),
            token_count: None,
            created_at: i as i64 * 100,
            tool_calls_json: None,
            thinking: None,
            images_json: None,
            attachment_ids_json: None,
            model: None,
            elapsed_ms: None,
        };
        let head: Vec<_> = (0..4).map(msg).collect();
        let window: Vec<_> = (10..14).map(msg).collect();

        // 有摘要：前缀被截断点之前的部分全部过滤掉，窗口同理。
        let summary = ChatSummaryRecord {
            summary: "早期对话摘要".into(),
            cutoff_at: 500,
            compressed_count: 2,
            updated_at: 0,
            ..Default::default()
        };
        let (head_out, window_out) =
            super::apply_summary_cutoff(head.clone(), window.clone(), Some(&summary));
        assert!(
            head_out.is_empty(),
            "被摘要覆盖的前缀不能再进 prompt"
        );
        assert_eq!(window_out.len(), 4);

        // 没有摘要 / cutoff_at = 0：两条路径都原样保留，行为与从前一致。
        let (head_out, window_out) = super::apply_summary_cutoff(head.clone(), window.clone(), None);
        assert_eq!(head_out.len(), 4);
        assert_eq!(window_out.len(), 4);
        let empty = ChatSummaryRecord {
            summary: String::new(),
            cutoff_at: 0,
            compressed_count: 0,
            updated_at: 0,
            ..Default::default()
        };
        let (head_out, window_out) =
            super::apply_summary_cutoff(head.clone(), window.clone(), Some(&empty));
        assert_eq!(head_out.len(), 4);
        assert_eq!(window_out.len(), 4);
    }

    #[test]
    fn sink_first_delta_flushes_immediately_then_throttles() {
        use super::SinkState;
        use std::time::{Duration, Instant};
        let mut state = SinkState::default();
        let t0 = Instant::now();
        state.push(super::Delta {
            text: Some("你好".into()),
            thinking: None,
        });
        // 首个增量：窗口无历史发出记录 → 立即放行，不等待 16ms。
        let (text, thinking) = state.take_due_at(t0);
        assert_eq!(text, "你好");
        assert!(thinking.is_empty());

        // 窗口内连续到达的增量被合并，不逐 token 发送。
        state.push(super::Delta {
            text: Some("，".into()),
            thinking: None,
        });
        let (text, _) = state.take_due_at(t0 + Duration::from_millis(3));
        assert!(text.is_empty());
        assert!(state.next_flush_in().is_some());
        state.push(super::Delta {
            text: Some("世界".into()),
            thinking: None,
        });
        let (text, _) = state.take_due_at(t0 + Duration::from_millis(17));
        assert_eq!(text, "，世界");

        // 下一次唤醒时间在窗口到期后不再挂起，避免空转。
        assert!(state.next_flush_in().is_none());
    }

    // =====================================================================
    // P3.2 B7：完整工作流端到端集成测试（确定性 Mock Engine）
    // ---------------------------------------------------------------------
    // 真实运行（全部走生产代码）：
    //   SQLite 迁移 / create_task / 状态机 / ActivityRecorder / ApprovalBroker +
    //   审批持久化 / execute_tools_with_context 的 write_file 真实落盘 / File Changes
    //   采集 / Diff 计算与校验 / Checkpoint 快照 / 三方 Hash 恢复 / 原子写回 /
    //   恢复记录 + Activity 落库 / 各类历史查询 / 关闭重开数据库模拟重启。
    // Mock（确定性地替代真实模型推理）：
    //   模型本应「自行决定调用 write_file」，这里用一段固定的 tool-call JSON 代替
    //   模型输出（无模型进程、无网络）。审批人点击「批准」由测试内的 responder
    //   模拟，但仍经过真实 ApprovalBroker + approval::decide 持久化链路。
    // =====================================================================
    #[tokio::test]
    async fn p3_2_b7_full_workflow_e2e_with_mock_engine() {
        use crate::infra::file_diff as fd;
        use crate::infra::task as task_repo;
        use crate::types::ApprovalStatus;

        let tmp = std::env::temp_dir().join(format!("b7-e2e-{}", uuid::Uuid::new_v4()));
        let root = tmp.join("ws");
        let data_dir = tmp.join("data");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let db_path = tmp.join("app.db");

        // ---- 0. 真实 DB + 迁移 ----
        let mut conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::infra::migrations::run(&mut conn).unwrap();

        // ---- 1. 创建 Agent Task（真实 create_task）----
        let mut cfg = crate::types::SessionConfig::default();
        cfg.workspace_path = root.to_string_lossy().to_string();
        cfg.agent_mode = true;
        cfg.agent_permission = "full".to_string();
        let task = task_repo::create_task(&conn, "e2e：更新 note.txt", Some("mock-model"), &cfg).unwrap();
        let task_id = task.id.clone();
        let turn_id = "turn-e2e".to_string();
        assert_eq!(task.status, crate::types::TaskStatus::Pending);
        drop(conn);
        let db: crate::infra::db::Db = std::sync::Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open(&db_path).unwrap(),
        ));
        { db.lock().unwrap().pragma_update(None, "foreign_keys", "ON").unwrap(); }

        // ---- 2. Agent 执行：BeginTurn → running（真实状态机）----
        {
            let c = db.lock().unwrap();
            task_repo::transition(&c, &task_id, &task_repo::Transition::BeginTurn { turn_id: turn_id.clone() }).unwrap();
            assert_eq!(
                task_repo::task_state(&c, &task_id).unwrap().unwrap().status,
                Some(crate::types::TaskStatus::Running)
            );
        }

        // ---- 3. Activity：任务开始（真实记录器）----
        let activity = crate::infra::activity::ActivityRecorder::new(
            Some(db.clone()), task_id.clone(), turn_id.clone(), None,
        );
        activity.record(
            crate::infra::activity::event_type::TASK_STARTED,
            "任务开始执行", "e2e", crate::infra::activity::status::RUNNING,
            json!({ "turnId": turn_id }),
        ).await;

        // ---- 4. Checkpoint A：快照原始内容（真实快照）----
        let original = "original line\nsecond line\n";
        std::fs::write(root.join("note.txt"), original).unwrap();
        let cp = crate::infra::checkpoint::create(&data_dir, &task_id, &root, "", "e2e-before")
            .unwrap().unwrap();
        let cp_id = cp.meta.id.clone();
        let a_hash = crate::infra::restore::hash_text(original);

        // ---- 5. 审批 + 工具写文件（Mock 模型工具调用，真实审批/落盘/采集）----
        let approvals = crate::state::ApprovalBroker::new();
        let channel: tauri::ipc::Channel<ChatEvent> = tauri::ipc::Channel::new(|_| Ok(()));
        let meta = ChatEventMeta {
            request_id: "e2e".into(), session_id: task_id.clone(), turn_id: turn_id.clone(),
        };
        let file_rec = crate::infra::file_changes::FileChangeRecorder::new(
            Some(db.clone()), task_id.clone(), turn_id.clone(), None,
        );
        let ctx = super::ApprovalContext {
            approvals: &approvals,
            channel: &channel,
            meta: &meta,
            session_id: &task_id,
            task_db: Some(db.clone()),
            approval_db: db.clone(),
            activity: Some(&activity),
            file_changes: Some(&file_rec),
            auto_approve: false,
            timeout_secs: 30,
            engine: None,
            subagent_engine: None,
        };
        let ws = test_workspace(&root, AgentPermission::Full);
        let updated = "updated line\nsecond line\n";
        // 下面这段 tool-call JSON 是「Mock Engine 的输出」：确定性地替代模型推理。
        let calls = json!([{
            "id": "w1",
            "function": {
                "name": "write_file",
                "arguments": format!("{{\"path\":\"note.txt\",\"content\":{}}}", serde_json::to_string(updated).unwrap())
            }
        }]);
        let allowed = allowed_tool_names(&Some(json!([{"function":{"name":"write_file"}}])));

        // Mock 审批人：等审批落库后批准（仍走真实 decide 持久化 + Broker 唤醒）。
        let db_r = db.clone();
        let approvals_r = &approvals;
        let responder = async {
            let mut aid: Option<String> = None;
            for _ in 0..2000 {
                // 只在首次从 DB 找到 pending 审批；此后 decide 已把状态改为 approved，
                // 必须用记住的 id 继续重试 respond（waiter 落库后才登记）。
                if aid.is_none() {
                    aid = {
                        let c = db_r.lock().unwrap();
                        c.query_row("SELECT approval_id FROM approvals WHERE status='pending' ORDER BY rowid LIMIT 1", [], |r| r.get(0)).ok()
                    };
                }
                if let Some(ref id) = aid {
                    {
                        let c = db_r.lock().unwrap();
                        // 幂等：重复 decide 返回 false 属正常。
                        let _ = crate::infra::approval::decide(
                            &c, id, ApprovalStatus::Approved,
                            crate::infra::approval::decision::ALLOW, None,
                            crate::infra::fsutil::now_ms(),
                        );
                    }
                    // 决策已在 DB 落库即安全放行；Broker waiter 落库后才登记，重试到出现。
                    if approvals_r.respond(id, crate::state::ApprovalDecision::Allow) {
                        return;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            panic!("E2E：审批请求未在预期时间内落库或被唤醒");
        };
        let http_client = reqwest::Client::new();
        let app_settings = crate::types::AppSettings::default();
        let tool_cancel = CancelToken::new();
        let (results, ()) = tokio::join!(
            super::execute_tools_with_context(
                &calls, &http_client, &app_settings,
                &allowed, Some(&ws), &tool_cancel, Some(&ctx), None, Some(&task_id),
            ),
            responder,
        );
        let results = results.unwrap();
        assert!(results[0]["result"]["error"].is_null(), "写文件应成功: {}", results[0]);
        assert_eq!(std::fs::read_to_string(root.join("note.txt")).unwrap(), updated);

        // ---- 6. 审批一致性：approved + allow，任务回到 running ----
        {
            let c = db.lock().unwrap();
            let (status, decision): (String, Option<String>) = c.query_row(
                "SELECT status, decision FROM approvals WHERE session_id=?1", [&task_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).unwrap();
            assert_eq!(status, "approved");
            assert_eq!(decision.as_deref(), Some("allow"));
            assert_eq!(
                task_repo::task_state(&c, &task_id).unwrap().unwrap().status,
                Some(crate::types::TaskStatus::Running)
            );
        }

        // ---- 7. File Changes + Diff：精确记录、hash 一致、差异 ready ----
        let (change, diff_summary) = {
            let c = db.lock().unwrap();
            let page = fc::list_for_session(&c, &task_id, None, None, 50, None).unwrap().unwrap();
            assert_eq!(page.items.len(), 1, "应落一条精确文件变更");
            let change = page.items[0].clone();
            assert_eq!(change.operation, crate::types::FileOperation::Modified);
            assert_eq!(change.confidence, crate::types::FileChangeConfidence::Exact);
            assert_eq!(change.after_hash.as_deref(), Some(crate::infra::restore::hash_text(updated).as_str()));
            let detail = fd::get_detail(&c, &change).unwrap();
            (change, detail.summary)
        };
        assert_eq!(diff_summary.status, fd::status::READY, "差异应可验证");

        // ---- 8. 任务终态：complete → completed（真实状态机）----
        {
            let c = db.lock().unwrap();
            task_repo::transition(&c, &task_id, &task_repo::Transition::Complete { turn_id: turn_id.clone() }).unwrap();
        }
        activity.record(
            crate::infra::activity::event_type::TASK_COMPLETED,
            "任务完成", "e2e", crate::infra::activity::status::SUCCESS, json!({}),
        ).await;

        // ---- 9. 恢复预览：三方 Hash（C==B≠A → 可恢复）----
        let (exec, records) = {
            let c = db.lock().unwrap();
            let baselines = crate::infra::restore::gather_baselines(&c, &task_id).unwrap();
            let cp = crate::infra::checkpoint::load(&data_dir, &task_id, &cp_id).unwrap();
            let preview = crate::infra::restore::build_preview(&task_id, &cp, &baselines, Some(&root));
            let d = preview.decisions.iter().find(|d| d.file_path == "note.txt").unwrap();
            assert_eq!(d.safety, crate::types::RestoreSafety::Restorable, "C==B≠A 应可恢复");
            assert!(d.can_restore);
            assert_eq!(d.restore_target_hash.as_deref(), Some(a_hash.as_str()));
            let items = [crate::infra::restore::RestoreExecuteItem {
                file_path: "note.txt".into(),
                preview_current_hash: d.current_hash.clone(),
            }];
            crate::infra::restore::execute(&task_id, &cp, &baselines, Some(&root), &items).unwrap()
        };
        assert_eq!(exec.restored_count, 1);
        assert_eq!(std::fs::read_to_string(root.join("note.txt")).unwrap(), original, "应恢复到快照内容");

        // ---- 10. 恢复记录 + Activity 落库（真实）----
        {
            let c = db.lock().unwrap();
            crate::infra::restore::persist_execution(&c, &exec, &records).unwrap();
        }

        // ---- 11. 历史记录查询 + 关闭重开数据库模拟重启 ----
        drop(db);
        {
            let mut conn2 = rusqlite::Connection::open(&db_path).unwrap();
            conn2.pragma_update(None, "foreign_keys", "ON").unwrap();
            crate::infra::migrations::run(&mut conn2).unwrap(); // 幂等
            // Task 终态持久化。
            assert_eq!(
                task_repo::task_detail(&conn2, &task_id).unwrap().unwrap().summary.status,
                crate::types::TaskStatus::Completed,
            );
            // File Changes 持久化。
            assert_eq!(fc::list_for_session(&conn2, &task_id, None, None, 50, None).unwrap().unwrap().items.len(), 1);
            // Diff 持久化。
            assert_eq!(fd::get_detail(&conn2, &change).unwrap().summary.status, fd::status::READY);
            // 恢复历史持久化。
            let hist = crate::infra::restore::list_for_task(&conn2, &task_id, 50, None).unwrap();
            assert_eq!(hist.len(), 1);
            assert_eq!(hist[0].restore_status, crate::infra::restore::status::RESTORED);
            assert_eq!(hist[0].restored_hash.as_deref(), Some(a_hash.as_str()));
            // Activity 关联：任务开始 / 审批 / 文件变更 / 恢复 都在同一 task 下。
            let acts = crate::infra::activity::list_for_session(&conn2, &task_id, 200, None).unwrap().unwrap();
            let types: Vec<&str> = acts.items.iter().map(|a| a.event_type.as_str()).collect();
            assert!(types.contains(&"task_started"));
            assert!(types.contains(&"approval_requested"));
            assert!(types.contains(&"approval_approved"));
            assert!(types.contains(&"file_modified"));
            assert!(types.contains(&"restore_started"));
            assert!(types.contains(&"restore_file_restored"));
            assert!(types.contains(&"restore_completed"));
            assert!(acts.items.iter().all(|a| a.session_id == task_id));
            // 不同 Task 严格隔离。
            assert!(crate::infra::restore::list_for_task(&conn2, "task-other", 50, None).unwrap().is_empty());
            assert!(fc::list_for_session(&conn2, "task-other", None, None, 50, None).unwrap().is_none());
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // =====================================================================
    // P3.2 第四阶段：真实本地模型驱动的完整链路验收（需外部模型服务，故 #[ignore]）
    // ---------------------------------------------------------------------
    // 与 B7 Mock E2E 的唯一区别：write_file 的 tool-call 由**真实本地模型**
    // （OpenAI 兼容端点 127.0.0.1:13300，可用 FORU_REAL_MODEL_BASE 覆盖）产出，
    // 而非测试内写死的 JSON。其余链路全部复用同一批生产代码：
    //   create_task / 状态机 / ActivityRecorder / ApprovalBroker + approval::decide /
    //   execute_tools_with_context 真实落盘 / File Changes 采集 / Diff 计算与校验 /
    //   Checkpoint 快照 / 三方 Hash 恢复 / 原子写回 / 记录落库 / 关闭重开数据库。
    //
    // 运行方式（先启动真实模型服务）：
    //   cargo test --lib p3_2_real_model_full_workflow -- --ignored --nocapture
    // 未设置 FORU_REAL_MODEL_BASE 或服务不可用时直接跳过，不影响常规测试套件。
    // =====================================================================
    #[tokio::test]
    #[ignore = "需要真实本地模型 OpenAI 兼容服务（默认 127.0.0.1:13300）"]
    async fn p3_2_real_model_full_workflow() {
        use crate::engine::openai_compat::OpenAiCompat;
        use crate::infra::file_diff as fd;
        use crate::infra::task as task_repo;
        use crate::types::ApprovalStatus;

        // 未显式开启真机验收则跳过（避免常规 CI/本地缺少服务时误失败）。
        let Ok(base) = std::env::var("FORU_REAL_MODEL_BASE") else {
            eprintln!("[real-e2e] 未设置 FORU_REAL_MODEL_BASE，跳过真机验收");
            return;
        };

        // ---- 0. 真实模型：先验证服务健康 + 产出 write_file tool-call ----
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .unwrap();
        let health = format!("{}/health", base.trim_end_matches('/'));
        match http.get(&health).send().await {
            Ok(r) if r.status().is_success() => {}
            other => {
                eprintln!("[real-e2e] 真实模型服务不可用（{health}）：{other:?}，跳过");
                return;
            }
        }
        let model_tag = std::env::var("FORU_REAL_MODEL_TAG").unwrap_or_else(|_| "local".into());
        // OpenAiCompat 内部会自行拼接 /v1/chat/completions，base 只到根。
        let engine = OpenAiCompat::new(
            http.clone(),
            base.trim_end_matches('/').to_string(),
            None::<String>,
            model_tag.clone(),
            "real-e2e",
        );
        let system = "你是一个文件编辑助手。必须用 write_file 工具完成用户的修改请求。";
        let user = "请把 note.txt 的内容改成如下两行（保留末尾换行）：\n---\nreal model line\nsecond line\n---";
        let msgs = [
            ChatMessage::text("system", system),
            ChatMessage::text("user", user),
        ];
        let tools = json!([{
            "type":"function",
            "function":{
                "name":"write_file",
                "description":"写入文件内容",
                "parameters":{"type":"object","properties":{
                    "path":{"type":"string"},"content":{"type":"string"}
                },"required":["path","content"]}
            }
        }]);
        let req = ChatReq {
            model: model_tag.clone(),
            messages: &msgs,
            temperature: Some(0.0),
            max_tokens: Some(200),
            tools: Some(&tools),
            tool_choice: Some(json!("auto")),
            ..Default::default()
        };
        let done = engine
            .chat_once(&req, &CancelToken::new())
            .await
            .expect("[real-e2e] 真实模型推理失败");
        let calls = done.tool_calls.clone().expect("[real-e2e] 真实模型未产出 tool_call");
        let calls = if calls.is_string() {
            serde_json::from_str::<serde_json::Value>(calls.as_str().unwrap()).unwrap()
        } else {
            calls
        };
        let arr = calls.as_array().expect("[real-e2e] tool_calls 不是数组");
        assert!(!arr.is_empty(), "[real-e2e] 真实模型未调用任何工具");
        let first = &arr[0];
        let name = first["function"]["name"].as_str()
            .or_else(|| first["name"].as_str()).unwrap_or("");
        assert_eq!(name, "write_file", "[real-e2e] 真实模型未选择 write_file，实际: {name}");
        let args: serde_json::Value = {
            let a = &first["function"]["arguments"];
            if a.is_string() { serde_json::from_str(a.as_str().unwrap()).unwrap() } else { a.clone() }
        };
        let rel_path = args["path"].as_str().expect("[real-e2e] 缺 path").to_string();
        // 屏蔽模型可能写的目录前缀，只取文件名，工作区根目录即 note.txt。
        let file_name = std::path::Path::new(&rel_path)
            .file_name().and_then(|s| s.to_str()).unwrap_or("note.txt").to_string();
        let model_content = args["content"].as_str().expect("[real-e2e] 缺 content").to_string();
        assert!(model_content.contains("real model line"), "[real-e2e] 真实模型写入内容不符: {model_content:?}");
        eprintln!("[real-e2e] 真实模型工具调用: {name}({rel_path}) content={model_content:?}");

        // ---- 1~4. 复用 B7 真实链路：DB / Task / 状态机 / Activity / Checkpoint ----
        let tmp = std::env::temp_dir().join(format!("real-e2e-{}", uuid::Uuid::new_v4()));
        let root = tmp.join("ws");
        let data_dir = tmp.join("data");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let db_path = tmp.join("app.db");
        let mut conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::infra::migrations::run(&mut conn).unwrap();

        let mut cfg = crate::types::SessionConfig::default();
        cfg.workspace_path = root.to_string_lossy().to_string();
        cfg.agent_mode = true;
        cfg.agent_permission = "full".to_string();
        let task = task_repo::create_task(&conn, "real-e2e：真实模型改文件", Some(&model_tag), &cfg).unwrap();
        let task_id = task.id.clone();
        let turn_id = "turn-real".to_string();
        drop(conn);
        let db: crate::infra::db::Db = std::sync::Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open(&db_path).unwrap(),
        ));
        { db.lock().unwrap().pragma_update(None, "foreign_keys", "ON").unwrap(); }
        {
            let c = db.lock().unwrap();
            task_repo::transition(&c, &task_id, &task_repo::Transition::BeginTurn { turn_id: turn_id.clone() }).unwrap();
        }
        let activity = crate::infra::activity::ActivityRecorder::new(
            Some(db.clone()), task_id.clone(), turn_id.clone(), None,
        );
        activity.record(
            crate::infra::activity::event_type::TASK_STARTED,
            "真实模型任务开始", "real-e2e", crate::infra::activity::status::RUNNING,
            json!({ "turnId": turn_id }),
        ).await;

        // Checkpoint A：快照原始内容。
        let original = "original line\nsecond line\n";
        let target = root.join(&file_name);
        std::fs::write(&target, original).unwrap();
        let cp = crate::infra::checkpoint::create(&data_dir, &task_id, &root, "", "real-before")
            .unwrap().unwrap();
        let cp_id = cp.meta.id.clone();
        let a_hash = crate::infra::restore::hash_text(original);

        // ---- 5. 真实审批 Broker + 真实工具落盘（tool-call 来自真实模型）----
        let approvals = crate::state::ApprovalBroker::new();
        let channel: tauri::ipc::Channel<ChatEvent> = tauri::ipc::Channel::new(|_| Ok(()));
        let meta = ChatEventMeta {
            request_id: "real-e2e".into(), session_id: task_id.clone(), turn_id: turn_id.clone(),
        };
        let file_rec = crate::infra::file_changes::FileChangeRecorder::new(
            Some(db.clone()), task_id.clone(), turn_id.clone(), None,
        );
        let ctx = super::ApprovalContext {
            approvals: &approvals,
            channel: &channel,
            meta: &meta,
            session_id: &task_id,
            task_db: Some(db.clone()),
            approval_db: db.clone(),
            activity: Some(&activity),
            file_changes: Some(&file_rec),
            auto_approve: false,
            timeout_secs: 30,
            engine: None,
            subagent_engine: None,
        };
        let ws = test_workspace(&root, AgentPermission::Full);
        let allowed = allowed_tool_names(&Some(json!([{"function":{"name":"write_file"}}])));
        let db_r = db.clone();
        let approvals_r = &approvals;
        let responder = async {
            let mut aid: Option<String> = None;
            for _ in 0..2000 {
                if aid.is_none() {
                    aid = {
                        let c = db_r.lock().unwrap();
                        c.query_row("SELECT approval_id FROM approvals WHERE status='pending' ORDER BY rowid LIMIT 1", [], |r| r.get(0)).ok()
                    };
                }
                if let Some(ref id) = aid {
                    {
                        let c = db_r.lock().unwrap();
                        let _ = crate::infra::approval::decide(
                            &c, id, ApprovalStatus::Approved,
                            crate::infra::approval::decision::ALLOW, None,
                            crate::infra::fsutil::now_ms(),
                        );
                    }
                    if approvals_r.respond(id, crate::state::ApprovalDecision::Allow) { return; }
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            panic!("[real-e2e] 审批请求未落库或未被唤醒");
        };
        let app_settings = crate::types::AppSettings::default();
        let tool_cancel = CancelToken::new();
        let (results, ()) = tokio::join!(
            super::execute_tools_with_context(
                &calls, &http, &app_settings,
                &allowed, Some(&ws), &tool_cancel, Some(&ctx), None, Some(&task_id),
            ),
            responder,
        );
        let results = results.unwrap();
        assert!(results[0]["result"]["error"].is_null(), "[real-e2e] 写文件失败: {}", results[0]);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), model_content, "[real-e2e] 落盘内容与真实模型输出不一致");

        // ---- 6. 审批一致性 ----
        {
            let c = db.lock().unwrap();
            let (status, decision): (String, Option<String>) = c.query_row(
                "SELECT status, decision FROM approvals WHERE session_id=?1", [&task_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).unwrap();
            assert_eq!(status, "approved");
            assert_eq!(decision.as_deref(), Some("allow"));
        }

        // ---- 7. File Changes + Diff（真实采集 + hash 校验）----
        let change = {
            let c = db.lock().unwrap();
            let page = fc::list_for_session(&c, &task_id, None, None, 50, None).unwrap().unwrap();
            assert_eq!(page.items.len(), 1, "[real-e2e] 应落一条精确文件变更");
            let change = page.items[0].clone();
            assert_eq!(change.confidence, crate::types::FileChangeConfidence::Exact);
            assert_eq!(change.after_hash.as_deref(), Some(crate::infra::restore::hash_text(&model_content).as_str()));
            let detail = fd::get_detail(&c, &change).unwrap();
            assert_eq!(detail.summary.status, fd::status::READY, "[real-e2e] 差异应可验证");
            change
        };

        // ---- 8. 终态 ----
        {
            let c = db.lock().unwrap();
            task_repo::transition(&c, &task_id, &task_repo::Transition::Complete { turn_id: turn_id.clone() }).unwrap();
        }
        activity.record(
            crate::infra::activity::event_type::TASK_COMPLETED,
            "真实模型任务完成", "real-e2e", crate::infra::activity::status::SUCCESS, json!({}),
        ).await;

        // ---- 9~10. 三方 Hash 恢复 + 记录落库 ----
        {
            let c = db.lock().unwrap();
            let baselines = crate::infra::restore::gather_baselines(&c, &task_id).unwrap();
            let cp = crate::infra::checkpoint::load(&data_dir, &task_id, &cp_id).unwrap();
            let preview = crate::infra::restore::build_preview(&task_id, &cp, &baselines, Some(&root));
            let d = preview.decisions.iter().find(|d| d.file_path == file_name).unwrap();
            assert_eq!(d.safety, crate::types::RestoreSafety::Restorable, "[real-e2e] C==B≠A 应可恢复");
            let items = [crate::infra::restore::RestoreExecuteItem {
                file_path: file_name.clone(), preview_current_hash: d.current_hash.clone(),
            }];
            let (exec, records) = crate::infra::restore::execute(&task_id, &cp, &baselines, Some(&root), &items).unwrap();
            assert_eq!(exec.restored_count, 1);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), original, "[real-e2e] 应恢复到快照 A");
            crate::infra::restore::persist_execution(&c, &exec, &records).unwrap();
        }

        // ---- 11. 关闭重开数据库：验证状态与历史持久化 ----
        drop(db);
        {
            let mut conn2 = rusqlite::Connection::open(&db_path).unwrap();
            conn2.pragma_update(None, "foreign_keys", "ON").unwrap();
            crate::infra::migrations::run(&mut conn2).unwrap();
            assert_eq!(
                task_repo::task_detail(&conn2, &task_id).unwrap().unwrap().summary.status,
                crate::types::TaskStatus::Completed,
            );
            assert_eq!(fc::list_for_session(&conn2, &task_id, None, None, 50, None).unwrap().unwrap().items.len(), 1);
            assert_eq!(fd::get_detail(&conn2, &change).unwrap().summary.status, fd::status::READY);
            let hist = crate::infra::restore::list_for_task(&conn2, &task_id, 50, None).unwrap();
            assert_eq!(hist.len(), 1);
            assert_eq!(hist[0].restore_status, crate::infra::restore::status::RESTORED);
            assert_eq!(hist[0].restored_hash.as_deref(), Some(a_hash.as_str()));
            let acts = crate::infra::activity::list_for_session(&conn2, &task_id, 200, None).unwrap().unwrap();
            let types: Vec<&str> = acts.items.iter().map(|a| a.event_type.as_str()).collect();
            for t in ["task_started", "approval_requested", "approval_approved", "file_modified", "restore_started", "restore_file_restored", "restore_completed"] {
                assert!(types.contains(&t), "[real-e2e] 缺少 Activity 事件: {t}");
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
        eprintln!("[real-e2e] 真实模型完整链路验收通过 ✓");
    }

    /// P1 真机长对话验收（需要本地 OpenAI 兼容服务，故默认忽略）。
    ///
    /// 运行：
    ///   FORU_REAL_MODEL_BASE=http://127.0.0.1:13300 \
    ///   FORU_REAL_MODEL_CTX=4096 \
    ///   cargo test --lib p1_real_model_long_conversation -- --ignored --nocapture
    ///
    /// 验证：超长历史在请求前被判定为 Compact；裁剪后预算回到窗口内；
    /// 真实模型能正常返回，而不是 exceed_context_size_error / HTTP 400。
    #[tokio::test]
    #[ignore = "需要真实本地模型 OpenAI 兼容服务"]
    async fn p1_real_model_long_conversation() {
        use crate::engine::openai_compat::OpenAiCompat;

        let Ok(base) = std::env::var("FORU_REAL_MODEL_BASE") else {
            eprintln!("[p1-real] 未设置 FORU_REAL_MODEL_BASE，跳过真机验收");
            return;
        };
        let window_tokens: u64 = std::env::var("FORU_REAL_MODEL_CTX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4096);
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .unwrap();
        let health = format!("{}/health", base.trim_end_matches('/'));
        if !http.get(&health).send().await.is_ok_and(|r| r.status().is_success()) {
            eprintln!("[p1-real] 真实模型服务不可用（{health}），跳过");
            return;
        }

        let mut messages = vec![ChatMessage::text("system", "你是简洁的助手。")];
        for i in 0..80 {
            messages.push(ChatMessage::text(
                "user",
                &format!("第 {i} 轮问题：{}", "请记住这段历史上下文。".repeat(30)),
            ));
            messages.push(ChatMessage::text(
                "assistant",
                &format!("第 {i} 轮回答：{}", "已收到，继续。".repeat(30)),
            ));
        }
        messages.push(ChatMessage::text("user", "只用一句话总结上面发生过什么。"));
        let window = budget_window(window_tokens);
        let before = context_budget::budget_from_assembled(
            &messages, None, window, 256, false, 1.0,
        );
        context_budget::log_report(&before, "p1-real", "openai-compatible");
        assert!(
            matches!(context_budget::decide(&before), BudgetAction::Compact { .. }),
            "真机长对话应触发压缩"
        );
        let dropped = context_budget::safe_trim_messages(
            &mut messages,
            Some("早期历史：多轮问答，助手持续确认收到上下文。"),
            before.ceiling,
        );
        let after = context_budget::budget_from_assembled(
            &messages, None, window, 256, false, 1.0,
        );
        assert_eq!(context_budget::decide(&after), BudgetAction::Send);
        eprintln!(
            "[p1-real] 窗口={window_tokens} 裁剪前={} 裁剪后={} 丢弃={dropped}",
            before.total, after.total
        );

        let model = std::env::var("FORU_REAL_MODEL_TAG").unwrap_or_else(|_| "local".into());
        let engine = OpenAiCompat::new(
            http,
            base.trim_end_matches('/').to_string(),
            None::<String>,
            model,
            "p1-real",
        );
        let request = ChatReq {
            messages: &messages,
            max_tokens: Some(256),
            ..Default::default()
        };
        let done = engine
            .chat_once(&request, &CancelToken::new())
            .await
            .expect("裁剪后的请求应被真实模型接受");
        // Spark 是思考型模型，正文可能为空而 thinking 有内容；两者至少一个非空即正常。
        let has_body = !done.content.trim().is_empty();
        let has_thinking = done
            .thinking
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty());
        assert!(has_body || has_thinking, "模型应有正常回复");
        assert!(
            !context_budget::is_context_overflow_error(&done.content),
            "不应出现上下文超限提示"
        );
        eprintln!(
            "[p1-real] 引擎实测 prompt_tokens={:?} body={has_body} thinking={has_thinking}",
            done.prompt_tokens
        );
        eprintln!("[p1-real] 真实模型长对话验收通过 ✓");
    }

    // ===== P1：上下文预算与自动压缩 =====

    fn budget_window(active: u64) -> WindowInfo {
        WindowInfo { tokens: active, source: "engineActive" }
    }

    fn long_history() -> Vec<ChatMessage> {
        let mut messages = vec![ChatMessage::text("system", "必须保留的系统规则")];
        for i in 0..60 {
            messages.push(ChatMessage::text(
                "user",
                &format!("历史问题 {i}：{}", "长".repeat(100)),
            ));
            messages.push(ChatMessage::text(
                "assistant",
                &format!("历史回答 {i}：{}", "答".repeat(100)),
            ));
        }
        messages.push(ChatMessage::text("user", "当前问题"));
        messages
    }

    #[test]
    fn p1_short_conversation_is_sent_without_compaction() {
        let messages = vec![
            ChatMessage::text("system", "规则"),
            ChatMessage::text("user", "你好"),
        ];
        let report = context_budget::budget_from_assembled(
            &messages, None, budget_window(16_384), 512, false, 1.0,
        );
        assert_eq!(context_budget::decide(&report), BudgetAction::Send);
    }

    #[test]
    fn p1_over_budget_history_is_trimmed_then_sent() {
        let mut messages = long_history();
        let window = budget_window(4096);
        let before = context_budget::budget_from_assembled(
            &messages, None, window, 512, false, 1.0,
        );
        assert!(matches!(context_budget::decide(&before), BudgetAction::Compact { .. }));

        let dropped = context_budget::safe_trim_messages(
            &mut messages, Some("早期对话摘要"), before.ceiling,
        );
        assert!(dropped > 0, "应裁剪早期消息");
        let after = context_budget::budget_from_assembled(
            &messages, None, window, 512, false, 1.0,
        );
        assert_eq!(context_budget::decide(&after), BudgetAction::Send);
        assert_eq!(messages.last().unwrap().content, "当前问题", "当前输入永不丢弃");
        assert!(messages[0].content.contains("早期对话摘要"), "摘要并入 system");
    }

    #[test]
    fn p1_summary_failure_degrades_without_orphan_tool_and_still_fits() {
        let mut messages = long_history();
        // 在历史中插入一组完整的工具轮次。
        messages.insert(
            3,
            ChatMessage {
                role: "assistant".into(),
                content: String::new(),
                images: None,
                tool_calls: Some(json!([{"id":"t1","function":{"name":"read_file"}}])),
                tool_call_id: None,
            },
        );
        messages.insert(
            4,
            ChatMessage {
                role: "tool".into(),
                content: "文件内容".into(),
                images: None,
                tool_calls: None,
                tool_call_id: Some("t1".into()),
            },
        );
        let window = budget_window(4096);
        let before = context_budget::budget_from_assembled(
            &messages, None, window, 512, false, 1.0,
        );
        let dropped = context_budget::safe_trim_messages(&mut messages, None, before.ceiling);
        assert!(dropped > 0);
        let after = context_budget::budget_from_assembled(
            &messages, None, window, 512, false, 1.0,
        );
        assert_eq!(context_budget::decide(&after), BudgetAction::Send);
        assert_eq!(messages.last().unwrap().content, "当前问题");
        // 不存在孤儿 tool：有 tool 结果时必定还能找到 assistant(tool_calls)。
        let has_calls = messages.iter().any(|m| m.tool_calls.is_some());
        assert!(!messages.iter().any(|m| m.role == "tool") || has_calls);
    }

    #[test]
    fn p1_long_single_input_cannot_be_hidden_by_trimming_history() {
        let mut messages = vec![
            ChatMessage::text("system", "规则"),
            ChatMessage::text("user", "可裁剪的历史"),
            ChatMessage::text("user", &"超长输入".repeat(8_000)),
        ];
        let window = budget_window(8192);
        let before = context_budget::budget_from_assembled(
            &messages, None, window, 512, false, 1.0,
        );
        assert!(matches!(context_budget::decide(&before), BudgetAction::CannotFit { .. }));
        let dropped = context_budget::safe_trim_messages(&mut messages, None, before.ceiling);
        assert_eq!(dropped, 1, "只丢历史也救不了超长单条输入");
        let after = context_budget::budget_from_assembled(
            &messages, None, window, 512, false, 1.0,
        );
        assert!(matches!(context_budget::decide(&after), BudgetAction::CannotFit { .. }));
    }

    #[test]
    fn p1_budget_adapts_to_different_model_windows() {
        let messages = long_history();
        let small = context_budget::budget_from_assembled(
            &messages, None, budget_window(8192), 512, false, 1.0,
        );
        let large = context_budget::budget_from_assembled(
            &messages, None, budget_window(131_072), 512, false, 1.0,
        );
        assert!(matches!(context_budget::decide(&small), BudgetAction::Compact { .. }));
        assert_eq!(context_budget::decide(&large), BudgetAction::Send);
    }

    fn transcript_record(role: &str, content: &str, calls: Option<serde_json::Value>) -> MessageRecord {
        MessageRecord {
            id: String::new(),
            session_id: String::new(),
            role: role.into(),
            content: content.into(),
            token_count: None,
            created_at: 0,
            tool_calls_json: calls.map(|v| v.to_string()),
            thinking: None,
            images_json: None,
            attachment_ids_json: None,
            model: None,
            elapsed_ms: None,
        }
    }

    #[test]
    fn p1_compression_transcript_keeps_tool_round_and_agent_progress() {
        let older = vec![
            transcript_record("user", "用户要求：用 Rust 完成修复并跑测试", None),
            transcript_record(
                "assistant",
                "已写入文件",
                Some(json!([{"function":{"name":"write_file"},"result":"已写 src/main.rs"}])),
            ),
            transcript_record("user", "最近进度：测试还没跑", None),
        ];
        let transcript = build_compression_transcript(&older, 1_000);
        assert!(transcript.contains("用户要求：用 Rust 完成修复并跑测试"));
        assert!(transcript.contains("[工具:write_file → 已写 src/main.rs]"));
        assert!(transcript.contains("最近进度：测试还没跑"));
        assert!(
            transcript.find("用户要求").unwrap() < transcript.find("最近进度").unwrap(),
            "转录必须保持时间正序"
        );
        // 窗口太小则放弃压缩，不能把明显超限的摘要请求发给模型。
        assert!(build_compression_transcript(&older, 10).is_empty());
    }

}


/// P5.2 补充修复回归：发消息门禁绝不隐式恢复模型。
///
/// 「持久化的模型选择」与「实际运行状态」必须严格分离：
/// - 刚启动 / 空闲卸载 / 用户卸载后 state=idle/stopped 且无 adapter，
///   必须 NeedManualLoad，不能因为 active_target 还在就自动加载；
/// - 只有 ready + adapter 才 Ready；loading 只等待用户主动加载；error 报失败。
#[cfg(test)]
mod load_gate_tests {
    use super::{chat_load_gate, ChatLoadGate, NO_MODEL_LOADED_HINT};

    #[test]
    fn fresh_start_without_adapter_requires_manual_load() {
        // 启动后默认状态 idle，即使数据库里存着 active_target 也不能加载。
        assert_eq!(chat_load_gate("idle", false), ChatLoadGate::NeedManualLoad);
        assert_eq!(chat_load_gate("stopped", false), ChatLoadGate::NeedManualLoad);
        assert_eq!(chat_load_gate("", false), ChatLoadGate::NeedManualLoad);
    }

    #[test]
    fn ready_without_adapter_is_not_treated_as_loaded() {
        // ready 但 adapter 缺失（状态与 inner 不一致）不能放行，否则 deref 空适配器。
        assert_eq!(chat_load_gate("ready", false), ChatLoadGate::NeedManualLoad);
    }

    #[test]
    fn only_ready_with_adapter_is_allowed() {
        assert_eq!(chat_load_gate("ready", true), ChatLoadGate::Ready);
    }

    #[test]
    fn loading_waits_for_user_initiated_load() {
        assert_eq!(chat_load_gate("loading", false), ChatLoadGate::WaitUserLoading);
    }

    #[test]
    fn error_state_reports_failure() {
        assert_eq!(chat_load_gate("error", false), ChatLoadGate::Failed);
    }

    #[test]
    fn no_model_hint_tells_user_to_load_manually() {
        assert!(NO_MODEL_LOADED_HINT.contains("主动加载"));
    }
}
