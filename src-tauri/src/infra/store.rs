//! 会话 / 消息 / 模型 / 附件的 SQLite 仓储（业务逻辑不放在 commands）。

use std::path::Path;

use crate::infra::fast_hash::{fast_map_with_capacity, FastMap};
use crate::infra::scanner::{has_mmproj_for_file, hf_repo_from_cache_dir, is_mmproj_name};

use rusqlite::{params, Connection, OptionalExtension};

use crate::constants::{MAX_TITLE_CHARS, RAG_TOP_K};
use crate::error::AppResult;
use crate::infra::fsutil::{now_ms, truncate_chars};
use crate::types::{
    AttachmentRecord, ChatSummaryRecord, LibraryItem, MessageRecord, ModelRecord, SessionConfig,
    SessionDetail, SessionRecord, SessionSummary,
};

pub fn create_session(conn: &Connection, title: &str, model_id: Option<&str>) -> AppResult<SessionRecord> {
    let id = uuid::Uuid::new_v4().to_string();
    let ts = now_ms();
    let title = if title.trim().is_empty() {
        "新对话".to_string()
    } else {
        truncate_chars(title.trim(), MAX_TITLE_CHARS)
    };
    conn.execute(
        "INSERT INTO sessions(id, title, created_at, updated_at, model_id, meta_json) VALUES(?1,?2,?3,?4,?5,'{}')",
        params![id, title, ts, ts, model_id],
    )?;
    Ok(SessionRecord {
        id,
        title,
        created_at: ts,
        updated_at: ts,
        model_id: model_id.map(|s| s.to_string()),
    })
}

pub fn get_session(conn: &Connection, id: &str) -> AppResult<Option<SessionRecord>> {
    let record = conn
        .query_row(
            "SELECT id, title, created_at, updated_at, model_id FROM sessions WHERE id = ?1",
            [id],
            |row| {
                Ok(SessionRecord {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    created_at: row.get(2)?,
                    updated_at: row.get(3)?,
                    model_id: row.get(4)?,
                })
            },
        )
        .optional()?;
    Ok(record)
}

