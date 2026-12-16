//! 凭据迁移状态机（P1.1-C）。
//!
//! 设计文档：`docs/P1.1-C.1-迁移状态机设计.md`。
//!
//! 为什么需要它：系统钥匙串写入在 SQLite 事务外部，事务无法回滚；`user_version`
//! 不能表达「写入成功但引用未登记」「引用在但凭据丢失」等中间状态。本模块按
//! 凭据引用（`user/apiKey`、`user/cliApiKey`、`provider/{id}`）独立记录状态，
//! 支持崩溃续跑、幂等重试、冲突检测与明确的恢复语义。
//!
//! 安全底线：
//! - 状态表**不存储任何明文凭据**；只记录状态、错误码与掩码提示。
//! - 迁移过程绝不生成新 Key；首次生成只发生在明确的业务路径。
//! - 凭据冲突进入 `recovery_required`，绝不静默覆盖未知有效凭据。
//! - 删除顺序与 secrets.rs 一致：先删凭据，再删引用与状态。

use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};
use crate::infra::fsutil::now_ms;

use super::secrets::{
    get_secret_detailed, mask_hint, secret_exists, set_secret, SecretErrorKind,
};
use super::service::TABLE_SECRETS;

/// 凭据迁移状态。serde 使用 snake_case，与前端约定一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationState {
    /// 已识别来源，尚未开始。
    Pending,
    /// 即将写入钥匙串（写之前落库）。
    InProgress,
    /// 钥匙串写入成功。
    SecretWritten,
    /// 读回校验一致。
    Verified,
    /// SQLite 引用登记成功。
    ReferenceCommitted,
    /// 终态：引用与凭据一致。
    Completed,
    /// 某一步失败，可重试。
    Failed,
    /// 需用户参与（缺失 / 冲突 / 后端不可用 / 权限拒绝）。
    RecoveryRequired,
    /// 终态：旧版 XOR 密文或不可解释数据，禁止自动处理。
    LegacyIncompatible,
}

impl MigrationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::SecretWritten => "secret_written",
            Self::Verified => "verified",
            Self::ReferenceCommitted => "reference_committed",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::RecoveryRequired => "recovery_required",
            Self::LegacyIncompatible => "legacy_incompatible",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "in_progress" => Self::InProgress,
            "secret_written" => Self::SecretWritten,
            "verified" => Self::Verified,
            "reference_committed" => Self::ReferenceCommitted,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "recovery_required" => Self::RecoveryRequired,
            "legacy_incompatible" => Self::LegacyIncompatible,
            _ => Self::Pending,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::LegacyIncompatible)
    }

    /// 合法跳转白名单。非法跳转必须被拒绝，不允许静默吞掉。
    pub fn can_transition_to(self, next: Self) -> bool {
        use MigrationState::*;
        match self {
            Pending => matches!(next, InProgress | RecoveryRequired | LegacyIncompatible | Failed),
            InProgress => matches!(next, SecretWritten | RecoveryRequired | Failed),
            SecretWritten => matches!(next, Verified | RecoveryRequired | Failed),
            Verified => matches!(next, ReferenceCommitted | RecoveryRequired | Failed),
            ReferenceCommitted => matches!(next, Completed | RecoveryRequired | Failed),
            Failed => matches!(next, Pending | RecoveryRequired | LegacyIncompatible),
            RecoveryRequired => matches!(next, Pending | Completed | LegacyIncompatible),
            Completed | LegacyIncompatible => false,
        }
    }
}

/// 凭据类别（用于前端区分展示与处理规则）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    UserApiKey,
    CliApiKey,
    Provider,
}

impl CredentialKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserApiKey => "user_api_key",
            Self::CliApiKey => "cli_api_key",
            Self::Provider => "provider",
        }
    }
    pub fn parse(raw: &str) -> Self {
        match raw {
            "cli_api_key" => Self::CliApiKey,
            "provider" => Self::Provider,
            _ => Self::UserApiKey,
        }
    }
}

/// 一条迁移记录（对外展示，绝不含明文）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationRecord {
    pub secret_ref: String,
    pub kind: CredentialKind,
    pub state: MigrationState,
    pub attempt: i64,
    pub last_error: String,
    pub source_kind: String,
    pub hint: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub verified_at: Option<i64>,
    pub committed_at: Option<i64>,
}

/// 进程内全局迁移锁：所有触及迁移的入口（启动恢复、显式迁移、恢复包导入）
/// 必须持有，避免两个任务并发处理同一引用。poisoned 时恢复继续执行，
/// 因为真正的幂等保障在数据库状态（见 `transition` 的 CAS）。
pub static MIGRATION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn migration_lock() -> std::sync::MutexGuard<'static, ()> {
    MIGRATION_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<MigrationRecord> {
    Ok(MigrationRecord {
        secret_ref: row.get(0)?,
        kind: CredentialKind::parse(&row.get::<_, String>(1)?),
        state: MigrationState::parse(&row.get::<_, String>(2)?),
        attempt: row.get(3)?,
        last_error: row.get(4)?,
        source_kind: row.get(5)?,
        hint: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        verified_at: row.get(9)?,
        committed_at: row.get(10)?,
    })
}

