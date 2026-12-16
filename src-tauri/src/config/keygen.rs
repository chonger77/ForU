//! API Key 首次生成的显式决策（P1.1-D / F-3）。
//!
//! P1.1-C 审计发现：`settings_set` 在「api_enabled && Key 为空」时直接生成 UUID。
//! 该路径把「用户开启 API」与「后端静默生成新 Key」混在一起，在以下异常状态下
//! 会让旧客户端失效或掩盖用户曾配置过 Key 的事实：
//! - 孤儿引用（有引用、凭据丢失）；
//! - 迁移记录显示曾配置过（凭据与引用都被删除，但状态表还在）；
//! - 凭据损坏 / 后端不可用。
//!
//! 本模块把决策收敛为纯函数 `decide`，并规定**只有 `GenerateFirstTime` 允许生成**。
//! 生成必须通过 `api_key_generate` IPC（显式用户操作 + F-1 原生对话框授权），
//! `settings_set` 不再隐式生成。

use crate::error::{AppError, AppResult};
use crate::infra::fsutil::now_ms;

use super::migration::get_record;
use super::secrets::{secret_status, set_secret, SecretStatus};

/// 对某一凭据引用「是否允许生成新 Key」的判断结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyGenerationDecision {
    /// 已有有效凭据：绝不覆盖，直接使用。
    AlreadyConfigured,
    /// 从未配置（无凭据、无引用、无迁移记录）：允许显式首次生成。
    GenerateFirstTime,
    /// 孤儿引用：曾配置但凭据丢失，需用户重新配置或恢复包恢复。
    OrphanReference,
    /// 迁移记录显示曾配置：需恢复，不得静默生成新 Key 冒充旧 Key。
    PreviouslyConfigured,
    /// 凭据损坏：需重新配置，不视为未设置。
    Corrupted,
    /// 系统凭据服务不可用：明确报错，不生成。
    BackendUnavailable,
}

impl KeyGenerationDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AlreadyConfigured => "already_configured",
            Self::GenerateFirstTime => "generate_first_time",
            Self::OrphanReference => "orphan_reference",
            Self::PreviouslyConfigured => "previously_configured",
            Self::Corrupted => "corrupted",
            Self::BackendUnavailable => "backend_unavailable",
        }
    }

    /// 是否允许首次生成。只有一种状态允许。
    pub fn allows_generation(self) -> bool {
        matches!(self, Self::GenerateFirstTime)
    }

    /// 给用户的明确错误码（前端据此决定提示）。
    pub fn error_code(self) -> &'static str {
        match self {
            Self::AlreadyConfigured => "api_key_already_configured",
            Self::GenerateFirstTime => "",
            Self::OrphanReference => "missing_credential",
            Self::PreviouslyConfigured => "prior_configuration_exists",
            Self::Corrupted => "corrupted",
            Self::BackendUnavailable => "backend_unavailable",
        }
    }
}

/// 只读判断：对 `scope/key` 是否允许首次生成。
pub fn decide(
    conn: &rusqlite::Connection,
    scope: &str,
    key: &str,
) -> AppResult<KeyGenerationDecision> {
    match secret_status(conn, scope, key) {
        SecretStatus::Configured => Ok(KeyGenerationDecision::AlreadyConfigured),
        SecretStatus::MissingCredential => Ok(KeyGenerationDecision::OrphanReference),
        SecretStatus::Corrupted => Ok(KeyGenerationDecision::Corrupted),
        SecretStatus::BackendUnavailable => Ok(KeyGenerationDecision::BackendUnavailable),
        SecretStatus::NotConfigured => {
            // 凭据与引用都不存在，但迁移状态表仍在 → 证明曾配置过；
            // 静默生成会让仍持有旧 Key 的调用方全部失效。
            let reference = format!("{scope}/{key}");
            if get_record(conn, &reference)?.is_some() {
                Ok(KeyGenerationDecision::PreviouslyConfigured)
            } else {
                Ok(KeyGenerationDecision::GenerateFirstTime)
            }
        }
    }
}

/// 生成并安全存储新 Key。**仅当 `decide` 判定为 GenerateFirstTime 时生效**。
/// 生成后写入迁移状态为 completed，避免将来凭据丢失时被误判为「从未配置」。
pub fn generate_first_time(
    conn: &rusqlite::Connection,
    scope: &str,
    key: &str,
) -> AppResult<String> {
    let decision = decide(conn, scope, key)?;
    if !decision.allows_generation() {
        return Err(AppError::Secret(decision.error_code().to_string()));
    }
    let generated = uuid::Uuid::new_v4().simple().to_string();
    set_secret(conn, scope, key, &generated)?;
    record_user_set(conn, scope, key)?;
    Ok(generated)
}

