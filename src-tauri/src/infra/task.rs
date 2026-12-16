//! P3.2 B1：Agent Task 领域逻辑（会话即任务）。
//!
//! 职责：
//! 1. 任务状态机 —— 单一收口 `transition`，校验 is_task / 状态合法性 / turn 归属，
//!    防止旧 turn 覆盖新 turn、防止终态被迟到事件覆盖，DB 失败不假装成功。
//! 2. 任务 CRUD —— 创建（会话 + 配置 + task 标识同事务）、分页列表、详情、状态。
//! 3. 启动恢复 —— 幂等地把上次未完成的任务标记为 failed，并记录中断原因。
//!
//! 约定：task_id == session_id；普通会话 is_task=0 且 status=NULL，不参与状态机。

use std::collections::HashMap;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{AppError, AppResult};
use crate::infra::fsutil::now_ms;
use crate::types::{SessionConfig, TaskDetail, TaskStatus, TaskSummary};

// ---------------------------------------------------------------------------
// 状态机
// ---------------------------------------------------------------------------

/// 任务状态（与 DTO `TaskStatus` 一一对应；这里用 &'static str 直接落库）。
pub const STATUS_PENDING: &str = "pending";
pub const STATUS_RUNNING: &str = "running";
pub const STATUS_WAITING_APPROVAL: &str = "waiting_approval";
pub const STATUS_COMPLETED: &str = "completed";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_CANCELLED: &str = "cancelled";

/// 终态：不允许被"迟到的旧 turn 事件"覆盖。
/// 但用户显式"继续执行"会通过 `begin_turn` 显式开启新 turn，属合法流转。
fn is_terminal(status: &str) -> bool {
    matches!(status, STATUS_COMPLETED | STATUS_FAILED | STATUS_CANCELLED)
}

fn parse_status(raw: Option<String>) -> AppResult<Option<TaskStatus>> {
    match raw {
        None => Ok(None),
        Some(s) => match s.as_str() {
            STATUS_PENDING => Ok(Some(TaskStatus::Pending)),
            STATUS_RUNNING => Ok(Some(TaskStatus::Running)),
            STATUS_WAITING_APPROVAL => Ok(Some(TaskStatus::WaitingApproval)),
            STATUS_COMPLETED => Ok(Some(TaskStatus::Completed)),
            STATUS_FAILED => Ok(Some(TaskStatus::Failed)),
            STATUS_CANCELLED => Ok(Some(TaskStatus::Cancelled)),
            _ => Err(AppError::Db(format!("未知任务状态: {s}"))),
        },
    }
}

/// 一次状态转换的意图。所有状态写入都必须经此枚举，禁止散落的 UPDATE。
#[derive(Debug, Clone)]
pub enum Transition {
    /// 开启一个新 turn（由 create_task 之外的执行入口调用）：校验 active_turn_id。
    /// 允许 pending/completed/failed/cancelled → running。
    BeginTurn { turn_id: String },
    /// 进入等待审批：仅 running → waiting_approval。
    WaitingApproval { turn_id: String },
    /// 审批完成继续：仅 waiting_approval → running。
    ResumeAfterApproval { turn_id: String },
    /// 当前 turn 成功落库完成：仅 running → completed。
    Complete { turn_id: String },
    /// 执行异常/持久化失败：running/waiting_approval → failed。
    Fail { turn_id: String, reason: Option<String> },
    /// 用户取消：running/waiting_approval → cancelled。
    Cancel { turn_id: String, reason: Option<String> },
}

/// 读取任务的当前状态要素（供状态机校验使用）。
#[derive(Debug, Clone)]
pub struct TaskState {
    pub is_task: bool,
    pub status: Option<TaskStatus>,
    pub active_turn_id: Option<String>,
}