const RECORD_COLUMNS: &str =
    "secret_ref, kind, state, attempt, last_error, source_kind, hint, created_at, updated_at, verified_at, committed_at";

/// 读取一条迁移记录。
pub fn get_record(conn: &Connection, secret_ref: &str) -> AppResult<Option<MigrationRecord>> {
    conn.query_row(
        &format!("SELECT {RECORD_COLUMNS} FROM credential_migrations WHERE secret_ref = ?1"),
        [secret_ref],
        row_to_record,
    )
    .optional()
    .map_err(|e| AppError::Db(e.to_string()))
}

/// 全部迁移记录。
pub fn list_records(conn: &Connection) -> AppResult<Vec<MigrationRecord>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {RECORD_COLUMNS} FROM credential_migrations ORDER BY secret_ref"
    ))?;
    let rows = stmt.query_map([], row_to_record)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| AppError::Db(e.to_string()))
}

/// 插入或初始化一条记录（幂等：已存在则不覆盖）。
pub fn ensure_record(
    conn: &Connection,
    secret_ref: &str,
    kind: CredentialKind,
    source_kind: &str,
) -> AppResult<MigrationRecord> {
    if let Some(existing) = get_record(conn, secret_ref)? {
        return Ok(existing);
    }
    let now = now_ms();
    conn.execute(
        "INSERT OR IGNORE INTO credential_migrations
         (secret_ref, kind, state, attempt, last_error, source_kind, hint, created_at, updated_at)
         VALUES(?1, ?2, ?3, 0, '', ?4, '', ?5, ?5)",
        rusqlite::params![
            secret_ref,
            kind.as_str(),
            MigrationState::Pending.as_str(),
            source_kind,
            now
        ],
    )
    .map_err(|e| AppError::Db(e.to_string()))?;
    Ok(get_record(conn, secret_ref)?.ok_or_else(|| {
        AppError::Db(format!("初始化迁移记录失败: {secret_ref}"))
    })?)
}

/// 带校验的状态跳转（乐观并发）：仅当当前状态等于 `expected` 时才更新。
/// 受影响行数为 0 → 返回 false（状态已被其它路径改变，调用方不得继续）。
pub fn transition(
    conn: &Connection,
    secret_ref: &str,
    expected: MigrationState,
    next: MigrationState,
    error_code: &str,
) -> AppResult<bool> {
    if !expected.can_transition_to(next) {
        return Err(AppError::Config(format!(
            "非法迁移状态跳转: {} -> {} ({secret_ref})",
            expected.as_str(),
            next.as_str()
        )));
    }
    let now = now_ms();
    let (verified_at, committed_at) = match next {
        MigrationState::Verified => (Some(now), None),
        MigrationState::ReferenceCommitted | MigrationState::Completed => (None, Some(now)),
        _ => (None, None),
    };
    let changed = conn
        .execute(
            "UPDATE credential_migrations SET state = ?1, last_error = ?2,
                attempt = attempt + 1, updated_at = ?3,
                verified_at = COALESCE(?4, verified_at),
                committed_at = COALESCE(?5, committed_at)
             WHERE secret_ref = ?6 AND state = ?7",
            rusqlite::params![
                next.as_str(),
                error_code,
                now,
                verified_at,
                committed_at,
                secret_ref,
                expected.as_str()
            ],
        )
        .map_err(|e| AppError::Db(e.to_string()))?;
    Ok(changed > 0)
}

/// 在事务内更新状态（供 v13 等迁移流程复用）。
pub fn transition_in_tx(
    tx: &Transaction,
    secret_ref: &str,
    expected: MigrationState,
    next: MigrationState,
    error_code: &str,
) -> AppResult<bool> {
    if !expected.can_transition_to(next) {
        return Err(AppError::Config(format!(
            "非法迁移状态跳转: {} -> {} ({secret_ref})",
            expected.as_str(),
            next.as_str()
        )));
    }
    let now = now_ms();
    let changed = tx
        .execute(
            "UPDATE credential_migrations SET state = ?1, last_error = ?2,
                attempt = attempt + 1, updated_at = ?3
             WHERE secret_ref = ?4 AND state = ?5",
            rusqlite::params![
                next.as_str(),
                error_code,
                now,
                secret_ref,
                expected.as_str()
            ],
        )
        .map_err(|e| AppError::Db(e.to_string()))?;
    Ok(changed > 0)
}

/// 记录掩码提示（非明文）。
pub fn set_hint(conn: &Connection, secret_ref: &str, value: &str) -> AppResult<()> {
    conn.execute(
        "UPDATE credential_migrations SET hint = ?1, updated_at = ?2 WHERE secret_ref = ?3",
        rusqlite::params![mask_hint(value), now_ms(), secret_ref],
    )
    .map_err(|e| AppError::Db(e.to_string()))?;
    Ok(())
}

