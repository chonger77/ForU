//! P3.2 B4：Agent Task 文件变更事实记录（会话即任务）。
//!
//! 职责：
//! 1. 精确采集 —— 文件工具（write_file/apply_patch/delete_file/move_file/copy_file）
//!    执行前后对目标文件做内容 SHA-256，记录 created/modified/deleted/moved/copied；
//! 2. 推断采集 —— shell / MCP 执行前后对**工作区文本文件**做快照差异，标记为 inferred；
//! 3. 查询 —— 按会话/路径/操作分页读取，供任务详情展示；
//! 4. 为 B5 Diff / B6 安全恢复预留：取某文件最近一次 Agent 写入后的 after_hash、
//!    历史 before/after hash 序列（三方比较的 A/B/C 数据基础）。
//!
//! 约定：
//! - 本表是「文件怎么变了」的权威事实账本；Activity 只做时间线审计，职责分离。
//! - Hash 一律基于**文件内容**（sha2），绝不用 mtime + 文件大小代替。
//! - `hash`/`hash_error` 双 NULL/值组合明确区分三种状态：
//!     (None, None)         = 文件不存在
//!     (Some(hash), None)   = 文件存在（空文件是固定的 sha256("")）
//!     (None, Some(reason)) = 读取/哈希失败（状态未知，绝不伪造成不存在）
//! - 不保存文件完整内容，不扫描工作区外目录，不记录敏感环境变量。
//! - 所有 DB 操作经 `db::call`（spawn_blocking），不在 Tokio poll 线程同步执行。

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::AppResult;
use crate::types::{
    FileChangeConfidence, FileChangePage, FileChangeRecord, FileOperation,
};

/// 文件操作类型（落库稳定字符串）。
pub mod operation {
    pub const CREATED: &str = "created";
    pub const MODIFIED: &str = "modified";
    pub const DELETED: &str = "deleted";
    pub const MOVED: &str = "moved";
    pub const COPIED: &str = "copied";
}

/// 变更来源类型。
pub mod source_type {
    pub const TOOL: &str = "tool";
    pub const SHELL: &str = "shell";
    pub const MCP: &str = "mcp";
}

/// 采集可信度。
pub mod confidence {
    pub const EXACT: &str = "exact";
    pub const INFERRED: &str = "inferred";
}

/// 单次参与快照的文件最大字节数：超过则跳过（避免大文件阻塞与误追踪二进制产物）。
const SNAPSHOT_FILE_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// 单次工作区快照最多文件数（安全上限，避免一次工具调用扫描过多文件）。
const SNAPSHOT_MAX_FILES: usize = 2000;

/// 文件内容状态：区分不存在 / 有内容 hash / 读取失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileHashState {
    /// 文件不存在。
    Missing,
    /// 文件存在且成功计算内容 hash（空文件为 sha256("")）。
    Hashed(String),
    /// 文件可能存在但读取/哈希失败，附带原因。
    ReadError(String),
}

impl FileHashState {
    /// 同步计算单个文件的状态。调用方需保证本函数在阻塞线程池或同步上下文执行。
    pub fn from_path(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::Missing,
            Err(e) => Self::ReadError(format!("读取元数据失败: {e}")),
            Ok(meta) => {
                if !meta.is_file() {
                    return Self::Missing;
                }
                if meta.len() > SNAPSHOT_FILE_MAX_BYTES {
                    return Self::ReadError(format!(
                        "文件超过 {} 字节，跳过哈希",
                        SNAPSHOT_FILE_MAX_BYTES
                    ));
                }
                match crate::infra::hash::sha256_file_sync(path, |_| {}) {
                    Ok(hash) => Self::Hashed(hash),
                    Err(e) => Self::ReadError(e.message().to_string()),
                }
            }
        }
    }

    /// 拆成 (hash, hash_error) 两列。
    pub fn into_columns(self) -> (Option<String>, Option<String>) {
        match self {
            FileHashState::Missing => (None, None),
            FileHashState::Hashed(hash) => (Some(hash), None),
            FileHashState::ReadError(reason) => (None, Some(reason)),
        }
    }

    /// 是否代表文件存在且有内容 hash。
    pub fn is_present(&self) -> bool {
        matches!(self, FileHashState::Hashed(_))
    }
}

