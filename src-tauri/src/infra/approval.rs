//! P3.2 B3：Agent Task 审批持久化（会话即任务）。
//!
//! 职责：
//! 1. 追加审批请求 —— 工具执行前先落一条 `pending` 记录，落库成功后才通知前端等待；
//! 2. 原子决策 —— 用 `UPDATE ... WHERE approval_id=? AND status='pending'` 保证
//!    重复点击/并发决策只有一个生效，终态不可被覆盖（DB 触发器兜底）；
//! 3. 查询 —— 按会话（+ 可选状态/轮次）分页读取审批历史，供任务详情展示；
//! 4. 失效 —— 进程重启后遗留的 `pending` 记录统一标记为 `expired`（保留历史，
//!    不假装内存 waiter 仍存在，也不恢复任何工具执行）。
//!
//! 约定（与 B2 Activity 职责分离）：
//! - 本模块是审批的**权威状态与决策**记录；Activity 只负责时间线审计事件。
//! - 所有 DB 操作经 `db::call`（spawn_blocking），**不在 Tokio poll 线程同步执行**。
//! - 只有 is_task=1 的会话才会产生/暴露审批记录（普通会话的审批仍走内存路径，
//!   但审批 IPC 一律拒绝非任务会话）。

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use crate::error::{AppError, AppResult};
use crate::types::{ApprovalPage, ApprovalRecord, ApprovalStatus};

/// 决策结果的字符串值（落库用稳定字符串）。
pub mod decision {
    pub const ALLOW: &str = "allow";
    pub const ALLOW_SESSION: &str = "allow_session";
    pub const DENY: &str = "deny";
    pub const TIMEOUT: &str = "timeout";
    pub const CANCEL: &str = "cancel";
    pub const RESTART: &str = "restart";
}

/// 追加一条审批请求（status=pending）。approval_id 由后端生成（UUID）。
///
/// 重复 approval_id 会命中主键冲突并返回错误——调用方必须生成新的 id，
/// 借此对「同一请求重复落库」提供原子保护。
#[allow(clippy::too_many_arguments)]
pub fn request(
    conn: &Connection,
    approval_id: &str,
    session_id: &str,
    turn_id: Option<&str>,
    tool_name: &str,
    request_payload: &Value,
    permission_scope: &str,
    requested_at: i64,
    expires_at: i64,
) -> AppResult<()> {
    let payload_json = serde_json::to_string(request_payload)?;
    conn.execute(
        "INSERT INTO approvals(approval_id, session_id, turn_id, tool_name, request_payload, \
         permission_scope, status, decision, decision_reason, requested_at, decided_at, expires_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,NULL,NULL,?8,NULL,?9)",
        params![
            approval_id,
            session_id,
            turn_id,
            tool_name,
            payload_json,
            permission_scope,
            ApprovalStatus::Pending.as_str(),
            requested_at,
            expires_at,
        ],
    )?;
    Ok(())
}

/// 原子决策：仅当记录存在且仍为 pending 时写入终态，返回是否成功写入。
///
/// - 返回 `Ok(true)`：本次决策生效（调用方可据此唤醒等待中的 Agent）。
/// - 返回 `Ok(false)`：记录不存在、已是终态（重复点击/旧 turn 迟到决策）——静默忽略。
/// - 返回 `Err`：数据库错误；调用方**不得默认放行**，必须按拒绝/失败处理。
///
/// 终态参数只允许 approved/rejected/cancelled/expired，禁止把记录改回 pending。
pub fn decide(
    conn: &Connection,
    approval_id: &str,
    status: ApprovalStatus,
    decision: &str,
    reason: Option<&str>,
    decided_at: i64,
) -> AppResult<bool> {
    if status == ApprovalStatus::Pending {
        return Err(AppError::Config("审批决策不能写入 pending 状态".into()));
    }
    let changed = conn.execute(
        "UPDATE approvals SET status=?2, decision=?3, decision_reason=?4, decided_at=?5 \
         WHERE approval_id=?1 AND status='pending'",
        params![
            approval_id,
            status.as_str(),
            decision,
            reason,
            decided_at,
        ],
    )?;
    Ok(changed == 1)
}