pub fn task_state(conn: &Connection, session_id: &str) -> AppResult<Option<TaskState>> {
    conn.query_row(
        "SELECT is_task, status, active_turn_id FROM sessions WHERE id = ?1",
        [session_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )
    .optional()?
    .map(|(is_task, status, active_turn_id)| {
        Ok(TaskState {
            is_task: is_task != 0,
            status: parse_status(status)?,
            active_turn_id,
        })
    })
    .transpose()
}

/// 统一状态转换：所有写入点都必须调用它。
///
/// 校验顺序：
/// 1. 会话存在且 is_task=1；否则返回错误（普通会话不得产生任务状态）。
/// 2. turn 归属：`BeginTurn` 之外，active_turn_id 必须等于传入 turn_id；
///    否则视为旧 turn / 非法 turn，拒绝（防止旧 turn 覆盖新 turn）。
/// 3. 状态合法性：按转换矩阵校验 from → to。
/// 4. 终态保护：非 `BeginTurn` 的转换若目标会话处于终态，一律拒绝（迟到事件）。
/// 5. 写库：UPDATE ... WHERE id 且带上期望条件；affected_rows==0 视为失败，不假装成功。
pub fn transition(conn: &Connection, session_id: &str, tr: &Transition) -> AppResult<TaskStatus> {
    let state = task_state(conn, session_id)?
        .ok_or_else(|| AppError::Db(format!("任务不存在: {session_id}")))?;
    if !state.is_task {
        return Err(AppError::Config("该会话不是 Agent 任务，不能写入任务状态".into()));
    }

    let current = state.status.ok_or_else(|| {
        AppError::Db("任务状态为空（创建任务时应置为 pending）".into())
    })?;

    let turn_id = match tr {
        Transition::BeginTurn { turn_id }
        | Transition::WaitingApproval { turn_id }
        | Transition::ResumeAfterApproval { turn_id }
        | Transition::Complete { turn_id }
        | Transition::Fail { turn_id, .. }
        | Transition::Cancel { turn_id, .. } => turn_id,
    };

    // 终态保护：除 BeginTurn（用户显式续跑）外，终态不接受任何迟到事件。
    if !matches!(tr, Transition::BeginTurn { .. }) && is_terminal(status_str(current)) {
        return Err(AppError::Config(format!(
            "任务已处于终态 {}，忽略迟到事件（turn={turn_id}）",
            status_str(current)
        )));
    }

    // turn 归属校验：非 BeginTurn 必须由当前活动 turn 发起。
    if !matches!(tr, Transition::BeginTurn { .. }) {
        match state.active_turn_id.as_deref() {
            Some(active) if active == turn_id => {}
            _ => {
                return Err(AppError::Config(format!(
                    "turn {turn_id} 不是当前活动 turn（当前为 {:?}），拒绝写入状态",
                    state.active_turn_id
                )))
            }
        }
    }

    let (target, reason): (TaskStatus, Option<String>) = match tr {
        Transition::BeginTurn { .. } => {
            // pending 首次执行，或终态后续跑；绝不允许从 running/waiting 重入。
            if matches!(current, TaskStatus::Running | TaskStatus::WaitingApproval) {
                return Err(AppError::Config(format!(
                    "任务已在执行中（{}），拒绝重复开始",
                    status_str(current)
                )));
            }
            (TaskStatus::Running, None)
        }
        Transition::WaitingApproval { .. } => {
            if !matches!(current, TaskStatus::Running) {
                return Err(AppError::Config(format!(
                    "只有 running 才能进入 waiting_approval，当前 {}",
                    status_str(current)
                )));
            }
            (TaskStatus::WaitingApproval, None)
        }
        Transition::ResumeAfterApproval { .. } => {
            if !matches!(current, TaskStatus::WaitingApproval) {
                return Err(AppError::Config(format!(
                    "只有 waiting_approval 才能恢复 running，当前 {}",
                    status_str(current)
                )));
            }
            (TaskStatus::Running, None)
        }
        Transition::Complete { .. } => {
            if !matches!(current, TaskStatus::Running) {
                return Err(AppError::Config(format!(
                    "只有 running 才能 completed，当前 {}",
                    status_str(current)
                )));
            }
            (TaskStatus::Completed, None)
        }
        Transition::Fail { reason, .. } => {
            if !matches!(current, TaskStatus::Running | TaskStatus::WaitingApproval) {
                return Err(AppError::Config(format!(
                    "running/waiting_approval 才能 failed，当前 {}",
                    status_str(current)
                )));
            }
            (TaskStatus::Failed, reason.clone())
        }
        Transition::Cancel { reason, .. } => {
            if !matches!(current, TaskStatus::Running | TaskStatus::WaitingApproval) {
                return Err(AppError::Config(format!(
                    "running/waiting_approval 才能 cancelled，当前 {}",
                    status_str(current)
                )));
            }
            (TaskStatus::Cancelled, reason.clone())
        }
    };

    // 写库：BeginTurn 同时设置 active_turn_id；其余转换保持当前 turn。
    let affected = if matches!(tr, Transition::BeginTurn { .. }) {
        conn.execute(
            "UPDATE sessions SET status = ?2, status_reason = NULL, status_updated_at = ?3, \
             active_turn_id = ?4, updated_at = ?3 WHERE id = ?1",
            params![session_id, status_str(target), now_ms(), turn_id],
        )?
    } else {
        conn.execute(
            "UPDATE sessions SET status = ?2, status_reason = ?3, status_updated_at = ?4, \
             updated_at = ?4 WHERE id = ?1 AND active_turn_id = ?5",
            params![session_id, status_str(target), reason, now_ms(), turn_id],
        )?
    };
    if affected == 0 {
        return Err(AppError::Db(format!(
            "任务状态写入失败（affected=0）: {session_id} → {}",
            status_str(target)
        )));
    }
    Ok(target)
}

fn status_str(s: TaskStatus) -> &'static str {
    match s {
        TaskStatus::Pending => STATUS_PENDING,
        TaskStatus::Running => STATUS_RUNNING,
        TaskStatus::WaitingApproval => STATUS_WAITING_APPROVAL,
        TaskStatus::Completed => STATUS_COMPLETED,
        TaskStatus::Failed => STATUS_FAILED,
        TaskStatus::Cancelled => STATUS_CANCELLED,
    }
}

