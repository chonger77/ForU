//! P3.2 B2：Agent Task Activity 活动记录（会话即任务）。
//!
//! 职责：
//! 1. 追加写入 —— 活动只允许 INSERT，不允许 UPDATE 覆盖（迁移里用触发器兜底）。
//! 2. 读取 —— 按会话取最近 N 条，正序返回，支持游标向前翻页加载更早记录。
//! 3. 摘要 —— 把工具执行结果压成一行可读摘要，避免把大段输出原文写进数据库。
//! 4. 实时通知 —— 记录成功后广播 `task:activity` 全局事件，前端据此增量更新。
//!
//! 约定：
//! - Activity 与 Session-as-Task 兼容：只有 is_task=1 的会话才会产生活动。
//! - 不保存模型逐 Token 输出，不保存凭据/环境变量，文本一律走 redact 脱敏。

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use crate::error::AppResult;
use crate::infra::db::Db;
use crate::infra::fsutil::now_ms;
use crate::infra::redact::redact;
use crate::types::{ActivityPage, ActivityRecord};

/// 活动事件类型。落库用稳定字符串，前端按此分类渲染。
pub mod event_type {
    /// 任务开始执行。
    pub const TASK_STARTED: &str = "task_started";
    /// Agent 执行阶段（推理 / 工具执行）。
    pub const AGENT_PHASE: &str = "agent_phase";
    /// 工具调用开始。
    pub const TOOL_STARTED: &str = "tool_call_started";
    /// 工具调用成功。
    pub const TOOL_SUCCEEDED: &str = "tool_call_succeeded";
    /// 工具调用失败。
    pub const TOOL_FAILED: &str = "tool_call_failed";
    /// 进入审批等待（B2 旧事件，保留兼容历史数据）。
    pub const APPROVAL_WAITING: &str = "approval_waiting";
    /// 审批结果（通过 / 拒绝 / 超时；B2 旧事件，保留兼容历史数据）。
    pub const APPROVAL_RESOLVED: &str = "approval_resolved";
    /// P3.2 B3：审批请求已创建并持久化。
    pub const APPROVAL_REQUESTED: &str = "approval_requested";
    /// P3.2 B3：审批通过。
    pub const APPROVAL_APPROVED: &str = "approval_approved";
    /// P3.2 B3：审批被拒绝。
    pub const APPROVAL_REJECTED: &str = "approval_rejected";
    /// P3.2 B3：审批等待超时。
    pub const APPROVAL_EXPIRED: &str = "approval_expired";
    /// P3.2 B3：审批被取消。
    pub const APPROVAL_CANCELLED: &str = "approval_cancelled";
    /// P3.2 B4：文件变更事件（时间线审计；完整事实在 file_changes 表）。
    pub const FILE_CREATED: &str = "file_created";
    pub const FILE_MODIFIED: &str = "file_modified";
    pub const FILE_DELETED: &str = "file_deleted";
    pub const FILE_MOVED: &str = "file_moved";
    pub const FILE_COPIED: &str = "file_copied";
    /// P3.2 B6：安全恢复开始（预览通过、用户确认后）。
    pub const RESTORE_STARTED: &str = "restore_started";
    /// P3.2 B6：单文件恢复成功。
    pub const RESTORE_FILE_RESTORED: &str = "restore_file_restored";
    /// P3.2 B7：单文件已处于目标状态（C==A），未执行覆盖——不是失败。
    pub const RESTORE_FILE_ALREADY: &str = "restore_file_already";
    /// P3.2 B7：单文件按安全规则跳过（缺 A/B、inferred、无工作区）——不是失败。
    pub const RESTORE_FILE_SKIPPED: &str = "restore_file_skipped";
    /// P3.2 B7：单文件存在外部修改冲突，已安全跳过——不是写回失败。
    pub const RESTORE_FILE_CONFLICT: &str = "restore_file_conflict";
    /// P3.2 B6：单文件恢复失败（真正的写回失败）。
    pub const RESTORE_FILE_FAILED: &str = "restore_file_failed";
    /// P3.2 B6：一次恢复完成（全部成功）。
    pub const RESTORE_COMPLETED: &str = "restore_completed";
    /// P3.2 B6：一次恢复部分失败。
    pub const RESTORE_PARTIAL_FAILURE: &str = "restore_partial_failure";
    /// 任务完成。
    pub const TASK_COMPLETED: &str = "task_completed";
    /// 任务失败。
    pub const TASK_FAILED: &str = "task_failed";
    /// 任务取消。
    pub const TASK_CANCELLED: &str = "task_cancelled";
}

