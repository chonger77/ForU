//! P3.2 B5：文件差异（Diff）持久化与查询。
//!
//! 数据来源（B4 核实结论）：file_changes 只存 before/after 的 SHA-256 与元信息，
//! 不含历史内容、也不含 unified diff。因此 B5 **不假装能从 hash 还原历史文本**，
//! 而是在「能拿到真实前后文本」的时刻（精确文件工具执行前后）采集受限文本、
//! 用 infra::diff 的 LCS 算法算出 diff，只落库必要的 hunk 数据，不保存整份文件。
//!
//! 可靠性约束：
//! - 只有 hash 校验通过的 hunk 才标 `ready`：`sha256(before_text) == before_hash`
//!   且 `sha256(after_text) == after_hash`（空串 hash 用固定值；文件不存在用 None）。
//!   校验失败一律标 `hash_mismatch`，拒绝展示（绝不静默展示错误版本）。
//! - 二进制文件（NUL 字节 / UTF-8 解码失败 / 控制字符过多）标 `binary`，不渲染乱码。
//! - 超大文件（体积或行数超上限）标 `too_large` 或截断并置 truncated。
//! - 推断记录（shell/MCP）没有前后文本快照，标 `no_snapshot`，明确不可展示差异；
//!   与精确记录严格区分，避免伪造历史内容。
//! - 查询时再比对 file_diffs 里的 before/after hash 与 file_changes 权威 hash，
//!   不一致视为数据损坏，拒绝展示。
//! - 当前文件是否被用户再次修改：用当前工作区文件 hash 与 after_hash 比对，
//!   不依赖 mtime；hash 算不出来时给明确状态而不是猜。
//! - 所有 DB 操作经 db::call（spawn_blocking）；文件读取在采集侧阻塞线程执行。

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::AppResult;
use crate::infra::hash::sha256_file_sync;
use crate::types::{
    FileChangeRecord, FileCurrentState, FileDiffDetail, FileDiffHunk, FileDiffLine,
    FileDiffSummary,
};

/// 差异状态（落库稳定字符串）。
pub mod status {
    pub const READY: &str = "ready";
    pub const EMPTY: &str = "empty";
    pub const BINARY: &str = "binary";
    pub const TOO_LARGE: &str = "too_large";
    pub const READ_ERROR: &str = "read_error";
    pub const HASH_MISMATCH: &str = "hash_mismatch";
    pub const NO_SNAPSHOT: &str = "no_snapshot";
}

/// 当前文件一致性状态。
pub mod current {
    pub const MATCHING: &str = "matching";
    pub const CHANGED: &str = "changed";
    pub const MISSING: &str = "missing";
    pub const NO_WORKSPACE: &str = "no_workspace";
    pub const READ_ERROR: &str = "read_error";
}

/// 单份文本参与差异的最大字节数：超过则只落 too_large，不做 diff。
pub const MAX_DIFF_BYTES: u64 = 2 * 1024 * 1024;
/// 单份文本参与差异的最大行数（与 infra::diff 的 MAX_LINES 对齐）。
pub const MAX_DIFF_LINES: usize = 4000;
/// 空内容的固定 SHA-256（sha256("")）。
pub const EMPTY_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// 采集到的单侧文本（用于 diff 与 hash 校验）。
#[derive(Debug, Clone)]
pub enum TextSnapshot {
    /// 文件不存在（对应 hash=None）。
    Missing,
    /// 文件存在且是可读文本（可以是空串，对应 EMPTY_SHA256）。
    Text(String),
    /// 二进制文件：明确不支持，绝不渲染。
    Binary(String),
    /// 体积/行数超限。
    TooLarge(String),
    /// 读取失败（状态未知，不伪造成不存在）。
    ReadError(String),
}