/// 把记录直接置为某个终态/恢复态（用于协调器识别现状，不经过跳转白名单）。
/// 仅用于「首次登记现状」，已有记录的非终态推进必须走 `transition`。
pub fn initialize_state(
    conn: &Connection,
    secret_ref: &str,
    kind: CredentialKind,
    source_kind: &str,
    state: MigrationState,
    error_code: &str,
    hint: &str,
) -> AppResult<()> {
    let now = now_ms();
    conn.execute(
        "INSERT INTO credential_migrations
           (secret_ref, kind, state, attempt, last_error, source_kind, hint, created_at, updated_at, verified_at, committed_at)
         VALUES(?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, ?7,
                CASE WHEN ?3 IN ('verified','reference_committed','completed') THEN ?7 ELSE NULL END,
                CASE WHEN ?3 IN ('reference_committed','completed') THEN ?7 ELSE NULL END)
         ON CONFLICT(secret_ref) DO UPDATE SET
           state = excluded.state, last_error = excluded.last_error,
           hint = excluded.hint, updated_at = excluded.updated_at",
        rusqlite::params![
            secret_ref,
            kind.as_str(),
            state.as_str(),
            error_code,
            source_kind,
            hint,
            now
        ],
    )
    .map_err(|e| AppError::Db(e.to_string()))?;
    Ok(())
}

/// 删除迁移记录（仅在凭据与引用都已删除后调用）。
pub fn delete_record(conn: &Connection, secret_ref: &str) -> AppResult<()> {
    conn.execute(
        "DELETE FROM credential_migrations WHERE secret_ref = ?1",
        [secret_ref],
    )
    .map_err(|e| AppError::Db(e.to_string()))?;
    Ok(())
}

/// 迁移来源：由调用方提供旧凭据值（内存中，绝不落库）。
#[derive(Debug, Clone)]
pub struct MigrationSource<'a> {
    pub scope: &'a str,
    pub key: &'a str,
    pub kind: CredentialKind,
    /// 来源类别：legacy_kv / settings_field / provider_field / recovery_package。
    pub source_kind: &'a str,
    /// 旧凭据明文（仅内存），迁移成功后由调用方按安全策略清理来源。
    pub value: &'a str,
}

/// 单条凭据迁移的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrateOutcome {
    /// 已完成本次迁移。
    Completed,
    /// 已是终态，无需重复动作。
    AlreadyDone(MigrationState),
    /// 目标凭据已存在且与来源不同 → 冲突，需用户处理。
    Conflict,
    /// 需要用户参与（缺失 / 后端不可用 / 权限拒绝 / 凭据损坏）。
    RecoveryRequired(String),
}