pub fn list_sessions(conn: &Connection, query: Option<&str>) -> AppResult<Vec<SessionSummary>> {
    let query = query.map(str::trim).filter(|q| !q.is_empty());
    let like = query.map(|q| format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    let fts = query
        .filter(|q| q.chars().count() >= 3)
        .map(|q| format!("\"{}\"", q.replace('"', "\"\"")));
    let message_filter = if query.is_none() {
        "?2 IS NULL"
    } else if fts.is_some() {
        "EXISTS(SELECT 1 FROM messages_fts JOIN messages m ON m.rowid = messages_fts.rowid
                WHERE m.session_id = s.id AND messages_fts MATCH ?2)"
    } else {
        "EXISTS(SELECT 1 FROM messages m WHERE m.session_id = s.id
                AND m.content LIKE ?1 ESCAPE '\\' AND ?2 IS NULL)"
    };
    let sql = format!(
        r#"
        SELECT s.id, s.title, s.created_at, s.updated_at, s.model_id,
          (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id),
          COALESCE(
            (SELECT content FROM messages m WHERE m.session_id = s.id AND m.role = 'user' ORDER BY created_at DESC LIMIT 1),
            (SELECT content FROM messages m WHERE m.session_id = s.id ORDER BY created_at DESC LIMIT 1)
          )
        FROM sessions s
        WHERE (?1 IS NULL OR s.title LIKE ?1 ESCAPE '\' OR {message_filter})
        ORDER BY s.updated_at DESC
        LIMIT 300
        "#
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![like, fts], |row| {
        Ok(SessionSummary {
            session: SessionRecord {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at: row.get(2)?,
                updated_at: row.get(3)?,
                model_id: row.get(4)?,
            },
            message_count: row.get(5)?,
            last_message: row.get(6)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn session_detail(conn: &Connection, id: &str) -> AppResult<Option<SessionDetail>> {
    let Some(session) = get_session(conn, id)? else {
        return Ok(None);
    };
    let messages = list_messages(conn, id)?;
    Ok(Some(SessionDetail { session, messages }))
}

pub fn rename_session(conn: &Connection, id: &str, title: &str) -> AppResult<()> {
    let title = truncate_chars(title.trim(), MAX_TITLE_CHARS);
    conn.execute(
        "UPDATE sessions SET title = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, title, now_ms()],
    )?;
    Ok(())
}

pub fn delete_session(conn: &Connection, id: &str) -> AppResult<()> {
    conn.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
    Ok(())
}

pub fn set_session_model(conn: &Connection, id: &str, model_id: Option<&str>) -> AppResult<()> {
    conn.execute(
        "UPDATE sessions SET model_id = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, model_id, now_ms()],
    )?;
    Ok(())
}

/// 读取会话级配置（存于 sessions.meta_json）。缺失字段用默认值兼容旧数据。
pub fn get_session_config(conn: &Connection, id: &str) -> AppResult<SessionConfig> {
    let raw: Option<String> = conn
        .query_row("SELECT meta_json FROM sessions WHERE id = ?1", [id], |r| r.get(0))
        .optional()?
        .flatten();
    let Some(raw) = raw else {
        return Ok(SessionConfig::default());
    };
    // 兼容早期写入的空串 / '{}'。
    if raw.trim().is_empty() || raw.trim() == "{}" {
        return Ok(SessionConfig::default());
    }
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

/// 写入会话级配置到 sessions.meta_json。
pub fn set_session_config(conn: &Connection, id: &str, config: &SessionConfig) -> AppResult<()> {
    let json = serde_json::to_string(config)?;
    conn.execute(
        "UPDATE sessions SET meta_json = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, json, now_ms()],
    )?;
    Ok(())
}

pub fn touch_session(conn: &Connection, id: &str) -> AppResult<()> {
    conn.execute(
        "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
        params![id, now_ms()],
    )?;
    Ok(())
}

/// 上下文压缩的原料：消息总数、分界时间与待摘要的旧消息。
///
/// 只读取摘要需要的字段（不带 images_json / attachment_ids_json），
/// 避免长会话里把几十张 base64 图片全部读进内存。
pub struct CompressionInput {
    pub total: i64,
    /// 分界消息（最后一条被压缩的消息）的时间；None 表示消息不足。
    pub split_at: Option<i64>,
    /// 待摘要的旧消息（按时间升序，最多 limit 条）。
    pub older: Vec<MessageRecord>,
}

/// 读取会话压缩所需的材料，不加载整段会话。
pub fn load_compression_input(
    conn: &Connection,
    session_id: &str,
    keep_recent: usize,
    after_ms: i64,
    limit: usize,
) -> AppResult<CompressionInput> {
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
        [session_id],
        |row| row.get(0),
    )?;
    // 分界点 = 倒数第 keep_recent 条消息（再看一条即为最后一条旧消息）。
    let split_at: Option<i64> = conn
        .query_row(
            "SELECT created_at FROM messages WHERE session_id = ?1
             ORDER BY created_at DESC, rowid DESC LIMIT 1 OFFSET ?2",
            params![session_id, keep_recent as i64],
            |row| row.get(0),
        )
        .optional()?;
    let Some(split_at) = split_at else {
        return Ok(CompressionInput { total, split_at: None, older: Vec::new() });
    };
    let mut stmt = conn.prepare(
        "SELECT id, session_id, role, content, token_count, created_at, tool_calls_json, thinking, NULL, NULL, model
         FROM (
           SELECT id, session_id, role, content, token_count, created_at, tool_calls_json, thinking, model, rowid AS _rid
           FROM messages
           WHERE session_id = ?1 AND created_at <= ?2 AND created_at > ?3
             AND role IN ('user', 'assistant')
           ORDER BY created_at DESC, _rid DESC
           LIMIT ?4
         )
         ORDER BY created_at ASC, _rid ASC",
    )?;
    let rows = stmt.query_map(
        params![session_id, split_at, after_ms, limit as i64],
        |row| {
            Ok(MessageRecord {
                id: row.get(0)?,
                session_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                token_count: row.get(4)?,
                created_at: row.get(5)?,
                tool_calls_json: row.get(6)?,
                thinking: row.get(7)?,
                images_json: row.get(8)?,
                attachment_ids_json: row.get(9)?,
                model: row.get(10)?,
            })
        },
    )?;
    let mut older = Vec::new();
    for row in rows {
        older.push(row?);
    }
    Ok(CompressionInput { total, split_at: Some(split_at), older })
}

/// 会话上下文摘要的 kv key。
fn chat_summary_key(session_id: &str) -> String {
    format!("session.summary:{session_id}")
}

/// 读取会话的上下文压缩摘要；不存在或损坏时返回 None（按无摘要继续对话）。
pub fn get_chat_summary(
    conn: &Connection,
    session_id: &str,
) -> AppResult<Option<ChatSummaryRecord>> {
    let raw = crate::infra::db::kv_get(conn, &chat_summary_key(session_id))?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    Ok(serde_json::from_str(&raw).ok().filter(|record: &ChatSummaryRecord| {
        !record.summary.trim().is_empty()
    }))
}

/// 写入会话的上下文压缩摘要。
pub fn set_chat_summary(
    conn: &Connection,
    session_id: &str,
    record: &ChatSummaryRecord,
) -> AppResult<()> {
    let json = serde_json::to_string(record)?;
    crate::infra::db::kv_set(conn, &chat_summary_key(session_id), &json)
}

pub fn list_messages(conn: &Connection, session_id: &str) -> AppResult<Vec<MessageRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, session_id, role, content, token_count, created_at, tool_calls_json, thinking, images_json, attachment_ids_json, model
         FROM messages WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC",
    )?;
    let rows = stmt.query_map([session_id], |row| {
        Ok(MessageRecord {
            id: row.get(0)?,
            session_id: row.get(1)?,
            role: row.get(2)?,
            content: row.get(3)?,
            token_count: row.get(4)?,
            created_at: row.get(5)?,
            tool_calls_json: row.get(6)?,
            thinking: row.get(7)?,
            images_json: row.get(8)?,
            attachment_ids_json: row.get(9)?,
            model: row.get(10)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 读取会话的**最后 N 条**消息（按创建时间升序返回）。
///
/// 与 `list_messages` + 内存裁剪等价，但把裁剪下推到 SQL：
/// 原实现会把整个会话的消息（含 base64 图片）全部读进内存再丢掉前面的，
/// 长会话下这一轮就是纯粹的无谓 IO。
pub fn list_messages_tail(
    conn: &Connection,
    session_id: &str,
    limit: usize,
) -> AppResult<Vec<MessageRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT id, session_id, role, content, token_count, created_at, tool_calls_json, thinking, images_json, attachment_ids_json, model
         FROM (
           SELECT rowid AS _rid, id, session_id, role, content, token_count, created_at,
                  tool_calls_json, thinking, images_json, attachment_ids_json, model
           FROM messages
           WHERE session_id = ?1
           ORDER BY created_at DESC, rowid DESC
           LIMIT ?2
         )
         ORDER BY created_at ASC, _rid ASC",
    )?;
    let rows = stmt.query_map(params![session_id, limit as i64], |row| {
        Ok(MessageRecord {
            id: row.get(0)?,
            session_id: row.get(1)?,
            role: row.get(2)?,
            content: row.get(3)?,
            token_count: row.get(4)?,
            created_at: row.get(5)?,
            tool_calls_json: row.get(6)?,
            thinking: row.get(7)?,
            images_json: row.get(8)?,
            attachment_ids_json: row.get(9)?,
            model: row.get(10)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn insert_message(conn: &Connection, msg: &MessageRecord) -> AppResult<()> {
    conn.execute(
        "INSERT INTO messages(id, session_id, role, content, token_count, created_at, tool_calls_json, thinking, images_json, attachment_ids_json, model)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            msg.id,
            msg.session_id,
            msg.role,
            msg.content,
            msg.token_count,
            msg.created_at,
            msg.tool_calls_json,
            msg.thinking,
            msg.images_json,
            msg.attachment_ids_json,
            msg.model
        ],
    )?;
    touch_session(conn, &msg.session_id)?;
    Ok(())
}

pub fn message_count(conn: &Connection) -> AppResult<i64> {
    let count = conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))?;
    Ok(count)
}

/// 删除指定会话中某条消息（含）之后的所有消息，用于「重新生成」。
/// 以 rowid 为序，保证与 list_messages 的顺序一致。返回删除条数。
pub fn truncate_messages_from(conn: &Connection, message_id: &str) -> AppResult<i64> {
    let rowid: Option<i64> = conn.query_row(
        "SELECT rowid FROM messages WHERE id = ?1",
        params![message_id],
        |row| row.get(0),
    ).optional()?;
    let Some(rowid) = rowid else {
        return Ok(0);
    };
    // 拿到该消息的会话：既用于限定删除范围，也用于删除后更新时间戳。
    let (session_id, created_at): (String, i64) = conn.query_row(
        "SELECT session_id, created_at FROM messages WHERE rowid = ?1",
        params![rowid],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    // 必须限定会话，避免误删其它会话中 rowid 更大的消息。
    let deleted = conn.execute(
        "DELETE FROM messages WHERE rowid >= ?1 AND session_id = ?2",
        params![rowid, session_id],
    )? as i64;
    // 截断点落在已压缩区间内：摘要覆盖的原始消息已不存在，摘要必须失效，
    // 否则后续对话会拿到一段指向已删除内容的「记忆」。
    if let Some(summary) = get_chat_summary(conn, &session_id)? {
        if created_at <= summary.cutoff_at {
            crate::infra::db::kv_delete(conn, &chat_summary_key(&session_id))?;
        }
    }
    touch_session(conn, &session_id)?;
    Ok(deleted)
}

/// 删除单条消息（按 id）。消息不存在时返回 false 而非报错，方便前端幂等处理。
/// 删除后更新所属会话时间戳，保持侧栏排序正确。
pub fn delete_message(conn: &Connection, message_id: &str) -> AppResult<bool> {
    let session_id: Option<String> = conn
        .query_row(
            "SELECT session_id FROM messages WHERE id = ?1",
            params![message_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(session_id) = session_id else {
        return Ok(false);
    };
    let created_at: Option<i64> = conn
        .query_row(
            "SELECT created_at FROM messages WHERE id = ?1",
            params![message_id],
            |row| row.get(0),
        )
        .optional()?;
    conn.execute("DELETE FROM messages WHERE id = ?1", params![message_id])?;
    // 删掉的是摘要覆盖范围内的消息：摘要不再可信，一并失效。
    if let (Some(created_at), Some(summary)) = (created_at, get_chat_summary(conn, &session_id)?) {
        if created_at <= summary.cutoff_at {
            crate::infra::db::kv_delete(conn, &chat_summary_key(&session_id))?;
        }
    }
    touch_session(conn, &session_id)?;
    Ok(true)
}

pub fn session_exists(conn: &Connection, id: &str) -> AppResult<bool> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM sessions WHERE id = ?1", [id], |r| r.get(0))?;
    Ok(count > 0)
}

/// 从已有会话派生一个新会话：复制消息到新会话（生成新 id），原会话保持不变。
///
/// `upto_message_id` 为可选的分叉点（含该条）：只复制该消息及其之前的消息，
/// 传入 None 时复制全部。角色、内容、工具调用、思考、图片、token 统计均原样保留。
/// 全程在一个事务内完成，任一步失败都不会留下半复制的会话。
pub fn fork_session(
    conn: &Connection,
    source_id: &str,
    upto_message_id: Option<&str>,
    title: &str,
) -> AppResult<SessionRecord> {
    let source = get_session(conn, source_id)?
        .ok_or_else(|| crate::error::AppError::Config("源会话不存在".into()))?;

    // 确定分叉点：以 rowid 为序（与 list_messages 一致），找不到分叉点时按全部复制。
    let cutoff_rowid = match upto_message_id {
        Some(id) => conn
            .query_row("SELECT rowid FROM messages WHERE id = ?1 AND session_id = ?2", params![id, source_id], |r| r.get::<_, i64>(0))
            .optional()?,
        None => None,
    };

    // 用 unchecked_transaction 以支持从 &Connection 开启（db::call 只提供不可变引用）。
    let tx = conn.unchecked_transaction()?;
    let new_session = create_session(&tx, title, source.model_id.as_deref())?;

    let copy_rows: Vec<(i64, MessageRecord)> = {
        let mut s = tx.prepare(
            "SELECT rowid, id, session_id, role, content, token_count, created_at, tool_calls_json, thinking, images_json, attachment_ids_json, model
             FROM messages WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC",
        )?;
        let mut out = Vec::new();
        for r in s.query_map([source_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                MessageRecord {
                    id: row.get(1)?,
                    session_id: row.get(2)?,
                    role: row.get(3)?,
                    content: row.get(4)?,
                    token_count: row.get(5)?,
                    created_at: row.get(6)?,
                    tool_calls_json: row.get(7)?,
                    thinking: row.get(8)?,
                    images_json: row.get(9)?,
                    attachment_ids_json: row.get(10)?,
                    model: row.get(11)?,
                },
            ))
        })? {
            out.push(r?);
        }
        out
    };
    for (rowid, msg) in copy_rows {
        if let Some(cutoff) = cutoff_rowid {
            if rowid > cutoff {
                break;
            }
        }
        let copied = MessageRecord {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: new_session.id.clone(),
            role: msg.role,
            content: msg.content,
            token_count: msg.token_count,
            created_at: msg.created_at,
            tool_calls_json: msg.tool_calls_json,
            thinking: msg.thinking,
            images_json: msg.images_json,
            attachment_ids_json: None,
            model: msg.model,
        };
        tx.execute(
            "INSERT INTO messages(id, session_id, role, content, token_count, created_at, tool_calls_json, thinking, images_json, attachment_ids_json, model)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                copied.id, copied.session_id, copied.role, copied.content,
                copied.token_count, copied.created_at, copied.tool_calls_json,
                copied.thinking, copied.images_json, copied.attachment_ids_json, copied.model
            ],
        )?;
    }
    // 派生会话的配置（temperature/systemPrompt 等）也一并继承，体验上等价于"继续这个会话"。
    if let Ok(config) = get_session_config(&tx, source_id) {
        set_session_config(&tx, &new_session.id, &config)?;
    }
    tx.commit()?;
    Ok(new_session)
}

pub fn upsert_model(conn: &Connection, model: &ModelRecord) -> AppResult<()> {
    conn.execute(
        "INSERT INTO models(id, source, path, quant, params_b, format, size_bytes, sha256, added_at, repo, origin_url)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(id) DO UPDATE SET
           source = excluded.source, path = excluded.path, quant = excluded.quant,
           params_b = excluded.params_b, format = excluded.format,
           size_bytes = excluded.size_bytes, sha256 = excluded.sha256,
           repo = COALESCE(excluded.repo, models.repo),
           origin_url = COALESCE(excluded.origin_url, models.origin_url)",
        params![
            model.id,
            model.source,
            model.path,
            model.quant,
            model.params_b,
            model.format,
            model.size_bytes,
            model.sha256,
            model.added_at,
            model.repo,
            model.origin_url
        ],
    )?;
    Ok(())
}

fn model_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModelRecord> {
    let path: Option<String> = row.get(2)?;
    let id: String = row.get(0)?;
    let repo: Option<String> = row.get(9)?;
    let origin_url: Option<String> = row.get(10)?;
    let name = model_display_name(&id, path.as_deref(), repo.as_deref());
    let has_projector = path.as_deref().map(has_mmproj_for_file).unwrap_or(false);
    Ok(ModelRecord {
        id,
        source: row.get(1)?,
        path,
        quant: row.get(3)?,
        params_b: row.get(4)?,
        format: row.get(5)?,
        size_bytes: row.get(6)?,
        sha256: row.get(7)?,
        added_at: row.get(8)?,
        has_projector,
        repo: repo.clone(),
        origin_url,
        name,
    })
}

/// 立即清除历史遗留的投影文件记录（文件本身保留）。
/// 这样重启后不用等用户手动扫描，模型库也不会再出现「投影文件卡片」。
pub fn purge_projector_records(conn: &Connection) -> AppResult<usize> {
    let models = list_models(conn)?;
    let mut removed = 0usize;
    for model in models {
        let basename = model
            .path
            .as_deref()
            .and_then(|path| Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if is_mmproj_name(&basename) {
            delete_model(conn, &model.id)?;
            removed += 1;
        }
    }
    Ok(removed)
}

pub fn list_models(conn: &Connection) -> AppResult<Vec<ModelRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, source, path, quant, params_b, format, size_bytes, sha256, added_at, repo, origin_url
         FROM models ORDER BY added_at DESC",
    )?;
    let rows = stmt.query_map([], model_from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn get_model(conn: &Connection, id: &str) -> AppResult<Option<ModelRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, source, path, quant, params_b, format, size_bytes, sha256, added_at, repo, origin_url
         FROM models WHERE id = ?1",
    )?;
    let mut rows = stmt.query_map([id], model_from_row)?;
    match rows.next() {
        Some(row) => Ok(Some(row?)),
        None => Ok(None),
    }
}

pub fn delete_model(conn: &Connection, id: &str) -> AppResult<()> {
    conn.execute("DELETE FROM models WHERE id = ?1", [id])?;
    Ok(())
}

pub fn model_display_name(id: &str, path: Option<&str>, repo: Option<&str>) -> String {
    // 完整仓库名优先：用户能一眼看出「是谁的模型」，而不是只看到文件名。
    if let Some(repo) = repo.filter(|repo| !repo.trim().is_empty()) {
        return repo.to_string();
    }
    // HF 快照目录的末级是 commit sha（如 f45bda56…），直接展示对用户没有意义。
    // 扫描入库时 id 已带解析好的仓库名（local:hf:<org>/<repo>），这是最可靠的来源。
    if let Some(repo) = id.strip_prefix("local:hf:") {
        if !repo.is_empty() {
            return repo.to_string();
        }
    }
    if let Some(path) = path {
        if !path.is_empty() {
            let p = Path::new(path);
            // 兼容历史记录 / 外部导入：路径中任意层级的 models--<org>--<repo>
            // 都应还原为仓库名，而不是暴露快照 hash。
            for component in p.components() {
                let part = component.as_os_str().to_string_lossy();
                if let Some(repo) = hf_repo_from_cache_dir(&part) {
                    return repo;
                }
            }
            if let Some(name) = p.file_name().and_then(|f| f.to_str()) {
                return name.to_string();
            }
        }
    }
    id.trim_start_matches("local:").to_string()
}

// ---------- 附件与 RAG ----------

// ---------- 资料库 ----------

/// 资料库条目入库。
pub fn insert_library_item(conn: &Connection, item: &LibraryItem) -> AppResult<()> {
    conn.execute(
        "INSERT INTO library_items(id, name, path, mime, size_bytes, source, created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            item.id,
            item.name,
            item.path,
            item.mime,
            item.size_bytes,
            item.source,
            item.created_at
        ],
    )?;
    Ok(())
}

/// 列出资料库条目（按导入时间倒序，最新的在前）。
pub fn list_library_items(conn: &Connection) -> AppResult<Vec<LibraryItem>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, path, mime, size_bytes, source, created_at
         FROM library_items ORDER BY created_at DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(LibraryItem {
            id: row.get(0)?,
            name: row.get(1)?,
            path: row.get(2)?,
            mime: row.get(3)?,
            size_bytes: row.get(4)?,
            source: row.get(5)?,
            created_at: row.get(6)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 取单个资料库条目。
pub fn get_library_item(conn: &Connection, id: &str) -> AppResult<Option<LibraryItem>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, path, mime, size_bytes, source, created_at
         FROM library_items WHERE id = ?1",
    )?;
    let mut rows = stmt.query_map([id], |row| {
        Ok(LibraryItem {
            id: row.get(0)?,
            name: row.get(1)?,
            path: row.get(2)?,
            mime: row.get(3)?,
            size_bytes: row.get(4)?,
            source: row.get(5)?,
            created_at: row.get(6)?,
        })
    })?;
    match rows.next() {
        Some(row) => Ok(Some(row?)),
        None => Ok(None),
    }
}

/// 删除资料库条目（只删记录；文件副本由命令层清理）。
pub fn delete_library_item(conn: &Connection, id: &str) -> AppResult<()> {
    conn.execute("DELETE FROM library_items WHERE id = ?1", [id])?;
    Ok(())
}

pub fn insert_attachment(conn: &Connection, att: &AttachmentRecord) -> AppResult<()> {
    conn.execute(
        "INSERT INTO attachments(id, session_id, name, path, mime, size_bytes, created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            att.id,
            att.session_id,
            att.name,
            att.path,
            att.mime,
            att.size_bytes,
            att.created_at
        ],
    )?;
    Ok(())
}

pub fn list_attachments(conn: &Connection, session_id: &str) -> AppResult<Vec<AttachmentRecord>> {
    let mut stmt = conn.prepare(
        "SELECT a.id, a.session_id, a.name, a.path, a.mime, a.size_bytes, a.created_at,
          (SELECT COUNT(*) FROM chunks c WHERE c.attachment_id = a.id)
         FROM attachments a WHERE a.session_id = ?1 ORDER BY a.created_at ASC",
    )?;
    let rows = stmt.query_map([session_id], |row| {
        Ok(AttachmentRecord {
            id: row.get(0)?,
            session_id: row.get(1)?,
            name: row.get(2)?,
            path: row.get(3)?,
            mime: row.get(4)?,
            size_bytes: row.get(5)?,
            created_at: row.get(6)?,
            chunk_count: row.get(7)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn delete_attachment(conn: &Connection, id: &str) -> AppResult<()> {
    conn.execute("DELETE FROM attachments WHERE id = ?1", [id])?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ChunkRow {
    #[allow(dead_code)]
    pub id: String,
    #[allow(dead_code)]
    pub attachment_id: String,
    pub text: String,
    pub embedding: Option<Vec<f32>>,
}
pub fn insert_chunk(
    conn: &Connection,
    attachment_id: &str,
    session_id: &str,
    ord: i64,
    text: &str,
    embedding: Option<&[f32]>,
) -> AppResult<()> {
    let blob: Option<Vec<u8>> = embedding.map(|v| {
        let mut bytes = Vec::with_capacity(v.len() * 4);
        for f in v {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        bytes
    });
    conn.execute(
        "INSERT INTO chunks(id, attachment_id, session_id, ord, text, embedding, created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            uuid::Uuid::new_v4().to_string(),
            attachment_id,
            session_id,
            ord,
            text,
            blob,
            now_ms()
        ],
    )?;
    Ok(())
}

pub fn list_chunks(conn: &Connection, session_id: &str) -> AppResult<Vec<ChunkRow>> {
    let mut stmt = conn.prepare(
        "SELECT c.id, c.attachment_id, c.text, c.embedding FROM chunks c
         JOIN attachments a ON a.id = c.attachment_id
         WHERE c.session_id = ?1 ORDER BY a.created_at ASC, c.ord ASC",
    )?;
    let rows = stmt.query_map([session_id], |row| {
        let blob: Option<Vec<u8>> = row.get(3)?;
        let embedding = blob.map(|bytes| {
            bytes
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect::<Vec<f32>>()
        });
        Ok(ChunkRow {
            id: row.get(0)?,
            attachment_id: row.get(1)?,
            text: row.get(2)?,
            embedding,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 关键词/向量混合召回，返回 (文本, 分数)。RAG 全部本地完成。
/// 实现要点（性能）：
/// - 查询侧的词袋与哈希向量**只算一次**。旧实现把 `hash_embedding(query)` 写在
///   每条分块的循环里，等于每条分块重算一遍查询向量。
/// - 分块侧词袋复用同一个 `HashMap`，分块级分配降到零。
/// - 单次 SQL 流式扫描，边读边打分，只保留 top-k 的正文，
///   不再把整个会话的全部分块和向量一次性读进内存。
/// - 向量直接从 BLOB 字节算余弦，省掉「每条分块一个 `Vec<f32>`」的中间分配。
pub fn search_chunks(
    conn: &Connection,
    session_id: &str,
    query: &str,
    limit: usize,
) -> AppResult<Vec<(String, f32)>> {
    let top_k = limit.min(RAG_TOP_K);
    if top_k == 0 {
        return Ok(Vec::new());
    }

    // 查询侧预计算：整个召回过程只用一次。
    let query_grams = crate::infra::attachment::trigram_counts(query);
    if query_grams.is_empty() {
        return Ok(Vec::new());
    }
    let query_norm = gram_norm(&query_grams);
    let query_emb = crate::infra::attachment::hash_embedding(query);

    let mut stmt = conn.prepare(
        "SELECT c.text, c.embedding FROM chunks c
         JOIN attachments a ON a.id = c.attachment_id
         WHERE c.session_id = ?1 ORDER BY a.created_at ASC, c.ord ASC",
    )?;
    let mut rows = stmt.query([session_id])?;

    // 分块侧词袋与小写化缓冲区复用，避免每条分块重新分配。
    let mut scratch: FastMap<u64, f32> = fast_map_with_capacity(1024);
    let mut scratch_buf = String::with_capacity(1024);
    // 只保留 top-k 候选：(分数, 原始顺序, 正文)。
    let mut candidates: Vec<(f32, usize, String)> = Vec::with_capacity(top_k);
    let mut order = 0usize;

    while let Some(row) = rows.next()? {
        let text_ref = row.get_ref(0)?;
        let embedding_ref = row.get_ref(1)?;
        let text = match text_ref {
            rusqlite::types::ValueRef::Text(bytes) => {
                std::str::from_utf8(bytes).unwrap_or_default()
            }
            rusqlite::types::ValueRef::Blob(bytes) => {
                std::str::from_utf8(bytes).unwrap_or_default()
            }
            _ => "",
        };

        crate::infra::attachment::count_trigrams_into(text, &mut scratch, &mut scratch_buf);
        let lexical = cosine_grams(&query_grams, query_norm, &scratch);
        let sem = match embedding_ref {
            rusqlite::types::ValueRef::Blob(bytes) => {
                cosine_vec_bytes(&query_emb, bytes).max(0.0)
            }
            _ => 0.0,
        };
        let score = lexical * 0.7 + sem * 0.3;
        let current = order;
        order += 1;
        if score <= 0.01 {
            continue;
        }

        // 与旧实现一致：分数降序；同分时按原始顺序靠前的优先。
        let better = |a: (f32, usize), b: (f32, usize)| -> bool {
            match a.0.partial_cmp(&b.0) {
                Some(std::cmp::Ordering::Greater) => true,
                Some(std::cmp::Ordering::Equal) => a.1 < b.1,
                _ => false,
            }
        };
        if candidates.len() < top_k {
            candidates.push((score, current, text.to_string()));
        } else {
            // 找出当前最差的一条（分数最低；同分时原始顺序靠后的更差）。
            let mut worst = 0usize;
            for i in 1..candidates.len() {
                let a = (candidates[i].0, candidates[i].1);
                let b = (candidates[worst].0, candidates[worst].1);
                let worse = match a.0.partial_cmp(&b.0) {
                    Some(std::cmp::Ordering::Less) => true,
                    Some(std::cmp::Ordering::Equal) => a.1 > b.1,
                    _ => false,
                };
                if worse {
                    worst = i;
                }
            }
            let worst_score = (candidates[worst].0, candidates[worst].1);
            if better((score, current), worst_score) {
                candidates[worst] = (score, current, text.to_string());
            }
        }
    }

    candidates.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.cmp(&b.1))
    });
    Ok(candidates
        .into_iter()
        .map(|(score, _, text)| (text, score))
        .collect())
}

/// 词袋向量的模长（平方和开根）。
fn gram_norm(grams: &FastMap<u64, f32>) -> f32 {
    let mut sum = 0.0f32;
    for v in grams.values() {
        sum += v * v;
    }
    sum.sqrt()
}

/// 关键词余弦：`a` 为查询词袋，`b` 为分块词袋。
///
/// 按**查询侧**迭代：查询词袋通常只有十几个三元组，分块词袋有几百个。
/// 反过来迭代需要对每个分块三元组做一次哈希查找（每条分块上千次），
/// 按查询侧迭代则只有十几次。分块侧的平方和只需累加，不需要哈希。
fn cosine_grams(
    a: &FastMap<u64, f32>,
    a_norm: f32,
    b: &FastMap<u64, f32>,
) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    for (key, av) in a.iter() {
        if let Some(bv) = b.get(key) {
            dot += av * bv;
        }
    }
    let mut nb = 0.0f32;
    for v in b.values() {
        nb += v * v;
    }
    if a_norm == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (a_norm * nb.sqrt())
    }
}

/// 向量余弦：`b` 直接以 little-endian f32 字节给出，省去中间 `Vec<f32>`。
fn cosine_vec_bytes(a: &[f32], b: &[u8]) -> f32 {
    let n = a.len().min(b.len() / 4);
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..n {
        let bv = f32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        dot += a[i] * bv;
        na += a[i] * a[i];
        nb += bv * bv;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::migrations;
    use rusqlite::Connection;

    fn seeded() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut conn).unwrap();
        conn
    }

    fn msg(sid: &str, id: &str, role: &str, content: &str, content_extra: Option<&str>) -> MessageRecord {
        MessageRecord {
            id: id.into(),
            session_id: sid.into(),
            role: role.into(),
            content: content.into(),
            token_count: Some(3),
            created_at: 1000,
            tool_calls_json: None,
            thinking: content_extra.map(|s| s.into()),
            images_json: None,
            attachment_ids_json: None,
            model: None,
        }
    }

    #[test]
    fn compression_input_selects_older_messages_without_pulling_images() {
        let conn = seeded();
        let session = create_session(&conn, "压缩原料", None).unwrap();
        for (index, (role, created)) in [
            ("user", 1_000i64),
            ("assistant", 2_000),
            ("user", 3_000),
            ("assistant", 4_000),
            ("user", 5_000),
        ]
        .iter()
        .enumerate()
        {
            let mut message = msg(&session.id, &format!("m{index}"), role, &format!("内容{index}"), None);
            message.created_at = *created;
            insert_message(&conn, &message).unwrap();
        }

        let input = load_compression_input(&conn, &session.id, 2, 0, 24).unwrap();
        assert_eq!(input.total, 5);
        // 保留最近 2 条（4000/5000），最后一条被压缩的是 3000。
        assert_eq!(input.split_at, Some(3_000));
        assert_eq!(input.older.len(), 3);
        assert_eq!(input.older.last().unwrap().created_at, 3_000);

        // 传入上一次的 cutoff 后只返回更新的旧消息；这里没有 → 空列表。
        let next = load_compression_input(&conn, &session.id, 2, 3_000, 24).unwrap();
        assert!(next.older.is_empty());
    }

    #[test]
    fn chat_summary_roundtrip_and_truncate_invalidates() {
        let conn = seeded();
        let session = create_session(&conn, "摘要", None).unwrap();
        let mut first = msg(&session.id, "m1", "user", "第一问", None);
        first.created_at = 1_000;
        let mut second = msg(&session.id, "m2", "assistant", "第一答", None);
        second.created_at = 2_000;
        let mut third = msg(&session.id, "m3", "user", "第二问", None);
        third.created_at = 3_000;
        insert_message(&conn, &first).unwrap();
        insert_message(&conn, &second).unwrap();
        insert_message(&conn, &third).unwrap();

        let record = ChatSummaryRecord {
            summary: "早期对话摘要".into(),
            cutoff_at: 2_000,
            compressed_count: 2,
            updated_at: 5,
        };
        set_chat_summary(&conn, &session.id, &record).unwrap();
        let loaded = get_chat_summary(&conn, &session.id).unwrap().expect("摘要应可读回");
        assert_eq!(loaded.summary, "早期对话摘要");
        assert_eq!(loaded.cutoff_at, 2_000);
        assert_eq!(loaded.compressed_count, 2);

        // 截断点落在摘要覆盖范围内：原始消息已删除，摘要必须一起失效。
        assert_eq!(truncate_messages_from(&conn, "m2").unwrap(), 2);
        assert!(get_chat_summary(&conn, &session.id).unwrap().is_none());
    }

    #[test]
    fn chat_summary_survives_truncate_after_cutoff() {
        let conn = seeded();
        let session = create_session(&conn, "摘要保留", None).unwrap();
        let mut first = msg(&session.id, "m1", "user", "旧问题", None);
        first.created_at = 1_000;
        let mut second = msg(&session.id, "m2", "assistant", "旧回答", None);
        second.created_at = 2_000;
        let mut third = msg(&session.id, "m3", "user", "新问题", None);
        third.created_at = 3_000;
        insert_message(&conn, &first).unwrap();
        insert_message(&conn, &second).unwrap();
        insert_message(&conn, &third).unwrap();
        set_chat_summary(
            &conn,
            &session.id,
            &ChatSummaryRecord {
                summary: "只覆盖第一条".into(),
                cutoff_at: 1_000,
                compressed_count: 1,
                updated_at: 5,
            },
        )
        .unwrap();

        // 截断只影响摘要之后的消息：摘要仍与现存历史一致，必须保留。
        assert_eq!(truncate_messages_from(&conn, "m3").unwrap(), 1);
        assert!(get_chat_summary(&conn, &session.id).unwrap().is_some());
    }

    #[test]
    fn message_attachment_ids_roundtrip() {
        let conn = seeded();
        let session = create_session(&conn, "附件重发", None).unwrap();
        let mut message = msg(&session.id, "m1", "user", "带附件的问题", None);
        message.attachment_ids_json = Some(r#"["att-a","att-b"]"#.into());

        insert_message(&conn, &message).unwrap();

        let loaded = list_messages(&conn, &session.id).unwrap();
        assert_eq!(loaded[0].attachment_ids_json.as_deref(), Some(r#"["att-a","att-b"]"#));
    }

    #[test]
    fn session_search_handles_chinese_short_queries_and_literal_wildcards() {
        let conn = seeded();
        let chinese = create_session(&conn, "项目 Alpha", None).unwrap();
        let literal = create_session(&conn, "其他", None).unwrap();
        insert_message(&conn, &msg(&chinese.id, "m1", "user", "本地大模型管理", None)).unwrap();
        insert_message(
            &conn,
            &msg(&literal.id, "m2", "user", "literal 100%_rate_ 中文正文", None),
        )
        .unwrap();

        for (query, expected) in [
            ("模型", chinese.id.as_str()),
            ("中文正文", literal.id.as_str()),
            ("alpha", chinese.id.as_str()),
            ("100%", literal.id.as_str()),
            ("%", literal.id.as_str()),
            ("_", literal.id.as_str()),
        ] {
            let hits = list_sessions(&conn, Some(query)).unwrap();
            assert_eq!(hits.len(), 1, "query={query}");
            assert_eq!(hits[0].session.id, expected, "query={query}");
        }
        assert!(list_sessions(&conn, Some("不存在的词")).unwrap().is_empty());
    }

    #[test]
    fn session_search_fts_tracks_updates_deletes_and_forks() {
        let conn = seeded();
        let source = create_session(&conn, "源会话", None).unwrap();
        insert_message(&conn, &msg(&source.id, "m1", "user", "旧关键词", None)).unwrap();
        assert_eq!(list_sessions(&conn, Some("旧关键词")).unwrap().len(), 1);

        conn.execute(
            "UPDATE messages SET content = '新关键词' WHERE id = 'm1'",
            [],
        )
        .unwrap();
        assert!(list_sessions(&conn, Some("旧关键词")).unwrap().is_empty());
        assert_eq!(list_sessions(&conn, Some("新关键词")).unwrap().len(), 1);

        let forked = fork_session(&conn, &source.id, None, "分支").unwrap();
        assert_eq!(list_sessions(&conn, Some("新关键词")).unwrap().len(), 2);
        delete_session(&conn, &source.id).unwrap();
        let hits = list_sessions(&conn, Some("新关键词")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session.id, forked.id);
        let copied_id = list_messages(&conn, &forked.id).unwrap()[0].id.clone();
        delete_message(&conn, &copied_id).unwrap();
        assert!(list_sessions(&conn, Some("新关键词")).unwrap().is_empty());
    }

    #[test]
    fn fork_copies_all_messages_and_keeps_source() {
        let mut conn = seeded();
        let src = create_session(&conn, "原会话", None).unwrap();
        for (id, role, text) in [("m1", "user", "问题一"), ("m2", "assistant", "回答一"), ("m3", "user", "问题二")] {
            insert_message(&conn, &msg(&src.id, id, role, text, Some("思考"))).unwrap();
        }

        let forked = fork_session(&mut conn, &src.id, None, "原会话 · 分支").unwrap();

        assert_ne!(forked.id, src.id);
        assert_eq!(forked.title, "原会话 · 分支");
        let copied = list_messages(&conn, &forked.id).unwrap();
        assert_eq!(copied.len(), 3);
        // 内容/角色/思考一致，但 id 全新、session_id 指向新会话。
        assert_eq!(copied[0].content, "问题一");
        assert_eq!(copied[1].content, "回答一");
        assert_eq!(copied[2].content, "问题二");
        assert_eq!(copied[0].thinking.as_deref(), Some("思考"));
        assert!(copied.iter().all(|m| m.session_id == forked.id));
        // 复制出的消息 id 必须全新，不能沿用原消息 id。
        let source_rows = list_messages(&conn, &src.id).unwrap();
        let source_ids: Vec<&str> = source_rows.iter().map(|m| m.id.as_str()).collect();
        assert!(copied.iter().all(|m| !source_ids.contains(&m.id.as_str())));
        // 原会话消息未被改动。
        assert_eq!(list_messages(&conn, &src.id).unwrap().len(), 3);
    }

    #[test]
    fn hf_snapshot_uses_repo_name_instead_of_commit_sha() {
        let id = "local:hf:lmstudio-community/gemma-4-12B-it-MLX-4bit";
        let path = "/Users/me/.cache/huggingface/hub/models--lmstudio-community--gemma-4-12B-it-MLX-4bit/snapshots/f45bda5639cf187cd5f127a5484813f5f1e3a6ad";
        assert_eq!(
            model_display_name(id, Some(path), None),
            "lmstudio-community/gemma-4-12B-it-MLX-4bit"
        );
        // 历史记录 id 未带 hf 前缀时，仍可从路径中的 models--<org>--<repo> 还原。
        assert_eq!(
            model_display_name("local:whatever", Some(path), None),
            "lmstudio-community/gemma-4-12B-it-MLX-4bit"
        );
        // 普通本地目录仍用末级目录名；无路径时退回 id。
        assert_eq!(
            model_display_name("local:Qwen3.5-9B-MLX-4bit", Some("/models/Qwen3.5-9B-MLX-4bit"), None),
            "Qwen3.5-9B-MLX-4bit"
        );
        assert_eq!(model_display_name("local:foo", None, None), "foo");
        // 下载记录保存了完整仓库名时，必须优先于文件名展示。
        assert_eq!(
            model_display_name(
                "local:Inkling-2-Mini-MLX-Affine",
                Some("/models/Inkling-2-Mini-MLX-Affine"),
                Some("mlx-community/Inkling-2-Mini-MLX-Affine")
            ),
            "mlx-community/Inkling-2-Mini-MLX-Affine"
        );
    }

    #[test]
    fn fork_stops_at_cutoff_message() {
        let mut conn = seeded();
        let src = create_session(&conn, "原会话", None).unwrap();
        for (id, role, text) in [("m1", "user", "问题一"), ("m2", "assistant", "回答一"), ("m3", "user", "问题二")] {
            insert_message(&conn, &msg(&src.id, id, role, text, None)).unwrap();
        }

        let forked = fork_session(&mut conn, &src.id, Some("m2"), "分支到回答一").unwrap();
        let copied = list_messages(&conn, &forked.id).unwrap();

        assert_eq!(copied.len(), 2, "应只复制到 m2（含）为止");
        assert_eq!(copied[1].content, "回答一");
    }

    #[test]
    fn library_items_roundtrip() {
        let conn = seeded();
        let item = LibraryItem {
            id: "lib1".into(),
            name: "需求文档.md".into(),
            path: "/Users/x/.foru/library/ab12.md".into(),
            mime: "text/markdown".into(),
            size_bytes: 128,
            source: "/Users/x/Desktop/需求文档.md".into(),
            created_at: 2000,
        };
        insert_library_item(&conn, &item).unwrap();

        let listed = list_library_items(&conn).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "需求文档.md");

        let loaded = get_library_item(&conn, "lib1").unwrap().unwrap();
        assert_eq!(loaded.source, "/Users/x/Desktop/需求文档.md");
        assert_eq!(loaded.size_bytes, 128);

        delete_library_item(&conn, "lib1").unwrap();
        assert!(list_library_items(&conn).unwrap().is_empty());
        assert!(get_library_item(&conn, "lib1").unwrap().is_none());
    }
}
