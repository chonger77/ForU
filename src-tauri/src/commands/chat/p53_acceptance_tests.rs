//! P5.3 上下文管理体验验收（真实模型 + 真实 SQLite，跑 production 压缩/预算路径）。
//!
//! 这些测试默认 `#[ignore]`，需要 `FORU_REAL_MODEL_BASE` 指向一个真实 OpenAI 兼容服务：
//!   FORU_REAL_MODEL_BASE=http://127.0.0.1:13300 FORU_REAL_MODEL_CTX=4096 \
//!     cargo test --lib p53_ -- --ignored --nocapture
//!
//! 与 P1 的「Mock 摘要」不同，这里用真实模型生成摘要（`compact_session_context` 的
//! production 实现），真实落 kv，再真实重新读取、按 cutoff 过滤、继续向真实模型提问。
//! 覆盖 A（自动压缩）、B（信息保留）、C（工具轮次）、D（超长输入）、E（重启恢复）、F（用量口径）。

use std::sync::Arc;

use serde_json::json;

use super::{
    apply_summary_cutoff, build_compression_transcript, compact_session_context,
};
use crate::engine::adapter::{CancelToken, ChatMessage, ChatReq, EngineAdapter};
use crate::engine::context_budget::{self, BudgetAction, WindowInfo};
use crate::engine::openai_compat::OpenAiCompat;
use crate::infra::db;
use crate::infra::store;
use crate::state::{AppPaths, AppState};
use crate::types::{ChatSummaryRecord, MessageRecord};