/// 读取单条审批记录（不存在返回 None）。
pub fn get(conn: &Connection, approval_id: &str) -> AppResult<Option<ApprovalRecord>> {
    conn.query_row(
        "SELECT approval_id, session_id, turn_id, tool_name, request_payload, permission_scope, \
         status, decision, decision_reason, requested_at, decided_at, expires_at \
         FROM approvals WHERE approval_id=?1",
        [approval_id],
        map_record,
    )
    .optional()
    .map_err(Into::into)
}

fn map_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalRecord> {
    let status_raw: String = row.get(6)?;
    let request_json: String = row.get(4)?;
    Ok(ApprovalRecord {
        approval_id: row.get(0)?,
        session_id: row.get(1)?,
        turn_id: row.get(2)?,
        tool_name: row.get(3)?,
        request_payload: serde_json::from_str(&request_json).unwrap_or(Value::Null),
        permission_scope: row.get(5)?,
        status: ApprovalStatus::parse(&status_raw).unwrap_or(ApprovalStatus::Expired),
        decision: row.get(7)?,
        decision_reason: row.get(8)?,
        requested_at: row.get(9)?,
        decided_at: row.get(10)?,
        expires_at: row.get(11)?,
    })
}

/// 读取一页审批记录（按时间正序）。status_filter 为 None 时返回全部。
///
/// `cursor` 语义同 Activity：给出游标时返回该游标之前的更早记录。
pub fn list(
    conn: &Connection,
    session_id: &str,
    status_filter: Option<ApprovalStatus>,
    turn_id: Option<&str>,
    limit: usize,
    cursor: Option<&str>,
) -> AppResult<ApprovalPage> {
    let limit = limit.clamp(1, 500) as i64;
    let status_key = status_filter.map(|s| s.as_str().to_string());
    let mut stmt = conn.prepare(
        "SELECT approval_id, session_id, turn_id, tool_name, request_payload, permission_scope, \
         status, decision, decision_reason, requested_at, decided_at, expires_at \
         FROM approvals \
         WHERE session_id = ?1 \
           AND (?2 IS NULL OR status = ?2) \
           AND (?3 IS NULL OR turn_id = ?3) \
           AND ( ?4 IS NULL \
                 OR requested_at < (SELECT requested_at FROM approvals WHERE approval_id = ?4) \
                 OR (requested_at = (SELECT requested_at FROM approvals WHERE approval_id = ?4) \
                     AND rowid < (SELECT rowid FROM approvals WHERE approval_id = ?4)) ) \
         ORDER BY requested_at DESC, rowid DESC \
         LIMIT ?5",
    )?;
    let rows = stmt.query_map(
        params![session_id, status_key, turn_id, cursor, limit + 1],
        map_record,
    )?;

    let mut collected: Vec<ApprovalRecord> = Vec::new();
    for row in rows {
        collected.push(row?);
    }
    let has_more = collected.len() > limit as usize;
    if has_more {
        collected.truncate(limit as usize);
    }
    collected.reverse();
    let next_cursor = if has_more {
        collected.first().map(|item| item.approval_id.clone())
    } else {
        None
    };
    Ok(ApprovalPage {
        items: collected,
        has_more,
        next_cursor,
    })
}