/// 用户显式重新配置凭据后：把迁移记录推进为 completed（仅当当前凭据可读）。
pub fn record_user_set(
    conn: &rusqlite::Connection,
    scope: &str,
    key: &str,
) -> AppResult<()> {
    let reference = format!("{scope}/{key}");
    let now = now_ms();
    conn.execute(
        "INSERT INTO credential_migrations
         (secret_ref, kind, state, attempt, last_error, source_kind, hint, created_at, updated_at, verified_at, committed_at)
         VALUES(?1, ?2, 'completed', 0, '', ?3, '', ?4, ?4, ?4, ?4)
         ON CONFLICT(secret_ref) DO UPDATE SET
           state = 'completed', last_error = '', updated_at = excluded.updated_at,
           verified_at = COALESCE(credential_migrations.verified_at, excluded.verified_at),
           committed_at = COALESCE(credential_migrations.committed_at, excluded.committed_at)",
        rusqlite::params![
            reference,
            if key == "cliApiKey" { "cli_api_key" } else { "user_api_key" },
            "explicit_user_action",
            now,
        ],
    )
    .map_err(|e| AppError::Db(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::secrets::test_lock;
    use crate::infra::migrations;

    fn conn() -> rusqlite::Connection {
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        migrations::run(&mut c).unwrap();
        c
    }

    #[test]
    fn never_configured_allows_explicit_generation() {
        let _g = test_lock();
        let c = conn();
        assert_eq!(decide(&c, "user", "apiKey").unwrap(), KeyGenerationDecision::GenerateFirstTime);
        let key = generate_first_time(&c, "user", "apiKey").unwrap();
        assert_eq!(key.len(), 32, "新 Key 应为 32 位十六进制 UUID");
        assert_eq!(decide(&c, "user", "apiKey").unwrap(), KeyGenerationDecision::AlreadyConfigured);
        // 重复生成必须失败，绝不覆盖已有有效凭据。
        let second = generate_first_time(&c, "user", "apiKey");
        assert!(second.is_err(), "已有有效 Key 时不得再次生成");
        let stored = super::super::secrets::get_secret(&c, "user", "apiKey").unwrap();
        assert_eq!(stored, key, "已有 Key 必须保持不变");
    }

    #[test]
    fn orphan_reference_blocks_generation() {
        let _g = test_lock();
        let c = conn();
        c.execute(
            "INSERT INTO config_secrets(scope, key, secret_ref, hint, value_enc, updated_at)
             VALUES('user','apiKey','user/apiKey','', '', 1)",
            [],
        )
        .unwrap();
        assert_eq!(decide(&c, "user", "apiKey").unwrap(), KeyGenerationDecision::OrphanReference);
        assert!(generate_first_time(&c, "user", "apiKey").is_err());
    }

    #[test]
    fn migration_record_blocks_generation_after_both_deleted() {
        let _g = test_lock();
        let c = conn();
        // 模拟「曾配置过」：迁移记录仍在，但凭据与引用都没有。
        c.execute(
            "INSERT INTO credential_migrations(secret_ref, kind, state, attempt, last_error, source_kind, hint, created_at, updated_at)
             VALUES('user/apiKey','user_api_key','recovery_required',0,'missing_credential','settings_field','',1,1)",
            [],
        )
        .unwrap();
        assert_eq!(decide(&c, "user", "apiKey").unwrap(), KeyGenerationDecision::PreviouslyConfigured);
        let err = generate_first_time(&c, "user", "apiKey").unwrap_err();
        assert!(err.message().contains("prior_configuration_exists"));
    }

    #[test]
    fn corrupted_credential_is_not_treated_as_absent() {
        let _g = test_lock();
        let c = conn();
        c.execute(
            "INSERT INTO config_secrets(scope, key, secret_ref, hint, value_enc, updated_at)
             VALUES('user','apiKey','user/apiKey','', 'deadbeef', 1)",
            [],
        )
        .unwrap();
        // 内存后端无条目，value_enc 残留不影响 secret_status；此处验证
        // 「有引用无凭据」不会落入 GenerateFirstTime。
        let decision = decide(&c, "user", "apiKey").unwrap();
        assert_ne!(decision, KeyGenerationDecision::GenerateFirstTime);
    }
}