// ---------------------------------------------------------------------------
// 任务 CRUD
// ---------------------------------------------------------------------------

/// 创建任务：会话插入 + 配置写入 + task 标识，必须在同一事务中完成。
/// 调用方需传入事务连接（db::call_tx 的闭包内），保证不产生半成品普通会话。
pub fn create_task(
    conn: &Connection,
    goal: &str,
    model_id: Option<&str>,
    config: &SessionConfig,
) -> AppResult<TaskSummary> {
    let goal = goal.trim();
    if goal.is_empty() {
        return Err(AppError::Config("任务目标不能为空".into()));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let ts = now_ms();
    let title: String = goal.chars().take(24).collect();
    let title = if title.trim().is_empty() {
        "新任务".to_string()
    } else {
        title
    };
    // meta_json 直接写配置。model_id 语义（P3.2 B1 最小修复后）：
    // sessions.model_id 记录「最近一次实际执行所用模型」——创建时写入用户选定值，
    // 任务真正开始执行后由 chat_send 以 engine_status.model_id 覆盖（见 record_exec_model）。
    // SessionConfig.model_id 是会话级配置（None=跟随引擎），不是实际执行模型来源；
    // 本阶段不做 Session 级模型切换，执行模型仍由全局引擎状态决定。
    let meta = serde_json::to_string(config)?;
    conn.execute(
        "INSERT INTO sessions(id, title, created_at, updated_at, model_id, meta_json, \
         is_task, goal, status, status_reason, status_updated_at, active_turn_id) \
         VALUES(?1,?2,?3,?4,?5,?6,1,?7,?8,NULL,?9,NULL)",
        params![id, title, ts, ts, model_id, meta, goal, STATUS_PENDING, ts],
    )?;
    load_task_summary(conn, &id)?
        .ok_or_else(|| AppError::Db("创建任务后读取失败".into()))
}

type TaskRow = (
    String, String, i64, i64, Option<String>, String, Option<String>,
    Option<String>, Option<i64>, Option<String>, i64, Option<String>,
);

fn row_to_summary(row: TaskRow) -> AppResult<TaskSummary> {
    let status = parse_status(row.6)?.unwrap_or(TaskStatus::Pending);
    Ok(TaskSummary {
        id: row.0,
        title: row.1,
        created_at: row.2,
        updated_at: row.3,
        model_id: row.4,
        goal: row.5,
        status,
        status_reason: row.7,
        status_updated_at: row.8.unwrap_or(0),
        active_turn_id: row.9,
        message_count: row.10,
        last_message: row.11,
    })
}

fn load_task_summary(conn: &Connection, id: &str) -> AppResult<Option<TaskSummary>> {
    let row: Option<TaskRow> = conn.query_row(
        "SELECT s.id, s.title, s.created_at, s.updated_at, s.model_id, s.goal, s.status, \
         s.status_reason, s.status_updated_at, s.active_turn_id, \
         (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id), \
         (SELECT content FROM messages m WHERE m.session_id = s.id AND m.role = 'user' ORDER BY created_at DESC LIMIT 1) \
         FROM sessions s WHERE s.id = ?1 AND s.is_task = 1",
        [id],
        |row| {
            Ok((
                row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?,
                row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?,
                row.get(10)?, row.get(11)?,
            ))
        },
    )
    .optional()?;
    row.map(row_to_summary).transpose()
}

/// 分页任务列表：只用 is_task=1 过滤，普通聊天不混入。status_filter 可选。
pub fn list_tasks(
    conn: &Connection,
    query: Option<&str>,
    status_filter: Option<TaskStatus>,
    limit: usize,
    offset: usize,
) -> AppResult<Vec<TaskSummary>> {
    let query = query.map(str::trim).filter(|q| !q.is_empty());
    let like = query.map(|q| format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    let status_filter = status_filter.map(status_str);
    let sql = format!(
        r#"
        SELECT s.id, s.title, s.created_at, s.updated_at, s.model_id, s.goal, s.status,
               s.status_reason, s.status_updated_at, s.active_turn_id,
               (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id),
               (SELECT content FROM messages m WHERE m.session_id = s.id AND m.role = 'user' ORDER BY created_at DESC LIMIT 1)
        FROM sessions s
        WHERE s.is_task = 1
          AND (?1 IS NULL OR s.title LIKE ?1 ESCAPE '\' OR s.goal LIKE ?1 ESCAPE '\')
          AND (?2 IS NULL OR s.status = ?2)
        ORDER BY s.updated_at DESC
        LIMIT ?3 OFFSET ?4
        "#
    );
    let effective_limit = if limit == 0 { i64::MAX } else { limit as i64 };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        params![like, status_filter, effective_limit, offset as i64],
        |row| {
            Ok((
                row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?,
                row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?,
                row.get(10)?, row.get(11)?,
            ))
        },
    )?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row_to_summary(row?)?);
    }
    Ok(out)
}

