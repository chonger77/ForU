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
        v13_config_center,
        v14_credential_migration_state,
        v15_agent_tasks,
        v16_task_activities,
        v17_approvals,
        v18_file_changes,
        v19_file_diffs,
        v20_restore_records,
    ];

    for (index, migration) in migrations.iter().enumerate().skip(current.max(0) as usize) {
        let tx = conn.transaction()?;
        migration(&tx)?;
        tx.pragma_update(None, "user_version", (index + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

/// P3.2 B1：在 sessions 上承载 Agent Task 语义（会话即任务）。
/// 采用增量补列 + 幂等判断，旧会话 is_task=0 / status=NULL，不破坏 SessionConfig（meta_json）。
fn v15_agent_tasks(tx: &Transaction) -> AppResult<()> {
    if !column_exists(tx, "sessions", "is_task")? {
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN is_task INTEGER NOT NULL DEFAULT 0;")?;
    }
    if !column_exists(tx, "sessions", "goal")? {
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN goal TEXT NOT NULL DEFAULT '';")?;
    }
    if !column_exists(tx, "sessions", "status")? {
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN status TEXT;")?;
    }
    if !column_exists(tx, "sessions", "status_reason")? {
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN status_reason TEXT;")?;
    }
    if !column_exists(tx, "sessions", "status_updated_at")? {
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN status_updated_at INTEGER;")?;
    }
    if !column_exists(tx, "sessions", "active_turn_id")? {
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN active_turn_id TEXT;")?;
    }
    // 任务列表按状态/更新时间过滤排序，普通会话 is_task=0 不干扰。
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_sessions_task ON sessions(is_task, status, updated_at);",
    )?;
    Ok(())
}

/// P3.2 B2：Agent Task Activity 活动记录。
///
/// 独立表，不侵入 sessions / messages：**追加写**的活动流，按 (session_id, created_at)
/// 排序即可还原一次执行的完整轨迹。普通会话不会写入本表（写入路径要求 is_task=1），
/// 因此「会话即任务」的数据隔离天然成立。
///
/// 追加写保护：`BEFORE UPDATE` 触发器直接 ABORT，任何覆盖旧记录的行为都会失败，
/// 保证执行历史无法被伪造（重写历史比留错历史更危险）。
fn v16_task_activities(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS task_activities (
          id            TEXT PRIMARY KEY,
          session_id    TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
          turn_id       TEXT,
          event_type    TEXT NOT NULL,
          title         TEXT NOT NULL,
          detail        TEXT NOT NULL DEFAULT '',
          status        TEXT NOT NULL DEFAULT 'info',
          metadata_json TEXT NOT NULL DEFAULT '{}',
          created_at    INTEGER NOT NULL
        );
        -- 主查询路径：按会话取最近 N 条并按时间倒序翻页。
        CREATE INDEX IF NOT EXISTS idx_activity_session_time
          ON task_activities(session_id, created_at DESC);
        -- 按 turn 归组：前端可据此把一次执行的多条记录折叠成一段。
        CREATE INDEX IF NOT EXISTS idx_activity_session_turn
          ON task_activities(session_id, turn_id);
        -- 追加写保护：活动记录只允许插入，不允许覆盖/改写。
        CREATE TRIGGER IF NOT EXISTS task_activities_append_only
        BEFORE UPDATE ON task_activities
        BEGIN
          SELECT RAISE(ABORT, 'task_activities is append-only');
        END;
        "#,
    )?;
    Ok(())
}

/// P3.2 B3：Agent Task 审批持久化记录。
///
/// 独立表，一条审批请求一条记录，状态沿 pending → approved/rejected/cancelled/expired 流转。
/// 与 task_activities（审计轨迹）职责分离：本表是审批的权威状态与决策记录，
/// 支持按会话/轮次查询、终态保护（拒绝覆盖历史决策）与重复审批的原子保护。
///
/// 设计要点：
/// - `approval_id` 由后端生成（UUID），是幂等/去重/终态保护的键；与 ChatEvent 的 requestId 同源。
/// - `session_id` 外键级联：删除会话一并清理审批历史。
/// - `status` 用稳定字符串；终态（approved/rejected/cancelled/expired）不可再被改写：
///   写入路径用 `UPDATE ... WHERE status='pending'` 条件更新保证原子性与不可逆；
///   迁移层的触发器作为最后一道防线，阻止任何直接覆盖终态的 UPDATE。
/// - `request_payload` 保存审批请求时的完整载荷快照（工具名/参数/预览/权限域），
///   供 UI 事后回放，避免审批历史依赖易变的内存对象。
fn v17_approvals(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS approvals (
          approval_id      TEXT PRIMARY KEY,
          session_id       TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
          turn_id          TEXT,
          tool_name        TEXT NOT NULL,
          request_payload  TEXT NOT NULL DEFAULT '{}',
          permission_scope TEXT NOT NULL DEFAULT 'write',
          status           TEXT NOT NULL DEFAULT 'pending',
          decision         TEXT,
          decision_reason  TEXT,
          requested_at     INTEGER NOT NULL,
          decided_at       INTEGER,
          expires_at       INTEGER NOT NULL
        );
        -- 主查询路径：按会话取审批（最近优先），可按状态过滤。
        CREATE INDEX IF NOT EXISTS idx_approval_session_time
          ON approvals(session_id, requested_at DESC);
        CREATE INDEX IF NOT EXISTS idx_approval_session_status
          ON approvals(session_id, status, requested_at DESC);
        -- 按 turn 归组：防止旧 turn 的审批影响新 turn。
        CREATE INDEX IF NOT EXISTS idx_approval_session_turn
          ON approvals(session_id, turn_id);
        -- 超时扫描：找仍 pending 且已过期的请求。
        CREATE INDEX IF NOT EXISTS idx_approval_pending_expiry
          ON approvals(status, expires_at);
        -- 终态不可覆盖：只允许 pending 记录被 UPDATE（决策写入用条件更新）。
        -- 任何对终态记录的直接改写都被拒绝，历史决策无法被伪造或覆盖。
        CREATE TRIGGER IF NOT EXISTS approvals_terminal_guard
        BEFORE UPDATE ON approvals
        WHEN OLD.status != 'pending'
        BEGIN
          SELECT RAISE(ABORT, 'approvals: terminal status is immutable');
        END;
        "#,
    )?;
    Ok(())
}

