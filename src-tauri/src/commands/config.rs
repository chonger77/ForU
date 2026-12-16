//! 配置中心 IPC 命令：Schema 查询、配置读写、分层解析、历史、导入导出、凭据管理。

use tauri::State;

use crate::config::schema::{ConfigScope, ParamSchema};
use crate::config::service::{
    self, ConfigBundle, ConfigEntry, ConfigHistoryEntry, ConfigValidationError,
};
use crate::config::secrets;
use crate::error::{AppError, AppResult};
use crate::infra::db;
use crate::state::AppState;

/// 参数 Schema 列表（前端据此渲染动态表单）。
#[tauri::command]
pub async fn config_schemas() -> AppResult<Vec<ParamSchema>> {
    Ok(crate::config::schema::builtin_schemas())
}

/// 某作用域下的全部配置条目。
#[tauri::command]
pub async fn config_list(
    state: State<'_, AppState>,
    scope: String,
) -> AppResult<Vec<ConfigEntry>> {
    let db = state.db.clone();
    db::call(&db, move |conn| service::list_scope(conn, &scope)).await
}

/// 全部作用域的全部配置条目（管理界面用）。
#[tauri::command]
pub async fn config_list_all(state: State<'_, AppState>) -> AppResult<Vec<ConfigEntry>> {
    let db = state.db.clone();
    db::call(&db, move |conn| service::list_all(conn)).await
}

/// 读取单个配置值（只查当前作用域，不做分层回退）。
#[tauri::command]
pub async fn config_get(
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<Option<serde_json::Value>> {
    let db = state.db.clone();
    db::call(&db, move |conn| service::get_raw(conn, &scope, &key)).await
}

/// 按分层优先级解析参数最终值。
///
/// `scopes` 由低到高排列，例如 `["system", "user", "model:abc"]`。
#[tauri::command]
pub async fn config_resolve(
    state: State<'_, AppState>,
    scopes: Vec<String>,
    key: String,
) -> AppResult<serde_json::Value> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        let (value, _scope) = service::resolve_effective(conn, &scopes, &key)?;
        Ok(value)
    })
    .await
}

/// 写入配置值。写入前按 Schema 校验，非法值返回字段级错误。
#[tauri::command]
pub async fn config_set(
    state: State<'_, AppState>,
    scope: String,
    key: String,
    value: serde_json::Value,
) -> AppResult<serde_json::Value> {
    // 敏感参数走凭据通道，普通通道直接拒绝。
    if let Some(schema) = crate::config::schema::find_builtin(&key) {
        if schema.sensitive {
            return Err(AppError::Config(format!(
                "参数「{}」是敏感凭据，请使用凭据写入接口",
                schema.label
            )));
        }
    }
    if let Some(schema) = crate::config::schema::find_builtin(&key) {
        let errors = service::validate_value(&schema, &value);
        if !errors.is_empty() {
            return Err(AppError::Config(format_validation(&errors)));
        }
    }
    let db = state.db.clone();
    db::call(&db, move |conn| {
        service::set_raw(conn, &scope, &key, &value, "set")?;
        Ok(value)
    })
    .await
}

/// 删除配置（回落到 Schema 默认值）。
#[tauri::command]
pub async fn config_delete(
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| service::delete_raw(conn, &scope, &key)).await
}

/// 变更历史。
#[tauri::command]
pub async fn config_history(
    state: State<'_, AppState>,
    scope: Option<String>,
    key: Option<String>,
    limit: Option<usize>,
) -> AppResult<Vec<ConfigHistoryEntry>> {
    let db = state.db.clone();
    let limit = limit.unwrap_or(100).min(1000);
    db::call(&db, move |conn| {
        service::history(conn, scope.as_deref(), key.as_deref(), limit)
    })
    .await
}

