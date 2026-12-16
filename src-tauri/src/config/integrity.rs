//! 凭据一致性诊断与安全修复（P1.1-C.5）。
//!
//! - `check` **只读**：不修改任何凭据、引用或状态，覆盖 10 类一致性问题。
//! - `repair` 必须**明确授权**（调用方传入要修复的 issue id），且只处理
//!   能够证明安全的情况；不确定的问题一律交给用户，绝不自动删除未知
//!   Keychain 条目或覆盖未知凭据。
//! - 所有对外返回**不含明文**，只含引用名、状态与错误码。

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::error::{AppResult, AppError};
use crate::infra::fsutil::now_ms;

use super::migration::{list_records, CredentialKind, MigrationState};
use super::secrets::{
    get_secret_detailed, mask_hint, secret_status_checked, set_secret, SecretErrorKind,
    SecretStatus,
};
use super::service::TABLE_SECRETS;

/// 一致性问题类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityIssueKind {
    /// 1. 有引用、无凭据（孤儿引用）。
    OrphanReference,
    /// 2. 有凭据、无引用。
    CredentialWithoutReference,
    /// 3. 多个引用指向同一凭据名。
    DuplicateReference,
    /// 4. 引用格式无效。
    InvalidReference,
    /// 5. 凭据状态损坏（非空但无法读取）。
    CorruptedCredential,
    /// 6. 后端不可用。
    BackendUnavailable,
    /// 7. Provider 已删除但凭据/引用仍存在。
    StaleProviderCredential,
    /// 8. 迁移状态未完成（非终态）。
    MigrationIncomplete,
    /// 9. 数据库与钥匙串状态不一致。
    DbKeychainMismatch,
    /// 10. 旧版密文残留（legacy_incompatible）。
    LegacyIncompatible,
}

impl IntegrityIssueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OrphanReference => "orphan_reference",
            Self::CredentialWithoutReference => "credential_without_reference",
            Self::DuplicateReference => "duplicate_reference",
            Self::InvalidReference => "invalid_reference",
            Self::CorruptedCredential => "corrupted_credential",
            Self::BackendUnavailable => "backend_unavailable",
            Self::StaleProviderCredential => "stale_provider_credential",
            Self::MigrationIncomplete => "migration_incomplete",
            Self::DbKeychainMismatch => "db_keychain_mismatch",
            Self::LegacyIncompatible => "legacy_incompatible",
        }
    }

    /// 是否可以自动修复（仅在能够证明安全时）。
    pub fn auto_repairable(self) -> bool {
        // 目前只有「有凭据无引用」可安全自动修复：凭据是真值，补登记引用
        // 不会覆盖任何用户数据，也不会生成新 Key。其余均需用户确认。
        matches!(self, Self::CredentialWithoutReference)
    }
}

/// 一条一致性问题（对外展示，不含明文）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityIssue {
    /// 稳定 id，供 repair 精确指定（如 `orphan_reference:user/apiKey`）。
    pub id: String,
    pub kind: IntegrityIssueKind,
    /// 凭据引用（scope/key），不含明文。
    pub secret_ref: String,
    pub detail: String,
    /// 该问题是否可由系统安全自动修复。
    pub auto_repairable: bool,
}

/// 完整诊断报告。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityReport {
    pub checked_at: i64,
    pub backend: String,
    /// 引用的凭据总数（config_secrets 行数）。
    pub reference_count: usize,
    pub issues: Vec<IntegrityIssue>,
    pub healthy: bool,
}

/// 修复结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairResult {
    pub issue_id: String,
    pub repaired: bool,
    pub message: String,
}

fn issue_id(kind: IntegrityIssueKind, secret_ref: &str) -> String {
    format!("{}:{}", kind.as_str(), secret_ref)
}