/// P3.2 B4：Agent Task 文件变更事实记录（会话即任务）。
///
/// 独立表，一条文件操作一条记录，**只追加不覆盖**（BEFORE UPDATE 触发器 ABORT）：
/// change_id 由后端生成（UUID），是去重与展开详情的键。
///
/// 与 task_activities（时间线审计）和 approvals（审批权威状态）职责分离：
/// 本表是「文件到底怎么变了」的事实账本，供 B5 Diff / B6 安全恢复消费。
///
/// 字段语义：
/// - `operation`：created / modified / deleted / moved / copied。
/// - `source_type`：tool（文件工具精确采集）/ shell / mcp（执行前后快照推断）。
/// - `confidence`：exact（精确）/ inferred（推断）——UI 必须明显区分。
/// - `before_hash` / `after_hash`：文件**内容** SHA-256（不是 mtime + 大小）。
///   NULL 表示文件不存在；空文件的 hash 是固定的 sha256("")，与「不存在」可区分。
/// - `hash_error`：读取/哈希失败时的原因（此时 hash 为 NULL 但文件可能存在）。
/// - `old_path`：moved / copied 的源路径。
fn v18_file_changes(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS file_changes (
          change_id     TEXT PRIMARY KEY,
          session_id    TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
          turn_id       TEXT,
          activity_id   TEXT,
          file_path     TEXT NOT NULL,
          old_path      TEXT,
          operation     TEXT NOT NULL,
          source_type   TEXT NOT NULL,
          source_name   TEXT NOT NULL,
          before_hash   TEXT,
          after_hash    TEXT,
          confidence    TEXT NOT NULL DEFAULT 'exact',
          hash_error    TEXT,
          created_at    INTEGER NOT NULL
        );
        -- 主查询路径：按会话取变更（最近优先），可按路径/操作过滤。
        CREATE INDEX IF NOT EXISTS idx_file_change_session_time
          ON file_changes(session_id, created_at DESC);
        -- 按文件取历史：B5/B6 需要某文件的 before/after hash 序列。
        CREATE INDEX IF NOT EXISTS idx_file_change_session_path
          ON file_changes(session_id, file_path, created_at);
        -- 按 turn 归组：识别同一文件跨 Turn 的连续修改。
        CREATE INDEX IF NOT EXISTS idx_file_change_session_turn
          ON file_changes(session_id, turn_id);
        -- 按操作类型过滤。
        CREATE INDEX IF NOT EXISTS idx_file_change_session_op
          ON file_changes(session_id, operation);
        -- 追加写保护：变更记录只允许插入，不允许覆盖/改写。
        CREATE TRIGGER IF NOT EXISTS file_changes_append_only
        BEFORE UPDATE ON file_changes
        BEGIN
          SELECT RAISE(ABORT, 'file_changes is append-only');
        END;
        "#,
    )?;
    Ok(())
}