/// 工作区快照：相对路径（正斜杠）→ 内容 hash。
pub type Snapshot = HashMap<String, String>;

/// 对工作区做一次文本文件内容快照。
///
/// 复用 workspace 的排除规则（.git / node_modules / target / 缓存等）与文本判定，
/// 只扫描工作区内的文本文件，设数量与单文件大小上限。同步函数，调用方负责放阻塞线程池。
pub fn snapshot_workspace(root: &Path, extra_excludes: &str) -> (Snapshot, bool) {
    let mut snap = Snapshot::new();
    let mut truncated = false;
    let entries = crate::infra::workspace::text_snapshot_entries(root, extra_excludes);
    for rel in entries {
        if snap.len() >= SNAPSHOT_MAX_FILES {
            truncated = true;
            break;
        }
        let abs = root.join(&rel);
        if let FileHashState::Hashed(hash) = FileHashState::from_path(&abs) {
            snap.insert(rel, hash);
        }
    }
    (snap, truncated)
}

/// 一条推断出的变更（快照差异）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferredChange {
    pub file_path: String,
    pub operation: &'static str,
    pub before_hash: Option<String>,
    pub after_hash: Option<String>,
}

/// 比较前后快照，推断新增 / 修改 / 删除。
///
/// 只读文件的 hash 不变则忽略；同一路径 hash 变化记 modified；
/// before 不存在 after 存在记 created；before 存在 after 不存在记 deleted。
pub fn diff_snapshots(before: &Snapshot, after: &Snapshot) -> Vec<InferredChange> {
    let mut out = Vec::new();
    for (path, after_hash) in after {
        match before.get(path) {
            None => out.push(InferredChange {
                file_path: path.clone(),
                operation: operation::CREATED,
                before_hash: None,
                after_hash: Some(after_hash.clone()),
            }),
            Some(before_hash) if before_hash != after_hash => out.push(InferredChange {
                file_path: path.clone(),
                operation: operation::MODIFIED,
                before_hash: Some(before_hash.clone()),
                after_hash: Some(after_hash.clone()),
            }),
            _ => {}
        }
    }
    for (path, before_hash) in before {
        if !after.contains_key(path) {
            out.push(InferredChange {
                file_path: path.clone(),
                operation: operation::DELETED,
                before_hash: Some(before_hash.clone()),
                after_hash: None,
            });
        }
    }
    out.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    out
}

/// 追加写入所需的记录输入（拥有所有权，便于跨 spawn_blocking 传递）。
#[derive(Debug, Clone)]
pub struct RecordInput {
    pub change_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub activity_id: Option<String>,
    pub file_path: String,
    pub old_path: Option<String>,
    pub operation: &'static str,
    pub source_type: &'static str,
    pub source_name: String,
    pub before_hash: Option<String>,
    pub after_hash: Option<String>,
    pub confidence: &'static str,
    pub hash_error: Option<String>,
    pub created_at: i64,
}

/// 追加一条文件变更记录。change_id 由后端生成（UUID），重复 id 命中主键冲突。
pub fn append(conn: &Connection, record: &RecordInput) -> AppResult<()> {
    conn.execute(
        "INSERT INTO file_changes(change_id, session_id, turn_id, activity_id, file_path, old_path, \
         operation, source_type, source_name, before_hash, after_hash, confidence, hash_error, created_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            record.change_id,
            record.session_id,
            record.turn_id,
            record.activity_id,
            record.file_path,
            record.old_path,
            record.operation,
            record.source_type,
            record.source_name,
            record.before_hash,
            record.after_hash,
            record.confidence,
            record.hash_error,
            record.created_at,
        ],
    )?;
    Ok(())
}