/// 活动状态（前端据此决定图标与配色）。
pub mod status {
    /// 中性信息。
    pub const INFO: &str = "info";
    /// 进行中。
    pub const RUNNING: &str = "running";
    /// 成功。
    pub const SUCCESS: &str = "success";
    /// 失败。
    pub const ERROR: &str = "error";
    /// 等待用户确认。
    pub const PENDING: &str = "pending";
}

/// 摘要与详情的最大长度。超长内容一律截断，避免把大段工具输出写进数据库。
const DETAIL_MAX_CHARS: usize = 600;
const SUMMARY_MAX_CHARS: usize = 240;

/// 形如 `KEY=value` 的疑似凭据（key/token/secret/password 一类）。命中即整段抹掉，
/// 避免把 `export API_TOKEN=xxx` 之类的命令行尾巴写进活动记录。
fn scrub_credential_assignments(text: &str) -> String {
    static ASSIGN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::RegexBuilder::new(
            r#"(?i)\b([A-Za-z0-9_.-]*(?:key|token|secret|password|passwd|credential)[A-Za-z0-9_.-]*\s*=\s*)("[^"]*"|'[^']*'|[^\s"']+)"#,
        )
        .build()
        .unwrap()
    });
    ASSIGN.replace_all(text, "${1}<redacted>").to_string()
}

/// 截断并脱敏一段文本（公开入口：执行链路在拼 metadata 前也要过一遍）。
pub fn scrub(text: &str, max_chars: usize) -> String {
    let cleaned = scrub_credential_assignments(&redact(text));
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// 截断并脱敏一段文本（内部别名）。
fn sanitize_text(text: &str, max_chars: usize) -> String {
    scrub(text, max_chars)
}

/// 把工具执行结果压成一行摘要。
///
/// 只取「对用户有意义」的部分：报错文案、路径、命令、条数、输出首行。
/// 绝不整体搬运工具输出原文（可能包含几 MB 的构建日志）。
pub fn summarize_tool_result(result: &Value) -> String {
    if let Some(error) = result.get("error").and_then(|v| v.as_str()) {
        return sanitize_text(error, SUMMARY_MAX_CHARS);
    }
    if result.get("denied").and_then(|v| v.as_bool()).unwrap_or(false) {
        let reason = result
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("用户未批准该操作");
        return sanitize_text(reason, SUMMARY_MAX_CHARS);
    }
    // 只读工具的常见返回：优先给出定位信息。
    let path = result.get("path").and_then(|v| v.as_str()).unwrap_or("");
    if !path.is_empty() {
        return sanitize_text(path, SUMMARY_MAX_CHARS);
    }
    if let Some(command) = result.get("command").and_then(|v| v.as_str()) {
        return sanitize_text(command, SUMMARY_MAX_CHARS);
    }
    if let Some(count) = result.get("count").and_then(|v| v.as_u64()) {
        return format!("共 {count} 项");
    }
    // 命令输出：只取首行，避免整段日志进库。
    for key in ["stdout", "stderr", "output", "content", "text", "message"] {
        if let Some(text) = result.get(key).and_then(|v| v.as_str()) {
            let first_line = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("");
            if !first_line.is_empty() {
                return sanitize_text(first_line, SUMMARY_MAX_CHARS);
            }
        }
    }
    if result.is_object() {
        let keys: Vec<String> = result
            .as_object()
            .map(|map| map.keys().take(6).cloned().collect())
            .unwrap_or_default();
        if !keys.is_empty() {
            return format!("返回字段：{}", keys.join("、"));
        }
    }
    sanitize_text(&result.to_string(), SUMMARY_MAX_CHARS)
}

/// 判断工具结果是否代表失败。
pub fn tool_result_failed(result: &Value) -> bool {
    result.get("error").is_some()
}

/// 追加一条活动记录。调用方保证 session_id 存在且 is_task=1。
pub fn append(
    conn: &Connection,
    session_id: &str,
    turn_id: Option<&str>,
    event_type: &str,
    title: &str,
    detail: &str,
    status: &str,
    metadata: &Value,
) -> AppResult<ActivityRecord> {
    let id = uuid::Uuid::new_v4().to_string();
    let created_at = now_ms();
    // metadata 统一规范成 JSON 对象：前端契约是 `Record<string, unknown>`。
    let metadata_value = match metadata {
        Value::Object(_) => metadata.clone(),
        Value::Null => Value::Object(Default::default()),
        other => serde_json::json!({ "value": other.clone() }),
    };
    let metadata_json = serde_json::to_string(&metadata_value)?;
    conn.execute(
        "INSERT INTO task_activities(id, session_id, turn_id, event_type, title, detail, \
         status, metadata_json, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            id,
            session_id,
            turn_id,
            event_type,
            sanitize_text(title, DETAIL_MAX_CHARS),
            sanitize_text(detail, DETAIL_MAX_CHARS),
            status,
            metadata_json,
            created_at
        ],
    )?;
    Ok(ActivityRecord {
        id,
        session_id: session_id.to_string(),
        turn_id: turn_id.map(str::to_string),
        event_type: event_type.to_string(),
        title: sanitize_text(title, DETAIL_MAX_CHARS),
        detail: sanitize_text(detail, DETAIL_MAX_CHARS),
        status: status.to_string(),
        metadata: metadata_value,
        created_at,
    })
}