/// 导出全部配置（不含敏感明文）。
#[tauri::command]
pub async fn config_export(state: State<'_, AppState>) -> AppResult<ConfigBundle> {
    let db = state.db.clone();
    db::call(&db, move |conn| service::export_bundle(conn)).await
}

/// 导入配置包（合并模式）。
#[tauri::command]
pub async fn config_import(
    state: State<'_, AppState>,
    bundle: ConfigBundle,
) -> AppResult<usize> {
    let db = state.db.clone();
    db::call(&db, move |conn| service::import_bundle(conn, &bundle)).await
}

/// 批量写入（管理界面一次性保存一组参数）。
#[tauri::command]
pub async fn config_set_many(
    state: State<'_, AppState>,
    scope: String,
    values: Vec<(String, serde_json::Value)>,
) -> AppResult<()> {
    // 先整体校验，有任何一项非法就整批拒绝，避免写一半。
    let errors: Vec<ConfigValidationError> = service::validate_values(&values);
    if !errors.is_empty() {
        return Err(AppError::Config(format_validation(&errors)));
    }
    let db = state.db.clone();
    db::call(&db, move |conn| {
        for (key, value) in values {
            service::set_raw(conn, &scope, &key, &value, "set_many")?;
        }
        Ok(())
    })
    .await
}