/// 读取并缓存单个凭据状态；用户拒绝授权/后端不可用时置 blocked 并返回 None，
/// 后续条目不再访问 Keychain。
fn status_of(
    conn: &Connection,
    cache: &mut HashMap<(String, String), SecretStatus>,
    blocked: &mut bool,
    scope: &str,
    key: &str,
) -> Option<SecretStatus> {
    if *blocked {
        return None;
    }
    let k = (scope.to_string(), key.to_string());
    if let Some(s) = cache.get(&k) {
        return Some(*s);
    }
    match secret_status_checked(conn, scope, key) {
        Ok(s) => {
            cache.insert(k, s);
            Some(s)
        }
        Err(_) => {
            *blocked = true;
            None
        }
    }
}

/// 只读诊断：覆盖任务要求的 10 类检查。不修改任何数据。
///
/// 不预先调用 `backend_status()` 探针：避免诊断开始前先产生一次额外 Keychain
/// 访问。状态由每个候选条目的 `secret_status_checked` 判定；一旦遇到权限拒绝
/// 或后端不可用立即中止后续条目访问，防止连续弹窗。
pub fn check(conn: &Connection) -> AppResult<IntegrityReport> {
    let checked_at = now_ms();
    let mut issues: Vec<IntegrityIssue> = Vec::new();

    // P3.1-D：一次诊断内按 (scope,key) 缓存凭据状态。
    // 原先「引用状态检查」「已知凭据存在性检查」「迁移状态检查」会各自对同一条目
    // 调用 secret_status / get_secret_detailed，造成重复 Keychain 访问。
    // 这里统一从缓存取状态：Configured 即证明凭据可读，可直接替代 get_secret_detailed 的
    // 存在性判定（不再读取明文）。
    let mut status_cache: HashMap<(String, String), SecretStatus> = HashMap::new();
    let mut keychain_blocked = false;
    let mut backend_issue_reported = false;

    // 收集 config_secrets 全部引用。
    let mut refs: Vec<(String, String, String, i64)> = Vec::new(); // scope,key,secret_ref,enc_len
    {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT scope, key, secret_ref, length(COALESCE(value_enc,'')) FROM {TABLE_SECRETS} ORDER BY scope, key"
            ))
            .map_err(|e| AppError::Db(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| AppError::Db(e.to_string()))?;
        for row in rows {
            refs.push(row.map_err(|e| AppError::Db(e.to_string()))?);
        }
    }

    let report_backend_unavailable = |issues: &mut Vec<IntegrityIssue>,
                                      reported: &mut bool| {
        if !*reported {
            issues.push(IntegrityIssue {
                id: issue_id(IntegrityIssueKind::BackendUnavailable, "*"),
                kind: IntegrityIssueKind::BackendUnavailable,
                secret_ref: "*".into(),
                detail: "系统凭据服务当前不可用或授权被拒绝，无法读取或保存密钥".into(),
                auto_repairable: false,
            });
            *reported = true;
        }
    };

    // 检查 1/3/4/5/9/10：孤儿、重复、无效、损坏、不一致、旧密文。
    let mut ref_names: HashMap<String, usize> = HashMap::new();
    for (scope, key, secret_ref, enc_len) in &refs {
        *ref_names.entry(secret_ref.clone()).or_insert(0) += 1;

        // 4. 无效引用：secret_ref 应为 scope/key。
        let expected = format!("{scope}/{key}");
        if secret_ref != &expected {
            issues.push(IntegrityIssue {
                id: issue_id(IntegrityIssueKind::InvalidReference, secret_ref),
                kind: IntegrityIssueKind::InvalidReference,
                secret_ref: secret_ref.clone(),
                detail: format!("引用名与作用域不匹配，应为 {expected}"),
                auto_repairable: false,
            });
        }

        // 10. 旧版密文残留。
        if *enc_len > 0 {
            issues.push(IntegrityIssue {
                id: issue_id(IntegrityIssueKind::LegacyIncompatible, secret_ref),
                kind: IntegrityIssueKind::LegacyIncompatible,
                secret_ref: secret_ref.clone(),
                detail: "检测到旧版 value_enc 密文，禁止自动处理，需用户确认".into(),
                auto_repairable: false,
            });
        }

        // 1/5/9：凭据状态（走缓存，同一条目只访问一次 Keychain）。
        if !keychain_blocked {
            match status_of(
                conn,
                &mut status_cache,
                &mut keychain_blocked,
                scope,
                key,
            ) {
                Some(SecretStatus::MissingCredential) => {
                    issues.push(IntegrityIssue {
                        id: issue_id(IntegrityIssueKind::OrphanReference, secret_ref),
                        kind: IntegrityIssueKind::OrphanReference,
                        secret_ref: secret_ref.clone(),
                        detail: "数据库有引用登记，但凭据不存在（需重新配置，不会自动生成）".into(),
                        auto_repairable: false,
                    });
                }
                Some(SecretStatus::Corrupted) => {
                    issues.push(IntegrityIssue {
                        id: issue_id(IntegrityIssueKind::CorruptedCredential, secret_ref),
                        kind: IntegrityIssueKind::CorruptedCredential,
                        secret_ref: secret_ref.clone(),
                        detail: "凭据损坏或含旧版密文，需重新配置".into(),
                        auto_repairable: false,
                    });
                }
                Some(SecretStatus::BackendUnavailable) => {
                    report_backend_unavailable(&mut issues, &mut backend_issue_reported);
                }
                Some(SecretStatus::Configured) | Some(SecretStatus::NotConfigured) => {}
                None => report_backend_unavailable(&mut issues, &mut backend_issue_reported),
            }
        }
    }

    // 3. 多个引用指向同一凭据名。
    for (name, count) in &ref_names {
        if *count > 1 {
            issues.push(IntegrityIssue {
                id: issue_id(IntegrityIssueKind::DuplicateReference, name),
                kind: IntegrityIssueKind::DuplicateReference,
                secret_ref: name.clone(),
                detail: format!("有 {count} 条引用登记指向同一凭据"),
                auto_repairable: false,
            });
        }
    }

    // 7. Provider 已删除但凭据/引用仍存在。
    let provider_ids: HashSet<String> = crate::infra::db::kv_get(conn, "providers")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_array().cloned())
        .map(|list| {
            list.iter()
                .filter_map(|item| item.get("id").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    // 只有确实存在 providers 配置时才判断"已删除"，避免空配置误报所有 provider。
    let has_provider_config = crate::infra::db::kv_get(conn, "providers")
        .ok()
        .flatten()
        .is_some();
    if has_provider_config {
        for (scope, key, secret_ref, _) in &refs {
            if scope == "provider" && !provider_ids.contains(key) {
                issues.push(IntegrityIssue {
                    id: issue_id(IntegrityIssueKind::StaleProviderCredential, secret_ref),
                    kind: IntegrityIssueKind::StaleProviderCredential,
                    secret_ref: secret_ref.clone(),
                    detail: "Provider 已从配置中删除，但凭据引用仍存在".into(),
                    auto_repairable: false,
                });
            }
        }
    }

    // 8. 迁移状态未完成。
    for record in list_records(conn)? {
        if !record.state.is_terminal() {
            issues.push(IntegrityIssue {
                id: issue_id(IntegrityIssueKind::MigrationIncomplete, &record.secret_ref),
                kind: IntegrityIssueKind::MigrationIncomplete,
                secret_ref: record.secret_ref.clone(),
                detail: format!(
                    "迁移状态为 {}（{}），尚未完成",
                    record.state.as_str(),
                    record.last_error
                ),
                auto_repairable: false,
            });
        }
    }

    // 2. 有凭据、无引用：扫描候选引用（仅 user 两类 + providers）。
    //    由于 keyring 无法枚举全部条目，这里只对已知引用做判定。
    if !keychain_blocked {
        let mut known: Vec<(CredentialKind, &str, &str)> = vec![
            (CredentialKind::UserApiKey, "user", "apiKey"),
            (CredentialKind::CliApiKey, "user", "cliApiKey"),
        ];
        // providers 列表中的 id 也是已知引用。
        let provider_keys: Vec<String> = provider_ids.iter().cloned().collect();
        for id in &provider_keys {
            known.push((CredentialKind::Provider, "provider", id));
        }
        for (_, scope, key) in known {
            if keychain_blocked {
                break;
            }
            let secret_ref = format!("{scope}/{key}");
            let has_ref = refs.iter().any(|(_, _, r, _)| r == &secret_ref);
            if has_ref {
                continue;
            }
            // Configured 即证明凭据可读；复用状态缓存，不再额外读明文。
            match status_of(
                conn,
                &mut status_cache,
                &mut keychain_blocked,
                scope,
                key,
            ) {
                Some(SecretStatus::Configured) => {
                    issues.push(IntegrityIssue {
                        id: issue_id(IntegrityIssueKind::CredentialWithoutReference, &secret_ref),
                        kind: IntegrityIssueKind::CredentialWithoutReference,
                        secret_ref: secret_ref.clone(),
                        detail: "凭据存在但数据库未登记引用（可安全补登记）".into(),
                        auto_repairable: true,
                    });
                }
                // 其它状态（缺失 / 损坏 / 后端不可用）：无凭据可补，交给迁移状态处理。
                Some(_) => {}
                None => report_backend_unavailable(&mut issues, &mut backend_issue_reported),
            }
        }
    }

    // 9. 数据库与钥匙串状态不一致：引用存在且状态为 completed，但凭据不可读。
    for record in list_records(conn)? {
        if record.state == MigrationState::Completed {
            let (scope, key) = match record.secret_ref.split_once('/') {
                Some(pair) => pair,
                None => continue,
            };
            if keychain_blocked {
                break;
            }
            match status_of(
                conn,
                &mut status_cache,
                &mut keychain_blocked,
                scope,
                key,
            ) {
                Some(SecretStatus::Configured) => {}
                Some(_) => {
                    issues.push(IntegrityIssue {
                        id: issue_id(IntegrityIssueKind::DbKeychainMismatch, &record.secret_ref),
                        kind: IntegrityIssueKind::DbKeychainMismatch,
                        secret_ref: record.secret_ref.clone(),
                        detail: "状态标记为完成，但凭据当前不可读".into(),
                        auto_repairable: false,
                    });
                }
                None => report_backend_unavailable(&mut issues, &mut backend_issue_reported),
            }
        }
    }

    Ok(IntegrityReport {
        checked_at,
        backend: if keychain_blocked { "unavailable" } else { "keychain" }.to_string(),
        reference_count: refs.len(),
        healthy: issues.is_empty(),
        issues,
    })
}

/// 修复指定的问题。
///
/// 安全约束：
/// - 只处理调用方显式列出的 issue id；
/// - 只有 `auto_repairable()` 为真的问题才可自动修复；
/// - 「有凭据无引用」修复时从凭据读回值重新登记引用，不生成新 Key；
/// - 其余问题返回 `repaired=false` 并说明需用户处理，绝不删除 Keychain 条目。
pub fn repair(conn: &Connection, issue_ids: &[String]) -> AppResult<Vec<RepairResult>> {
    let _guard = super::migration::migration_lock();
    let report = check(conn)?;
    let mut results = Vec::new();

    for requested in issue_ids {
        let Some(issue) = report.issues.iter().find(|i| &i.id == requested) else {
            results.push(RepairResult {
                issue_id: requested.clone(),
                repaired: false,
                message: "该问题不存在或已修复".into(),
            });
            continue;
        };
        if !issue.kind.auto_repairable() {
            results.push(RepairResult {
                issue_id: requested.clone(),
                repaired: false,
                message: format!(
                    "此问题需用户确认处理，不允许自动修复：{}",
                    issue.detail
                ),
            });
            continue;
        }
        let (scope, key) = match issue.secret_ref.split_once('/') {
            Some(pair) => pair,
            None => {
                results.push(RepairResult {
                    issue_id: requested.clone(),
                    repaired: false,
                    message: "引用格式无效，无法自动修复".into(),
                });
                continue;
            }
        };
        // 从凭据读回真实值：若能读回，说明凭据存在；重新登记引用（set_secret 内部读回校验）。
        match get_secret_detailed(conn, scope, key) {
            Ok(value) if !value.trim().is_empty() => {
                set_secret(conn, scope, key, &value)?;
                // 掩码仅用于展示，值本身不落库。
                let _ = mask_hint(&value);
                results.push(RepairResult {
                    issue_id: requested.clone(),
                    repaired: true,
                    message: "已补登记凭据引用（未生成新 Key）".into(),
                });
            }
            Err(error)
                if matches!(
                    error.kind,
                    SecretErrorKind::PermissionDenied | SecretErrorKind::BackendUnavailable
                ) =>
            {
                // 用户拒绝授权/后端不可用：立即终止后续修复，避免反复弹窗。
                return Err(AppError::Secret(error.kind.as_str().to_string()));
            }
            _ => {
                results.push(RepairResult {
                    issue_id: requested.clone(),
                    repaired: false,
                    message: "凭据当前不可读，无法补登记".into(),
                });
            }
        }
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::secrets::{delete_secret, SecretBackend};
    use crate::infra::migrations;

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        migrations::run(&mut c).unwrap();
        c
    }

    fn unique_key() -> String {
        format!("p1c5-{}", now_ms())
    }

    /// P3.1-D：同一次完整性检查内，同一凭据只读一次（状态缓存生效）。
    #[test]
    fn check_reads_each_credential_once() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        let key = unique_key();
        let value = format!("sk-integrity-{key}");
        super::super::secrets::set_secret(&c, "user", &key, &value).unwrap();
        // 让该条目同时出现在：config_secrets 引用 + 已完成迁移记录。
        // check 会走「引用状态」「迁移状态一致性」两处，旧实现各读一次。
        super::super::migration::initialize_state(
            &c,
            &format!("user/{key}"),
            CredentialKind::UserApiKey,
            "test",
            MigrationState::Completed,
            "",
            "",
        )
        .unwrap();
        super::super::secrets::test_reset_read_count();

        let _ = check(&c).unwrap();
        // check 共检查 3 个不同条目：本次插入的 user/<key>、默认候选 user/apiKey、
        // user/cliApiKey。状态缓存生效时每个条目恰好读一次 = 3；
        // 若无缓存，user/<key> 会在「引用状态」与「迁移状态」各读一次 = 4。
        assert_eq!(
            super::super::secrets::test_read_count(),
            3,
            "每个凭据在一次 check 内应只读一次（无重复读取）"
        );
    }

    /// 用户拒绝授权后诊断必须立即停止，不再探测后续条目；再次主动诊断才重新请求。
    #[test]
    fn check_stops_after_permission_denied_and_allows_explicit_retry() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        // 两个已登记引用，确保旧实现会继续探测第二个条目。
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope,key,secret_ref,hint,value_enc,updated_at) VALUES('user','apiKey','user/apiKey','','',1)"),
            [],
        ).unwrap();
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope,key,secret_ref,hint,value_enc,updated_at) VALUES('provider','p','provider/p','','',1)"),
            [],
        ).unwrap();
        super::super::secrets::test_set_permission_denied(true);
        super::super::secrets::test_reset_read_count();

        let report = check(&c).unwrap();
        assert_eq!(
            super::super::secrets::test_read_count(),
            1,
            "拒绝授权后不得继续探测后续凭据"
        );
        assert_eq!(report.backend, "unavailable");
        assert!(report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::BackendUnavailable));

        // 用户再次主动诊断（授权恢复）：允许重新请求并完成检查。
        super::super::secrets::test_set_permission_denied(false);
        super::super::secrets::test_reset_read_count();
        let retried = check(&c).unwrap();
        assert!(super::super::secrets::test_read_count() >= 1, "主动重试应重新访问凭据");
        assert_eq!(retried.backend, "keychain");
    }

    #[test]
    fn check_is_read_only() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        let before: String = c
            .query_row(
                &format!("SELECT group_concat(scope||'/'||key) FROM {TABLE_SECRETS}"),
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
            .unwrap_or_default();
        let _ = check(&c).unwrap();
        let after: String = c
            .query_row(
                &format!("SELECT group_concat(scope||'/'||key) FROM {TABLE_SECRETS}"),
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
            .unwrap_or_default();
        assert_eq!(before, after, "诊断不得修改引用");
    }

    #[test]
    fn orphan_reference_is_reported() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        let key = unique_key();
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope,key,secret_ref,hint,value_enc,updated_at) VALUES('user',?1,?2,'','',1)"),
            rusqlite::params![key, format!("user/{key}")],
        ).unwrap();
        let report = check(&c).unwrap();
        assert!(report.issues.iter().any(|i| {
            i.kind == IntegrityIssueKind::OrphanReference && i.secret_ref == format!("user/{key}")
        }), "孤儿引用应被报告");
    }

    #[test]
    fn invalid_reference_is_reported() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope,key,secret_ref,hint,value_enc,updated_at) VALUES('provider','x','wrong/ref','','',1)"),
            [],
        ).unwrap();
        let report = check(&c).unwrap();
        assert!(report.issues.iter().any(|i| i.kind == IntegrityIssueKind::InvalidReference));
    }

    #[test]
    fn legacy_cipher_is_reported() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope,key,secret_ref,hint,value_enc,updated_at) VALUES('provider','y','provider/y','','deadbeef',1)"),
            [],
        ).unwrap();
        let report = check(&c).unwrap();
        assert!(report.issues.iter().any(|i| i.kind == IntegrityIssueKind::LegacyIncompatible));
    }

    #[test]
    fn repair_rejects_non_auto_repairable() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        let key = unique_key();
        c.execute(
            &format!("INSERT INTO {TABLE_SECRETS}(scope,key,secret_ref,hint,value_enc,updated_at) VALUES('user',?1,?2,'','',1)"),
            rusqlite::params![key, format!("user/{key}")],
        ).unwrap();
        let id = issue_id(IntegrityIssueKind::OrphanReference, &format!("user/{key}"));
        let results = repair(&c, &[id.clone()]).unwrap();
        assert_eq!(results[0].repaired, false, "孤儿引用不得自动修复");
        // 修复不得凭空生成凭据。
        assert!(!crate::config::secrets::secret_exists(&c, "user", &key));
    }

    /// 有凭据无引用 → 可安全补登记，且不生成新 Key。
    #[test]
    fn repair_registers_missing_reference() {
        let _guard = super::super::secrets::test_lock();
        let c = conn();
        let key = unique_key();
        let value = format!("sk-repair-{key}");
        // 让 provider id 出现在 kv.providers，使其成为「已知引用」。
        // keyring 无法枚举全部条目，只检查 kv.providers 中的已知 id。
        let providers = serde_json::json!([{"id": key, "name": "test"}]);
        crate::infra::db::kv_set(&c, "providers", &providers.to_string()).unwrap();
        // 写凭据会顺带登记引用；手动删掉引用以模拟「有凭据无引用」。
        set_secret(&c, "provider", &key, &value).unwrap();
        c.execute(&format!("DELETE FROM {TABLE_SECRETS} WHERE scope='provider' AND key=?1"), [&key]).unwrap();

        let report = check(&c).unwrap();
        let id = issue_id(IntegrityIssueKind::CredentialWithoutReference, &format!("provider/{key}"));
        assert!(report.issues.iter().any(|i| i.id == id), "应报告有凭据无引用: {:?}", report.issues);
        let results = repair(&c, &[id]).unwrap();
        assert!(results[0].repaired, "有凭据无引用应可安全修复: {}", results[0].message);
        let ref_count: i64 = c.query_row(
            &format!("SELECT count(*) FROM {TABLE_SECRETS} WHERE scope='provider' AND key=?1"),
            [&key], |r| r.get(0)).unwrap();
        assert_eq!(ref_count, 1);
        let _ = delete_secret(&c, "provider", &key);
    }
}