pub fn get_task(conn: &Connection, id: &str) -> AppResult<Option<TaskSummary>> {
    load_task_summary(conn, id)
}

/// 任务详情：复用会话消息与配置查询，不复制数据。
pub fn task_detail(conn: &Connection, id: &str) -> AppResult<Option<TaskDetail>> {
    let summary = match load_task_summary(conn, id)? {
        Some(s) => s,
        None => return Ok(None),
    };
    // 复用既有消息与配置查询（展示模型/目录/权限/模式）。
    let messages = crate::infra::store::list_messages(conn, id)?;
    let config = crate::infra::store::get_session_config(conn, id)?;
    Ok(Some(TaskDetail {
        summary,
        messages,
        config,
    }))
}

/// P3.2 B1 最小修复一：在任务实际开始执行阶段，把本次真实执行模型
/// （来自 chat_send 的 engine_status.model_id）持久化到 sessions.model_id。
///
/// 语义：这里记录的是「最近一次实际执行模型」，不是创建时选定、也不是未来模型。
/// 校验条件（防止旧 turn / 普通会话污染）：
/// - `is_task = 1`：普通会话完全不受影响（affected=0，模型不被改动）；
/// - `active_turn_id = turn_id`：只有当前活动 turn 能写，旧 turn 覆盖不了新 turn 的模型记录；
/// - `model_id` 非空时才写，避免把展示模型清成 NULL。
///
/// 返回是否实际写入一行（供调用方记录日志/诊断；不写库失败不算生成失败）。
pub fn record_exec_model(
    conn: &Connection,
    session_id: &str,
    turn_id: &str,
    model_id: &str,
) -> AppResult<bool> {
    if model_id.trim().is_empty() {
        return Ok(false);
    }
    let affected = conn.execute(
        "UPDATE sessions SET model_id = ?2, updated_at = ?3 \
         WHERE id = ?1 AND is_task = 1 AND active_turn_id = ?4",
        params![session_id, model_id, now_ms(), turn_id],
    )?;
    Ok(affected > 0)
}

// ---------------------------------------------------------------------------
// 启动恢复（幂等）
// ---------------------------------------------------------------------------