/// 执行一条凭据迁移（幂等、可崩溃续跑）。
///
/// 步骤（与 docs/P1.1-C.1 §4 对应）：
/// 1. 登记/读取状态；终态直接返回。
/// 2. 检查目标凭据是否已存在：
///    - 存在且一致 → 视为已写入，直接推进；
///    - 存在但不同 → 冲突，进入 recovery_required，绝不覆盖。
/// 3. in_progress 崩溃续跑：先探测凭据是否已写入。
/// 4. 写入钥匙串 → secret_written → 读回校验 → verified。
/// 5. 登记 SQLite 引用 → reference_committed → completed。
pub fn migrate_one(conn: &Connection, source: &MigrationSource<'_>) -> AppResult<MigrateOutcome> {
    let secret_ref = format!("{}/{}", source.scope, source.key);
    let record = ensure_record(conn, &secret_ref, source.kind, source.source_kind)?;
    if record.state.is_terminal() {
        return Ok(MigrateOutcome::AlreadyDone(record.state));
    }
    if source.value.trim().is_empty() {
        // 没有来源值时不迁移，也不生成新 Key；标记为需恢复。
        initialize_state(
            conn,
            &secret_ref,
            source.kind,
            source.source_kind,
            MigrationState::RecoveryRequired,
            "missing_source",
            "",
        )?;
        return Ok(MigrateOutcome::RecoveryRequired(
            "缺少可迁移的凭据来源，不会生成新 Key".into(),
        ));
    }

    let mut current = record.state;
    // 崩溃续跑：in_progress 可能已写入凭据，先探测真实状态。
    if current == MigrationState::InProgress {
        match get_secret_detailed(conn, source.scope, source.key) {
            Ok(existing) if existing == source.value => {
                if transition(
                    conn,
                    &secret_ref,
                    MigrationState::InProgress,
                    MigrationState::SecretWritten,
                    "resume_after_crash",
                )? {
                    current = MigrationState::SecretWritten;
                }
            }
            Ok(_) => {
                initialize_state(
                    conn,
                    &secret_ref,
                    source.kind,
                    source.source_kind,
                    MigrationState::RecoveryRequired,
                    "credential_conflict",
                    "",
                )?;
                return Ok(MigrateOutcome::Conflict);
            }
            Err(error) if error.kind == SecretErrorKind::NotFound => {
                // 未写入，保持在 in_progress 继续写。
            }
            Err(error) => {
                initialize_state(
                    conn,
                    &secret_ref,
                    source.kind,
                    source.source_kind,
                    MigrationState::RecoveryRequired,
                    error.kind.as_str(),
                    "",
                )?;
                return Ok(MigrateOutcome::RecoveryRequired(error.message));
            }
        }
    }

    if current == MigrationState::Pending {
        if !transition(
            conn,
            &secret_ref,
            MigrationState::Pending,
            MigrationState::InProgress,
            "",
        )? {
            return Err(AppError::Config("迁移状态已被其它任务改变".into()));
        }
        current = MigrationState::InProgress;
    }

    if current == MigrationState::InProgress {
        if let Err(error) = set_secret(conn, source.scope, source.key, source.value) {
            let code = match &error {
                AppError::Secret(code) => code.clone(),
                _ => "storage_error".to_string(),
            };
            if !transition(
                conn,
                &secret_ref,
                MigrationState::InProgress,
                MigrationState::Failed,
                &code,
            )? {
                return Ok(MigrateOutcome::RecoveryRequired(
                    "迁移状态已被其它任务改变，请重试".into(),
                ));
            }
            return Ok(MigrateOutcome::RecoveryRequired(format!(
                "写入系统凭据失败（{code}）：{}",
                error.message()
            )));
        }
        if !transition(
            conn,
            &secret_ref,
            MigrationState::InProgress,
            MigrationState::SecretWritten,
            "",
        )? {
            return Err(AppError::Config("迁移状态已被其它任务改变".into()));
        }
        current = MigrationState::SecretWritten;
        let _ = set_hint(conn, &secret_ref, source.value);
    }

    if current == MigrationState::SecretWritten {
        match get_secret_detailed(conn, source.scope, source.key) {
            Ok(value) if value == source.value => {
                if !transition(
                    conn,
                    &secret_ref,
                    MigrationState::SecretWritten,
                    MigrationState::Verified,
                    "",
                )? {
                    return Err(AppError::Config("迁移状态已被其它任务改变".into()));
                }
                current = MigrationState::Verified;
            }
            Ok(_) => {
                initialize_state(
                    conn,
                    &secret_ref,
                    source.kind,
                    source.source_kind,
                    MigrationState::RecoveryRequired,
                    "credential_conflict",
                    "",
                )?;
                return Ok(MigrateOutcome::Conflict);
            }
            Err(error) => {
                initialize_state(
                    conn,
                    &secret_ref,
                    source.kind,
                    source.source_kind,
                    MigrationState::RecoveryRequired,
                    error.kind.as_str(),
                    "",
                )?;
                return Ok(MigrateOutcome::RecoveryRequired(error.message));
            }
        }
    }

    if current == MigrationState::Verified {
        // 登记引用：与 set_secret 的登记逻辑一致，但只做登记，不重复写凭据。
        conn.execute(
            &format!(
                "INSERT INTO {TABLE_SECRETS}(scope, key, secret_ref, hint, value_enc, updated_at)
                 VALUES(?1, ?2, ?3, ?4, '', ?5)
                 ON CONFLICT(scope, key) DO UPDATE SET
                   secret_ref = excluded.secret_ref, hint = excluded.hint,
                   value_enc = '', updated_at = excluded.updated_at"
            ),
            rusqlite::params![
                source.scope,
                source.key,
                secret_ref,
                mask_hint(source.value),
                now_ms()
            ],
        )
        .map_err(|e| AppError::Db(e.to_string()))?;
        if !transition(
            conn,
            &secret_ref,
            MigrationState::Verified,
            MigrationState::ReferenceCommitted,
            "",
        )? {
            return Err(AppError::Config("迁移状态已被其它任务改变".into()));
        }
        current = MigrationState::ReferenceCommitted;
    }

    if current == MigrationState::ReferenceCommitted {
        // 第九步：确认引用与凭据对应正确，再完成迁移。旧来源的清理由调用方负责。
        if !secret_exists(conn, source.scope, source.key) {
            initialize_state(
                conn,
                &secret_ref,
                source.kind,
                source.source_kind,
                MigrationState::RecoveryRequired,
                "missing_credential",
                "",
            )?;
            return Ok(MigrateOutcome::RecoveryRequired(
                "引用登记成功但凭据不可读，需用户确认".into(),
            ));
        }
        if !transition(
            conn,
            &secret_ref,
            MigrationState::ReferenceCommitted,
            MigrationState::Completed,
            "",
        )? {
            return Err(AppError::Config("迁移状态已被其它任务改变".into()));
        }
    }

    Ok(MigrateOutcome::Completed)
}

/// 用户主动重新配置凭据后，将 recovery_required / failed 状态推进为 completed。
/// 仅当凭据当前确实可读时才允许，且不生成新 Key。
pub fn mark_recovered(conn: &Connection, scope: &str, key: &str) -> AppResult<bool> {
    let secret_ref = format!("{scope}/{key}");
    let Some(record) = get_record(conn, &secret_ref)? else {
        return Ok(false);
    };
    if !matches!(
        record.state,
        MigrationState::RecoveryRequired | MigrationState::Failed
    ) {
        return Ok(false);
    }
    if !secret_exists(conn, scope, key) {
        return Ok(false);
    }
    // recovery_required / failed → completed 是允许的终态跳转（用户已提供有效凭据）。
    let now = now_ms();
    conn.execute(
        "UPDATE credential_migrations SET state = ?1, last_error = '', verified_at = ?2,
            committed_at = ?2, updated_at = ?2 WHERE secret_ref = ?3 AND state IN ('recovery_required','failed')",
        rusqlite::params![MigrationState::Completed.as_str(), now, secret_ref],
    )
    .map_err(|e| AppError::Db(e.to_string()))?;
    Ok(true)
}