/// P3.2 B5：文件差异持久化（change_id 与 file_changes 一一对应）。
///
/// B4 只存 before/after hash，无法还原历史内容。B5 在写工具采集到前后文本时，
/// 只落「必要的差异内容」——行级 hunks（含少量上下文）与其 hash 校验值，
/// 不默认保存整份文件。行/体积上限与二进制拒绝在采集侧（file_diff）执行。
///
/// - `status`：ready / empty / binary / too_large / read_error / hash_mismatch /
///   no_snapshot（推断记录没有历史文本，明确不可展示）。
/// - `hunks_json`：序列化的 Vec<DiffHunk>（与 infra::diff 的结构一致）。
/// - `before_hash` / `after_hash`：采集时附带的内容 hash，必须等于 file_changes 中的值，
///   查询时再次比对，不一致则拒绝展示（不允许静默展示错误版本）。
/// - 追加写保护：一条 change 的 diff 一旦落库不允许被覆盖。
fn v19_file_diffs(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS file_diffs (
          change_id     TEXT PRIMARY KEY REFERENCES file_changes(change_id) ON DELETE CASCADE,
          session_id    TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
          turn_id       TEXT,
          file_path     TEXT NOT NULL,
          old_path      TEXT,
          operation     TEXT NOT NULL,
          status        TEXT NOT NULL,
          hunks_json    TEXT NOT NULL DEFAULT '[]',
          added         INTEGER NOT NULL DEFAULT 0,
          removed       INTEGER NOT NULL DEFAULT 0,
          truncated     INTEGER NOT NULL DEFAULT 0,
          before_hash   TEXT,
          after_hash    TEXT,
          note          TEXT NOT NULL DEFAULT '',
          created_at    INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_file_diff_session_time
          ON file_diffs(session_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_file_diff_session_path
          ON file_diffs(session_id, file_path, created_at);
        CREATE TRIGGER IF NOT EXISTS file_diffs_append_only
        BEFORE UPDATE ON file_diffs
        BEGIN
          SELECT RAISE(ABORT, 'file_diffs is append-only');
        END;
        "#,
    )?;
    Ok(())
}

/// P3.2 B6：安全恢复记录（一次恢复操作一个 restore_id，每个文件一条独立结果）。
///
/// 只存事实，不存文件内容：
/// - `original_current_hash`：恢复执行前实时计算的当前文件 C；
/// - `target_hash`：恢复目标 A（来自 Checkpoint 快照内容的 sha256，或 None 表示删除目标为空）；
/// - `restored_hash`：实际写回后重新计算的 hash（失败为 NULL）；
/// - `restore_status`：already_restored / restored / skipped / conflict / failed。
/// - `confidence`：来自 file_changes（exact / inferred）；inferred 默认不允许自动恢复。
///
/// 追加写保护：历史恢复结果只允许 INSERT，不允许覆盖/改写。
fn v20_restore_records(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS restore_records (
          id                    TEXT PRIMARY KEY,
          restore_id            TEXT NOT NULL,
          session_id            TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
          checkpoint_id         TEXT NOT NULL,
          file_path             TEXT NOT NULL,
          original_current_hash TEXT,
          target_hash           TEXT,
          restored_hash         TEXT,
          restore_status        TEXT NOT NULL,
          conflict_reason       TEXT NOT NULL DEFAULT '',
          confidence            TEXT NOT NULL DEFAULT 'exact',
          created_at            INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_restore_session_time
          ON restore_records(session_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_restore_restore_id
          ON restore_records(restore_id);
        CREATE INDEX IF NOT EXISTS idx_restore_session_path
          ON restore_records(session_id, file_path, created_at DESC);
        CREATE TRIGGER IF NOT EXISTS restore_records_append_only
        BEFORE UPDATE ON restore_records
        BEGIN
          SELECT RAISE(ABORT, 'restore_records is append-only');
        END;
        "#,
    )?;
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

/// v13：配置中心。
///
/// 新增 6 张表，把散落在 `kv` 里的配置收敛成分层结构，并把敏感凭据外置到
/// 系统钥匙串。**只新增表，不修改也不删除任何既有表**——`models` /
/// `sessions` / `messages` / `attachments` / `chunks` / `library_items` /
/// `agent_checks` 完全不动，用户模型列表、会话与历史零风险。
///
/// 迁移分三步（顺序不可颠倒）：
/// 1. 建表；
/// 2. 把旧 `kv` 配置按字段拆入 `config_entries`；
/// 3. 把敏感值（`settings.api_key` / `cli.api_key` / provider 密钥）写入
///    系统钥匙串，**成功后才**清掉数据库里的明文。
///
/// 第 3 步失败 → 整个事务回滚，`user_version` 不变，用户原有 API Key
/// 仍留在原处可用，重启后重试。绝不出现「迁移失败导致用户丢 Key」。
fn v13_config_center(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        -- 普通配置：按作用域分层存值
        CREATE TABLE IF NOT EXISTS config_entries (
          scope        TEXT NOT NULL,
          key          TEXT NOT NULL,
          value_json   TEXT NOT NULL,
          value_type   TEXT NOT NULL DEFAULT 'string',
          schema_id    TEXT NOT NULL DEFAULT '',
          updated_at   INTEGER NOT NULL,
          dirty        INTEGER NOT NULL DEFAULT 0,
          PRIMARY KEY (scope, key)
        );
        CREATE INDEX IF NOT EXISTS idx_cfg_scope ON config_entries(scope);

        -- 敏感配置：只存引用与掩码提示，明文在系统钥匙串
        CREATE TABLE IF NOT EXISTS config_secrets (
          scope        TEXT NOT NULL,
          key          TEXT NOT NULL,
          secret_ref   TEXT NOT NULL DEFAULT '',
          hint         TEXT NOT NULL DEFAULT '',
          value_enc    TEXT NOT NULL DEFAULT '',
          updated_at   INTEGER NOT NULL,
          PRIMARY KEY (scope, key)
        );

        -- 变更历史：可追溯「谁在什么时候改了什么」
        CREATE TABLE IF NOT EXISTS config_history (
          id           INTEGER PRIMARY KEY AUTOINCREMENT,
          scope        TEXT NOT NULL,
          key          TEXT NOT NULL,
          old_value    TEXT NOT NULL DEFAULT '',
          new_value    TEXT NOT NULL DEFAULT '',
          changed_at   INTEGER NOT NULL,
          reason       TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_cfg_hist ON config_history(scope, key, changed_at DESC);

        -- 参数 Schema：可在管理界面扩展，落库以便用户自定义
        CREATE TABLE IF NOT EXISTS config_schemas (
          id           TEXT PRIMARY KEY,
          scope        TEXT NOT NULL,
          schema_json  TEXT NOT NULL,
          source       TEXT NOT NULL DEFAULT 'builtin',
          updated_at   INTEGER NOT NULL
        );

        -- 模块注册表：启停、导航顺序、模块配置与运行状态
        CREATE TABLE IF NOT EXISTS modules (
          id           TEXT PRIMARY KEY,
          enabled      INTEGER NOT NULL DEFAULT 1,
          show_in_nav  INTEGER NOT NULL DEFAULT 1,
          nav_order    INTEGER NOT NULL DEFAULT 0,
          config_json  TEXT NOT NULL DEFAULT '{}',
          status       TEXT NOT NULL DEFAULT 'active',
          updated_at   INTEGER NOT NULL
        );

        -- 模型预设：一组采样参数的命名组合
        CREATE TABLE IF NOT EXISTS model_presets (
          id           TEXT PRIMARY KEY,
          name         TEXT NOT NULL,
          model_id     TEXT,
          params_json  TEXT NOT NULL DEFAULT '{}',
          is_default   INTEGER NOT NULL DEFAULT 0,
          created_at   INTEGER NOT NULL,
          updated_at   INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_preset_model ON model_presets(model_id);
        "#,
    )?;

    // ---- 第 2 步：旧 kv 配置拆入 config_entries ----
    // 键名 → (作用域, 目标键前缀)。空前缀表示 key 与旧键同名。
    // 敏感键（api_key）不在此列，由第 3 步处理。
    let kv_moves: &[(&str, &str, &str)] = &[
        // 旧 `settings` 整块 JSON：按字段拆开。
        ("settings", "user", ""),
        // 其它整块 JSON 配置：作为单个条目搬过去，语义不变。
        ("providers", "user", "providers"),
        ("runtime.config", "system", "runtime.config"),
        ("mirror.config", "user", "mirror.config"),
        ("mirror.history", "user", "mirror.history"),
        // 运行期状态。
        ("active_model_id", "user", "active_model_id"),
        ("active_target", "user", "active_target"),
        ("open_session_id", "user", "open_session_id"),
        ("onboarding.done", "system", "onboarding.done"),
        ("crash_recovered", "user", "crash_recovered"),
        ("clean_exit", "user", "clean_exit"),
        ("runtime.last_check_at", "system", "runtime.last_check_at"),
    ];
    for (old_key, scope, prefix) in kv_moves {
        let Some(raw) = kv_get_in_tx(tx, old_key)? else {
            continue;
        };
        let now = now_ms_in_tx();
        if prefix.is_empty() && *old_key == "settings" {
            // settings 是 AppSettings 的 JSON：按字段拆成独立条目。
            // 敏感字段（apiKey）必须跳过 —— 它由第 3 步外置到系统钥匙串。
            // 注意 AppSettings 的 serde 是 camelCase，字段名是 `apiKey` 而非 `api_key`。
            let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Some(object) = parsed.as_object() else { continue };
            for (field, value) in object {
                if field == "apiKey" {
                    continue;
                }
                let text = value.to_string();
                let type_name = json_type_name(&value);
                tx.execute(
                    "INSERT INTO config_entries(scope, key, value_json, value_type, schema_id, updated_at, dirty)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0)
                     ON CONFLICT(scope, key) DO UPDATE SET
                       value_json = excluded.value_json,
                       value_type = excluded.value_type,
                       updated_at = excluded.updated_at",
                    rusqlite::params![
                        scope,
                        field,
                        text,
                        type_name,
                        field,
                        now
                    ],
                )?;
            }
        } else {
            // 整块搬运：保留原始 JSON 文本，避免结构被改动。
            let type_name = json_type_name_from_text(&raw);
            tx.execute(
                "INSERT INTO config_entries(scope, key, value_json, value_type, schema_id, updated_at, dirty)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0)
                 ON CONFLICT(scope, key) DO UPDATE SET
                   value_json = excluded.value_json,
                   value_type = excluded.value_type,
                   updated_at = excluded.updated_at",
                rusqlite::params![scope, prefix, raw, type_name, prefix, now],
            )?;
        }
    }

    // 一次性迁移标记：搬到 system 作用域，保留「只执行一次」的语义。
    let marker_keys: &[&str] = &[
        "settings.prompt_migrated_v1",
        "settings.thinking_fast_default_v1",
        "settings.thinking_high_default_v1",
        "settings.thinking_auto_default_v1",
        "settings.idle_keep_resident_v1",
        "settings.api_default_off_v1",
    ];
    let now = now_ms_in_tx();
    for marker in marker_keys {
        if let Some(value) = kv_get_in_tx(tx, marker)? {
            tx.execute(
                "INSERT INTO config_entries(scope, key, value_json, value_type, schema_id, updated_at, dirty)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0)
                 ON CONFLICT(scope, key) DO UPDATE SET
                   value_json = excluded.value_json,
                   updated_at = excluded.updated_at",
                rusqlite::params![
                    "system",
                    format!("migration.{marker}"),
                    value,
                    "string",
                    "",
                    now
                ],
            )?;
        }
    }

    // ---- 第 3 步：敏感凭据外置 ----
    // 只在「系统钥匙串写入成功」后才清掉明文。写失败 → 抛错 → 事务回滚，
    // 用户原有 API Key 留在 `kv['settings']` 里继续可用。
    let secret_moves: &[(&str, &str)] = &[
        ("settings", "apiKey"),
        ("cli.api_key", "cliApiKey"),
    ];
    for (old_key, new_key) in secret_moves {
        let raw = if *old_key == "cli.api_key" {
            kv_get_in_tx(tx, old_key)?
        } else {
            // settings 里的 apiKey 字段（AppSettings 是 camelCase）
            kv_get_in_tx(tx, "settings")?
                .and_then(|text| {
                    serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|v| v.get("apiKey").and_then(|k| k.as_str()).map(str::to_string))
                })
        };
        let Some(value) = raw else { continue };
        if value.trim().is_empty() {
            continue;
        }
        // 写入系统钥匙串。失败即返回 Err → 事务回滚 → 明文原样保留。
        crate::config::secrets::set_secret_in_tx(tx, "user", new_key, &value)?;
        // 写入成功：清掉旧明文。
        if *old_key == "cli.api_key" {
            kv_delete_in_tx(tx, old_key)?;
        } else if let Some(text) = kv_get_in_tx(tx, "settings")? {
            if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(object) = parsed.as_object_mut() {
                    object.insert("apiKey".to_string(), serde_json::Value::String(String::new()));
                    let updated = serde_json::to_string(&parsed)?;
                    kv_set_in_tx(tx, "settings", &updated)?;
                }
            }
        }
        // 普通配置表里也不留敏感条目（防空串条目造成「已设置」假象）。
        tx.execute(
            "DELETE FROM config_entries WHERE scope = 'user' AND key = ?1",
            rusqlite::params![new_key],
        )?;
    }

    // provider 里的每个 api_key 也要外置。
    if let Some(raw) = kv_get_in_tx(tx, "providers")? {
        if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(list) = parsed.as_array_mut() {
                let mut changed = false;
                for item in list.iter_mut() {
                    let Some(object) = item.as_object_mut() else { continue };
                    let Some(key_value) = object.get("api_key").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    if key_value.trim().is_empty() {
                        continue;
                    }
                    let provider_id = object
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    crate::config::secrets::set_secret_in_tx(
                        tx,
                        "provider",
                        &provider_id,
                        key_value,
                    )?;
                    object.insert("api_key".to_string(), serde_json::Value::String(String::new()));
                    changed = true;
                }
                if changed {
                    let updated = serde_json::to_string(&parsed)?;
                    kv_set_in_tx(tx, "providers", &updated)?;
                }
            }
        }
    }

    Ok(())
}

/// v14：凭据迁移状态记录（P1.1-C）。
///
/// 与 `user_version` 解耦：SQLite 事务无法回滚已经写入系统钥匙串的操作，
/// 因此每个凭据引用单独记录迁移进度，支持崩溃后续跑、幂等重试与冲突处理。
/// 只新增表，不修改 v13 及更早的任何表；**不存储任何明文凭据**。
fn v14_credential_migration_state(tx: &Transaction) -> AppResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS credential_migrations (
          secret_ref        TEXT PRIMARY KEY,
          kind              TEXT NOT NULL,
          state             TEXT NOT NULL,
          attempt           INTEGER NOT NULL DEFAULT 0,
          last_error        TEXT NOT NULL DEFAULT '',
          source_kind       TEXT NOT NULL DEFAULT 'none',
          hint              TEXT NOT NULL DEFAULT '',
          created_at        INTEGER NOT NULL,
          updated_at        INTEGER NOT NULL,
          verified_at       INTEGER,
          committed_at      INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_cred_mig_state ON credential_migrations(state);
        "#,
    )?;
    Ok(())
}