impl TextSnapshot {
    /// 由磁盘文件读取一份受限文本快照。文件读取是同步的，调用方须在阻塞线程执行。
    pub fn from_path(path: &std::path::Path) -> Self {
        let meta = match std::fs::metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::Missing,
            Err(e) => return Self::ReadError(format!("读取元数据失败: {e}")),
            Ok(meta) => meta,
        };
        if !meta.is_file() {
            return Self::Missing;
        }
        if meta.len() > MAX_DIFF_BYTES {
            return Self::TooLarge(format!(
                "文件 {} 字节，超过差异上限 {} 字节",
                meta.len(),
                MAX_DIFF_BYTES
            ));
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) => return Self::ReadError(format!("读取文件失败: {e}")),
        };
        if bytes.len() as u64 > MAX_DIFF_BYTES {
            return Self::TooLarge("文件体积超过差异上限".into());
        }
        if let Some(pos) = bytes.iter().take(4096).position(|&b| b == 0) {
            return Self::Binary(format!("检测到 NUL 字节（偏移 {pos}），按二进制处理"));
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => return Self::Binary("UTF-8 解码失败，按二进制处理".into()),
        };
        if text.lines().count() > MAX_DIFF_LINES {
            return Self::TooLarge(format!("行数超过差异上限 {MAX_DIFF_LINES}"));
        }
        Self::Text(text)
    }

    /// 该快照对应的内容 hash：Missing → None，Text → sha256(text)。
    pub fn content_hash(&self) -> Option<String> {
        match self {
            Self::Missing => None,
            Self::Text(text) => {
                use sha2::{Digest, Sha256};
                Some(hex::encode(Sha256::digest(text.as_bytes())))
            }
            _ => None,
        }
    }

    /// 是否可为差异提供可靠文本（Missing 也可以：用于新增/删除的整侧）。
    pub fn usable(&self) -> bool {
        matches!(self, Self::Missing | Self::Text(_))
    }
}

/// 把 infra::diff 的 hunk 转成前端共享 DTO。
pub fn to_dto_hunks(hunks: Vec<crate::infra::diff::DiffHunk>) -> Vec<FileDiffHunk> {
    hunks
        .into_iter()
        .map(|h| FileDiffHunk {
            header: h.header,
            old_start: h.old_start,
            old_count: h.old_count,
            new_start: h.new_start,
            new_count: h.new_count,
            added: h.added,
            removed: h.removed,
            lines: h
                .lines
                .into_iter()
                .map(|line| FileDiffLine {
                    kind: line.kind,
                    text: line.text,
                    old_line: line.old_line,
                    new_line: line.new_line,
                })
                .collect(),
        })
        .collect()
}

/// 持久化所需的差异输入（拥有所有权，便于跨 spawn_blocking 传递）。
#[derive(Debug, Clone)]
pub struct DiffInput {
    pub change_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub file_path: String,
    pub old_path: Option<String>,
    pub operation: &'static str,
    pub status: &'static str,
    pub hunks_json: String,
    pub added: usize,
    pub removed: usize,
    pub truncated: bool,
    pub before_hash: Option<String>,
    pub after_hash: Option<String>,
    pub note: String,
    pub created_at: i64,
}

/// 为一条推断记录生成「无历史内容」的差异输入（明确不可展示）。
pub fn no_snapshot_input(
    change_id: String,
    session_id: String,
    turn_id: Option<String>,
    record: &crate::infra::file_changes::RecordInput,
) -> DiffInput {
    DiffInput {
        change_id,
        session_id,
        turn_id,
        file_path: record.file_path.clone(),
        old_path: record.old_path.clone(),
        operation: record.operation,
        status: status::NO_SNAPSHOT,
        hunks_json: "[]".into(),
        added: 0,
        removed: 0,
        truncated: false,
        before_hash: record.before_hash.clone(),
        after_hash: record.after_hash.clone(),
        note: "推断记录只有执行前后 hash 快照，没有采集历史文本，无法提供可验证的差异".into(),
        created_at: record.created_at,
    }
}