/// 把上次进程遗留的 running / waiting_approval 任务标记为 failed。
/// - running → failed(reason=process_interrupted)
/// - waiting_approval → failed(reason=approval_lost_after_restart)
/// 重复执行幂等：第二次没有匹配行，返回 0。
pub fn recover_interrupted(conn: &Connection) -> AppResult<usize> {
    let ts = now_ms();
    let a = conn.execute(
        "UPDATE sessions SET status = ?1, status_reason = ?2, status_updated_at = ?3, active_turn_id = NULL \
         WHERE is_task = 1 AND status = 'running'",
        params![STATUS_FAILED, "process_interrupted", ts],
    )?;
    let b = conn.execute(
        "UPDATE sessions SET status = ?1, status_reason = ?2, status_updated_at = ?3, active_turn_id = NULL \
         WHERE is_task = 1 AND status = 'waiting_approval'",
        params![STATUS_FAILED, "approval_lost_after_restart", ts],
    )?;
    Ok(a + b)
}

// ---------------------------------------------------------------------------
// per-session 执行门闩（覆盖整个 turn 生命周期）
// ---------------------------------------------------------------------------

/// 同一 session 最多一个活动 Agent turn。用返回的所有权 Permit 保证释放：
/// 正常完成 / 取消 / 异常 / 早退（Drop）都会释放，且只释放自己持有的 turn。
#[derive(Default)]
pub struct TaskLatches {
    active: Mutex<HashMap<String, String>>, // session_id -> turn_id
}

/// 门闩被占用时返回的结构化信息（供命令层构造 AppError）。
#[derive(Debug, Clone)]
pub struct BusyInfo {
    pub session_id: String,
    pub active_turn_id: String,
}

impl TaskLatches {
    /// 尝试占用；成功返回 permit，失败返回当前占用者信息。
    pub fn try_acquire(&self, session_id: &str, turn_id: &str) -> Result<TaskPermit<'_>, BusyInfo> {
        let mut map = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = map.get(session_id) {
            return Err(BusyInfo {
                session_id: session_id.to_string(),
                active_turn_id: active.clone(),
            });
        }
        map.insert(session_id.to_string(), turn_id.to_string());
        Ok(TaskPermit {
            latches: self,
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
        })
    }

    /// 供测试/诊断查询当前占用者。
    pub fn active_turn(&self, session_id: &str) -> Option<String> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
    }
}

/// 门闩持有者；Drop 时仅当仍由自己持有时才释放，避免误释放后来者。
pub struct TaskPermit<'a> {
    latches: &'a TaskLatches,
    session_id: String,
    turn_id: String,
}