/// 仅当会话是任务（is_task=1）时返回审批页；普通会话返回 None（越权隔离）。
pub fn list_for_session(
    conn: &Connection,
    session_id: &str,
    status_filter: Option<ApprovalStatus>,
    turn_id: Option<&str>,
    limit: usize,
    cursor: Option<&str>,
) -> AppResult<Option<ApprovalPage>> {
    let is_task: Option<i64> = conn
        .query_row(
            "SELECT is_task FROM sessions WHERE id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?;
    match is_task {
        Some(1) => Ok(Some(list(
            conn,
            session_id,
            status_filter,
            turn_id,
            limit,
            cursor,
        )?)),
        _ => Ok(None),
    }
}

/// 进程重启后把所有遗留的 pending 审批标记为 expired（保留历史记录）。
///
/// 不恢复任何内存 waiter，也不恢复工具执行——只是明确地把孤儿请求失效，
/// 让 UI 能如实展示「已过期/已失效」。返回被失效的记录数。
pub fn expire_stale_pending(conn: &Connection, now_ms: i64) -> AppResult<usize> {
    let changed = conn.execute(
        "UPDATE approvals SET status='expired', decision=?1, decided_at=?2 \
         WHERE status='pending'",
        params![decision::RESTART, now_ms],
    )?;
    Ok(changed)
}

/// 查询某会话是否还有 pending 审批（供 UI 徽标/状态补充；非任务会话返回 false）。
pub fn has_pending(conn: &Connection, session_id: &str) -> AppResult<bool> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM approvals WHERE session_id=?1 AND status='pending'",
        [session_id],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::migrations;
    use crate::infra::fsutil::now_ms;

    fn mem_conn() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut conn).unwrap();
        conn
    }

    fn make_task(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json, is_task, goal, status, \
             status_updated_at) VALUES(?1, 't', 1, 1, '{}', 1, 'g', 'running', 1)",
            [id],
        )
        .unwrap();
    }

    fn make_plain_session(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json) \
             VALUES(?1, 'p', 1, 1, '{}')",
            [id],
        )
        .unwrap();
    }

    fn seed(conn: &Connection, id: &str, session: &str, turn: &str) {
        request(
            conn,
            id,
            session,
            Some(turn),
            "write_file",
            &serde_json::json!({"path":"a.ts"}),
            "write",
            100,
            100 + 30_000,
        )
        .unwrap();
    }

    #[test]
    fn request_then_decide_is_atomic_and_terminal_is_immutable() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        seed(&conn, "a1", "s1", "t1");

        // 首次决策生效。
        assert!(decide(
            &conn,
            "a1",
            ApprovalStatus::Approved,
            decision::ALLOW,
            None,
            200,
        )
        .unwrap());
        let record = get(&conn, "a1").unwrap().unwrap();
        assert_eq!(record.status, ApprovalStatus::Approved);
        assert_eq!(record.decided_at, Some(200));
        assert_eq!(record.decision.as_deref(), Some(decision::ALLOW));

        // 重复决策（含不同终态）都不生效，历史决策不被覆盖。
        assert!(!decide(
            &conn,
            "a1",
            ApprovalStatus::Rejected,
            decision::DENY,
            Some("改主意"),
            300,
        )
        .unwrap());
        let record = get(&conn, "a1").unwrap().unwrap();
        assert_eq!(record.status, ApprovalStatus::Approved);
        assert_eq!(record.decided_at, Some(200));

        // 直接 UPDATE 终态记录也被触发器拒绝。
        let direct = conn.execute(
            "UPDATE approvals SET status='rejected' WHERE approval_id='a1'",
            [],
        );
        assert!(direct.is_err(), "终态记录不得被直接覆盖");
    }

    #[test]
    fn duplicate_request_id_is_rejected() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        seed(&conn, "a1", "s1", "t1");
        let again = request(
            &conn,
            "a1",
            "s1",
            Some("t1"),
            "run_command",
            &serde_json::json!({}),
            "run",
            101,
            101 + 30_000,
        );
        assert!(again.is_err(), "重复 approval_id 必须被主键约束拒绝");
    }

    #[test]
    fn decision_on_unknown_or_pending_guard() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        // 不存在的请求不能决策。
        assert!(!decide(
            &conn,
            "missing",
            ApprovalStatus::Approved,
            decision::ALLOW,
            None,
            1,
        )
        .unwrap());
        // 不允许把记录写回 pending。
        seed(&conn, "a1", "s1", "t1");
        assert!(decide(
            &conn,
            "a1",
            ApprovalStatus::Pending,
            decision::ALLOW,
            None,
            1,
        )
        .is_err());
    }

    #[test]
    fn list_pagination_order_and_filters() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        for i in 0..5 {
            request(
                &conn,
                &format!("a{i}"),
                "s1",
                Some("t1"),
                "write_file",
                &serde_json::json!({"i": i}),
                "write",
                100 + i as i64,
                100 + 30_000,
            )
            .unwrap();
        }
        decide(
            &conn,
            "a0",
            ApprovalStatus::Rejected,
            decision::DENY,
            None,
            200,
        )
        .unwrap();

        let all = list(&conn, "s1", None, None, 3, None).unwrap();
        assert_eq!(all.items.len(), 3);
        assert!(all.has_more, "共 5 条，取 3 条应还有更早记录");
        assert!(all.next_cursor.is_some());
        // 时间正序：最新的一页是最靠近 now 的三条（a2/a3/a4）。
        assert_eq!(all.items[0].approval_id, "a2");
        assert_eq!(all.items[2].approval_id, "a4");

        // 游标翻页取更早记录（a0/a1）。
        let older = list(&conn, "s1", None, None, 3, all.next_cursor.as_deref()).unwrap();
        assert_eq!(older.items.len(), 2);
        assert!(!older.has_more);
        assert_eq!(older.items[0].approval_id, "a0");

        let rejected = list(
            &conn,
            "s1",
            Some(ApprovalStatus::Rejected),
            None,
            10,
            None,
        )
        .unwrap();
        assert_eq!(rejected.items.len(), 1);
        assert_eq!(rejected.items[0].approval_id, "a0");

        let turn_other = list(&conn, "s1", None, Some("t9"), 10, None).unwrap();
        assert!(turn_other.items.is_empty());
    }

    #[test]
    fn list_for_session_isolates_plain_sessions() {
        let conn = mem_conn();
        make_task(&conn, "task-1");
        make_plain_session(&conn, "plain-1");
        seed(&conn, "a1", "task-1", "t1");
        assert!(list_for_session(&conn, "task-1", None, None, 10, None)
            .unwrap()
            .is_some());
        assert!(list_for_session(&conn, "plain-1", None, None, 10, None)
            .unwrap()
            .is_none());
        assert!(list_for_session(&conn, "missing", None, None, 10, None)
            .unwrap()
            .is_none());
    }

    #[test]
    fn expire_stale_pending_keeps_history_and_skips_terminal() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        seed(&conn, "a1", "s1", "t1");
        seed(&conn, "a2", "s1", "t1");
        decide(
            &conn,
            "a2",
            ApprovalStatus::Approved,
            decision::ALLOW,
            None,
            150,
        )
        .unwrap();

        let expired = expire_stale_pending(&conn, now_ms()).unwrap();
        assert_eq!(expired, 1, "只有 pending 记录被失效");
        assert_eq!(
            get(&conn, "a1").unwrap().unwrap().status,
            ApprovalStatus::Expired
        );
        assert_eq!(
            get(&conn, "a1").unwrap().unwrap().decision.as_deref(),
            Some(decision::RESTART)
        );
        assert_eq!(
            get(&conn, "a2").unwrap().unwrap().status,
            ApprovalStatus::Approved,
            "已决策的记录不受重启失效影响"
        );
        // 再跑一次幂等，不应重复失效已 expired 的记录。
        assert_eq!(expire_stale_pending(&conn, now_ms()).unwrap(), 0);
    }

    #[test]
    fn has_pending_reflects_live_requests() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        assert!(!has_pending(&conn, "s1").unwrap());
        seed(&conn, "a1", "s1", "t1");
        assert!(has_pending(&conn, "s1").unwrap());
        decide(
            &conn,
            "a1",
            ApprovalStatus::Approved,
            decision::ALLOW,
            None,
            200,
        )
        .unwrap();
        assert!(!has_pending(&conn, "s1").unwrap());
    }
}