/// 读取敏感凭据。
///
/// 仅供本机管理界面显示（如确认已设置）。前端展示时默认脱敏。
#[tauri::command]
pub async fn secret_get(
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<String> {
    let db = state.db.clone();
    db::call(&db, move |conn| secrets::get_secret(conn, &scope, &key)).await
}

/// 写入敏感凭据（存系统钥匙串，数据库只存引用）。
/// P1.1-D（F-1）：必须先在 Rust 侧弹出系统原生对话框取得用户授权。
#[tauri::command]
pub async fn secret_set(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    scope: String,
    key: String,
    value: String,
) -> AppResult<()> {
    use crate::config::consent::{self, ConsentPrompter, ConsentRequest, NativeDialogPrompter};
    let prompter = NativeDialogPrompter::new(app);
    let request = ConsentRequest::SetSecret {
        reference: format!("{scope}/{key}"),
    };
    let grant = consent::require_consent(&prompter, &request).await?;
    consent::guarded_set_secret(&state.db, &grant, scope, key, value).await
}

/// 删除敏感凭据。P1.1-D（F-1）：需系统原生对话框授权。
#[tauri::command]
pub async fn secret_delete(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<()> {
    use crate::config::consent::{self, ConsentPrompter, ConsentRequest, NativeDialogPrompter};
    let prompter = NativeDialogPrompter::new(app);
    let request = ConsentRequest::DeleteSecret {
        reference: format!("{scope}/{key}"),
    };
    let grant = consent::require_consent(&prompter, &request).await?;
    consent::guarded_delete_secret(&state.db, &grant, scope, key).await
}

/// 敏感凭据是否已设置（不返回明文）。
#[tauri::command]
pub async fn secret_exists(
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<bool> {
    let db = state.db.clone();
    db::call(&db, move |conn| Ok(secrets::secret_exists(conn, &scope, &key))).await
}

/// 当前凭据存储后端（系统钥匙串 / 不可用）。
#[tauri::command]
pub async fn secret_backend() -> AppResult<String> {
    Ok(secrets::available_backend().to_string())
}

/// 凭据服务的详细状态：后端是否可用、各类凭据当前状态。
/// 只返回状态与掩码提示，绝不返回明文。
#[tauri::command]
pub async fn secret_status(
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<secrets::SecretStatus> {
    let db = state.db.clone();
    db::call(&db, move |conn| Ok(secrets::secret_status(conn, &scope, &key)))
        .await
}

// ===== P1.1-C：凭据迁移状态机与一致性诊断 =====

/// 全部凭据迁移记录（不含明文）。
#[tauri::command]
pub async fn secret_migration_list(state: State<'_, AppState>) -> AppResult<Vec<crate::config::migration::MigrationRecord>> {
    let db = state.db.clone();
    db::call(&db, |conn| crate::config::migration::list_records(conn)).await
}

/// 单条凭据的迁移状态（不存在返回 None）。
#[tauri::command]
pub async fn secret_migration_status(
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<Option<crate::config::migration::MigrationRecord>> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        crate::config::migration::get_record(conn, &format!("{scope}/{key}"))
    })
    .await
}

/// 用户主动重新配置凭据后，确认恢复完成（仅当凭据确实可读）。
#[tauri::command]
pub async fn secret_migration_mark_recovered(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<bool> {
    use crate::config::consent::{self, ConsentPrompter, ConsentRequest, NativeDialogPrompter};
    let prompter = NativeDialogPrompter::new(app);
    let request = ConsentRequest::MarkRecovered {
        reference: format!("{scope}/{key}"),
    };
    let grant = consent::require_consent(&prompter, &request).await?;
    consent::guarded_mark_recovered(&state.db, &grant, scope, key).await
}

/// 重新执行一次启动协调（只读推断，不修改凭据）。
#[tauri::command]
pub async fn secret_migration_reconcile(state: State<'_, AppState>) -> AppResult<usize> {
    let db = state.db.clone();
    db::call(&db, |conn| crate::config::migration::reconcile_current_states(conn)).await
}

/// 凭据一致性诊断（只读，不返回明文）。
#[tauri::command]
pub async fn secret_integrity_check(
    state: State<'_, AppState>,
) -> AppResult<crate::config::integrity::IntegrityReport> {
    let db = state.db.clone();
    db::call(&db, |conn| crate::config::integrity::check(conn)).await
}

/// 凭据一致性修复（仅处理明确授权且可证明安全的问题）。
/// P1.1-D（F-1）：除 issue id 显式授权外，还须系统原生对话框确认。
#[tauri::command]
pub async fn secret_integrity_repair(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    issue_ids: Vec<String>,
) -> AppResult<Vec<crate::config::integrity::RepairResult>> {
    use crate::config::consent::{self, ConsentPrompter, ConsentRequest, NativeDialogPrompter};
    let prompter = NativeDialogPrompter::new(app);
    let request = ConsentRequest::RepairIntegrity {
        issue_ids: issue_ids.clone(),
    };
    let grant = consent::require_consent(&prompter, &request).await?;
    consent::guarded_repair_integrity(&state.db, &grant, issue_ids).await
}

// ===== P1.1-C.4：加密恢复包（用户主动导出/导入） =====

/// 恢复条目摘要（供前端展示将要导出的凭据，不含明文）。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryCredentialInfo {
    pub secret_ref: String,
    pub kind: String,
}

/// 列出当前可导出的凭据（只返回引用，不返回明文）。
///
/// 仅由凭据管理页面的用户主动操作调用。遇到权限拒绝/后端不可用立即返回错误，
/// 不再继续探测后续条目。
#[tauri::command]
pub async fn secret_recovery_list(state: State<'_, AppState>) -> AppResult<Vec<RecoveryCredentialInfo>> {
    let db = state.db.clone();
    db::call(&db, |conn| {
        let mut out = Vec::new();
        let mut push_if_configured = |scope: &str, key: &str, kind: &str| -> AppResult<()> {
            match secrets::secret_status_checked(conn, scope, key) {
                Ok(secrets::SecretStatus::Configured) => out.push(RecoveryCredentialInfo {
                    secret_ref: format!("{scope}/{key}"),
                    kind: kind.to_string(),
                }),
                Ok(_) => {}
                Err(kind) => return Err(AppError::Secret(kind.as_str().to_string())),
            }
            Ok(())
        };
        for (scope, key, kind) in [
            ("user", "apiKey", "user_api_key"),
            ("user", "cliApiKey", "cli_api_key"),
        ] {
            push_if_configured(scope, key, kind)?;
        }
        // provider/{id}：来自 kv.providers 的已知 id。
        if let Ok(Some(raw)) = crate::infra::db::kv_get(conn, "providers") {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(list) = value.as_array() {
                    for item in list {
                        if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                            push_if_configured("provider", id, "provider")?;
                        }
                    }
                }
            }
        }
        Ok(out)
    })
    .await
}

