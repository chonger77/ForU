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
#[tauri::command]
pub async fn secret_set(
    state: State<'_, AppState>,
    scope: String,
    key: String,
    value: String,
) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| secrets::set_secret(conn, &scope, &key, &value)).await
}

/// 删除敏感凭据。
#[tauri::command]
pub async fn secret_delete(
    state: State<'_, AppState>,
    scope: String,
    key: String,
) -> AppResult<()> {
    let db = state.db.clone();
    db::call(&db, move |conn| secrets::delete_secret(conn, &scope, &key)).await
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
}