/// 异步批量追加：经 db::call，不阻塞 poll 线程。返回成功写入条数。
pub async fn append_batch(
    db: &crate::infra::db::Db,
    records: Vec<RecordInput>,
) -> AppResult<usize> {
    if records.is_empty() {
        return Ok(0);
    }
    crate::infra::db::call(db, move |conn| {
        let mut written = 0usize;
        for record in &records {
            match append(conn, record) {
                Ok(()) => written += 1,
                Err(error) => {
                    // 单条写入失败必须显式暴露一致性风险，绝不静默吞掉。
                    log::error!(
                        "文件变更记录写入失败（change_id={} path={}）：{}；文件已变更但事实账本缺失，存在一致性风险",
                        record.change_id,
                        record.file_path,
                        error.message()
                    );
                }
            }
        }
        Ok(written)
    })
    .await
}

fn map_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<FileChangeRecord> {
    let operation_raw: String = row.get(6)?;
    let confidence_raw: String = row.get(11)?;
    Ok(FileChangeRecord {
        change_id: row.get(0)?,
        session_id: row.get(1)?,
        turn_id: row.get(2)?,
        activity_id: row.get(3)?,
        file_path: row.get(4)?,
        old_path: row.get(5)?,
        operation: FileOperation::parse(&operation_raw).unwrap_or(FileOperation::Modified),
        source_type: row.get(7)?,
        source_name: row.get(8)?,
        before_hash: row.get(9)?,
        after_hash: row.get(10)?,
        confidence: FileChangeConfidence::parse(&confidence_raw)
            .unwrap_or(FileChangeConfidence::Inferred),
        hash_error: row.get(12)?,
        created_at: row.get(13)?,
    })
}

const SELECT_COLS: &str =
    "change_id, session_id, turn_id, activity_id, file_path, old_path, operation, \
     source_type, source_name, before_hash, after_hash, confidence, hash_error, created_at";

/// 读取单条变更记录。
pub fn get(conn: &Connection, change_id: &str) -> AppResult<Option<FileChangeRecord>> {
    conn.query_row(
        &format!("SELECT {SELECT_COLS} FROM file_changes WHERE change_id=?1"),
        [change_id],
        map_record,
    )
    .optional()
    .map_err(Into::into)
}

/// 读取一页文件变更（按时间正序）。可选按 file_path / operation 过滤。
///
/// cursor 语义同 Activity：给出游标时返回该游标之前的更早记录。
pub fn list(
    conn: &Connection,
    session_id: &str,
    file_path: Option<&str>,
    operation: Option<FileOperation>,
    limit: usize,
    cursor: Option<&str>,
) -> AppResult<FileChangePage> {
    let limit = limit.clamp(1, 500) as i64;
    let op_key = operation.map(|o| o.as_str().to_string());
    let mut stmt = conn.prepare(&format!(
        "SELECT {SELECT_COLS} FROM file_changes \
         WHERE session_id = ?1 \
           AND (?2 IS NULL OR file_path = ?2) \
           AND (?3 IS NULL OR operation = ?3) \
           AND ( ?4 IS NULL \
                 OR created_at < (SELECT created_at FROM file_changes WHERE change_id = ?4) \
                 OR (created_at = (SELECT created_at FROM file_changes WHERE change_id = ?4) \
                     AND rowid < (SELECT rowid FROM file_changes WHERE change_id = ?4)) ) \
         ORDER BY created_at DESC, rowid DESC \
         LIMIT ?5"
    ))?;
    let rows = stmt.query_map(
        params![session_id, file_path, op_key, cursor, limit + 1],
        map_record,
    )?;
    let mut collected: Vec<FileChangeRecord> = Vec::new();
    for row in rows {
        collected.push(row?);
    }
    let has_more = collected.len() > limit as usize;
    if has_more {
        collected.truncate(limit as usize);
    }
    collected.reverse();
    let next_cursor = if has_more {
        collected.first().map(|item| item.change_id.clone())
    } else {
        None
    };
    Ok(FileChangePage {
        items: collected,
        has_more,
        next_cursor,
    })
}