/// 恢复包导出核心（可单测）：读取凭据明文仅在内存，加密后写用户选定路径。
pub(crate) fn recovery_export_core(
    conn: &rusqlite::Connection,
    password: &str,
    path_buf: &std::path::Path,
) -> AppResult<usize> {
    use crate::config::recovery::{create_package, serialize_package, CredentialToExport};
    use crate::config::secrets::SecretErrorKind;
    let _guard = crate::config::migration::migration_lock();
    let mut creds = Vec::new();
    // 读取可导出的凭据明文（仅在内存）。
    let mut push_existing = |scope: &str, key: &str, kind: &str| -> AppResult<()> {
        match secrets::get_secret_detailed(conn, scope, key) {
            Ok(value) => {
                creds.push(CredentialToExport {
                    secret_ref: format!("{scope}/{key}"),
                    kind: kind.into(),
                    value,
                });
                Ok(())
            }
            // 未配置的条目不导出；其它错误（权限拒绝/损坏/后端不可用）立即终止，
            // 绝不继续探测后续凭据。
            Err(error) if error.kind == SecretErrorKind::NotFound => Ok(()),
            Err(error) => Err(AppError::Secret(error.kind.as_str().to_string())),
        }
    };
    for (scope, key, kind) in [
        ("user", "apiKey", "user_api_key"),
        ("user", "cliApiKey", "cli_api_key"),
    ] {
        push_existing(scope, key, kind)?;
    }
    if let Ok(Some(raw)) = crate::infra::db::kv_get(conn, "providers") {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(list) = value.as_array() {
                for item in list {
                    if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                        push_existing("provider", id, "provider")?;
                    }
                }
            }
        }
    }
    let count = creds.len();
    let pkg = create_package(&creds, password, env!("CARGO_PKG_VERSION"))?;
    let bytes = serialize_package(&pkg)?;
    std::fs::write(path_buf, bytes).map_err(|e| AppError::Io(e.to_string()))?;
    // 凭据副本在 creds 中随函数结束释放；不缓存、不写日志。
    Ok(count)
}

/// 创建加密恢复包并写入用户选定路径。密码只在内存用于派生密钥，不落盘。
#[tauri::command]
pub async fn secret_recovery_export(
    state: State<'_, AppState>,
    password: String,
    path: String,
) -> AppResult<usize> {
    let db = state.db.clone();
    let path_buf = std::path::PathBuf::from(&path);
    db::call(&db, move |conn| recovery_export_core(conn, &password, &path_buf)).await
}

/// 恢复结果条目。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryRestoreItem {
    pub secret_ref: String,
    pub restored: bool,
    pub detail: String,
}