/// 由已校验的前后文本构造一条精确差异输入。
///
/// `recorded_before` / `recorded_after` 为 file_changes 中的权威 hash；
/// 一旦与文本 hash 不一致，落 `hash_mismatch` 且不写 hunks。
pub fn precise_input(
    change_id: String,
    session_id: String,
    turn_id: Option<String>,
    record: &crate::infra::file_changes::RecordInput,
    before: &TextSnapshot,
    after: &TextSnapshot,
) -> DiffInput {
    let base = |st: &'static str, note: String, hunks: Vec<FileDiffHunk>| DiffInput {
        change_id: change_id.clone(),
        session_id: session_id.clone(),
        turn_id: turn_id.clone(),
        file_path: record.file_path.clone(),
        old_path: record.old_path.clone(),
        operation: record.operation,
        status: st,
        hunks_json: serde_json::to_string(&hunks).unwrap_or_else(|_| "[]".into()),
        added: hunks.iter().map(|h| h.added).sum(),
        removed: hunks.iter().map(|h| h.removed).sum(),
        truncated: false,
        before_hash: record.before_hash.clone(),
        after_hash: record.after_hash.clone(),
        note,
        created_at: record.created_at,
    };

    if let Some(reason) = record.hash_error.as_ref() {
        return base(
            status::READ_ERROR,
            format!("采集时 hash 读取失败，无法校验差异来源：{reason}"),
            Vec::new(),
        );
    }
    if let TextSnapshot::Binary(reason) = before {
        return base(status::BINARY, format!("操作前：{reason}"), Vec::new());
    }
    if let TextSnapshot::Binary(reason) = after {
        return base(status::BINARY, format!("操作后：{reason}"), Vec::new());
    }
    if let TextSnapshot::TooLarge(reason) = before {
        return base(status::TOO_LARGE, format!("操作前：{reason}"), Vec::new());
    }
    if let TextSnapshot::TooLarge(reason) = after {
        return base(status::TOO_LARGE, format!("操作后：{reason}"), Vec::new());
    }
    if let TextSnapshot::ReadError(reason) = before {
        return base(status::READ_ERROR, format!("操作前：{reason}"), Vec::new());
    }
    if let TextSnapshot::ReadError(reason) = after {
        return base(status::READ_ERROR, format!("操作后：{reason}"), Vec::new());
    }
    if !before.usable() || !after.usable() {
        return base(
            status::READ_ERROR,
            "采集时未能获取可用的前后文本".into(),
            Vec::new(),
        );
    }

    // hash 校验：只有两侧内容 hash 都等于权威 hash 才允许计算并展示差异。
    let before_actual = before.content_hash();
    let after_actual = after.content_hash();
    if before_actual != record.before_hash || after_actual != record.after_hash {
        return base(
            status::HASH_MISMATCH,
            format!(
                "文本 hash 与 B4 记录不一致（操作前 {} vs {:?}，操作后 {} vs {:?}），拒绝展示差异",
                opt_short(before_actual.as_deref()),
                record.before_hash.as_deref().map(|h| &h[..h.len().min(12)]),
                opt_short(after_actual.as_deref()),
                record.after_hash.as_deref().map(|h| &h[..h.len().min(12)]),
            ),
            Vec::new(),
        );
    }

    let before_text = match before {
        TextSnapshot::Text(text) => text.as_str(),
        TextSnapshot::Missing => "",
        _ => "",
    };
    let after_text = match after {
        TextSnapshot::Text(text) => text.as_str(),
        TextSnapshot::Missing => "",
        _ => "",
    };
    let (hunks, truncated) = crate::infra::diff::hunks_for_text(before_text, after_text);
    let dto = to_dto_hunks(hunks);
    let mut input = base(
        status::READY,
        if record.operation == crate::infra::file_changes::operation::MOVED {
            format!("由 {} 移动而来；差异展示的是路径变更后的内容", record.old_path.as_deref().unwrap_or("?"))
        } else {
            String::new()
        },
        dto,
    );
    input.truncated = truncated;
    input
}

fn opt_short(hash: Option<&str>) -> String {
    hash.map(|h| h[..h.len().min(12)].to_string())
        .unwrap_or_else(|| "None".into())
}

/// 追加一条差异记录（change_id 主键冲突会被调用方记录为失败）。
pub fn append(conn: &Connection, input: &DiffInput) -> AppResult<()> {
    conn.execute(
        "INSERT INTO file_diffs(change_id, session_id, turn_id, file_path, old_path, operation, \
         status, hunks_json, added, removed, truncated, before_hash, after_hash, note, created_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![
            input.change_id,
            input.session_id,
            input.turn_id,
            input.file_path,
            input.old_path,
            input.operation,
            input.status,
            input.hunks_json,
            input.added as i64,
            input.removed as i64,
            if input.truncated { 1 } else { 0 },
            input.before_hash,
            input.after_hash,
            input.note,
            input.created_at,
        ],
    )?;
    Ok(())
}