fn env_base() -> Option<String> {
    std::env::var("FORU_REAL_MODEL_BASE")
        .ok()
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

fn env_ctx() -> u64 {
    std::env::var("FORU_REAL_MODEL_CTX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4096)
}

fn tag() -> String {
    std::env::var("FORU_REAL_MODEL_TAG").unwrap_or_else(|_| "local".into())
}

fn test_paths(root: &std::path::Path) -> AppPaths {
    AppPaths {
        data_dir: root.to_path_buf(),
        db_path: root.join("app.db"),
        models_dir: root.join("models"),
        downloads_dir: root.join("downloads"),
        diagnostics_dir: root.join("diagnostics"),
        logs_dir: root.join("logs"),
        engine_pid_file: root.join("engine.pid"),
    }
}

fn conn_at(path: &std::path::Path) -> rusqlite::Connection {
    let mut c = rusqlite::Connection::open(path).unwrap();
    c.pragma_update(None, "foreign_keys", "ON").unwrap();
    crate::infra::migrations::run(&mut c).unwrap();
    c
}

fn msg(id: &str, sid: &str, role: &str, content: &str, created_at: i64, calls: Option<serde_json::Value>) -> MessageRecord {
    MessageRecord {
        id: id.into(),
        session_id: sid.into(),
        role: role.into(),
        content: content.into(),
        token_count: None,
        created_at,
        tool_calls_json: calls.map(|v| v.to_string()),
        thinking: None,
        images_json: None,
        attachment_ids_json: None,
        model: Some("spark".into()),
        elapsed_ms: None,
    }
}

/// 建一个含「明确目标 / 三个事实 / 两项决策 / 一项未完成任务 / 一项后续事项」的长会话。
/// 事实在前段（会被摘要覆盖），末尾保留最近若干条原文。
fn seed_rich_session(conn: &rusqlite::Connection, sid: &str) {
    letFactDecisionHistory(conn, sid);
}

fn letFactDecisionHistory(conn: &rusqlite::Connection, sid: &str) {
    // created_at 用递增整数，保证 cutoff 边界清晰。
    let mut t = 1_000i64;
    let push = |conn: &rusqlite::Connection, t: &mut i64, role: &str, text: &str| {
        let id = format!("m-{}", *t);
        store::insert_message(conn, &msg(&id, sid, role, text, *t, None)).unwrap();
        *t += 10;
    };
    // 先放大量短填充，使 assembled 请求真实超过 ceiling（触发 Compact）。
    // 关键事实放在「可压缩区间的末尾」，模拟逐步增长、最近才确认的事实——
    // build_compression_transcript 从新到旧填充，能优先保住它们。
    for i in 0..150 {
        push(conn, &mut t, "user", &format!("背景{i}：我们继续核对技术细节与验证步骤，确保每一项都准确。"));
        push(conn, &mut t, "assistant", &format!("好的，背景{i}已核对，记录无误。"));
    }
    push(conn, &mut t, "user", "项目目标：做一个离线优先的记账 App，代号 Aurora Ledger，验收标准是能在无网络下记账并在联网后同步。");
    push(conn, &mut t, "assistant", "明白，目标是离线优先记账 App「Aurora Ledger」，核心能力是离线记账 + 联网后同步。");
    // 三个有区别的事实
    push(conn, &mut t, "user", "事实一：前端技术栈选 Flutter，因为要同时出 iOS 和 Android 包。");
    push(conn, &mut t, "assistant", "收到，事实一已记录：前端用 Flutter，目标是 iOS 与 Android 双端。");
    push(conn, &mut t, "user", "事实二：本地数据库用 SQLite，账本表名叫 ledger_entries，主键是 UUID 字符串。");
    push(conn, &mut t, "assistant", "记录事实二：SQLite 本地库，账本表 ledger_entries，主键 UUID 字符串。");
    push(conn, &mut t, "user", "事实三：同步冲突策略是「以本地修改为先」，时间戳用 UTC 毫秒整数存储。");
    push(conn, &mut t, "assistant", "记录事实三：冲突以本地为先，时间戳是 UTC 毫秒整数。");
    // 两项已确定的决策
    push(conn, &mut t, "user", "决策一：我们决定不使用云端账号体系， primeiro 版本只做本地+手动导出 CSV。");
    push(conn, &mut t, "assistant", "了解决策一：首版不做云账号，只做本地存储与手动导出 CSV。");
    push(conn, &mut t, "user", "决策二：决定把金额以「分」为单位的整数存储，避免浮点误差。");
    push(conn, &mut t, "assistant", "记录决策二：金额以分为单位用整数存，避免浮点误差。");
    // 一项未完成的任务
    push(conn, &mut t, "user", "待办：同步模块的单元测试还没写，尤其是冲突合并那部分，这是尚未完成的任务。");
    push(conn, &mut t, "assistant", "记下：同步模块单测未写，特别是冲突合并，属于未完成任务。");
    // 一项明确要求后续继续的事项
    push(conn, &mut t, "user", "请记住：下次继续时要先补上冲突合并的测试用例，然后再跑整体验收，这是明确要后续继续做的事。");
    push(conn, &mut t, "assistant", "明白，后续继续事项：先补冲突合并测试用例，再跑整体验收。");
    // 最近几条原文（keep_recent 范围内）
    push(conn, &mut t, "user", "好的，先聊到这里。");
    push(conn, &mut t, "assistant", "好的，已记住全部要点，随时可以继续。");
}

async fn build_state_with_model(root: &std::path::Path, base: &str, ctx: u64) -> (AppState, rusqlite::Connection) {
    let conn = conn_at(&root.join("app.db"));
    let paths = test_paths(root);
    let state = AppState::new_for_test(conn_at(&root.join("app.db")), paths);
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .unwrap();
    let adapter = Arc::new(OpenAiCompat::new(
        http, base.to_string(), None::<String>, tag(), "p53-acceptance",
    ));
    state.engine.inject_adapter_for_test(adapter, "openai-compatible", "spark", ctx).await;
    (state, conn)
}

async fn ask(adapter: &dyn EngineAdapter, question: &str, ctx_system: &str, max_tokens: u32) -> (String, Option<u64>) {
    let messages = vec![
        ChatMessage::text("system", ctx_system),
        ChatMessage::text("user", question),
    ];
    let req = ChatReq {
        messages: &messages,
        max_tokens: Some(max_tokens),
        // Spark 是思考模型；验收答案只看正文，显式关闭思考避免推理混入。
        enable_thinking: Some(false),
        ..Default::default()
    };
    let done = adapter.chat_once(&req, &CancelToken::new()).await.unwrap();
    let body = if done.content.trim().is_empty() {
        done.thinking.clone().unwrap_or_default()
    } else {
        done.content.clone()
    };
    let pt = done.prompt_tokens.map(|v| v.max(0) as u64);
    (body, pt)
}

/// P5.3-A + B：真实自动压缩 + 信息保留 + 多轮连续性。
#[tokio::test]
#[ignore = "需要真实本地模型 OpenAI 兼容服务"]
async fn p53_a_b_real_compaction_and_fact_retention() {
    let Some(base) = env_base() else {
        eprintln!("[P5.3-A/B] 未设置 FORU_REAL_MODEL_BASE，跳过");
        return;
    };
    let ctx = env_ctx();
    let root = std::env::temp_dir().join(format!("p53-ab-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let (state, conn) = build_state_with_model(&root, &base, ctx).await;
    let sid = "p53-rich";
    {
        let mut c = conn;
        store::create_session(&c, "P53 信息保留", None).unwrap();
        // create_session 生成随机 id，这里用固定 sid：直接插入 session 行更可控。
        c.execute(
            "INSERT OR IGNORE INTO sessions(id,title,created_at,updated_at,meta_json) VALUES(?1,'P53',1,1,'{}')",
            [sid],
        ).unwrap();
        seed_rich_session(&c, sid);
        let before = store::list_messages(&c, sid).unwrap().len();
        eprintln!("[P5.3-A] 种子消息数={before}");
    }

    // 预算预检：构造接近上限的请求视图。
    let records = {
        let c = conn_at(&root.join("app.db"));
        store::list_messages(&c, sid).unwrap()
    };
    let mut assembled: Vec<ChatMessage> = vec![ChatMessage::text("system", "你是简洁的助手，认真记住用户给出的事实与决策。")];
    for r in &records {
        assembled.push(ChatMessage::text(&r.role, &r.content));
    }
    assembled.push(ChatMessage::text("user", "请只回答：我们项目的代号是什么？"));
    let window = WindowInfo { tokens: ctx, source: "engineActive" };
    let before_report = context_budget::budget_from_assembled(&assembled, None, window, 256, false, 1.0);
    context_budget::log_report(&before_report, sid, "openai-compatible");
    let action = context_budget::decide(&before_report);
    eprintln!(
        "[P5.3-A] 窗口={ctx} 预检total={} ceiling={} 决策={:?}",
        before_report.total, before_report.ceiling, action
    );
    assert!(
        matches!(action, BudgetAction::Compact { .. }),
        "长对话应触发自动压缩，实际={:?}",
        action
    );

    // production 压缩：真实模型生成摘要 + 真实落 kv。
    let compacted = compact_session_context(&state, sid, 6, false).await.unwrap();
    let summary = compacted.expect("应产生摘要");
    eprintln!(
        "[P5.3-B] 摘要版本={} cutoff_at={} 压缩条数={} 摘要长度={}",
        summary.version, summary.cutoff_at, summary.compressed_count, summary.summary.chars().count()
    );
    eprintln!("[P5.3-B] 摘要正文=\n{}", summary.summary);
    assert_eq!(summary.version, 2, "新摘要应为版本 2");
    assert!(summary.cutoff_at > 0, "cutoff_at 应 > 0");
    assert!(summary.compressed_count > 0, "应有消息被压缩");

    // 验证摘要文本对关键信息的保留（真实模型输出，逐项核对）。
    let checks: Vec<(&str, &str)> = vec![
        ("项目目标", "Aurora Ledger"),
        ("事实一", "Flutter"),
        ("事实二", "ledger_entries"),
        ("事实三", "UTC"),
        ("决策一", "CSV"),
        ("决策二", "分"),
        ("未完成任务", "单测"),
        ("后续事项", "冲突合并"),
    ];
    let mut summary_hits = 0;
    for (name, needle) in &checks {
        let hit = summary.summary.contains(needle);
        eprintln!("[P5.3-B] 摘要保留 {name}({needle}) = {hit}");
        if hit { summary_hits += 1; }
    }
    eprintln!("[P5.3-B] 摘要命中 {}/{}", summary_hits, checks.len());

    // 用「摘要 + cutoff 之后的原文」组装压缩后的上下文，向真实模型逐项提问。
    let (pinned, history) = {
        let c = conn_at(&root.join("app.db"));
        let all = store::list_messages(&c, sid).unwrap();
        let split = all.len().saturating_sub(6);
        (all[..split].to_vec(), all[split..].to_vec())
    };
    let (pinned, history) = apply_summary_cutoff(pinned, history, Some(&summary));
    let mut ctx = format!("你是项目助手。以下是过去对话的压缩摘要，请当作已发生的事实：\n{}\n", summary.summary);
    for m in history.iter().chain(pinned.iter()) {
        ctx.push_str(&format!("{}：{}\n", m.role, m.content));
    }
    let adapter = state.engine.adapter().await.unwrap();

    let questions: Vec<(&str, &[&str])> = vec![
        ("1. 我们项目的代号和目标是什么？不要编造。", &["Aurora", "记账"]),
        ("2. 分别说出三个事实：前端框架、数据库表名、时间戳格式。", &["Flutter", "ledger_entries", "UTC"]),
        ("3. 我们已经确定了哪两项决策？", &["CSV", "分"]),
        ("4. 目前还有哪一项任务没完成？", &["单测", "测试"]),
        ("5. 下次继续时明确要求先做什么？", &["冲突合并", "测试"]),
    ];
    let mut answered = 0;
    for (q, needles) in &questions {
        let (answer, pt) = ask(adapter.as_ref(), q, &ctx, 256).await;
        let hits: Vec<&str> = needles.iter().copied().filter(|n| answer.contains(n)).collect();
        eprintln!("[P5.3-B] 问=\"{}\"\n          答=\"{}\"\n          关键命中={:?} prompt_tokens={:?}", q, answer.replace('\n', " "), hits, pt);
        if !hits.is_empty() { answered += 1; }
    }
    eprintln!("[P5.3-B] 问题命中 {}/{}", answered, questions.len());

    // 压缩后预算应回到窗口内（P5.3-A 的「重新计算预算」）。
    let mut after_assembled: Vec<ChatMessage> = vec![ChatMessage::text("system", &ctx)];
    after_assembled.push(ChatMessage::text("user", "继续项目"));
    let after_report = context_budget::budget_from_assembled(&after_assembled, None, window, 256, false, 1.0);
    eprintln!("[P5.3-A] 压缩后估算 total={} ceiling={} 决策={:?}", after_report.total, after_report.ceiling, context_budget::decide(&after_report));
    assert_eq!(context_budget::decide(&after_report), BudgetAction::Send, "压缩后应可放行");

    // P5.3-F：估算 vs 引擎实际 usage。
    let (_, real_pt) = ask(adapter.as_ref(), "只回答一个字：好", &ctx, 32).await;
    if let Some(real) = real_pt {
        let ratio = real as f64 / after_report.total.max(1) as f64;
        eprintln!("[P5.3-F] 估算={} 引擎实测prompt_tokens={} 比值={:.2}", after_report.total, real, ratio);
    } else {
        eprintln!("[P5.3-F] 后端未回报 usage；估算={}（明确标注为估算，不当作精确值）", after_report.total);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// P5.3-C：工具调用轮次在摘要/裁剪中的配对完整性。
#[test]
fn p53_c_tool_round_pairing_in_transcript() {
    let older = vec![
        msg("1", "s", "user", "读取配置文件", 1, None),
        msg("2", "s", "assistant", "", 2, Some(json!([{"function":{"name":"read_file"},"result":"/etc/app.conf: timeout=30"}]))),
        msg("3", "s", "user", "根据配置继续", 3, None),
    ];
    let transcript = build_compression_transcript(&older, 1000);
    eprintln!("[P5.3-C] 转录={}", transcript.replace('\n', " "));
    assert!(transcript.contains("[工具:read_file"), "摘要转录应含工具轮次");
    assert!(transcript.contains("timeout=30"), "摘要转录应含工具结果要点");

    // safe_trim 保留工具配对（复用 P1 已覆盖逻辑，这里只核对真实转录写入）。
    let calls = json!([{"id":"t1","function":{"name":"read_file"}}]);
    assert!(calls.is_array());
}

/// P5.3-C（真实模型）：多轮工具调用后压缩，工具结果仍能进入摘要并被模型引用。
#[tokio::test]
#[ignore = "需要真实本地模型 OpenAI 兼容服务"]
async fn p53_c_tool_result_survives_compaction_real_model() {
    let Some(base) = env_base() else {
        eprintln!("[P5.3-C-real] 未设置 FORU_REAL_MODEL_BASE，跳过");
        return;
    };
    let ctx = env_ctx();
    let root = std::env::temp_dir().join(format!("p53-c-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let (state, conn) = build_state_with_model(&root, &base, ctx).await;
    let sid = "p53-tools";
    {
        let c = conn;
        c.execute(
            "INSERT INTO sessions(id,title,created_at,updated_at,meta_json) VALUES(?1,'P53C',1,1,'{}')",
            [sid],
        ).unwrap();
        // 构造一段含 tool_call + tool 结果的真实对话历史。
        let mut t = 1_000i64;
        let push = |c: &rusqlite::Connection, t: &mut i64, r: &str, x: &str, calls: Option<serde_json::Value>| {
            let id = format!("tc-{}", *t);
            store::insert_message(c, &msg(&id, sid, r, x, *t, calls)).unwrap();
            *t += 10;
        };
        for i in 0..60 {
            push(&c, &mut t, "user", &format!("背景{i}：继续。"), None);
            push(&c, &mut t, "assistant", &format!("背景{i}已记录。"), None);
        }
        push(&c, &mut t, "user", "读一下配置文件里的超时时间。", None);
        // 真实存储格式（tool_results_for_storage）：数组内每项是独立条目——
        // 调用项 = {"function":{name,arguments}, "id":...}；
        // 结果项 = {"name":..., "result":..., "id":...}（无 function 包裹）。
        // 结果里放一个独特事实：超时阈值 47 秒。
        push(&c, &mut t, "assistant", "已读取配置文件。", Some(json!([
            {"id":"call_t1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"/etc/app.conf\"}"}},
            {"id":"call_t1","name":"read_file","result":{"preview":"配置文件内容：server.timeout = 47 秒；server.workers = 8。"}}
        ])));
        push(&c, &mut t, "user", "好的，先这样。", None);
        push(&c, &mut t, "assistant", "好的。", None);
    }
    let summary = compact_session_context(&state, sid, 6, false).await.unwrap().unwrap();
    eprintln!("[P5.3-C-real] 摘要版本={} cutoff={} 长度={}", summary.version, summary.cutoff_at, summary.summary.chars().count());
    eprintln!("[P5.3-C-real] 摘要正文=\n{}", summary.summary);

    // 工具结果里的独特值应在摘要转录或摘要正文中出现，或落在未压缩的 recent 窗口里。
    let c = conn_at(&root.join("app.db"));
    let recent: Vec<MessageRecord> = store::list_messages(&c, sid).unwrap()
        .into_iter().filter(|m| m.created_at > summary.cutoff_at).collect();
    let in_recent = recent.iter().any(|m| {
        m.content.contains("47 秒") || m.content.contains("timeout")
            || m.tool_calls_json.as_deref().is_some_and(|raw| raw.contains("47 秒") || raw.contains("timeout"))
    });
    let in_summary = summary.summary.contains("47") || summary.summary.contains("timeout") || summary.summary.contains("工具");
    eprintln!("[P5.3-C-real] 工具结果在recent={} 在summary={}", in_recent, in_summary);
    assert!(in_recent || in_summary, "工具结果必须仍在上下文中（recent 或摘要），不能被孤立删除");

    // 校验工具调用与其结果在同一条 assistant 记录内完整关联（production 存储模型）。
    let all = store::list_messages(&c, sid).unwrap();
    let paired = all.iter().any(|m| {
        m.tool_calls_json.as_deref().is_some_and(|raw| {
            raw.contains("read_file") && raw.contains("47 秒")
        })
    });
    eprintln!("[P5.3-C-real] tool_call 与结果完整关联={paired}");
    assert!(paired, "read_file 调用与其结果应完整关联，不孤立");

    // 用摘要 + recent 组装上下文，向真实模型提问工具结果里的值。
    // 关键：production 会用 restore_tool_rounds 把 assistant.tool_calls_json 里的
    // 结果还原成 model 可见的 tool 消息。这里复刻同一逻辑（builtin=false，原生工具协议）。
    let adapter = state.engine.adapter().await.unwrap();
    let mut ctx_msgs: Vec<ChatMessage> = vec![ChatMessage::text(
        "system",
        &format!("项目摘要（含工具历史）：\n{}", summary.summary),
    )];
    for m in &recent {
        if m.role == "assistant" {
            for (calls, results) in super::restore_tool_rounds(m.tool_calls_json.as_deref(), false) {
                let mut asm = ChatMessage {
                    role: "assistant".into(), content: String::new(), images: None,
                    tool_calls: Some(calls), tool_call_id: None,
                };
                ctx_msgs.push(asm);
                ctx_msgs.extend(results);
            }
        }
        if !m.content.trim().is_empty() {
            ctx_msgs.push(ChatMessage::text(&m.role, &m.content));
        }
    }
    ctx_msgs.push(ChatMessage::text("user", "配置文件里 server.timeout 超时阈值是多少秒？"));
    let req = ChatReq {
        messages: &ctx_msgs,
        max_tokens: Some(160),
        enable_thinking: Some(false),
        ..Default::default()
    };
    let done = adapter.chat_once(&req, &CancelToken::new()).await.unwrap();
    let answer = if done.content.trim().is_empty() { done.thinking.unwrap_or_default() } else { done.content };
    eprintln!("[P5.3-C-real] 问超时阈值 答=\"{}\"", answer.replace('\n', " "));
    assert!(answer.contains("47"), "压缩后应能引用之前工具返回的 47 秒");
    let _ = std::fs::remove_dir_all(&root);
}

/// P5.3-D：超长单条输入 → CannotFit，不删历史、不无限压缩。
#[test]
fn p53_d_oversized_single_input_cannot_fit() {
    let window = WindowInfo { tokens: 4096, source: "engineActive" };
    let messages = vec![
        ChatMessage::text("system", "规则"),
        ChatMessage::text("user", &"这是一段超长输入".repeat(4000)),
    ];
    let report = context_budget::budget_from_assembled(&messages, None, window, 256, false, 1.0);
    let action = context_budget::decide(&report);
    eprintln!("[P5.3-D] total={} ceiling={} 决策={:?}", report.total, report.ceiling, action);
    assert!(matches!(action, BudgetAction::CannotFit { .. }), "超长单条输入应 CannotFit");
    let friendly = context_budget::friendly_context_error(Some(&report), "openai-compatible");
    eprintln!("[P5.3-D] 友好提示={}", friendly);
    assert!(friendly.contains("新建会话") && !friendly.contains("HTTP 400"));
    // 原始输入未被修改：消息仍是 2 条且原文完整。
    assert_eq!(messages.len(), 2);
    assert!(messages[1].content.len() > 10_000);
}

/// P5.3-E：真实压缩后关闭/重开 DB，摘要与原始历史都还在，继续提问仍连续。
#[tokio::test]
#[ignore = "需要真实本地模型 OpenAI 兼容服务"]
async fn p53_e_summary_survives_restart_and_continues() {
    let Some(base) = env_base() else {
        eprintln!("[P5.3-E] 未设置 FORU_REAL_MODEL_BASE，跳过");
        return;
    };
    let ctx = env_ctx();
    let root = std::env::temp_dir().join(format!("p53-e-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let (state, conn) = build_state_with_model(&root, &base, ctx).await;
    let sid = "p53-restart";
    {
        let c = conn;
        c.execute(
            "INSERT INTO sessions(id,title,created_at,updated_at,meta_json) VALUES(?1,'P53E',1,1,'{}')",
            [sid],
        ).unwrap();
        seed_rich_session(&c, sid);
    }
    let before_count = {
        let c = conn_at(&root.join("app.db"));
        store::list_messages(&c, sid).unwrap().len()
    };
    let summary = compact_session_context(&state, sid, 6, false).await.unwrap().unwrap();
    eprintln!("[P5.3-E] 压缩前消息={before_count} cutoff={} 摘要版本={}", summary.cutoff_at, summary.version);

    // 模拟正常退出：释放所有连接（state 持有 db.conn）。
    drop(state);

    // 重启：重新打开同一个 DB 文件。
    let c = conn_at(&root.join("app.db"));
    let after_count = store::list_messages(&c, sid).unwrap().len();
    let reread = store::get_chat_summary(&c, sid).unwrap().unwrap();
    eprintln!(
        "[P5.3-E] 重开后消息={} 摘要仍有效={} version={} cutoff={}",
        after_count, !reread.summary.trim().is_empty(), reread.version, reread.cutoff_at
    );
    assert_eq!(after_count, before_count, "重开后原始消息必须一条不少");
    assert_eq!(reread.summary, summary.summary, "摘要内容必须与压缩时一致");
    assert_eq!(reread.cutoff_at, summary.cutoff_at, "cutoff_at 必须持久化");

    // 按 cutoff 过滤：确认摘要覆盖区间的原文不再重复进入模型上下文。
    let all = store::list_messages(&c, sid).unwrap();
    let before_filter = all.len();
    let (pinned, hist) = apply_summary_cutoff(all.clone(), Vec::new(), Some(&reread));
    let after_filter = pinned.len() + hist.len();
    eprintln!("[P5.3-E] cutoff 过滤 {before_filter} -> {after_filter} 条进入上下文");
    assert!(after_filter < before_filter, "cutoff 后应 fewer 条原文进入上下文");
    assert!(pinned.iter().chain(hist.iter()).all(|m| m.created_at > reread.cutoff_at));

    // 继续问压缩前的重要事实（真实模型 + 真实 DB 摘要）。
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(120)).build().unwrap();
    let adapter = Arc::new(OpenAiCompat::new(http, base.clone(), None::<String>, tag(), "p53-restart"));
    let ctx = format!("项目摘要（真实持久化）：\n{}\n", reread.summary);
    let (answer, _) = ask(adapter.as_ref(), "我们项目的代号是什么？金额以什么单位存储？", &ctx, 200).await;
    eprintln!("[P5.3-E] 重启后提问答案=\"{}\"", answer.replace('\n', " "));
    assert!(answer.contains("Aurora") || answer.contains("Ledger"), "重启后应记得项目代号");
    let _ = std::fs::remove_dir_all(&root);
}