/// 恢复包导入核心（可单测）：每条先探测冲突，存在不同有效凭据时不覆盖。
pub(crate) fn recovery_import_core(
    conn: &rusqlite::Connection,
    password: &str,
    path_buf: &std::path::Path,
) -> AppResult<Vec<RecoveryRestoreItem>> {
    use crate::config::recovery::{decrypt_package, parse_package};
    use crate::config::secrets::SecretErrorKind;
    let _guard = crate::config::migration::migration_lock();
    let bytes = std::fs::read(path_buf).map_err(|e| AppError::Io(e.to_string()))?;
    let pkg = parse_package(&bytes)?;
    let decrypted = decrypt_package(&pkg, password)?;
    let mut results = Vec::new();
    for (secret_ref, _kind, value) in decrypted {
        let (scope, key) = match secret_ref.split_once('/') {
            Some(pair) => pair,
            None => continue,
        };
        let mut restored = false;
        let detail;
        match secrets::get_secret_detailed(conn, scope, key) {
            Ok(existing) if existing == value => {
                detail = "凭据已存在且一致，跳过".into();
            }
            Ok(_) => {
                detail = "目标已存在不同凭据，为保护现有凭据未覆盖".into();
            }
            Err(error) if error.kind == SecretErrorKind::NotFound => {
                secrets::set_secret(conn, scope, key, &value)?;
                let _ = crate::config::migration::mark_recovered(conn, scope, key);
                restored = true;
                detail = "已恢复并校验".into();
            }
            Err(error)
                if matches!(
                    error.kind,
                    SecretErrorKind::PermissionDenied | SecretErrorKind::BackendUnavailable
                ) =>
            {
                // 用户拒绝授权 / 后端不可用：立即终止本次恢复，不再继续探测后续条目。
                return Err(AppError::Secret(error.kind.as_str().to_string()));
            }
            Err(error) => {
                detail = format!("凭据服务状态 {}，未写入", error.kind.as_str());
            }
        }
        results.push(RecoveryRestoreItem {
            secret_ref,
            restored,
            detail,
        });
    }
    Ok(results)
}

/// 从恢复包导入凭据。每条先探测冲突，存在不同有效凭据时不覆盖。
#[tauri::command]
pub async fn secret_recovery_import(
    state: State<'_, AppState>,
    password: String,
    path: String,
) -> AppResult<Vec<RecoveryRestoreItem>> {
    let db = state.db.clone();
    let path_buf = std::path::PathBuf::from(&path);
    db::call(&db, move |conn| recovery_import_core(conn, &password, &path_buf)).await
}


/// 把字段级校验错误格式化成一条可读消息。
fn format_validation(errors: &[ConfigValidationError]) -> String {
    let parts: Vec<String> = errors
        .iter()
        .map(|error| {
            let label = crate::config::schema::find_builtin(&error.key)
                .map(|s| s.label)
                .unwrap_or_else(|| error.key.clone());
            format!("{label}：{}", error.message)
        })
        .collect();
    parts.join("；")
}

/// 作用域字符串是否合法（供前端校验）。
#[tauri::command]
pub async fn config_scope_valid(scope: String) -> AppResult<bool> {
    Ok(service::is_valid_scope(&scope))
}