/// 读取一页活动记录（正序）。
///
/// `cursor` 为 None 时返回最新 `limit` 条；给出游标时返回该游标之前的更早记录。
/// 查询在库内按时间倒序取数，输出前再翻正，保证前端「越新越靠下」。
pub fn list(
    conn: &Connection,
    session_id: &str,
    limit: usize,
    cursor: Option<&str>,
) -> AppResult<ActivityPage> {
    let limit = limit.clamp(1, 500) as i64;
    let mut stmt = conn.prepare(
        "SELECT id, session_id, turn_id, event_type, title, detail, status, metadata_json, created_at \
         FROM task_activities \
         WHERE session_id = ?1 AND ( \
             ?2 IS NULL \
             OR created_at < (SELECT created_at FROM task_activities WHERE id = ?2) \
             OR (created_at = (SELECT created_at FROM task_activities WHERE id = ?2) \
                 AND rowid < (SELECT rowid FROM task_activities WHERE id = ?2)) \
         ) \
         ORDER BY created_at DESC, rowid DESC \
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![session_id, cursor, limit + 1], |row| {
        let metadata_json: String = row.get(7)?;
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            metadata_json,
            row.get::<_, i64>(8)?,
        ))
    })?;

    let mut collected: Vec<ActivityRecord> = Vec::new();
    for row in rows {
        let (id, session_id, turn_id, event_type, title, detail, status, metadata_json, created_at) =
            row?;
        let metadata = serde_json::from_str::<Value>(&metadata_json).unwrap_or(Value::Null);
        collected.push(ActivityRecord {
            id,
            session_id,
            turn_id,
            event_type,
            title,
            detail,
            status,
            metadata,
            created_at,
        });
    }

    // 多取一条用来判断「还有更早的记录」。
    let has_more = collected.len() > limit as usize;
    if has_more {
        collected.truncate(limit as usize);
    }
    // 翻正：时间正序（旧 → 新）。
    collected.reverse();
    let next_cursor = if has_more {
        collected.first().map(|item| item.id.clone())
    } else {
        None
    };
    Ok(ActivityPage {
        items: collected,
        has_more,
        next_cursor,
    })
}

/// 活动记录器：在真实执行链路上把事件写进数据库并广播给前端。
///
/// - `db` 为 None 时所有写入都是空操作（普通会话不产生 Activity）。
/// - 写入走 `db::call`（spawn_blocking），不阻塞 Tokio poll 线程。
/// - 写入失败只记日志：活动记录是辅助信息，绝不能因此中断智能体执行。
#[derive(Clone)]
pub struct ActivityRecorder {
    db: Option<Db>,
    session_id: String,
    turn_id: String,
    app: Option<tauri::AppHandle>,
}

impl ActivityRecorder {
    pub fn new(
        db: Option<Db>,
        session_id: String,
        turn_id: String,
        app: Option<tauri::AppHandle>,
    ) -> Self {
        Self {
            db,
            session_id,
            turn_id,
            app,
        }
    }