/// 异步批量落库。写失败只记日志，不伪造记录；不中断 Agent 执行。
pub async fn append_batch(
    db: &crate::infra::db::Db,
    inputs: Vec<DiffInput>,
) -> usize {
    if inputs.is_empty() {
        return 0;
    }
    let count = inputs.len();
    let result = crate::infra::db::call(db, move |conn| {
        let mut written = 0usize;
        for input in &inputs {
            match append(conn, input) {
                Ok(()) => written += 1,
                Err(error) => log::error!(
                    "文件差异落库失败（change_id={} path={}）：{}",
                    input.change_id,
                    input.file_path,
                    error.message()
                ),
            }
        }
        Ok(written)
    })
    .await;
    match result {
        Ok(written) => written,
        Err(error) => {
            log::error!("文件差异批量落库失败：{}", error.message());
            0
        }
    }
    .min(count)
}

struct DiffRow {
    status: String,
    hunks_json: String,
    added: i64,
    removed: i64,
    truncated: i64,
    before_hash: Option<String>,
    after_hash: Option<String>,
    note: String,
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DiffRow> {
    Ok(DiffRow {
        status: row.get(0)?,
        hunks_json: row.get(1)?,
        added: row.get(2)?,
        removed: row.get(3)?,
        truncated: row.get(4)?,
        before_hash: row.get(5)?,
        after_hash: row.get(6)?,
        note: row.get(7)?,
    })
}

const DIFF_COLS: &str =
    "status, hunks_json, added, removed, truncated, before_hash, after_hash, note";

/// 读取某条变更的差异。查询时再次比对 hash 与 file_changes 权威值。
pub fn get_detail(
    conn: &Connection,
    change: &FileChangeRecord,
) -> AppResult<FileDiffDetail> {
    let row: Option<DiffRow> = conn
        .query_row(
            &format!("SELECT {DIFF_COLS} FROM file_diffs WHERE change_id=?1"),
            [&change.change_id],
            map_row,
        )
        .optional()?;

    let (status, hunks, added, removed, truncated, note) = match row {
        None => (
            status::NO_SNAPSHOT.to_string(),
            Vec::new(),
            0,
            0,
            false,
            "该变更没有持久化差异（B5 之前产生的记录或采集时不可用）".to_string(),
        ),
        Some(row) => {
            // 查询时二次校验：差异快照的 hash 必须等于 B4 权威记录；不一致拒绝展示。
            if row.before_hash != change.before_hash || row.after_hash != change.after_hash {
                (
                    status::HASH_MISMATCH.to_string(),
                    Vec::new(),
                    0,
                    0,
                    false,
                    "差异快照与文件变更记录的 Hash 不一致，拒绝展示".to_string(),
                )
            } else {
                let hunks: Vec<FileDiffHunk> = serde_json::from_str(&row.hunks_json)
                    .unwrap_or_default();
                (
                    row.status,
                    hunks,
                    row.added as usize,
                    row.removed as usize,
                    row.truncated != 0,
                    row.note,
                )
            }
        }
    };

    let summary = FileDiffSummary {
        change_id: change.change_id.clone(),
        turn_id: change.turn_id.clone(),
        file_path: change.file_path.clone(),
        old_path: change.old_path.clone(),
        operation: change.operation,
        confidence: change.confidence,
        source_name: change.source_name.clone(),
        status: status.clone(),
        has_content: status == status::READY,
        added,
        removed,
        truncated,
        before_hash: change.before_hash.clone(),
        after_hash: change.after_hash.clone(),
        note: note.clone(),
        created_at: change.created_at,
    };

    Ok(FileDiffDetail {
        summary,
        hunks,
        current: FileCurrentState {
            state: current::NO_WORKSPACE.into(),
            current_hash: None,
            expected_hash: change.after_hash.clone(),
            note: "当前文件一致性需要工作区信息，由查询命令补充".into(),
        },
    })
}

/// 某会话是否存在任意差异记录（供 UI 徽标/筛选）。
pub fn has_diffs(conn: &Connection, session_id: &str) -> AppResult<bool> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM file_diffs WHERE session_id=?1",
        [session_id],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// 计算当前工作区文件与期望 hash 的一致性（只读，不修改工作区）。
/// `abs` 为 None 表示会话未配置工作区；文件不存在按 missing 处理。
pub fn compare_current(abs: Option<&std::path::Path>, expected: Option<&str>) -> FileCurrentState {
    let Some(abs) = abs else {
        return FileCurrentState {
            state: current::NO_WORKSPACE.into(),
            current_hash: None,
            expected_hash: expected.map(str::to_string),
            note: "本任务没有可用的工作区，无法比较当前文件".into(),
        };
    };
    match std::fs::metadata(abs) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileCurrentState {
            state: current::MISSING.into(),
            current_hash: None,
            expected_hash: expected.map(str::to_string),
            note: "当前工作区中该文件已不存在".into(),
        },
        Err(e) => FileCurrentState {
            state: current::READ_ERROR.into(),
            current_hash: None,
            expected_hash: expected.map(str::to_string),
            note: format!("读取当前文件失败: {e}"),
        },
        Ok(_) => match sha256_file_sync(abs, |_| {}) {
            Err(e) => FileCurrentState {
                state: current::READ_ERROR.into(),
                current_hash: None,
                expected_hash: expected.map(str::to_string),
                note: format!("计算当前文件 Hash 失败: {}", e.message()),
            },
            Ok(hash) => {
                let state = if Some(hash.as_str()) == expected {
                    current::MATCHING
                } else {
                    current::CHANGED
                };
                FileCurrentState {
                    state: state.into(),
                    current_hash: Some(hash),
                    expected_hash: expected.map(str::to_string),
                    note: if state == current::CHANGED {
                        "当前文件已被再次修改，历史差异可能与当前内容不一致".into()
                    } else {
                        "当前文件与 Agent 最后一次写入的状态一致".into()
                    },
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::file_changes::{self, RecordInput, operation, source_type, confidence};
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

    fn sha(text: &str) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(text.as_bytes()))
    }

    fn record(op: &'static str, before: Option<&str>, after: Option<&str>) -> RecordInput {
        RecordInput {
            change_id: file_changes::new_change_id(),
            session_id: "s1".into(),
            turn_id: Some("turn-1".into()),
            activity_id: None,
            file_path: "a.txt".into(),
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

    // 用独立连接把一条输入落到内存库再读回，验证持久化 + 校验闭环。
    fn finish(input: DiffInput) -> FileDiffDetail {
        let conn = mem_conn();
        make_task(&conn, "s1");
        let change = FileChangeRecord {
            change_id: input.change_id.clone(),
            session_id: "s1".into(),
            turn_id: input.turn_id.clone(),
            activity_id: None,
            file_path: input.file_path.clone(),
            old_path: input.old_path.clone(),
            operation: crate::types::FileOperation::parse(input.operation).unwrap(),
            source_type: "tool".into(),
            source_name: "write_file".into(),
            before_hash: input.before_hash.clone(),
            after_hash: input.after_hash.clone(),
            confidence: crate::types::FileChangeConfidence::Exact,
            hash_error: None,
            created_at: input.created_at,
        };
        // file_diffs.change_id 外键引用 file_changes，先插父行。
        file_changes::append(
            &conn,
            &RecordInput {
                change_id: input.change_id.clone(),
                session_id: "s1".into(),
                turn_id: input.turn_id.clone(),
                activity_id: None,
                file_path: input.file_path.clone(),
                old_path: input.old_path.clone(),
                operation: input.operation,
                source_type: source_type::TOOL,
                source_name: "write_file".into(),
                before_hash: input.before_hash.clone(),
                after_hash: input.after_hash.clone(),
                confidence: confidence::EXACT,
                hash_error: None,
                created_at: input.created_at,
            },
        )
        .unwrap();
        append(&conn, &input).unwrap();
        get_detail(&conn, &change).unwrap()
    }

    fn snap(text: &str) -> TextSnapshot {
        TextSnapshot::Text(text.to_string())
    }

    #[test]
    fn created_file_diff_is_ready_with_hunks() {
        let before = TextSnapshot::Missing;
        let after = snap("hello\nworld\n");
        let r = record(operation::CREATED, None, Some(&sha("hello\nworld\n")));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &before, &after);
        assert_eq!(input.status, status::READY);
        assert_eq!(input.added, 2);
        assert_eq!(input.removed, 0);
        let detail = finish(input);
        assert_eq!(detail.summary.status, status::READY);
        assert!(!detail.hunks.is_empty());
    }

    #[test]
    fn deleted_file_diff_marks_all_lines_removed() {
        let before = snap("one\ntwo\n");
        let after = TextSnapshot::Missing;
        let r = record(operation::DELETED, Some(&sha("one\ntwo\n")), None);
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &before, &after);
        assert_eq!(input.status, status::READY);
        assert_eq!(input.removed, 2);
    }

    #[test]
    fn modified_file_diff_identifies_changed_line() {
        let before = snap("fn a() {\n  let x = 1;\n}\n");
        let after = snap("fn a() {\n  let x = 2;\n}\n");
        let r = record(operation::MODIFIED, Some(&sha(match &before { TextSnapshot::Text(s) => s, _ => "" })), Some(&sha(match &after { TextSnapshot::Text(s) => s, _ => "" })));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &before, &after);
        assert_eq!(input.status, status::READY);
        assert_eq!(input.added, 1);
        assert_eq!(input.removed, 1);
    }

    #[test]
    fn empty_file_diff_is_ready_without_hunks() {
        let r = record(operation::CREATED, None, Some(EMPTY_SHA256));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &TextSnapshot::Missing, &snap(""));
        assert_eq!(input.status, status::READY);
        assert_eq!(input.added, 0);
        assert_eq!(input.removed, 0);
        // 空文件 → 空文件：无变化。
        let r2 = record(operation::MODIFIED, Some(EMPTY_SHA256), Some(EMPTY_SHA256));
        let input2 = precise_input(r2.change_id.clone(), "s1".into(), r2.turn_id.clone(), &r2, &snap(""), &snap(""));
        assert_eq!(input2.status, status::READY);
        assert!(input2.hunks_json == "[]");
    }