/// 全部作用域枚举（供管理界面下拉）。
#[tauri::command]
pub async fn config_scopes() -> AppResult<Vec<String>> {
    Ok(vec![
        ConfigScope::System.as_str().to_string(),
        ConfigScope::Module.as_str().to_string(),
        ConfigScope::User.as_str().to_string(),
        ConfigScope::Model.as_str().to_string(),
        ConfigScope::Workspace.as_str().to_string(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_errors_are_formatted_with_labels() {
        let errors = vec![ConfigValidationError {
            key: "temperature".to_string(),
            message: "不能大于 2".to_string(),
        }];
        let text = format_validation(&errors);
        assert!(text.contains("温度"), "应显示参数标签: {text}");
        assert!(text.contains("不能大于 2"), "应显示错误原因: {text}");
    }

    #[test]
    fn multiple_errors_are_joined() {
        let errors = vec![
            ConfigValidationError {
                key: "temperature".to_string(),
                message: "非法".to_string(),
            },
            ConfigValidationError {
                key: "max_tokens".to_string(),
                message: "非法".to_string(),
            },
        ];
        let text = format_validation(&errors);
        assert!(text.contains('；'), "多个错误应合并展示: {text}");
    }

    // ===== P1.1-D：恢复包 IPC 核心函数的合成数据行为测试 =====
    // 全部使用内存凭据后端 + 临时文件，不读取真实数据库、不触碰真实 Keychain。

    use std::sync::atomic::{AtomicU64, Ordering};

    fn synthetic_conn() -> rusqlite::Connection {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::infra::migrations::run(&mut conn).unwrap();
        conn
    }

    fn unique_tag() -> String {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        format!(
            "{}-{}",
            crate::infra::fsutil::now_ms(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn temp_package_path(tag: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "foru-p1.1d-recovery-{}-{}-{}.json",
            std::process::id(),
            unique_tag(),
            tag
        ));
        // 只删除本测试自己生成的临时路径；不存在时无需处理。
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn recovery_export_core_writes_encrypted_package_without_plaintext() {
        let _guard = secrets::test_lock();
        let conn = synthetic_conn();
        let user_key = format!("sk-export-user-{}", unique_tag());
        let cli_key = format!("cli-export-{}", unique_tag());
        let provider_id = format!("p1d-provider-{}", unique_tag());
        let provider_key = format!("sk-export-provider-{}", unique_tag());
        secrets::set_secret(&conn, "user", "apiKey", &user_key).unwrap();
        secrets::set_secret(&conn, "user", "cliApiKey", &cli_key).unwrap();
        secrets::set_secret(&conn, "provider", &provider_id, &provider_key).unwrap();
        crate::infra::db::kv_set(
            &conn,
            "providers",
            &serde_json::json!([{ "id": provider_id, "name": "synthetic" }]).to_string(),
        )
        .unwrap();

        let path = temp_package_path("export");
        let count = recovery_export_core(&conn, "correct-password", &path).unwrap();
        assert_eq!(count, 3, "应导出 user / cli / provider 三类凭据");

        let bytes = std::fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for plaintext in [&user_key, &cli_key, &provider_key] {
            assert!(!text.contains(plaintext), "恢复包不得包含明文凭据");
        }
        let pkg = crate::config::recovery::parse_package(&bytes).unwrap();
        let decrypted = crate::config::recovery::decrypt_package(&pkg, "correct-password").unwrap();
        assert_eq!(decrypted.len(), 3);
        let refs: Vec<&str> = decrypted.iter().map(|item| item.0.as_str()).collect();
        assert!(refs.contains(&"user/apiKey"));
        assert!(refs.contains(&"user/cliApiKey"));
        assert!(refs.contains(&format!("provider/{provider_id}").as_str()));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn recovery_import_core_restores_into_clean_target() {
        let _guard = secrets::test_lock();
        let source = synthetic_conn();
        let user_key = format!("sk-import-user-{}", unique_tag());
        let cli_key = format!("cli-import-{}", unique_tag());
        secrets::set_secret(&source, "user", "apiKey", &user_key).unwrap();
        secrets::set_secret(&source, "user", "cliApiKey", &cli_key).unwrap();
        let path = temp_package_path("clean-import");
        recovery_export_core(&source, "correct-password", &path).unwrap();

        let target = synthetic_conn();
        // 测试凭据后端是进程内共享的：先把源端写入的值从全局测试存储清掉，
        // 模拟「另一台设备上的干净目标」。
        let _ = secrets::delete_secret(&target, "user", "apiKey");
        let _ = secrets::delete_secret(&target, "user", "cliApiKey");
        // 模拟"此前已登记需恢复"的凭据：导入成功后应被推进为 completed。
        crate::config::migration::initialize_state(
            &target,
            "user/apiKey",
            crate::config::migration::CredentialKind::UserApiKey,
            "recovery_package",
            crate::config::migration::MigrationState::RecoveryRequired,
            "missing_credential",
            "",
        )
        .unwrap();
        let results = recovery_import_core(&target, "correct-password", &path).unwrap();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|item| item.restored), "干净目标应全部恢复");
        assert_eq!(
            secrets::get_secret(&target, "user", "apiKey").unwrap(),
            user_key
        );
        assert_eq!(
            secrets::get_secret(&target, "user", "cliApiKey").unwrap(),
            cli_key
        );
        let record = crate::config::migration::get_record(&target, "user/apiKey")
            .unwrap()
            .expect("恢复后应留下迁移记录");
        assert_eq!(record.state, crate::config::migration::MigrationState::Completed);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn recovery_import_core_never_overwrites_existing_credential() {
        let _guard = secrets::test_lock();
        let source = synthetic_conn();
        let api_a = format!("sk-source-api-{}", unique_tag());
        let cli_b = format!("cli-source-{}", unique_tag());
        let provider_c = format!("sk-source-provider-{}", unique_tag());
        let provider_id = format!("p1d-conflict-{}", unique_tag());
        secrets::set_secret(&source, "user", "apiKey", &api_a).unwrap();
        secrets::set_secret(&source, "user", "cliApiKey", &cli_b).unwrap();
        secrets::set_secret(&source, "provider", &provider_id, &provider_c).unwrap();
        crate::infra::db::kv_set(
            &source,
            "providers",
            &serde_json::json!([{ "id": provider_id }]).to_string(),
        )
        .unwrap();
        let path = temp_package_path("conflict");
        recovery_export_core(&source, "correct-password", &path).unwrap();

        let target = synthetic_conn();
        let api_existing = format!("sk-existing-api-{}", unique_tag());
        secrets::set_secret(&target, "user", "apiKey", &api_existing).unwrap();
        secrets::set_secret(&target, "user", "cliApiKey", &cli_b).unwrap();
        // provider 在源端写入后仍留在共享测试存储中，清掉以模拟目标端缺失。
        let _ = secrets::delete_secret(&target, "provider", &provider_id);

        let results = recovery_import_core(&target, "correct-password", &path).unwrap();
        assert_eq!(results.len(), 3);
        let api_result = results
            .iter()
            .find(|item| item.secret_ref == "user/apiKey")
            .unwrap();
        assert!(!api_result.restored);
        assert!(api_result.detail.contains("未覆盖"));
        assert_eq!(
            secrets::get_secret(&target, "user", "apiKey").unwrap(),
            api_existing,
            "不同凭据绝不能被恢复包覆盖"
        );

        let cli_result = results
            .iter()
            .find(|item| item.secret_ref == "user/cliApiKey")
            .unwrap();
        assert!(!cli_result.restored);
        assert!(cli_result.detail.contains("一致"));
        assert_eq!(
            secrets::get_secret(&target, "user", "cliApiKey").unwrap(),
            cli_b
        );

        let provider_result = results
            .iter()
            .find(|item| item.secret_ref == format!("provider/{provider_id}"))
            .unwrap();
        assert!(provider_result.restored, "缺失的目标应允许恢复");
        assert_eq!(
            secrets::get_secret(&target, "provider", &provider_id).unwrap(),
            provider_c
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn recovery_core_rejects_wrong_password_and_short_password() {
        let _guard = secrets::test_lock();
        let source = synthetic_conn();
        secrets::set_secret(
            &source,
            "user",
            "apiKey",
            &format!("sk-password-test-{}", unique_tag()),
        )
        .unwrap();
        let path = temp_package_path("password");
        recovery_export_core(&source, "correct-password", &path).unwrap();

        let target = synthetic_conn();
        // 共享测试存储中仍有源端值；清掉后才能真正验证「密码错误不写入」。
        let _ = secrets::delete_secret(&target, "user", "apiKey");
        let wrong = recovery_import_core(&target, "wrong-password", &path).unwrap_err();
        assert!(
            wrong
                .message()
                .contains(crate::config::recovery::RecoveryError::InvalidPasswordOrTampered.as_str()),
            "错误密码必须被明确拒绝: {}",
            wrong.message()
        );
        assert!(
            !secrets::secret_exists(&target, "user", "apiKey"),
            "密码错误时不得写入任何凭据"
        );

        let short = recovery_export_core(&source, "short", &path).unwrap_err();
        assert!(short.message().contains(
            crate::config::recovery::RecoveryError::PasswordTooShort.as_str()
        ));

        let _ = std::fs::remove_file(&path);
    }
}
