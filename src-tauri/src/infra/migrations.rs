//! 迁移器：user_version 递增，每个迁移一个函数，只增不改历史迁移（§4）。

use rusqlite::{Connection, Transaction};

use crate::error::AppResult;

fn column_exists(tx: &Transaction, table: &str, column: &str) -> AppResult<bool> {
    let mut stmt = tx.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in rows {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn run(conn: &mut Connection) -> AppResult<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let migrations: &[fn(&Transaction) -> AppResult<()>] = &[
        v1_initial,
        v2_rag_and_attachments,
        v3_message_images,
        v4_message_model,
        v5_message_attachments,
        v6_query_indexes,
        v7_message_fts,
        v8_model_source,
        v9_library,
        v10_session_lineage,
        v11_message_elapsed,
        v12_agent_checks,
    ];

    for (index, migration) in migrations.iter().enumerate().skip(current.max(0) as usize) {
        let tx = conn.transaction()?;
        migration(&tx)?;
        tx.pragma_update(None, "user_version", (index + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

fn v1_initial(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS sessions (
          id TEXT PRIMARY KEY, title TEXT NOT NULL,
          created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
          model_id TEXT, meta_json TEXT NOT NULL DEFAULT '{}'
        );
        CREATE TABLE IF NOT EXISTS messages (
          id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
          role TEXT NOT NULL, content TEXT NOT NULL,
          token_count INTEGER, created_at INTEGER NOT NULL,
          tool_calls_json TEXT, thinking TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_msg_session ON messages(session_id, created_at);
        CREATE TABLE IF NOT EXISTS models (
          id TEXT PRIMARY KEY, source TEXT NOT NULL, path TEXT,
          quant TEXT, params_b REAL, format TEXT NOT NULL,
          size_bytes INTEGER, sha256 TEXT, added_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v TEXT NOT NULL);
        "#,
    )?;
    Ok(())
}

fn v2_rag_and_attachments(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS attachments (
          id TEXT PRIMARY KEY,
          session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
          name TEXT NOT NULL, path TEXT NOT NULL, mime TEXT NOT NULL,
          size_bytes INTEGER NOT NULL, created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_attach_session ON attachments(session_id, created_at);
        CREATE TABLE IF NOT EXISTS chunks (
          id TEXT PRIMARY KEY,
          attachment_id TEXT NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
          session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
          ord INTEGER NOT NULL, text TEXT NOT NULL,
          embedding BLOB, created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_chunks_session ON chunks(session_id, attachment_id, ord);
        "#,
    )?;
    Ok(())
}

/// v3：消息支持随消息发送的视觉图片（data URL 列表，存于 messages.images_json）。
fn v3_message_images(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        ALTER TABLE messages ADD COLUMN images_json TEXT;
        "#,
    )?;
    Ok(())
}

/// v4：记录每条助手回复实际使用的模型名（存于 messages.model）。
/// 历史消息为 NULL，前端据此优雅降级为不显示模型标签。
fn v4_message_model(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        ALTER TABLE messages ADD COLUMN model TEXT;
        "#,
    )?;
    Ok(())
}

/// v5：记录每条消息随附的会话附件 id，供非破坏性重新发送恢复文件与文件夹内容。
fn v5_message_attachments(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        ALTER TABLE messages ADD COLUMN attachment_ids_json TEXT;
        "#,
    )?;
    Ok(())
}

/// v6：为高频只读查询补索引。
///
/// - `idx_sessions_updated`：侧栏每次刷新都按 `updated_at DESC` 取会话，
///   没有索引时要把整张 sessions 表排序；有了索引就是范围扫描。
/// - `idx_msg_session_role`：会话列表要取「该会话最后一条 user 消息」，
///   原来的 `(session_id, created_at)` 索引能定位会话但不能按 role 过滤，
///   只能在该会话的消息里回扫；加上 role 后直接定位。
fn v6_query_indexes(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_msg_session_role ON messages(session_id, role, created_at);
        "#,
    )?;
    Ok(())
}

/// v11：记录每条助手回复的整轮耗时（含工具执行），用于回看「这轮做了什么、花了多久」。
fn v11_message_elapsed(tx: &Transaction) -> AppResult<()> {
    if !column_exists(tx, "messages", "elapsed_ms")? {
        tx.execute_batch("ALTER TABLE messages ADD COLUMN elapsed_ms INTEGER;")?;
    }
    Ok(())
}

/// v7：消息正文 trigram FTS5 索引，保留短词 LIKE 回退。
fn v7_message_fts(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE VIRTUAL TABLE messages_fts USING fts5(
          content,
          content='messages',
          content_rowid='rowid',
          tokenize='trigram'
        );
        CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
          INSERT INTO messages_fts(rowid, content) VALUES (new.rowid, new.content);
        END;
        CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
          INSERT INTO messages_fts(messages_fts, rowid, content)
          VALUES ('delete', old.rowid, old.content);
        END;
        CREATE TRIGGER messages_fts_au AFTER UPDATE OF content ON messages BEGIN
          INSERT INTO messages_fts(messages_fts, rowid, content)
          VALUES ('delete', old.rowid, old.content);
          INSERT INTO messages_fts(rowid, content) VALUES (new.rowid, new.content);
        END;
        INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');
        "#,
    )?;
    Ok(())
}

/// v8：记住模型来自哪个仓库、用户最初粘贴的地址。
/// 旧记录为 NULL，UI 会回退到按仓库生成的规范地址，并保留原有文件名展示。
fn v8_model_source(tx: &Transaction) -> AppResult<()> {
    // 测试与手动改过 user_version 的旧库可能已经有列；幂等补列避免直接报错。
    if !column_exists(tx, "models", "repo")? {
        tx.execute_batch("ALTER TABLE models ADD COLUMN repo TEXT;")?;
    }
    if !column_exists(tx, "models", "origin_url")? {
        tx.execute_batch("ALTER TABLE models ADD COLUMN origin_url TEXT;")?;
    }
    Ok(())
}

/// v9：资料库。跨会话复用的文档副本，只存元数据（文件本体在应用数据目录）。
fn v9_library(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS library_items (
          id TEXT PRIMARY KEY,
          name TEXT NOT NULL, path TEXT NOT NULL, mime TEXT NOT NULL,
          size_bytes INTEGER NOT NULL, source TEXT NOT NULL DEFAULT '',
          created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_library_created ON library_items(created_at DESC);
        "#,
    )?;
    Ok(())
}

/// v10：会话血缘。派生会话记录它的来源会话与分叉点消息，
/// 用于「派生自…」标识、一键跳回原会话、以及侧栏同源分支聚合。
/// 旧会话两列为 NULL，前端据此优雅降级（不显示血缘）。
fn v10_session_lineage(tx: &Transaction) -> AppResult<()> {
    if !column_exists(tx, "sessions", "parent_session_id")? {
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN parent_session_id TEXT;")?;
    }
    if !column_exists(tx, "sessions", "fork_message_id")? {
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN fork_message_id TEXT;")?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions(parent_session_id);",
    )?;
    Ok(())
}

/// v12：验证状态机。每个（会话, 检查命令）只保留一行当前状态：
/// 通过 / 失败 + 失败分类 + 已尝试次数，重启后仍能接着修或提示已触顶。
fn v12_agent_checks(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS agent_checks (
          session_id TEXT NOT NULL,
          command TEXT NOT NULL,
          kind TEXT NOT NULL DEFAULT 'unknown',
          status TEXT NOT NULL DEFAULT 'failed',
          attempts INTEGER NOT NULL DEFAULT 0,
          exit_code INTEGER,
          failure_summary TEXT NOT NULL DEFAULT '',
          updated_at INTEGER NOT NULL,
          PRIMARY KEY (session_id, command)
        );
        "#,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_idempotent_and_advance_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        run(&mut conn).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert!(version >= 8);
        // 再跑一次不应报错，也不应重复建表。
        run(&mut conn).unwrap();
    }

    #[test]
    fn v7_backfills_existing_messages() {
        use crate::infra::store;
        use crate::types::MessageRecord;

        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        run(&mut conn).unwrap();
        conn.execute_batch(
            "DROP TRIGGER messages_fts_ai;
             DROP TRIGGER messages_fts_ad;
             DROP TRIGGER messages_fts_au;
             DROP TABLE messages_fts;
             PRAGMA user_version = 6;",
        )
        .unwrap();
        let session = store::create_session(&conn, "旧数据", None).unwrap();
        store::insert_message(
            &conn,
            &MessageRecord {
                id: "old-message".into(),
                session_id: session.id.clone(),
                role: "user".into(),
                content: "迁移前已有的中文正文".into(),
                token_count: None,
                created_at: 1,
                tool_calls_json: None,
                thinking: None,
                images_json: None,
                attachment_ids_json: None,
                model: None,
                elapsed_ms: None,
            },
        )
        .unwrap();

        run(&mut conn).unwrap();

        let hits = store::list_sessions(&conn, Some("中文正文")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session.id, session.id);
    }

    #[test]
    fn migrates_real_database_copy_when_requested() {
        let Some(path) = std::env::var_os("FORU_MIGRATION_TEST_DB") else {
            return;
        };
        let mut conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        let sessions_before: i64 = conn
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        let messages_before: i64 = conn
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .unwrap();

        run(&mut conn).unwrap();

        let sessions_after: i64 = conn
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        let messages_after: i64 = conn
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        let indexed: i64 = conn
            .query_row("SELECT count(*) FROM messages_fts", [], |row| row.get(0))
            .unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let quick_check: String = conn
            .pragma_query_value(None, "quick_check", |row| row.get(0))
            .unwrap();
        conn.execute_batch("INSERT INTO messages_fts(messages_fts) VALUES('integrity-check');")
            .unwrap();

        assert_eq!(sessions_after, sessions_before);
        assert_eq!(messages_after, messages_before);
        assert_eq!(indexed, messages_before);
        assert!(version >= 8);
        assert_eq!(quick_check, "ok");
        println!(
            "真实数据库副本迁移通过: sessions={sessions_after}, messages={messages_after}, indexed={indexed}"
        );
    }

    #[test]
    fn truncate_messages_only_affects_target_session() {
        use crate::infra::store;
        use crate::types::MessageRecord;

        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        run(&mut conn).unwrap();

        let a = store::create_session(&conn, "A", None).unwrap();
        let b = store::create_session(&conn, "B", None).unwrap();
        let mk = |sid: &str, id: &str| MessageRecord {
            id: id.to_string(),
            session_id: sid.to_string(),
            role: "user".to_string(),
            content: "hi".to_string(),
            token_count: None,
            created_at: 1,
            tool_calls_json: None,
            thinking: None,
            images_json: None,
            attachment_ids_json: None,
            model: None,
            elapsed_ms: None,
        };
        // 插入顺序：A1, B1, A2, B2（B2 的 rowid 最大）。
        store::insert_message(&conn, &mk(&a.id, "a1")).unwrap();
        store::insert_message(&conn, &mk(&b.id, "b1")).unwrap();
        store::insert_message(&conn, &mk(&a.id, "a2")).unwrap();
        store::insert_message(&conn, &mk(&b.id, "b2")).unwrap();

        // 从 A2 截断：只应删掉 A2，不能误删 rowid 更大的 B2。
        let deleted = store::truncate_messages_from(&conn, "a2").unwrap();
        assert_eq!(deleted, 1, "只应删除 A 会话的 a2 一条");
        assert_eq!(store::list_messages(&conn, &a.id).unwrap().len(), 1);
        assert_eq!(store::list_messages(&conn, &b.id).unwrap().len(), 2);
    }
}