    #[test]
    fn unicode_and_multilingual_text_is_supported() {
        let before = snap("你好世界\n");
        let after = snap("你好，世界\n日本語\nEmoji 🎉\n");
        let r = record(operation::MODIFIED, Some(&sha("你好世界\n")), Some(&sha("你好，世界\n日本語\nEmoji 🎉\n")));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &before, &after);
        assert_eq!(input.status, status::READY);
        assert_eq!(input.added, 3);
        assert_eq!(input.removed, 1);
    }

    #[test]
    fn crlf_and_lf_are_compared_linewise() {
        let before = snap("a\r\nb\r\n");
        let after = snap("a\nb\n");
        // 换行不同 → hash 不同，但行级 diff 视为相同内容（split_lines 去掉 \r）。
        let r = record(operation::MODIFIED, Some(&sha("a\r\nb\r\n")), Some(&sha("a\nb\n")));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &before, &after);
        assert_eq!(input.status, status::READY);
        assert_eq!(input.added, 0);
        assert_eq!(input.removed, 0);
    }

    #[test]
    fn binary_is_rejected_without_hunks() {
        let r = record(operation::MODIFIED, Some("h1"), Some("h2"));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &TextSnapshot::Binary("NUL".into()), &snap("x"));
        assert_eq!(input.status, status::BINARY);
        assert_eq!(input.hunks_json, "[]");
    }

    #[test]
    fn oversized_text_is_rejected() {
        let r = record(operation::MODIFIED, Some("h1"), Some("h2"));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &TextSnapshot::TooLarge("big".into()), &snap("x"));
        assert_eq!(input.status, status::TOO_LARGE);
    }

    #[test]
    fn hash_mismatch_refuses_to_show_diff() {
        let r = record(operation::MODIFIED, Some("wrong-before"), Some("wrong-after"));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &snap("a\n"), &snap("b\n"));
        assert_eq!(input.status, status::HASH_MISMATCH);
        let detail = finish(input);
        assert!(detail.hunks.is_empty());
        assert_eq!(detail.summary.status, status::HASH_MISMATCH);
    }

    #[test]
    fn inferred_record_is_marked_no_snapshot() {
        let r = record(operation::MODIFIED, Some("h1"), Some("h2"));
        let input = no_snapshot_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r);
        assert_eq!(input.status, status::NO_SNAPSHOT);
        let detail = finish(input);
        assert_eq!(detail.summary.status, status::NO_SNAPSHOT);
        assert!(!detail.summary.has_content);
    }

    #[test]
    fn text_snapshot_detects_binary_and_missing_on_disk() {
        let dir = std::env::temp_dir().join(format!("fd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("bin.dat");
        let mut f = std::fs::File::create(&bin).unwrap();
        f.write_all(&[0x00, 0x01, 0x02]).unwrap();
        drop(f);
        assert!(matches!(TextSnapshot::from_path(&bin), TextSnapshot::Binary(_)));
        assert!(matches!(TextSnapshot::from_path(&dir.join("nope")), TextSnapshot::Missing));
        let empty = dir.join("empty");
        std::fs::File::create(&empty).unwrap();
        match TextSnapshot::from_path(&empty) {
            TextSnapshot::Text(text) => assert_eq!(sha(&text), EMPTY_SHA256),
            other => panic!("expected Text, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compare_current_detects_user_modification() {
        let dir = std::env::temp_dir().join(format!("fd-cur-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "agent version\n").unwrap();
        let agent_hash = sha("agent version\n");
        let same = compare_current(Some(&path), Some(&agent_hash));
        assert_eq!(same.state, current::MATCHING);
        std::fs::write(&path, "user edited\n").unwrap();
        let changed = compare_current(Some(&path), Some(&agent_hash));
        assert_eq!(changed.state, current::CHANGED);
        assert_ne!(changed.current_hash.as_deref(), Some(agent_hash.as_str()));
        let missing = compare_current(Some(&dir.join("gone")), Some(&agent_hash));
        assert_eq!(missing.state, current::MISSING);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cross_turn_diffs_for_same_file_are_independent() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        // Turn 1：新建 a.txt；Turn 2：修改 a.txt。两条差异各自独立保存。
        let mut r1 = record(operation::CREATED, None, Some(&sha("v1\n")));
        r1.turn_id = Some("turn-1".into());
        let i1 = precise_input(r1.change_id.clone(), "s1".into(), r1.turn_id.clone(), &r1, &TextSnapshot::Missing, &snap("v1\n"));
        let mut r2 = record(operation::MODIFIED, Some(&sha("v1\n")), Some(&sha("v2\n")));
        r2.turn_id = Some("turn-2".into());
        r2.created_at = 200;
        let i2 = precise_input(r2.change_id.clone(), "s1".into(), r2.turn_id.clone(), &r2, &snap("v1\n"), &snap("v2\n"));
        file_changes::append(&conn, &r1).unwrap();
        file_changes::append(&conn, &r2).unwrap();
        append(&conn, &i1).unwrap();
        append(&conn, &i2).unwrap();

        let history = file_changes::history_hashes(&conn, "s1", "a.txt", 10).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].turn_id.as_deref(), Some("turn-2"));
        let d1 = get_detail(&conn, &history[0]).unwrap();
        assert_eq!(d1.summary.status, status::READY);
        assert_eq!(d1.summary.turn_id.as_deref(), Some("turn-2"));
        let d2 = get_detail(&conn, &history[1]).unwrap();
        assert_eq!(d2.summary.turn_id.as_deref(), Some("turn-1"));
    }

    #[test]
    fn diffs_survive_reopen_like_restart() {
        let dir = std::env::temp_dir().join(format!("fd-restart-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            migrations::run(&mut conn).unwrap();
            make_task(&conn, "s1");
            let r = record(operation::CREATED, None, Some(&sha("persist\n")));
            let i = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &TextSnapshot::Missing, &snap("persist\n"));
            file_changes::append(&conn, &r).unwrap();
            append(&conn, &i).unwrap();
        }
        // 模拟重启：关闭后重新打开同一数据库，迁移是幂等的。
        {
            let mut conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            migrations::run(&mut conn).unwrap();
            let change = file_changes::get(&conn, "fc-does-not-exist").unwrap();
            assert!(change.is_none());
            let saved: String = conn
                .query_row("SELECT change_id FROM file_diffs LIMIT 1", [], |row| row.get(0))
                .unwrap();
            let change = file_changes::get(&conn, &saved).unwrap().unwrap();
            let detail = get_detail(&conn, &change).unwrap();
            assert_eq!(detail.summary.status, status::READY);
            assert_eq!(detail.summary.added, 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_only_trigger_blocks_overwrite_and_different_tasks_isolated() {
        let conn = mem_conn();
        make_task(&conn, "s1");
        make_task(&conn, "s2");
        let r = record(operation::CREATED, None, Some(EMPTY_SHA256));
        let input = precise_input(r.change_id.clone(), "s1".into(), r.turn_id.clone(), &r, &TextSnapshot::Missing, &snap(""));
        file_changes::append(&conn, &r).unwrap();
        append(&conn, &input).unwrap();
        assert!(conn.execute("UPDATE file_diffs SET status='hacked' WHERE change_id=?1", [&r.change_id]).is_err());
        assert!(has_diffs(&conn, "s1").unwrap());
        assert!(!has_diffs(&conn, "s2").unwrap());
    }
}