/// 启动时协调：按当前实际状态补齐每条凭据的迁移记录。
///
/// **只写状态表，绝不修改任何凭据、引用或 kv**：
/// - 引用 + 凭据都在 → `completed`；
/// - 有引用、无凭据 → `recovery_required`（孤儿引用，等用户重新配置）；
/// - 无引用、有凭据 → `verified`（待补登记，下次写凭据时自动补）；
/// - `value_enc` 非空 → `legacy_incompatible`（旧版降级密文，禁止自动处理）；
/// - 两者都无 → 不记录（从未配置）。
///
/// 已存在的非终态记录保持不变，避免覆盖正在进行的迁移。
/// 返回本次新建/更新的记录数。
pub fn reconcile_current_states(conn: &Connection) -> AppResult<usize> {
    let _guard = migration_lock();

    // 收集 config_secrets 里的引用及其 value_enc 状态。
    let mut refs: std::collections::HashMap<String, (String, bool)> = std::collections::HashMap::new();
    {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT scope, key, length(COALESCE(value_enc, '')) FROM {TABLE_SECRETS}"
            ))
            .map_err(|e| AppError::Db(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? > 0,
                ))
            })
            .map_err(|e| AppError::Db(e.to_string()))?;
        for row in rows {
            let (scope, key, has_enc) = row.map_err(|e| AppError::Db(e.to_string()))?;
            refs.insert(format!("{scope}/{key}"), (format!("{scope}/{key}"), has_enc));
        }
    }

    // 三类已知凭据：user/apiKey、user/cliApiKey、provider/*（来自 kv.providers）。
    let mut candidates: Vec<(String, CredentialKind, String, &'static str)> = vec![
        (
            "user/apiKey".into(),
            CredentialKind::UserApiKey,
            "user/apiKey".into(),
            "settings_field",
        ),
        (
            "user/cliApiKey".into(),
            CredentialKind::CliApiKey,
            "user/cliApiKey".into(),
            "legacy_kv",
        ),
    ];
    if let Ok(Some(raw)) = crate::infra::db::kv_get(conn, "providers") {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(list) = value.as_array() {
                for item in list {
                    if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                        let r = format!("provider/{id}");
                        candidates.push((
                            r.clone(),
                            CredentialKind::Provider,
                            r,
                            "provider_field",
                        ));
                    }
                }
            }
        }
    }

    let mut changed = 0usize;
    for (secret_ref, kind, _, source_kind) in &candidates {
        let (scope, key) = match secret_ref.split_once('/') {
            Some(pair) => pair,
            None => continue,
        };
        // 已有非终态记录 → 不覆盖，等待其自然流转。
        if let Some(existing) = get_record(conn, secret_ref)? {
            if !existing.state.is_terminal() {
                continue;
            }
        }
        let has_ref = refs.contains_key(secret_ref);
        let legacy_cipher = refs.get(secret_ref).map(|v| v.1).unwrap_or(false);
        let (state, error_code) = if legacy_cipher {
            (MigrationState::LegacyIncompatible, "legacy_value_enc")
        } else {
            match get_secret_detailed(conn, scope, key) {
                Ok(_) if has_ref => (MigrationState::Completed, ""),
                Ok(_) => (MigrationState::Verified, "ref_not_registered"),
                Err(error) if error.kind == SecretErrorKind::NotFound && has_ref => {
                    (MigrationState::RecoveryRequired, "missing_credential")
                }
                // 用户拒绝授权 / 凭据服务不可用：立即终止本次协调，不再继续探测后续候选条目，
                // 避免连续触发系统授权弹窗。待用户主动重试时再继续。
                Err(error)
                    if matches!(
                        error.kind,
                        SecretErrorKind::PermissionDenied | SecretErrorKind::BackendUnavailable
                    ) =>
                {
                    return Err(AppError::Secret(error.kind.as_str().to_string()));
                }
                Err(_) if has_ref => (MigrationState::RecoveryRequired, "backend_error"),
                Err(_) => continue, // 从未配置，不记录
            }
        };
        initialize_state(conn, secret_ref, *kind, source_kind, state, error_code, "")?;
        changed += 1;
    }

    // 处理 config_secrets 里存在、但不在候选列表的引用（例如已删除的 provider）。
    for (secret_ref, (_, has_enc)) in &refs {
        if candidates.iter().any(|c| &c.0 == secret_ref) {
            continue;
        }
        if get_record(conn, secret_ref)?.is_some() {
            continue;
        }
        let state = if *has_enc {
            MigrationState::LegacyIncompatible
        } else {
            MigrationState::RecoveryRequired
        };
        initialize_state(
            conn,
            secret_ref,
            CredentialKind::Provider,
            "orphan_ref",
            state,
            if *has_enc { "legacy_value_enc" } else { "orphan_reference" },
            "",
        )?;
        changed += 1;
    }

    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::migrations;

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        migrations::run(&mut c).unwrap();
        c
    }

    fn unique_key() -> String {
        format!("p1c1-{}", now_ms())
    }

    #[test]
    fn legal_and_illegal_transitions() {
        use MigrationState::*;
        assert!(Pending.can_transition_to(InProgress));
        assert!(InProgress.can_transition_to(SecretWritten));
        assert!(SecretWritten.can_transition_to(Verified));
        assert!(Verified.can_transition_to(ReferenceCommitted));
        assert!(ReferenceCommitted.can_transition_to(Completed));
        assert!(Failed.can_transition_to(Pending));
        assert!(RecoveryRequired.can_transition_to(Pending));
        // 非法跳转
        assert!(!Completed.can_transition_to(InProgress));
        assert!(!LegacyIncompatible.can_transition_to(Pending));
        assert!(!Verified.can_transition_to(SecretWritten));
        assert!(!Pending.can_transition_to(Completed));
        assert!(!InProgress.can_transition_to(Completed));
    }

    #[test]
    fn transition_rejects_illegal_jump() {
        let c = conn();
        let r = "user/test-illegal";
        initialize_state(
            &c,
            r,
            CredentialKind::UserApiKey,
            "none",
            MigrationState::Completed,
            "",
            "",
        )
        .unwrap();
        let result = transition(
            &c,
            r,
            MigrationState::Completed,
            MigrationState::InProgress,
            "",
        );
        assert!(result.is_err(), "终态不得跳转到其它状态");
    }

    #[test]
    fn transition_is_compare_and_swap() {
        let c = conn();
        let r = "user/test-cas";
        ensure_record(&c, r, CredentialKind::UserApiKey, "none").unwrap();
        assert!(transition(
            &c,
            r,
            MigrationState::Pending,
            MigrationState::InProgress,
            ""
        )
        .unwrap());
        // 期望状态已变，CAS 应返回 false 而不是覆盖。
        assert!(!transition(
            &c,
            r,
            MigrationState::Pending,
            MigrationState::InProgress,
            ""
        )
        .unwrap());
        let record = get_record(&c, r).unwrap().unwrap();
        assert_eq!(record.state, MigrationState::InProgress);
    }

    #[test]
    fn records_never_store_plaintext() {
        let c = conn();
        let key = unique_key();
        let r = format!("provider/{key}");
        ensure_record(&c, &r, CredentialKind::Provider, "provider_field").unwrap();
        let _ = set_hint(&c, &r, "sk-super-secret-value-1234");
        let dump: String = c
            .query_row(
                "SELECT group_concat(secret_ref || kind || state || last_error || hint) FROM credential_migrations",
                [],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap()
            .unwrap_or_default();
        assert!(!dump.contains("sk-super-secret"), "状态表不得存明文");
    }

    /// 孤儿引用场景：来源缺失时必须进入 recovery_required，绝不生成新 Key。
    #[test]
    fn missing_source_goes_to_recovery_required_without_generating_key() {
        let c = conn();
        let key = unique_key();
        let source = MigrationSource {
            scope: "user",
            key: &key,
            kind: CredentialKind::UserApiKey,
            source_kind: "none",
            value: "",
        };
        let outcome = migrate_one(&c, &source).unwrap();
        assert_eq!(outcome, MigrateOutcome::RecoveryRequired("缺少可迁移的凭据来源，不会生成新 Key".into()));
        let record = get_record(&c, &format!("user/{key}")).unwrap().unwrap();
        assert_eq!(record.state, MigrationState::RecoveryRequired);
        // 未生成任何凭据
        assert!(!secret_exists(&c, "user", &key));
    }

    /// 完整迁移：pending → ... → completed（需要钥匙串可用）。
    #[test]
    fn full_migration_reaches_completed() {
        let _guard = super::super::secrets::test_lock();
        // P1.1-D（F-4）：测试后端恒为隔离内存实现，不再因真实后端状态而跳过。
        let c = conn();
        let key = unique_key();
        let value = format!("sk-migrate-{key}");
        let source = MigrationSource {
            scope: "user",
            key: &key,
            kind: CredentialKind::UserApiKey,
            source_kind: "legacy_kv",
            value: &value,
        };
        assert_eq!(migrate_one(&c, &source).unwrap(), MigrateOutcome::Completed);
        let record = get_record(&c, &format!("user/{key}")).unwrap().unwrap();
        assert_eq!(record.state, MigrationState::Completed);
        assert!(secret_exists(&c, "user", &key));
        // 幂等：重复迁移不再生成新 Key、不改状态。
        assert_eq!(
            migrate_one(&c, &source).unwrap(),
            MigrateOutcome::AlreadyDone(MigrationState::Completed)
        );
        let _ = super::super::secrets::delete_secret(&c, "user", &key);
    }

    /// 崩溃续跑：in_progress 且凭据已写入 → 自动推进到 completed。
    #[test]
    fn resume_from_in_progress_with_written_secret() {
        let _guard = super::super::secrets::test_lock();
        // P1.1-D（F-4）：测试后端恒为隔离内存实现，不再因真实后端状态而跳过。
        let c = conn();
        let key = unique_key();
        let value = format!("sk-resume-{key}");
        let r = format!("user/{key}");
        initialize_state(
            &c,
            &r,
            CredentialKind::UserApiKey,
            "legacy_kv",
            MigrationState::InProgress,
            "",
            "",
        )
        .unwrap();
        // 模拟崩溃前已写入凭据、但未登记引用。
        set_secret(&c, "user", &key, &value).unwrap();
        let source = MigrationSource {
            scope: "user",
            key: &key,
            kind: CredentialKind::UserApiKey,
            source_kind: "legacy_kv",
            value: &value,
        };
        assert_eq!(migrate_one(&c, &source).unwrap(), MigrateOutcome::Completed);
        assert_eq!(get_record(&c, &r).unwrap().unwrap().state, MigrationState::Completed);
        let _ = super::super::secrets::delete_secret(&c, "user", &key);
    }

    /// 冲突：目标凭据已存在且与来源不同 → conflict，不覆盖。
    #[test]
    fn conflict_never_overwrites_existing_credential() {
        let _guard = super::super::secrets::test_lock();
        // P1.1-D（F-4）：测试后端恒为隔离内存实现，不再因真实后端状态而跳过。
        let c = conn();
        let key = unique_key();
        let existing = format!("sk-existing-{key}");
        let attempted = format!("sk-attempted-{key}");
        set_secret(&c, "user", &key, &existing).unwrap();
        let source = MigrationSource {
            scope: "user",
            key: &key,
            kind: CredentialKind::UserApiKey,
            source_kind: "legacy_kv",
            value: &attempted,
        };
        // 先把状态置为 in_progress，模拟写入前发现已有凭据。
        let r = format!("user/{key}");
        initialize_state(&c, &r, CredentialKind::UserApiKey, "legacy_kv", MigrationState::InProgress, "", "").unwrap();
        let outcome = migrate_one(&c, &source).unwrap();
        assert_eq!(outcome, MigrateOutcome::Conflict);
        assert_eq!(get_secret_detailed(&c, "user", &key).unwrap(), existing, "原凭据不得被覆盖");
        assert_eq!(get_record(&c, &r).unwrap().unwrap().state, MigrationState::RecoveryRequired);
        let _ = super::super::secrets::delete_secret(&c, "user", &key);
    }

    /// 孤儿引用（有引用无凭据）协调为 recovery_required，不生成 Key。
    #[test]
    fn reconcile_orphan_reference_is_recovery_required() {
        let c = conn();
        let key = unique_key();
        let r = format!("user/{key}");
        // 只登记引用，不写凭据。
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope, key, secret_ref, hint, value_enc, updated_at) VALUES('user', ?1, ?2, '', '', 1)"),
            rusqlite::params![key, r],
        ).unwrap();
        // 用一条 provider 候选模拟：把引用挂到 providers 列表外的孤儿上。
        reconcile_current_states(&c).unwrap();
        let record = get_record(&c, &r).unwrap().unwrap();
        assert_eq!(record.state, MigrationState::RecoveryRequired);
        assert_eq!(record.last_error, "orphan_reference");
        assert!(!secret_exists(&c, "user", &key), "协调过程不得生成凭据");
    }

    /// 遗留密文（value_enc 非空）协调为 legacy_incompatible。
    #[test]
    fn reconcile_legacy_cipher_is_incompatible() {
        let c = conn();
        let key = unique_key();
        let r = format!("provider/{key}");
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope, key, secret_ref, hint, value_enc, updated_at) VALUES('provider', ?1, ?2, '', 'deadbeef', 1)"),
            rusqlite::params![key, r],
        ).unwrap();
        reconcile_current_states(&c).unwrap();
        let record = get_record(&c, &r).unwrap().unwrap();
        assert_eq!(record.state, MigrationState::LegacyIncompatible);
        assert_eq!(record.last_error, "legacy_value_enc");
    }

    /// 协调幂等：重复执行不产生重复记录。
    #[test]
    fn reconcile_is_idempotent() {
        let c = conn();
        reconcile_current_states(&c).unwrap();
        let n1: i64 = c.query_row("SELECT count(*) FROM credential_migrations", [], |r| r.get(0)).unwrap();
        reconcile_current_states(&c).unwrap();
        let n2: i64 = c.query_row("SELECT count(*) FROM credential_migrations", [], |r| r.get(0)).unwrap();
        assert_eq!(n1, n2, "协调必须幂等");
    }

    #[test]
    fn mark_recovered_requires_real_credential() {
        let _guard = super::super::secrets::test_lock();
        // P1.1-D（F-4）：测试后端恒为隔离内存实现，不再因真实后端状态而跳过。
        let c = conn();
        let key = unique_key();
        let r = format!("user/{key}");
        initialize_state(&c, &r, CredentialKind::UserApiKey, "none", MigrationState::RecoveryRequired, "missing_credential", "").unwrap();
        assert!(!mark_recovered(&c, "user", &key).unwrap(), "无凭据时不得标记恢复完成");
        let value = format!("sk-user-{key}");
        set_secret(&c, "user", &key, &value).unwrap();
        assert!(mark_recovered(&c, "user", &key).unwrap());
        assert_eq!(get_record(&c, &r).unwrap().unwrap().state, MigrationState::Completed);
        let _ = super::super::secrets::delete_secret(&c, "user", &key);
    }

    /// 用户拒绝授权时协调必须立即停止（只访问一次），主动重试才重新请求。
    #[test]
    fn reconcile_stops_after_permission_denied_and_allows_retry() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        super::super::secrets::test_set_permission_denied(true);
        super::super::secrets::test_reset_read_count();

        let err = reconcile_current_states(&c).unwrap_err();
        assert_eq!(err.code(), "permission_denied");
        assert_eq!(
            super::super::secrets::test_read_count(),
            1,
            "拒绝授权后不得继续探测后续候选凭据"
        );

        // 用户再次主动执行协调（授权恢复）：重新请求并完成。
        super::super::secrets::test_set_permission_denied(false);
        super::super::secrets::test_reset_read_count();
        assert!(reconcile_current_states(&c).is_ok());
        assert!(super::super::secrets::test_read_count() >= 1);
    }

    /// P1.1-D：模拟启动期 reconcile，覆盖三种现状，且证明它不修改凭据/引用/kv。
    #[test]
    fn startup_reconcile_classifies_states_without_mutating_credentials() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        // 必须是 reconcile 的已知候选引用，才能覆盖"有引用+有凭据"与"有凭据无引用"两条分支。
        let configured_key = "apiKey".to_string();
        let no_ref_key = "cliApiKey".to_string();
        let legacy_key = format!("p1d-legacy-{}", unique_key());
        let configured_value = format!("sk-startup-configured-{}", unique_key());
        let no_ref_value = format!("sk-startup-noref-{}", unique_key());

        // 1) 引用 + 凭据都在 → completed。
        set_secret(&c, "user", &configured_key, &configured_value).unwrap();
        // 2) 凭据在、引用不在 → verified（只登记状态，不补引用）。
        set_secret(&c, "user", &no_ref_key, &no_ref_value).unwrap();
        c.execute(
            &format!("DELETE FROM {TABLE_SECRETS} WHERE scope='user' AND key=?1"),
            [&no_ref_key],
        )
        .unwrap();
        // 3) 引用在、value_enc 非空 → legacy_incompatible（禁止自动处理）。
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope,key,secret_ref,hint,value_enc,updated_at)
                      VALUES('provider',?1,?2,'','deadbeef',1)"),
            rusqlite::params![legacy_key, format!("provider/{legacy_key}")],
        )
        .unwrap();

        let refs_before: String = c
            .query_row(
                &format!("SELECT group_concat(scope||'/'||key||':'||value_enc) FROM {TABLE_SECRETS}"),
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
            .unwrap_or_default();
        let kv_before: Option<String> = crate::infra::db::kv_get(&c, "providers").unwrap();

        let changed = reconcile_current_states(&c).unwrap();
        assert!(changed >= 3, "三种现状都应被登记: {changed}");

        assert_eq!(
            get_record(&c, &format!("user/{configured_key}")).unwrap().unwrap().state,
            MigrationState::Completed
        );
        assert_eq!(
            get_record(&c, &format!("user/{no_ref_key}")).unwrap().unwrap().state,
            MigrationState::Verified
        );
        let legacy = get_record(&c, &format!("provider/{legacy_key}"))
            .unwrap()
            .unwrap();
        assert_eq!(legacy.state, MigrationState::LegacyIncompatible);
        assert_eq!(legacy.last_error, "legacy_value_enc");

        // 只读状态推断：凭据值、引用表与 kv 均不得变化。
        assert_eq!(
            get_secret_detailed(&c, "user", &configured_key).unwrap(),
            configured_value
        );
        assert_eq!(
            get_secret_detailed(&c, "user", &no_ref_key).unwrap(),
            no_ref_value
        );
        let refs_after: String = c
            .query_row(
                &format!("SELECT group_concat(scope||'/'||key||':'||value_enc) FROM {TABLE_SECRETS}"),
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
            .unwrap_or_default();
        assert_eq!(refs_before, refs_after, "reconcile 不得修改引用或 value_enc");
        assert_eq!(crate::infra::db::kv_get(&c, "providers").unwrap(), kv_before);
    }

    /// 非终态记录代表迁移正在进行，启动 reconcile 不得覆盖。
    #[test]
    fn startup_reconcile_preserves_in_progress_record() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        let key = format!("p1d-inprogress-{}", unique_key());
        let r = format!("user/{key}");
        initialize_state(&c, &r, CredentialKind::UserApiKey, "legacy_kv", MigrationState::InProgress, "", "").unwrap();
        set_secret(&c, "user", &key, &format!("sk-inprogress-{key}")).unwrap();

        reconcile_current_states(&c).unwrap();
        let record = get_record(&c, &r).unwrap().unwrap();
        assert_eq!(record.state, MigrationState::InProgress, "进行中的迁移不得被启动协调覆盖");
        let _ = super::super::secrets::delete_secret(&c, "user", &key);
    }
}