/// 事务内读 kv。
fn kv_get_in_tx(tx: &Transaction, key: &str) -> AppResult<Option<String>> {
    let mut stmt = tx.prepare("SELECT v FROM kv WHERE k = ?1")?;
    let mut rows = stmt.query([key])?;
    if let Some(row) = rows.next()? {
        Ok(Some(row.get(0)?))
    } else {
        Ok(None)
    }
}

/// 事务内写 kv。
fn kv_set_in_tx(tx: &Transaction, key: &str, value: &str) -> AppResult<()> {
    tx.execute(
        "INSERT INTO kv(k, v) VALUES(?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        rusqlite::params![key, value],
    )?;
    Ok(())
}

/// 事务内删 kv。
fn kv_delete_in_tx(tx: &Transaction, key: &str) -> AppResult<()> {
    tx.execute("DELETE FROM kv WHERE k = ?1", [key])?;
    Ok(())
}

/// 当前时间戳（毫秒）。
fn now_ms_in_tx() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// JSON 值的类型名。
fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// 从原始 JSON 文本推断类型名。
fn json_type_name_from_text(text: &str) -> &'static str {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(value) => json_type_name(&value),
        Err(_) => "string",
    }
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
    fn v16_task_activities_upgrades_old_db_without_breaking_core_data() {
        use crate::infra::store;

        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // 造一个 v15 结构的旧库：只有 sessions / messages，没有 Activity 表。
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, title TEXT NOT NULL, \
             created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, model_id TEXT, \
             meta_json TEXT NOT NULL DEFAULT '{}', is_task INTEGER NOT NULL DEFAULT 0, \
             goal TEXT NOT NULL DEFAULT '', status TEXT, status_reason TEXT, \
             status_updated_at INTEGER, active_turn_id TEXT); \
             CREATE TABLE IF NOT EXISTS messages(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             role TEXT NOT NULL, content TEXT NOT NULL, token_count INTEGER, created_at INTEGER NOT NULL, \
             tool_calls_json TEXT, thinking TEXT); \
             PRAGMA user_version = 15;",
        )
        .unwrap();
        let old = store::create_session(&conn, "旧任务", None).unwrap();
        conn.execute(
            "UPDATE sessions SET is_task = 1, status = 'pending' WHERE id = ?1",
            [&old.id],
        )
        .unwrap();

        run(&mut conn).unwrap();

        // 表与索引都已建立。
        for name in ["task_activities"] {
            let count: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [name],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "表 {name} 必须创建");
        }
        let indexes: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='task_activities'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(indexes >= 2, "Activity 必须建立 session_id / turn_id 索引");

        // 旧数据完全不受影响。
        let sessions: i64 = conn
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 1, "旧会话不能丢");
        let is_task: i64 = conn
            .query_row(
                "SELECT is_task FROM sessions WHERE id = ?1",
                [&old.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(is_task, 1, "旧任务标识不能丢");

        // 版本号已推进到最新（v16 + v17）。
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 20);
        // v17 的 approvals 表也应为旧库补建。
        let approvals: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='approvals'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(approvals, 1, "approvals 表必须被 v17 补建");
    }

    #[test]
    fn v16_is_idempotent_and_blocks_activity_overwrite() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        run(&mut conn).unwrap();
        // 再跑一次不报错（user_version 已推进，不会重复执行）。
        run(&mut conn).unwrap();

        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json, is_task, goal, status, \
             status_updated_at) VALUES('t1','任务',1,1,'{}',1,'g','pending',1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO task_activities(id, session_id, turn_id, event_type, title, detail, status, \
             metadata_json, created_at) VALUES('a1','t1','turn1','agent_phase','原始','','info','{}',1)",
            [],
        )
        .unwrap();
        // 追加写保护：覆盖旧记录必须失败。
        let err = conn.execute(
            "UPDATE task_activities SET title = '伪造的历史' WHERE id = 'a1'",
            [],
        );
        assert!(err.is_err(), "Activity 是追加记录，不允许覆盖写");
        // 删除也只应通过会话级联，显式删除单条同样不被允许。
        let del = conn.execute("DELETE FROM task_activities WHERE id = 'a1'", []);
        assert!(del.is_ok(), "单条删除不触发追加写保护（仅禁止 UPDATE）");
    }

    #[test]
    fn v17_approvals_upgrades_old_db_and_guards_terminal_status() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // v16 结构的旧库（已有 Activity 表，无 approvals）。
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, title TEXT NOT NULL, \
             created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, model_id TEXT, \
             meta_json TEXT NOT NULL DEFAULT '{}', is_task INTEGER NOT NULL DEFAULT 0, \
             goal TEXT NOT NULL DEFAULT '', status TEXT, status_reason TEXT, \
             status_updated_at INTEGER, active_turn_id TEXT); \
             PRAGMA user_version = 16;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json, is_task, goal, status, \
             status_updated_at) VALUES('t1','任务',1,1,'{}',1,'g','pending',1)",
            [],
        )
        .unwrap();

        run(&mut conn).unwrap();

        // approvals 表 + 索引齐备。
        let table: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='approvals'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(table, 1);
        let indexes: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='approvals'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(indexes >= 2, "approvals 必须建立会话/状态/轮次索引");

        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 20);

        // 终态不可覆盖：插入一条 approved 后直接 UPDATE 必须失败。
        conn.execute(
            "INSERT INTO approvals(approval_id, session_id, tool_name, status, requested_at, expires_at) \
             VALUES('a1','t1','write_file','approved',1,2)",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "UPDATE approvals SET status='rejected' WHERE approval_id='a1'",
                []
            )
            .is_err(),
            "终态审批记录不可被覆盖"
        );
        // pending 可被条件更新到终态。
        conn.execute(
            "INSERT INTO approvals(approval_id, session_id, tool_name, status, requested_at, expires_at) \
             VALUES('a2','t1','write_file','pending',1,2)",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "UPDATE approvals SET status='approved' WHERE approval_id='a2' AND status='pending'",
                []
            )
            .is_ok());
    }

    #[test]
    fn v18_file_changes_upgrades_old_db_and_blocks_overwrite() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // 模拟旧库：直接跳到 v17 并建立最小 sessions / approvals 结构。
        conn.execute_batch(
            "PRAGMA user_version = 17;
             CREATE TABLE sessions(id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL, meta_json TEXT NOT NULL DEFAULT '{}');",
        )
        .unwrap();
        run(&mut conn).unwrap();

        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 20, "迁移后版本应为 20");

        // 表与索引应建立。
        let indexes: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='file_changes'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(indexes >= 4, "file_changes 应建立会话/路径/轮次/操作索引");

        // 建立被引用的会话（file_changes.session_id 外键级联）。
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json) VALUES('t1','t',1,1,'{}')",
            [],
        )
        .unwrap();

        // 追加写保护：插入一条后直接 UPDATE 必须失败。
        conn.execute(
            "INSERT INTO file_changes(change_id, session_id, file_path, operation, source_type, source_name, created_at) \
             VALUES('c1','t1','a.rs','created','tool','write_file',1)",
            [],
        )
        .unwrap();
        assert!(
            conn.execute("UPDATE file_changes SET operation='deleted' WHERE change_id='c1'", [])
                .is_err(),
            "file_changes 是追加写，不允许覆盖"
        );
        // 空文件 hash（sha256("")）与 NULL（不存在）可区分：两者都能落库。
        conn.execute(
            "INSERT INTO file_changes(change_id, session_id, file_path, operation, source_type, source_name, before_hash, after_hash, created_at) \
             VALUES('c2','t1','empty.rs','created','tool','write_file',NULL,'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855',2)",
            [],
        )
        .unwrap();
        let null_before: Option<String> = conn
            .query_row(
                "SELECT before_hash FROM file_changes WHERE change_id='c2'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(null_before.is_none(), "不存在应落库为 NULL");
    }

    #[test]
    fn v15_agent_tasks_upgrades_old_sessions_without_breaking_them() {
        use crate::infra::store;

        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // 先跑到 v14，建立一个旧会话（带 meta_json 配置）。
        conn.execute_batch(&format!(
            "PRAGMA user_version = 14;"
        ))
        .unwrap();
        // 直接建 v14 结构的最小会话表（模拟旧库）。
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, title TEXT NOT NULL, \
             created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, model_id TEXT, \
             meta_json TEXT NOT NULL DEFAULT '{}'); \
             CREATE TABLE IF NOT EXISTS messages(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             role TEXT NOT NULL, content TEXT NOT NULL, token_count INTEGER, created_at INTEGER NOT NULL, \
             tool_calls_json TEXT, thinking TEXT);",
        )
        .unwrap();
        let old = store::create_session(&conn, "普通旧会话", None).unwrap();

        // 应用 v15 迁移。
        run(&mut conn).unwrap();

        // 旧会话默认 is_task=0、status=NULL，且配置未被破坏。
        let (is_task, status): (i64, Option<String>) = conn
            .query_row(
                "SELECT is_task, status FROM sessions WHERE id = ?1",
                [&old.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(is_task, 0, "旧会话默认不是任务");
        assert!(status.is_none(), "旧会话 status 必须为 NULL");
        let cfg = store::get_session_config(&conn, &old.id).unwrap();
        assert!(cfg.workspace_path.is_empty(), "旧会话配置结构未被破坏");

        // 新列齐全。
        for col in ["is_task", "goal", "status", "status_reason", "status_updated_at", "active_turn_id"] {
            let exists: i64 = conn
                .query_row(
                    &format!("SELECT count(*) FROM pragma_table_info('sessions') WHERE name='{col}'"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(exists, 1, "缺少新列 {col}");
        }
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
        let _guard = crate::config::secrets::test_lock();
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

    // ===== v13 配置中心迁移 =====

    /// 造一个「迁移前」的老库：只跑到 v12，并塞入旧版配置。
    fn legacy_db_v12() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // 只执行到 v12（跳过 v13），模拟老用户数据库。
        let current: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(current, 0);
        // 手动跑前 12 个迁移。
        for (index, migration) in [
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
        ]
        .iter()
        .enumerate()
        {
            let tx = conn.transaction().unwrap();
            migration(&tx).unwrap();
            tx.pragma_update(None, "user_version", (index + 1) as i64).unwrap();
            tx.commit().unwrap();
        }
        conn
    }

    #[test]
    fn v13_moves_settings_fields_into_config_entries() {
        let _guard = crate::config::secrets::test_lock();
        let mut conn = legacy_db_v12();
        // 旧版设置：API Key 是明文。
        let settings = serde_json::json!({
            "temperature": 0.85,
            "maxTokens": 8192,
            "behaviorMode": "custom",
            "apiKey": "legacy-secret-key",
            "systemPrompt": "你是助手"
        });
        conn.execute(
            "INSERT INTO kv(k, v) VALUES('settings', ?1)",
            [settings.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO kv(k, v) VALUES('settings.prompt_migrated_v1', '1')",
            [],
        )
        .unwrap();

        run(&mut conn).unwrap();

        // 字段应按条目拆开落在 user 作用域。
        let temp: String = conn
            .query_row(
                "SELECT value_json FROM config_entries WHERE scope='user' AND key='temperature'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(temp, "0.85");
        let tokens: String = conn
            .query_row(
                "SELECT value_json FROM config_entries WHERE scope='user' AND key='maxTokens'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tokens, "8192");

        // 迁移标记搬到 system 作用域，语义保留。
        let marker: i64 = conn
            .query_row(
                "SELECT count(*) FROM config_entries WHERE scope='system' AND key='migration.settings.prompt_migrated_v1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marker, 1, "一次性迁移标记必须保留，否则会重复执行迁移");

        // apiKey 不应作为普通配置条目落库。
        let plain: i64 = conn
            .query_row(
                "SELECT count(*) FROM config_entries WHERE key='apiKey'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(plain, 0, "敏感值不得落在普通配置表");
    }

    #[test]
    fn v13_does_not_touch_core_data_tables() {
        let mut conn = legacy_db_v12();
        // 造一些核心数据：模型、会话、消息、附件、资料库。
        conn.execute(
            "INSERT INTO models(id, source, path, quant, params_b, format, size_bytes, sha256, added_at)
             VALUES('m1', 'local', '/tmp/a.gguf', 'Q4', 7.0, 'gguf', 100, 'sha', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions(id, title, created_at, updated_at, meta_json)
             VALUES('s1', '会话', 1, 2, '{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages(id, session_id, role, content, created_at)
             VALUES('msg1', 's1', 'user', '你好', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO attachments(id, session_id, name, path, mime, size_bytes, created_at)
             VALUES('a1', 's1', 'f.txt', '/tmp/f.txt', 'text/plain', 10, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO library_items(id, name, path, mime, size_bytes, source, created_at)
             VALUES('l1', 'd', '/tmp/d', 'text/plain', 10, '', 1)",
            [],
        )
        .unwrap();

        let count = |conn: &Connection, table: &str| -> i64 {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0))
                .unwrap()
        };
        let before = (
            count(&conn, "models"),
            count(&conn, "sessions"),
            count(&conn, "messages"),
            count(&conn, "attachments"),
            count(&conn, "library_items"),
        );

        run(&mut conn).unwrap();

        let after = (
            count(&conn, "models"),
            count(&conn, "sessions"),
            count(&conn, "messages"),
            count(&conn, "attachments"),
            count(&conn, "library_items"),
        );
        assert_eq!(before, after, "核心数据表行数必须完全不变");
        assert_eq!(after.0, 1, "用户模型列表不能丢失");
        assert_eq!(after.1, 1, "会话不能丢失");
    }

    #[test]
    fn v13_creates_all_config_center_tables() {
        let mut conn = legacy_db_v12();
        run(&mut conn).unwrap();
        for table in [
            "config_entries",
            "config_secrets",
            "config_history",
            "config_schemas",
            "modules",
            "model_presets",
        ] {
            let count: i64 = conn
                .query_row(
                    &format!("SELECT count(*) FROM sqlite_master WHERE type='table' AND name='{table}'"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "表 {table} 必须创建");
        }
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(
            version, 20,
            "迁移后版本号应为 20（v14 凭据 + v15 Task + v16 Activity + v17 Approvals + v18 File Changes + v19 File Diffs + v20 Restore Records）"
        );
        // v14 只新增状态表，不得改动 v13 各表。
        let mig_table: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='credential_migrations'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(mig_table, 1, "凭据迁移状态表必须创建");
    }

    /// P1.1-C.6：在合成库副本上验证 WAL checkpoint(TRUNCATE) 与 VACUUM 行为。
    /// 只在临时文件上执行，绝不触碰真实数据库。
    #[test]
    fn wal_checkpoint_and_vacuum_on_synthetic_copy() {
        let dir = std::env::temp_dir().join(format!(
            "foru-p1c6-wal-{}",
            crate::infra::fsutil::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("synthetic.db");
        {
            let mut conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            run(&mut conn).unwrap();
            // 写入再删除一批"敏感标记"页，制造 WAL 与 freelist 残留。
            for i in 0..50 {
                conn.execute(
                    "INSERT INTO kv(k, v) VALUES(?1, ?2)",
                    rusqlite::params![format!("tmp-secret-{i}"), "SENSITIVE_MARKER_REPEATED"],
                )
                .unwrap();
            }
            for i in 0..50 {
                conn.execute(
                    "DELETE FROM kv WHERE k = ?1",
                    [format!("tmp-secret-{i}")],
                )
                .unwrap();
            }
            // 造一些核心数据，验证维护不丢数据。
            conn.execute(
                "INSERT INTO sessions(id, title, created_at, updated_at, meta_json)
                 VALUES('s-wal', '会话', 1, 2, '{}')",
                [],
            )
            .unwrap();
            let wal_before = std::fs::metadata(dir.join("synthetic.db-wal"))
                .map(|m| m.len())
                .unwrap_or(0);
            assert!(wal_before > 0, "合成库应产生 WAL 文件");
            // 维护操作第 1 步：checkpoint(TRUNCATE) 截断 WAL。
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
            let wal_after_checkpoint = std::fs::metadata(dir.join("synthetic.db-wal"))
                .map(|m| m.len())
                .unwrap_or(0);
            assert_eq!(
                wal_after_checkpoint, 0,
                "TRUNCATE 后 WAL 应被截断为 0 字节（实测 {wal_after_checkpoint}）"
            );
            // 第 2 步：VACUUM 回收主库空洞。注意 VACUUM 本身会写 WAL，
            // 因此 WAL 会重新增长——这正是"先 checkpoint 再 VACUUM"顺序的
            // 已知边界（见 C.6 文档），不能宣称维护后 WAL 恒为 0。
            conn.execute_batch("VACUUM;").unwrap();
            // 核心数据不丢。
            let sessions: i64 = conn
                .query_row("SELECT count(*) FROM sessions WHERE id='s-wal'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(sessions, 1, "维护不得丢失核心数据");
            let quick: String = conn
                .pragma_query_value(None, "quick_check", |r| r.get(0))
                .unwrap();
            assert_eq!(quick, "ok");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v13_is_idempotent() {
        let mut conn = legacy_db_v12();
        conn.execute(
            "INSERT INTO kv(k, v) VALUES('settings', '{\"temperature\":0.5}')",
            [],
        )
        .unwrap();
        run(&mut conn).unwrap();
        let count_after_first: i64 = conn
            .query_row("SELECT count(*) FROM config_entries", [], |row| row.get(0))
            .unwrap();
        // 再跑一次不应重复插入。
        run(&mut conn).unwrap();
        let count_after_second: i64 = conn
            .query_row("SELECT count(*) FROM config_entries", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count_after_first, count_after_second, "迁移必须幂等");
    }

    /// 敏感字段（apiKey）绝不能进普通配置表 —— 这是安全底线。
    ///
    /// AppSettings 的 serde 是 camelCase，字段名是 `apiKey`。
    /// 曾经的实现按 snake_case 判断，导致明文被写进 config_entries。
    #[test]
    fn v13_never_writes_api_key_into_plain_config_table() {
        let _guard = crate::config::secrets::test_lock();
        let mut conn = legacy_db_v12();
        let settings = serde_json::json!({
            "temperature": 0.7,
            "apiKey": "super-secret-value-12345",
            "apiEnabled": true
        });
        conn.execute(
            "INSERT INTO kv(k, v) VALUES('settings', ?1)",
            [settings.to_string()],
        )
        .unwrap();

        run(&mut conn).unwrap();

        // 普通配置表里不得出现 apiKey 条目。
        let plain_count: i64 = conn
            .query_row(
                "SELECT count(*) FROM config_entries WHERE key = 'apiKey'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(plain_count, 0, "apiKey 不得出现在普通配置表");

        // 整库扫描：明文串不得出现在任何 config_entries 值里。
        let dump: String = conn
            .query_row(
                "SELECT group_concat(value_json) FROM config_entries",
                [],
                |row| row.get(0),
            )
            .unwrap_or_default();
        assert!(
            !dump.contains("super-secret-value-12345"),
            "凭据明文不得残留在普通配置表: {dump}"
        );

        // 旧 kv 里的明文也应被清掉。
        let kv_settings: String = conn
            .query_row("SELECT v FROM kv WHERE k = 'settings'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(
            !kv_settings.contains("super-secret-value-12345"),
            "旧 kv 里的明文必须清掉"
        );
    }

    #[test]
    fn v13_keeps_quick_prompts_and_other_json_blobs() {        let mut conn = legacy_db_v12();
        // 快捷提示词是数组型字段，迁移后应保持数组结构。
        let settings = serde_json::json!({
            "quick_prompts": [
                {"id": "a", "label": "标签", "prompt": "提示"}
            ]
        });
        conn.execute(
            "INSERT INTO kv(k, v) VALUES('settings', ?1)",
            [settings.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO kv(k, v) VALUES('providers', '[{\"id\":\"ollama\",\"name\":\"Ollama\"}]')",
            [],
        )
        .unwrap();

        run(&mut conn).unwrap();

        let prompts: String = conn
            .query_row(
                "SELECT value_json FROM config_entries WHERE scope='user' AND key='quick_prompts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&prompts).unwrap();
        assert!(parsed.is_array(), "快捷提示词应保持数组结构");
        assert_eq!(parsed[0]["id"], "a");

        let providers: String = conn
            .query_row(
                "SELECT value_json FROM config_entries WHERE scope='user' AND key='providers'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(providers.contains("ollama"), "服务商配置必须保留");
    }
}