/// 仅任务会话可读取；普通会话返回 None（越权隔离）。
pub fn list_for_session(
    conn: &Connection,
    session_id: &str,
    file_path: Option<&str>,
    operation: Option<FileOperation>,
    limit: usize,
    cursor: Option<&str>,
) -> AppResult<Option<FileChangePage>> {
    let is_task: Option<i64> = conn
        .query_row(
            "SELECT is_task FROM sessions WHERE id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?;
    match is_task {
        Some(1) => Ok(Some(list(
            conn, session_id, file_path, operation, limit, cursor,
        )?)),
        _ => Ok(None),
    }
}

/// B6 预留：某文件最近一次 Agent 写入后的 after_hash。
/// 只取 confidence=exact 且 after_hash 非空的最近一条（推断快照不作为 Agent 写入权威）。
pub fn latest_after_hash(
    conn: &Connection,
    session_id: &str,
    file_path: &str,
) -> AppResult<Option<String>> {
    conn.query_row(
        "SELECT after_hash FROM file_changes \
         WHERE session_id=?1 AND file_path=?2 AND confidence='exact' AND after_hash IS NOT NULL \
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
        params![session_id, file_path],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// B6：某文件最近一条「精确」变更的完整记录（含 before/after hash 与 hash_error）。
/// 三方比较中的 B 必须来自精确记录；推断记录不能作为权威基线。
pub fn latest_exact_change(
    conn: &Connection,
    session_id: &str,
    file_path: &str,
) -> AppResult<Option<FileChangeRecord>> {
    conn.query_row(
        &format!(
            "SELECT {SELECT_COLS} FROM file_changes \
             WHERE session_id=?1 AND file_path=?2 AND confidence='exact' \
             ORDER BY created_at DESC, rowid DESC LIMIT 1"
        ),
        params![session_id, file_path],
        map_record,
    )
    .optional()
    .map_err(Into::into)
}

/// B6：某文件在任务中出现过的所有路径（精确 + 推断），去重，供预览枚举候选文件。
pub fn task_file_paths(conn: &Connection, session_id: &str) -> AppResult<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT file_path FROM file_changes WHERE session_id=?1 ORDER BY file_path",
    )?;
    let rows = stmt.query_map([session_id], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// B6 预留：某文件的历史 (before_hash, after_hash, turn_id, confidence) 序列。
/// 供三方 Hash 比较（Checkpoint A / Agent 最近写入 B / 当前工作区 C）使用。
pub fn history_hashes(
    conn: &Connection,
    session_id: &str,
    file_path: &str,
    limit: usize,
) -> AppResult<Vec<FileChangeRecord>> {
    let limit = limit.clamp(1, 500) as i64;
    let mut stmt = conn.prepare(&format!(
        "SELECT {SELECT_COLS} FROM file_changes \
         WHERE session_id=?1 AND file_path=?2 \
         ORDER BY created_at DESC, rowid DESC LIMIT ?3"
    ))?;
    let rows = stmt.query_map(params![session_id, file_path, limit], map_record)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 某会话是否已有文件变更记录（供 UI 徽标）。
pub fn has_changes(conn: &Connection, session_id: &str) -> AppResult<bool> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM file_changes WHERE session_id=?1",
        [session_id],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// 文件变更记录器：持有 DB / session / turn / workspace 快照配置，负责把采集到的
/// 变更落库并广播 `task:file-change` 事件供任务详情实时刷新。
/// 与 ActivityRecorder 同款语义：db 为 None 时普通会话不落库（但本模块仍可用于测试）。
#[derive(Clone)]
pub struct FileChangeRecorder {
    db: Option<crate::infra::db::Db>,
    session_id: String,
    turn_id: String,
    app: Option<tauri::AppHandle>,
}

impl FileChangeRecorder {
    pub fn new(
        db: Option<crate::infra::db::Db>,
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

    pub fn enabled(&self) -> bool {
        self.db.is_some()
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    /// P3.2 B5：把与 records 对应的差异载荷落库。
    /// change_id 由调用方与 file_changes 记录对齐；session/turn 由 recorder 统一填充。
    /// 写失败只记日志，不影响 Agent 执行。
    pub async fn commit_diffs(&self, mut diffs: Vec<crate::infra::file_diff::DiffInput>) -> usize {
        let Some(db) = self.db.clone() else {
            return 0;
        };
        if diffs.is_empty() {
            return 0;
        }
        for diff in &mut diffs {
            diff.session_id = self.session_id.clone();
            diff.turn_id = Some(self.turn_id.clone());
        }
        crate::infra::file_diff::append_batch(&db, diffs).await
    }

    /// 把一批变更落库并广播实时事件。写失败不中断 Agent 执行，但会记 error 日志。
    pub async fn commit(&self, mut records: Vec<RecordInput>) -> usize {
        let Some(db) = self.db.clone() else {
            return 0;
        };
        // 填充会话 / 轮次 / 时间（采集点不必重复传）。
        for record in &mut records {
            record.session_id = self.session_id.clone();
            record.turn_id = Some(self.turn_id.clone());
            if record.created_at == 0 {
                record.created_at = crate::infra::fsutil::now_ms();
            }
        }
        let count = records.len();
        if count == 0 {
            return 0;
        }
        let written = match append_batch(&db, records.clone()).await {
            Ok(written) => written,
            Err(error) => {
                log::error!(
                    "文件变更批量写入失败（session={}）：{}；存在事实账本缺失的一致性风险",
                    self.session_id,
                    error.message()
                );
                0
            }
        };
        if written > 0 {
            if let Some(app) = self.app.as_ref() {
                use tauri::Emitter;
                let payload: Vec<serde_json::Value> = records
                    .iter()
                    .map(|r| serde_json::json!({
                        "changeId": r.change_id,
                        "filePath": r.file_path,
                        "oldPath": r.old_path,
                        "operation": r.operation,
                        "sourceType": r.source_type,
                        "sourceName": r.source_name,
                        "confidence": r.confidence,
                    }))
                    .collect();
                let _ = app.emit(
                    "task:file-change",
                    serde_json::json!({
                        "sessionId": self.session_id,
                        "turnId": self.turn_id,
                        "changes": payload,
                    }),
                );
            }
        }
        written
    }
}

/// 生成变更 id（UUID），带前缀便于识别。
pub fn new_change_id() -> String {
    format!("fc-{}", uuid::Uuid::new_v4())
}

/// 由工具名推断 source_type。
pub fn source_type_for_tool(tool: &str) -> &'static str {
    if tool.starts_with("mcp__") {
        source_type::MCP
    } else if tool == "run_command" {
        source_type::SHELL
    } else {
        source_type::TOOL
    }
}

/// 该工具是否产生精确变更记录（内置文件写工具）。
pub fn is_precise_file_tool(tool: &str) -> bool {
    matches!(
        tool,
        "write_file" | "edit_file" | "apply_patch" | "delete_file" | "move_file" | "copy_file"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::migrations;
    use std::io::Write;

    fn mem_conn() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut conn).unwrap();
        conn
    }

    fn make_task(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json, is_task, goal, status, status_updated_at) \
             VALUES(?1,'t',1,1,'{}',1,'g','running',1)",
            [id],
        )
        .unwrap();
    }

    fn input(id: &str, path: &str, op: &'static str, before: Option<&str>, after: Option<&str>) -> RecordInput {
        RecordInput {
            change_id: id.into(),
            session_id: "s1".into(),
            turn_id: Some("turn-1".into()),
            activity_id: None,
            file_path: path.into(),
            old_path: None,
            operation: op,
            source_type: source_type::TOOL,
            source_name: "write_file".into(),
            before_hash: before.map(str::to_string),
            after_hash: after.map(str::to_string),
            confidence: confidence::EXACT,
            hash_error: None,
            created_at: 100,
        }
    }

    #[test]
    fn missing_vs_empty_vs_read_error_are_distinct() {
        let dir = std::env::temp_dir().join(format!("fc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.txt");
        std::fs::File::create(&empty).unwrap();
        let full = dir.join("full.txt");
        let mut f = std::fs::File::create(&full).unwrap();
        f.write_all(b"abc").unwrap();
        drop(f);

        assert_eq!(FileHashState::from_path(&dir.join("nope.txt")), FileHashState::Missing);
        assert_eq!(
            FileHashState::from_path(&empty),
            FileHashState::Hashed("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into())
        );
        assert_eq!(
            FileHashState::from_path(&full),
            FileHashState::Hashed("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into())
        );
        // 目录不是文件 → 视为不存在（不作为变更目标）。
        assert_eq!(FileHashState::from_path(&dir), FileHashState::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_snapshots_detects_create_modify_delete() {
        let mut before = Snapshot::new();
        before.insert("a.rs".into(), "h1".into());
        before.insert("b.rs".into(), "h2".into());
        before.insert("gone.rs".into(), "h3".into());
        let mut after = Snapshot::new();
        after.insert("a.rs".into(), "h1-changed".into()); // modified
        after.insert("b.rs".into(), "h2".into()); // unchanged
        after.insert("new.rs".into(), "h4".into()); // created
        // gone.rs deleted

        let diff = diff_snapshots(&before, &after);
        assert_eq!(diff.len(), 3);
        assert!(diff.iter().any(|c| c.file_path == "a.rs" && c.operation == operation::MODIFIED));
        assert!(diff.iter().any(|c| c.file_path == "new.rs" && c.operation == operation::CREATED));
        assert!(diff.iter().any(|c| c.file_path == "gone.rs" && c.operation == operation::DELETED));
    }

    #[test]
    fn append_is_persistent_and_list_filters_by_path_and_operation() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        append(&conn, &input("c1", "a.rs", operation::CREATED, None, Some("h1"))).unwrap();
        append(&conn, &input("c2", "a.rs", operation::MODIFIED, Some("h1"), Some("h2"))).unwrap();
        append(&conn, &input("c3", "b.rs", operation::DELETED, Some("h3"), None)).unwrap();

        let all = list(&conn, "s1", None, None, 50, None).unwrap();
        assert_eq!(all.items.len(), 3);
        assert_eq!(all.items[0].file_path, "a.rs"); // 时间正序，同时间靠 rowid
        assert_eq!(all.items[2].file_path, "b.rs");

        let only_a = list(&conn, "s1", Some("a.rs"), None, 50, None).unwrap();
        assert_eq!(only_a.items.len(), 2);
        let only_created = list(&conn, "s1", None, Some(FileOperation::Created), 50, None).unwrap();
        assert_eq!(only_created.items.len(), 1);
        assert_eq!(only_created.items[0].change_id, "c1");
    }

    #[test]
    fn list_pagination_is_chronological_with_cursor() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        for i in 0..5 {
            let mut r = input(&format!("c{i}"), "a.rs", operation::MODIFIED, Some("h"), Some("h2"));
            r.created_at = 100 + i as i64;
            append(&conn, &r).unwrap();
        }
        // 默认返回最新一页（时间正序），游标指向本页最早一条，用于加载更早记录。
        let page1 = list(&conn, "s1", None, None, 2, None).unwrap();
        assert_eq!(page1.items.len(), 2);
        assert!(page1.has_more);
        assert_eq!(page1.items[0].change_id, "c3");
        assert_eq!(page1.items[1].change_id, "c4");
        let cursor = page1.next_cursor.clone().unwrap();
        assert_eq!(cursor, "c3");
        let page2 = list(&conn, "s1", None, None, 2, Some(&cursor)).unwrap();
        assert_eq!(page2.items[0].change_id, "c1");
        assert_eq!(page2.items[1].change_id, "c2");
    }

    #[test]
    fn list_for_session_rejects_plain_session() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json, is_task) VALUES('plain','p',1,1,'{}',0)",
            [],
        )
        .unwrap();
        append(&conn, &input("c1", "a.rs", operation::CREATED, None, Some("h1"))).unwrap();
        assert!(list_for_session(&conn, "s1", None, None, 50, None).unwrap().is_some());
        assert!(list_for_session(&conn, "plain", None, None, 50, None).unwrap().is_none());
    }

    #[test]
    fn latest_after_hash_and_history_for_b6() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        let mut r1 = input("c1", "a.rs", operation::CREATED, None, Some("hash-v1"));
        r1.created_at = 100;
        append(&conn, &r1).unwrap();
        let mut r2 = input("c2", "a.rs", operation::MODIFIED, Some("hash-v1"), Some("hash-v2"));
        r2.created_at = 200;
        append(&conn, &r2).unwrap();
        // 推断记录不应覆盖 Agent 写入的权威 after_hash。
        let mut r3 = input("c3", "a.rs", operation::MODIFIED, Some("hash-v2"), Some("hash-inferred"));
        r3.confidence = confidence::INFERRED;
        r3.created_at = 300;
        append(&conn, &r3).unwrap();

        assert_eq!(
            latest_after_hash(&conn, "s1", "a.rs").unwrap().as_deref(),
            Some("hash-v2")
        );
        let history = history_hashes(&conn, "s1", "a.rs", 10).unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].change_id, "c3"); // 最近在前
    }

    #[test]
    fn append_only_trigger_blocks_overwrite() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        append(&conn, &input("c1", "a.rs", operation::CREATED, None, Some("h1"))).unwrap();
        assert!(conn
            .execute("UPDATE file_changes SET after_hash='hacked' WHERE change_id='c1'", [])
            .is_err());
    }

    #[test]
    fn different_tasks_are_isolated() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        make_task(&conn, "s2");
        append(&conn, &input("c1", "a.rs", operation::CREATED, None, Some("h1"))).unwrap();
        let mut r2 = input("c2", "b.rs", operation::MODIFIED, Some("h1"), Some("h2"));
        r2.session_id = "s2".into();
        r2.turn_id = Some("turn-2".into());
        append(&conn, &r2).unwrap();

        assert_eq!(list(&conn, "s1", None, None, 50, None).unwrap().items.len(), 1);
        assert_eq!(list(&conn, "s2", None, None, 50, None).unwrap().items.len(), 1);
        assert_eq!(list(&conn, "s1", None, None, 50, None).unwrap().items[0].change_id, "c1");
        assert_eq!(list(&conn, "s2", None, None, 50, None).unwrap().items[0].change_id, "c2");
    }

    #[test]
    fn same_file_across_turns_keeps_full_history() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        let mut r1 = input("c1", "a.rs", operation::CREATED, None, Some("h1"));
        r1.turn_id = Some("turn-1".into());
        r1.created_at = 100;
        append(&conn, &r1).unwrap();
        let mut r2 = input("c2", "a.rs", operation::MODIFIED, Some("h1"), Some("h2"));
        r2.turn_id = Some("turn-2".into());
        r2.created_at = 200;
        append(&conn, &r2).unwrap();

        let history = history_hashes(&conn, "s1", "a.rs", 10).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].turn_id.as_deref(), Some("turn-2")); // 最近在前
        assert_eq!(history[1].turn_id.as_deref(), Some("turn-1"));
        // 同一 turn 多次修改也能区分（每条独立记录）。
        assert_ne!(history[0].change_id, history[1].change_id);
    }

    #[test]
    fn snapshot_workspace_hashes_real_files_and_excludes_git() {
        let dir = std::env::temp_dir().join(format!("fc-snap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        std::fs::write(dir.join(".git").join("config"), b"secret").unwrap();
        let (snap, truncated) = snapshot_workspace(&dir, "");
        assert!(!truncated);
        assert_eq!(snap.len(), 1, ".git 应被排除");
        assert_eq!(
            snap.get("a.txt").map(String::as_str),
            Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
        );
        // 执行后新增文件 → 差异推断为 created。
        std::fs::write(dir.join("new.txt"), b"new").unwrap();
        let (snap2, _) = snapshot_workspace(&dir, "");
        let diff = diff_snapshots(&snap, &snap2);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].file_path, "new.txt");
        assert_eq!(diff[0].operation, operation::CREATED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_type_and_precise_tool_detection() {
        assert_eq!(source_type_for_tool("write_file"), source_type::TOOL);
        assert_eq!(source_type_for_tool("run_command"), source_type::SHELL);
        assert_eq!(source_type_for_tool("mcp__fs__write"), source_type::MCP);
        assert!(is_precise_file_tool("apply_patch"));
        assert!(!is_precise_file_tool("run_command"));
        assert!(!is_precise_file_tool("read_file"));
    }
}