    /// 任务是否处于「活动记录开启」状态。
    pub fn enabled(&self) -> bool {
        self.db.is_some()
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    /// 记录一条活动。
    pub async fn record(
        &self,
        event_type: &str,
        title: &str,
        detail: &str,
        status: &str,
        metadata: Value,
    ) {
        let Some(db) = self.db.clone() else {
            return;
        };
        let session_id = self.session_id.clone();
        let turn_id = self.turn_id.clone();
        let event_type = event_type.to_string();
        let title = title.to_string();
        let detail = detail.to_string();
        let status = status.to_string();
        let log_type = event_type.clone();
        let written = crate::infra::db::call(&db, move |conn| {
            append(
                conn,
                &session_id,
                Some(&turn_id),
                &event_type,
                &title,
                &detail,
                &status,
                &metadata,
            )
        })
        .await;
        match written {
            Ok(record) => {
                if let Some(app) = self.app.as_ref() {
                    use tauri::Emitter;
                    let _ = app.emit(
                        "task:activity",
                        serde_json::json!({
                            "sessionId": record.session_id,
                            "activity": record,
                        }),
                    );
                }
            }
            Err(error) => {
                log::warn!(
                    "活动记录写入失败（session={} type={log_type}）：{}",
                    self.session_id,
                    error.message()
                );
            }
        }
    }
}

/// 查询某个会话的活动页；会话不存在时返回 None。
pub fn list_for_session(
    conn: &Connection,
    session_id: &str,
    limit: usize,
    cursor: Option<&str>,
) -> AppResult<Option<ActivityPage>> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT is_task FROM sessions WHERE id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?;
    // 普通会话不是任务：Activity IPC 不得暴露任何非任务会话的数据。
    match exists {
        Some(is_task) if is_task != 0 => Ok(Some(list(conn, session_id, limit, cursor)?)),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::migrations;

    fn mem_conn() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut conn).unwrap();
        conn
    }

    fn make_task(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json, is_task, goal, status, \
             status_updated_at) VALUES(?1, 't', 1, 1, '{}', 1, 'g', 'pending', 1)",
            [id],
        )
        .unwrap();
    }

    #[test]
    fn append_and_read_back_in_chronological_order() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        for (i, title) in ["第一步", "第二步", "第三步"].iter().enumerate() {
            append(
                &conn,
                "s1",
                Some("t1"),
                event_type::AGENT_PHASE,
                title,
                "",
                status::INFO,
                &serde_json::json!({"i": i}),
            )
            .unwrap();
        }
        let page = list(&conn, "s1", 10, None).unwrap();
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.items[0].title, "第一步");
        assert_eq!(page.items[2].title, "第三步");
        assert_eq!(page.items[0].turn_id.as_deref(), Some("t1"));
        assert!(!page.has_more);
    }

    #[test]
    fn activities_are_isolated_between_tasks() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        make_task(&conn, "s2");
        append(
            &conn,
            "s1",
            None,
            event_type::TASK_STARTED,
            "A",
            "",
            status::INFO,
            &Value::Null,
        )
        .unwrap();
        append(
            &conn,
            "s2",
            None,
            event_type::TASK_STARTED,
            "B",
            "",
            status::INFO,
            &Value::Null,
        )
        .unwrap();
        let a = list(&conn, "s1", 10, None).unwrap();
        assert_eq!(a.items.len(), 1);
        assert_eq!(a.items[0].title, "A");
        let b = list(&conn, "s2", 10, None).unwrap();
        assert_eq!(b.items.len(), 1);
        assert_eq!(b.items[0].title, "B");
    }

    #[test]
    fn pagination_returns_newest_first_and_can_load_older() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        for i in 0..5 {
            append(
                &conn,
                "s1",
                None,
                event_type::AGENT_PHASE,
                &format!("e{i}"),
                "",
                status::INFO,
                &Value::Null,
            )
            .unwrap();
        }
        // created_at 同毫秒时靠 rowid 兜底排序，分页断言因此稳定。
        let page = list(&conn, "s1", 2, None).unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(page.has_more, "还有更早记录时应报告 has_more");
        let cursor = page.next_cursor.clone().unwrap();
        let older = list(&conn, "s1", 2, Some(&cursor)).unwrap();
        assert_eq!(older.items.len(), 2);
        // 更早的一页不应与第一页重叠。
        let first_ids: Vec<&str> = page.items.iter().map(|i| i.id.as_str()).collect();
        for item in &older.items {
            assert!(!first_ids.contains(&item.id.as_str()));
        }
    }

    #[test]
    fn update_is_rejected_by_append_only_trigger() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        append(
            &conn,
            "s1",
            None,
            event_type::AGENT_PHASE,
            "原始",
            "",
            status::INFO,
            &Value::Null,
        )
        .unwrap();
        let err = conn.execute(
            "UPDATE task_activities SET title = '篡改' WHERE session_id = 's1'",
            [],
        );
        assert!(err.is_err(), "活动记录必须禁止覆盖写");
    }

    #[test]
    fn normal_session_cannot_read_activity() {
        let conn = mem_conn();
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json) VALUES('normal','x',1,1,'{}')",
            [],
        )
        .unwrap();
        assert!(list_for_session(&conn, "normal", 10, None).unwrap().is_none());
        assert!(list_for_session(&conn, "missing", 10, None).unwrap().is_none());
    }

    #[test]
    fn credential_assignments_are_scrubbed() {
        let text = "curl -H 'x' https://api.example.com --data api_key=sk-abcdef123456789";
        let cleaned = scrub(text, 400);
        assert!(!cleaned.contains("sk-abcdef123456789"), "疑似凭据不得保留：{cleaned}");
        assert!(cleaned.contains("<redacted>"));
        // 普通的等号不是凭据，不应被误伤。
        let plain = scrub("a=b", 400);
        assert_eq!(plain, "a=b");
    }

    #[test]
    fn metadata_is_always_a_json_object() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        let record = append(
            &conn,
            "s1",
            None,
            event_type::AGENT_PHASE,
            "x",
            "",
            status::INFO,
            &Value::Null,
        )
        .unwrap();
        assert!(record.metadata.is_object(), "metadata 必须是 JSON 对象");
        let page = list(&conn, "s1", 10, None).unwrap();
        assert!(page.items[0].metadata.is_object());
    }

    #[test]
    fn tool_summary_is_short_and_hides_bulk_output() {
        let big = "x".repeat(10_000);
        let summary = summarize_tool_result(&serde_json::json!({ "stdout": big }));
        assert!(summary.chars().count() <= SUMMARY_MAX_CHARS + 1);
        let err = summarize_tool_result(&serde_json::json!({ "error": "文件不存在" }));
        assert_eq!(err, "文件不存在");
        assert!(tool_result_failed(&serde_json::json!({ "error": "x" })));
        assert!(!tool_result_failed(&serde_json::json!({ "path": "a.txt" })));
    }

    #[test]
    fn detail_is_redacted_and_truncated() {
        let secret = "Authorization: Bearer abc123def456ghi789";
        let record = append(
            &conn_with_task(),
            "s1",
            None,
            event_type::AGENT_PHASE,
            "x",
            secret,
            status::INFO,
            &Value::Null,
        )
        .unwrap();
        assert!(!record.detail.contains("abc123def456ghi789"));
    }

    #[test]
    fn activities_survive_restart() {
        let dir = std::env::temp_dir().join(format!(
            "foru-activity-restart-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("activity.db");

        // 第一次「运行」：写入若干活动后关闭。
        {
            let mut conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            migrations::run(&mut conn).unwrap();
            make_task(&conn, "s1");
            append(
                &conn,
                "s1",
                Some("turn-1"),
                event_type::TASK_STARTED,
                "任务开始执行",
                "",
                status::RUNNING,
                &Value::Null,
            )
            .unwrap();
            append(
                &conn,
                "s1",
                Some("turn-1"),
                event_type::TASK_COMPLETED,
                "任务已完成",
                "",
                status::SUCCESS,
                &Value::Null,
            )
            .unwrap();
        }

        // 第二次「运行」：重开数据库，历史活动仍在。
        {
            let mut conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            migrations::run(&mut conn).unwrap();
            let page = list(&conn, "s1", 50, None).unwrap();
            assert_eq!(page.items.len(), 2, "重启后历史 Activity 必须仍然存在");
            assert_eq!(page.items[0].event_type, event_type::TASK_STARTED);
            assert_eq!(page.items[1].event_type, event_type::TASK_COMPLETED);
            assert_eq!(page.items[0].turn_id.as_deref(), Some("turn-1"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn conn_with_task() -> Connection {
        let conn = mem_conn();
        make_task(&conn, "s1");
        conn
    }
}