impl Drop for TaskPermit<'_> {
    fn drop(&mut self) {
        let mut map = self.latches.active.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(&self.session_id).map(|s| s.as_str()) == Some(self.turn_id.as_str()) {
            map.remove(&self.session_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions(id TEXT PRIMARY KEY, title TEXT NOT NULL, \
             created_at INTEGER, updated_at INTEGER, model_id TEXT, meta_json TEXT, \
             is_task INTEGER NOT NULL DEFAULT 0, goal TEXT NOT NULL DEFAULT '', \
             status TEXT, status_reason TEXT, status_updated_at INTEGER, active_turn_id TEXT); \
             CREATE TABLE messages(id TEXT PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, \
             token_count INTEGER, created_at INTEGER, tool_calls_json TEXT, thinking TEXT, \
             images_json TEXT, attachment_ids_json TEXT, model TEXT, elapsed_ms INTEGER);",
        )
        .unwrap();
        conn
    }

    fn make_task(conn: &Connection) -> String {
        create_task(conn, "重构登录模块", None, &SessionConfig::default()).unwrap().id
    }

    #[test]
    fn create_task_sets_pending_and_is_task() {
        let conn = mem_conn();
        let id = make_task(&conn);
        let st = task_state(&conn, &id).unwrap().unwrap();
        assert!(st.is_task);
        assert_eq!(st.status, Some(TaskStatus::Pending));
    }

    #[test]
    fn transition_rejects_non_task_session() {
        let conn = mem_conn();
        conn.execute(
            "INSERT INTO sessions(id,title,created_at,updated_at,meta_json) VALUES('normal','x',1,1,'{}')",
            [],
        )
        .unwrap();
        let err = transition(&conn, "normal", &Transition::BeginTurn { turn_id: "t1".into() }).unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
    }

    #[test]
    fn full_happy_path_and_turn_guard() {
        let conn = mem_conn();
        let id = make_task(&conn);
        assert_eq!(
            transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap(),
            TaskStatus::Running
        );
        assert_eq!(
            transition(&conn, &id, &Transition::WaitingApproval { turn_id: "t1".into() }).unwrap(),
            TaskStatus::WaitingApproval
        );
        assert_eq!(
            transition(&conn, &id, &Transition::ResumeAfterApproval { turn_id: "t1".into() }).unwrap(),
            TaskStatus::Running
        );
        // 旧 turn 不能写状态
        assert!(transition(&conn, &id, &Transition::Complete { turn_id: "t0".into() }).is_err());
        assert_eq!(
            transition(&conn, &id, &Transition::Complete { turn_id: "t1".into() }).unwrap(),
            TaskStatus::Completed
        );
        // 终态迟到事件被拒
        assert!(transition(&conn, &id, &Transition::Fail {
            turn_id: "t1".into(),
            reason: None
        })
        .is_err());
        // 显式续跑允许
        assert_eq!(
            transition(&conn, &id, &Transition::BeginTurn { turn_id: "t2".into() }).unwrap(),
            TaskStatus::Running
        );
    }

    #[test]
    fn terminal_cannot_be_overwritten_by_late_event() {
        let conn = mem_conn();
        let id = make_task(&conn);
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap();
        transition(&conn, &id, &Transition::Cancel {
            turn_id: "t1".into(),
            reason: None,
        })
        .unwrap();
        // 取消后迟到的 Done（Complete）必须被拒绝
        assert!(transition(&conn, &id, &Transition::Complete { turn_id: "t1".into() }).is_err());
        let st = task_state(&conn, &id).unwrap().unwrap();
        assert_eq!(st.status, Some(TaskStatus::Cancelled));
    }

    #[test]
    fn recover_is_idempotent() {
        let conn = mem_conn();
        let id = make_task(&conn);
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap();
        assert_eq!(recover_interrupted(&conn).unwrap(), 1);
        assert_eq!(recover_interrupted(&conn).unwrap(), 0);
        let st = task_state(&conn, &id).unwrap().unwrap();
        assert_eq!(st.status, Some(TaskStatus::Failed));
        let reason: String = conn
            .query_row("SELECT status_reason FROM sessions WHERE id=?1", [&id], |r| r.get(0))
            .unwrap();
        assert_eq!(reason, "process_interrupted");
    }

    #[test]
    fn recover_marks_waiting_approval_as_approval_lost() {
        let conn = mem_conn();
        let id = make_task(&conn);
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap();
        transition(&conn, &id, &Transition::WaitingApproval { turn_id: "t1".into() }).unwrap();
        assert_eq!(recover_interrupted(&conn).unwrap(), 1);
        let st = task_state(&conn, &id).unwrap().unwrap();
        assert_eq!(st.status, Some(TaskStatus::Failed));
        let reason: String = conn
            .query_row("SELECT status_reason FROM sessions WHERE id=?1", [&id], |r| r.get(0))
            .unwrap();
        assert_eq!(reason, "approval_lost_after_restart");
        // 不恢复旧取消令牌/活动 turn：active_turn_id 应被清空。
        assert!(st.active_turn_id.is_none());
    }

    #[test]
    fn stale_turn_cannot_write_after_new_turn_begins() {
        let conn = mem_conn();
        let id = make_task(&conn);
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap();
        transition(&conn, &id, &Transition::Cancel {
            turn_id: "t1".into(),
            reason: None,
        })
        .unwrap();
        // 新 turn t2 开始
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t2".into() }).unwrap();
        // 旧 turn t1 的迟到 Complete 必须被拒（turn 归属不符）
        assert!(transition(&conn, &id, &Transition::Complete { turn_id: "t1".into() }).is_err());
        // 新 turn 可正常完成
        assert_eq!(
            transition(&conn, &id, &Transition::Complete { turn_id: "t2".into() }).unwrap(),
            TaskStatus::Completed
        );
    }

    fn model_of(conn: &Connection, id: &str) -> Option<String> {
        conn.query_row("SELECT model_id FROM sessions WHERE id=?1", [id], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn early_exit_fallback_cannot_overwrite_normal_terminal() {
        // 修复二：早退兜底写 failed(early_exit) 不得覆盖已成功落库的终态。
        // 兜底与正常终态均走 transition；终态保护确保后者获胜。
        for terminal in [
            Transition::Complete { turn_id: "t1".into() },
            Transition::Fail { turn_id: "t1".into(), reason: Some("boom".into()) },
            Transition::Cancel { turn_id: "t1".into(), reason: None },
        ] {
            let conn = mem_conn();
            let id = make_task(&conn);
            transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap();
            transition(&conn, &id, &terminal).unwrap();
            let before = task_state(&conn, &id).unwrap().unwrap().status;
            // 模拟兜底逻辑迟到执行
            let fallback = transition(
                &conn,
                &id,
                &Transition::Fail {
                    turn_id: "t1".into(),
                    reason: Some("early_exit_before_terminal_event".into()),
                },
            );
            assert!(fallback.is_err(), "兜底不应覆盖已落库终态 {before:?}");
            assert_eq!(task_state(&conn, &id).unwrap().unwrap().status, before);
        }
    }

    #[test]
    fn record_exec_model_syncs_executed_model_to_display() {
        // 修复一(1)：Task 开始执行后，展示模型（sessions.model_id）== 实际执行模型。
        let conn = mem_conn();
        let id = make_task(&conn); // 创建时 model_id = None
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap();
        assert!(record_exec_model(&conn, &id, "t1", "model-actual-A").unwrap());
        let summary = load_task_summary(&conn, &id).unwrap().unwrap();
        assert_eq!(summary.model_id.as_deref(), Some("model-actual-A"));
    }

    #[test]
    fn record_exec_model_updates_after_model_switch() {
        // 修复一(2)：模型切换后再次执行，模型记录更新为最近一次执行模型。
        let conn = mem_conn();
        let id = make_task(&conn);
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap();
        record_exec_model(&conn, &id, "t1", "model-A").unwrap();
        transition(&conn, &id, &Transition::Complete { turn_id: "t1".into() }).unwrap();
        // 用户切换引擎模型后续跑
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t2".into() }).unwrap();
        assert!(record_exec_model(&conn, &id, "t2", "model-B").unwrap());
        assert_eq!(model_of(&conn, &id).as_deref(), Some("model-B"));
    }

    #[test]
    fn record_exec_model_stale_turn_cannot_overwrite_new_turn() {
        // 修复一(3)：旧 turn 不能覆盖新 turn 的模型记录。
        let conn = mem_conn();
        let id = make_task(&conn);
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t1".into() }).unwrap();
        transition(&conn, &id, &Transition::Complete { turn_id: "t1".into() }).unwrap();
        transition(&conn, &id, &Transition::BeginTurn { turn_id: "t2".into() }).unwrap();
        record_exec_model(&conn, &id, "t2", "new-model").unwrap();
        // 旧 turn t1 迟到写入应被拒（active_turn_id 校验）
        assert!(!record_exec_model(&conn, &id, "t1", "old-model").unwrap());
        assert_eq!(model_of(&conn, &id).as_deref(), Some("new-model"));
    }

    #[test]
    fn record_exec_model_ignores_normal_session() {
        // 修复一(4)：普通 Session（is_task=0）不受影响。
        let conn = mem_conn();
        conn.execute(
            "INSERT INTO sessions(id,title,created_at,updated_at,model_id,meta_json,is_task,status) \
             VALUES('normal','x',1,1,'user-picked','{}',0,NULL)",
            [],
        )
        .unwrap();
        assert!(!record_exec_model(&conn, "normal", "t1", "exec-model").unwrap());
        assert_eq!(model_of(&conn, "normal").as_deref(), Some("user-picked"));
        // 空模型不写
        assert!(!record_exec_model(&conn, "normal", "t1", "   ").unwrap());
    }

    #[test]
    fn latch_per_session_and_release() {
        let latches = TaskLatches::default();
        let p1 = latches.try_acquire("s1", "t1").ok().unwrap();
        // 同 session 第二个请求 busy
        let busy = match latches.try_acquire("s1", "t2") {
            Err(b) => b,
            Ok(_) => panic!("同 session 第二个请求应被门闩拒绝"),
        };
        assert_eq!(busy.active_turn_id, "t1");
        // 不同 session 可并发
        let _p2 = latches.try_acquire("s2", "t3").unwrap();
        drop(p1);
        assert!(latches.active_turn("s1").is_none());
        assert!(latches.active_turn("s2").is_some());
    }
}
