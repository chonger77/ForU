//! ConfigService：统一配置读写、校验、分层解析、历史与导入导出。
//!
//! 所有业务模块都应通过本模块访问配置，不再各自 `kv_get` / `kv_set` 一块 JSON。
//! 分层优先级（低 → 高）：`System < Module < User < Model < Workspace`。

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::AppResult;

use super::schema::{builtin_schemas, ConfigScope, ParamSchema};

/// 配置表名。
pub const TABLE_ENTRIES: &str = "config_entries";
/// 敏感配置表名（只存引用，不存明文）。
pub const TABLE_SECRETS: &str = "config_secrets";
/// 配置变更历史表名。
pub const TABLE_HISTORY: &str = "config_history";

/// 一条配置项。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigEntry {
    /// 作用域（含实例前缀，如 `user`、`model:abc`）。
    pub scope: String,
    /// 参数 id。
    pub key: String,
    /// 值（JSON）。
    pub value: Value,
    /// 关联的 schema id。
    #[serde(default)]
    pub schema_id: String,
    /// 更新时间戳（毫秒）。
    pub updated_at: i64,
}

/// 一条变更历史。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHistoryEntry {
    pub id: i64,
    pub scope: String,
    pub key: String,
    pub old_value: Option<Value>,
    pub new_value: Option<Value>,
    pub changed_at: i64,
    #[serde(default)]
    pub reason: String,
}

/// 配置读取错误：字段级校验失败信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigValidationError {
    /// 出错的参数 id。
    pub key: String,
    /// 面向用户的中文说明。
    pub message: String,
}

/// 配置中心的服务门面。
///
/// 所有函数都是自由函数（便于在事务内复用），本类型只作为命名空间与
/// 文档锚点存在，业务代码直接调用本模块的函数。
pub struct ConfigService;

/// 构造某作用域的键：普通作用域直接用 `scope`，带实例的用 `scope:id`。
pub fn scope_key(scope: &str, instance: Option<&str>) -> String {
    match instance {
        Some(id) if !id.is_empty() => format!("{scope}:{id}"),
        _ => scope.to_string(),
    }
}

/// 解析作用域字符串与实例。
///
/// `user` → (`user`, None)；`model:abc` → (`model`, Some("abc"))。
pub fn split_scope(raw: &str) -> (String, Option<String>) {
    match raw.split_once(':') {
        Some((scope, instance)) => (scope.to_string(), Some(instance.to_string())),
        None => (raw.to_string(), None),
    }
}

/// 读取某作用域下的单个配置值。
pub fn get_raw(conn: &Connection, scope: &str, key: &str) -> AppResult<Option<Value>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT value_json FROM {TABLE_ENTRIES} WHERE scope = ?1 AND key = ?2"
    ))?;
    let mut rows = stmt.query([scope, key])?;
    if let Some(row) = rows.next()? {
        let text: String = row.get(0)?;
        return Ok(serde_json::from_str(&text).ok());
    }
    Ok(None)
}

/// 读取某作用域下的全部配置。
pub fn list_scope(conn: &Connection, scope: &str) -> AppResult<Vec<ConfigEntry>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT scope, key, value_json, schema_id, updated_at FROM {TABLE_ENTRIES} WHERE scope = ?1 ORDER BY key"
    ))?;
    let rows = stmt.query_map([scope], |row| {
        let scope: String = row.get(0)?;
        let key: String = row.get(1)?;
        let value_json: String = row.get(2)?;
        let schema_id: String = row.get(3)?;
        let updated_at: i64 = row.get(4)?;
        let value = serde_json::from_str(&value_json).unwrap_or(Value::Null);
        Ok(ConfigEntry {
            scope,
            key,
            value,
            schema_id,
            updated_at,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 读取全部作用域的全部配置。
pub fn list_all(conn: &Connection) -> AppResult<Vec<ConfigEntry>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT scope, key, value_json, schema_id, updated_at FROM {TABLE_ENTRIES} ORDER BY scope, key"
    ))?;
    let rows = stmt.query_map([], |row| {
        let scope: String = row.get(0)?;
        let key: String = row.get(1)?;
        let value_json: String = row.get(2)?;
        let schema_id: String = row.get(3)?;
        let updated_at: i64 = row.get(4)?;
        let value = serde_json::from_str(&value_json).unwrap_or(Value::Null);
        Ok(ConfigEntry {
            scope,
            key,
            value,
            schema_id,
            updated_at,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 写入配置值并记录历史。敏感参数一律拒绝（必须走 secrets 模块）。
pub fn set_raw(
    conn: &Connection,
    scope: &str,
    key: &str,
    value: &Value,
    reason: &str,
) -> AppResult<()> {
    if let Some(schema) = super::schema::find_builtin(key) {
        if schema.sensitive {
            return Err(crate::error::AppError::Config(format!(
                "参数「{}」是敏感凭据，必须通过凭据存储接口写入",
                schema.label
            )));
        }
    }
    let old = get_raw(conn, scope, key)?;
    let now = crate::infra::fsutil::now_ms();
    let text = serde_json::to_string(value)?;
    conn.execute(
        &format!(
            "INSERT INTO {TABLE_ENTRIES}(scope, key, value_json, value_type, schema_id, updated_at, dirty)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0)
             ON CONFLICT(scope, key) DO UPDATE SET
               value_json = excluded.value_json,
               value_type = excluded.value_type,
               schema_id = excluded.schema_id,
               updated_at = excluded.updated_at"
        ),
        rusqlite::params![
            scope,
            key,
            text,
            value_type_name(value),
            key,
            now
        ],
    )?;
    record_history(conn, scope, key, old.as_ref(), Some(value), reason)?;
    Ok(())
}

/// 删除一条配置（回落到 Schema 默认值）。
pub fn delete_raw(conn: &Connection, scope: &str, key: &str) -> AppResult<()> {
    let old = get_raw(conn, scope, key)?;
    conn.execute(
        &format!("DELETE FROM {TABLE_ENTRIES} WHERE scope = ?1 AND key = ?2"),
        rusqlite::params![scope, key],
    )?;
    record_history(conn, scope, key, old.as_ref(), None, "delete")?;
    Ok(())
}

/// 记录一条变更历史。
pub fn record_history(
    conn: &Connection,
    scope: &str,
    key: &str,
    old_value: Option<&Value>,
    new_value: Option<&Value>,
    reason: &str,
) -> AppResult<()> {
    let old_text = old_value.map(|v| v.to_string()).unwrap_or_default();
    let new_text = new_value.map(|v| v.to_string()).unwrap_or_default();
    conn.execute(
        &format!(
            "INSERT INTO {TABLE_HISTORY}(scope, key, old_value, new_value, changed_at, reason)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)"
        ),
        rusqlite::params![
            scope,
            key,
            old_text,
            new_text,
            crate::infra::fsutil::now_ms(),
            reason
        ],
    )?;
    Ok(())
}

/// 读取变更历史（按作用域 + 参数过滤，倒序）。
pub fn history(
    conn: &Connection,
    scope: Option<&str>,
    key: Option<&str>,
    limit: usize,
) -> AppResult<Vec<ConfigHistoryEntry>> {
    let mut sql = format!(
        "SELECT id, scope, key, old_value, new_value, changed_at, reason FROM {TABLE_HISTORY}"
    );
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(scope) = scope {
        clauses.push("scope = ?".to_string());
        params.push(Box::new(scope.to_string()));
    }
    if let Some(key) = key {
        clauses.push("key = ?".to_string());
        params.push(Box::new(key.to_string()));
    }
    if !clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
    }
    sql.push_str(" ORDER BY changed_at DESC, id DESC LIMIT ?");
    params.push(Box::new(limit as i64));
    let mut stmt = conn.prepare(&sql)?;
    let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let rows = stmt.query_map(refs.as_slice(), |row| {
        let old_text: String = row.get(3)?;
        let new_text: String = row.get(4)?;
        Ok(ConfigHistoryEntry {
            id: row.get(0)?,
            scope: row.get(1)?,
            key: row.get(2)?,
            old_value: serde_json::from_str(&old_text).ok(),
            new_value: serde_json::from_str(&new_text).ok(),
            changed_at: row.get(5)?,
            reason: row.get(6)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 值类型名（落库用）。
fn value_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 按分层优先级解析参数的最终值。
///
/// `scopes` 必须按**从低到高**的顺序传入，例如：
/// `["system", "module:model-library", "user", "model:abc", "workspace:xyz"]`。
///
/// 返回值：`(最终值, 命中该值的作用域)`。全部未命中时回落到 Schema 默认值，
/// 此时作用域为 `"default"`。
pub fn resolve_effective(
    conn: &Connection,
    scopes: &[String],
    key: &str,
) -> AppResult<(Value, String)> {
    // scopes 是低 → 高优先级，必须**从高到低**遍历，第一个命中的才是生效值。
    for scope in scopes.iter().rev() {
        if let Some(value) = get_raw(conn, scope, key)? {
            return Ok((value, scope.clone()));
        }
    }
    let fallback = super::schema::find_builtin(key)
        .map(|s| s.default)
        .unwrap_or(Value::Null);
    Ok((fallback, "default".to_string()))
}

/// 校验一个值是否符合 Schema。返回全部错误（不短路）。
pub fn validate_value(schema: &ParamSchema, value: &Value) -> Vec<ConfigValidationError> {
    let mut errors = Vec::new();
    let fail = |message: &str| ConfigValidationError {
        key: schema.id.clone(),
        message: message.to_string(),
    };

    // null 视为「不覆盖」，永远合法（多数采样参数用 null 表示沿用模型默认）。
    if value.is_null() {
        return errors;
    }

    match schema.value_type {
        super::schema::ValueType::Boolean => {
            if !value.is_boolean() {
                errors.push(fail("应为开关值"));
            }
        }
        super::schema::ValueType::Number => {
            match value.as_f64() {
                None => errors.push(fail("应为数值")),
                Some(number) => {
                    if let Some(min) = schema.min {
                        if number < min {
                            errors.push(fail(&format!("不能小于 {min}")));
                        }
                    }
                    if let Some(max) = schema.max {
                        if number > max {
                            errors.push(fail(&format!("不能大于 {max}")));
                        }
                    }
                }
            }
        }
        super::schema::ValueType::Integer => {
            match value.as_i64() {
                None => errors.push(fail("应为整数")),
                Some(number) => {
                    if let Some(min) = schema.min {
                        if (number as f64) < min {
                            errors.push(fail(&format!("不能小于 {min}")));
                        }
                    }
                    if let Some(max) = schema.max {
                        if (number as f64) > max {
                            errors.push(fail(&format!("不能大于 {max}")));
                        }
                    }
                }
            }
        }
        super::schema::ValueType::String | super::schema::ValueType::TextArea => {
            if !value.is_string() {
                errors.push(fail("应为文本"));
            }
        }
        super::schema::ValueType::StringArray => {
            match value.as_array() {
                None => errors.push(fail("应为字符串列表")),
                Some(items) => {
                    if items.iter().any(|item| !item.is_string()) {
                        errors.push(fail("列表项都应为文本"));
                    }
                }
            }
        }
        super::schema::ValueType::Select => {
            // 数字型 Select（如空闲卸载分钟）的选项 value 是字符串 "0"/"15"，
            // 而实际存储可能是数字 0/15，两种形态都要接受。
            let text = match value {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Number(number) => number.to_string(),
                _ => {
                    errors.push(fail("应为下拉选项之一"));
                    return errors;
                }
            };
            let allowed = schema
                .options
                .iter()
                .any(|option| option.value == text);
            if !allowed && !schema.options.is_empty() {
                errors.push(fail(&format!("「{text}」不是可选项")));
            }
        }
    }
    errors
}

/// 批量校验。
pub fn validate_values(
    values: &[(String, Value)],
) -> Vec<ConfigValidationError> {
    let mut errors = Vec::new();
    for (key, value) in values {
        if let Some(schema) = super::schema::find_builtin(key) {
            errors.extend(validate_value(&schema, value));
        }
    }
    errors
}

/// 导出的配置包。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigBundle {
    /// 格式版本，便于未来兼容导入。
    pub format_version: u32,
    /// 导出时间戳。
    pub exported_at: i64,
    /// 全部配置项。
    pub entries: Vec<ConfigEntry>,
    /// 敏感配置的「是否已设置」标记（不含明文）。
    #[serde(default)]
    pub secrets_present: Vec<String>,
}

/// 导出全部配置（不含敏感明文）。
pub fn export_bundle(conn: &Connection) -> AppResult<ConfigBundle> {
    let entries = list_all(conn)?;
    let mut secrets_present = Vec::new();
    let mut stmt = conn.prepare(&format!("SELECT scope, key FROM {TABLE_SECRETS}"))?;
    let rows = stmt.query_map([], |row| {
        let scope: String = row.get(0)?;
        let key: String = row.get(1)?;
        Ok(format!("{scope}/{key}"))
    })?;
    for row in rows {
        secrets_present.push(row?);
    }
    Ok(ConfigBundle {
        format_version: 1,
        exported_at: crate::infra::fsutil::now_ms(),
        entries,
        secrets_present,
    })
}

/// 导入配置包（合并模式：已存在的键被覆盖）。
pub fn import_bundle(conn: &Connection, bundle: &ConfigBundle) -> AppResult<usize> {
    if bundle.format_version > 1 {
        return Err(crate::error::AppError::Config(format!(
            "配置包版本 {} 高于当前支持的版本 1，无法导入",
            bundle.format_version
        )));
    }
    let mut count = 0usize;
    for entry in &bundle.entries {
        set_raw(conn, &entry.scope, &entry.key, &entry.value, "import")?;
        count += 1;
    }
    Ok(count)
}

/// 内置 Schema 列表（供前端渲染表单）。
pub fn schemas() -> Vec<ParamSchema> {
    builtin_schemas()
}

/// 按作用域枚举该作用域下已设置的参数 id。
pub fn keys_in_scope(conn: &Connection, scope: &str) -> AppResult<Vec<String>> {
    Ok(list_scope(conn, scope)?.into_iter().map(|e| e.key).collect())
}

/// 判断某作用域是否合法。
pub fn is_valid_scope(scope: &str) -> bool {
    let (base, _) = split_scope(scope);
    ConfigScope::parse(&base).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::migrations;

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut c).unwrap();
        c
    }

    #[test]
    fn builtin_schema_ids_are_unique() {
        let ids = super::super::schema::builtin_ids();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(ids.len(), sorted.len(), "参数 id 必须唯一");
    }

    #[test]
    fn builtin_defaults_satisfy_own_range() {
        for schema in builtin_schemas() {
            let errors = validate_value(&schema, &schema.default);
            assert!(
                errors.is_empty(),
                "参数 {} 的默认值不满足自身约束: {:?}",
                schema.id,
                errors
            );
        }
    }

    #[test]
    fn select_options_must_match_default() {
        for schema in builtin_schemas() {
            if schema.value_type != super::super::schema::ValueType::Select {
                continue;
            }
            // 数字型 Select 的默认值是数字，选项 value 是字符串，
            // 因此按「字符串形态」比对。
            let default = match &schema.default {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Number(number) => number.to_string(),
                _ => continue,
            };
            let allowed = schema.options.iter().any(|o| o.value == default);
            assert!(
                allowed,
                "参数 {} 的默认值 {} 不在选项列表中",
                schema.id,
                default
            );
        }
    }

    #[test]
    fn layer_priority_is_respected() {
        let c = conn();
        set_raw(&c, "system", "temperature", &serde_json::json!(0.1), "t").unwrap();
        set_raw(&c, "user", "temperature", &serde_json::json!(0.5), "t").unwrap();
        set_raw(&c, "model:abc", "temperature", &serde_json::json!(0.9), "t").unwrap();

        let scopes = vec![
            "system".to_string(),
            "user".to_string(),
            "model:abc".to_string(),
        ];
        let (value, scope) = resolve_effective(&c, &scopes, "temperature").unwrap();
        assert_eq!(value, serde_json::json!(0.9));
        assert_eq!(scope, "model:abc");

        // 去掉最高层后应回落到下一层。
        let (value, scope) =
            resolve_effective(&c, &["system".to_string(), "user".to_string()], "temperature")
                .unwrap();
        assert_eq!(value, serde_json::json!(0.5));
        assert_eq!(scope, "user");
    }

    #[test]
    fn unset_falls_back_to_schema_default() {
        let c = conn();
        let (value, scope) = resolve_effective(&c, &["user".to_string()], "temperature").unwrap();
        assert_eq!(value, serde_json::json!(0.7));
        assert_eq!(scope, "default");
    }

    #[test]
    fn range_validation_rejects_out_of_bounds() {
        let schema = super::super::schema::find_builtin("temperature").unwrap();
        assert!(validate_value(&schema, &serde_json::json!(0.7)).is_empty());
        assert!(!validate_value(&schema, &serde_json::json!(5.0)).is_empty());
        assert!(!validate_value(&schema, &serde_json::json!(-1.0)).is_empty());
        // null 永远合法：表示「不覆盖」。
        assert!(validate_value(&schema, &serde_json::Value::Null).is_empty());
    }

    #[test]
    fn select_rejects_unknown_option() {
        let schema = super::super::schema::find_builtin("reasoningEffort").unwrap();
        assert!(validate_value(&schema, &serde_json::json!("auto")).is_empty());
        assert!(!validate_value(&schema, &serde_json::json!("turbo")).is_empty());
    }

    #[test]
    fn sensitive_values_cannot_be_written_as_plain_entries() {
        let c = conn();
        let err = set_raw(&c, "user", "apiKey", &serde_json::json!("secret"), "t").unwrap_err();
        assert!(err.to_string().contains("敏感"), "错误信息应说明敏感: {err}");
    }

    #[test]
    fn history_records_old_and_new_values() {
        let c = conn();
        set_raw(&c, "user", "temperature", &serde_json::json!(0.5), "first").unwrap();
        set_raw(&c, "user", "temperature", &serde_json::json!(0.8), "second").unwrap();
        let rows = history(&c, Some("user"), Some("temperature"), 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].new_value, Some(serde_json::json!(0.8)));
        assert_eq!(rows[0].old_value, Some(serde_json::json!(0.5)));
    }

    #[test]
    fn delete_restores_schema_default() {
        let c = conn();
        set_raw(&c, "user", "temperature", &serde_json::json!(0.5), "t").unwrap();
        delete_raw(&c, "user", "temperature").unwrap();
        let (value, scope) = resolve_effective(&c, &["user".to_string()], "temperature").unwrap();
        assert_eq!(value, serde_json::json!(0.7));
        assert_eq!(scope, "default");
    }

    #[test]
    fn export_import_round_trip_preserves_values() {
        let c = conn();
        set_raw(&c, "user", "temperature", &serde_json::json!(0.42), "t").unwrap();
        set_raw(&c, "user", "maxTokens", &serde_json::json!(2048), "t").unwrap();
        let bundle = export_bundle(&c).unwrap();
        assert_eq!(bundle.entries.len(), 2);
        // 换一个新库导入，值应完全一致。
        let c2 = conn();
        let count = import_bundle(&c2, &bundle).unwrap();
        assert_eq!(count, 2);
        let (value, _) = resolve_effective(&c2, &["user".to_string()], "temperature").unwrap();
        assert_eq!(value, serde_json::json!(0.42));
    }

    #[test]
    fn import_rejects_newer_format_version() {
        let c = conn();
        let bundle = ConfigBundle {
            format_version: 99,
            exported_at: 0,
            entries: Vec::new(),
            secrets_present: Vec::new(),
        };
        assert!(import_bundle(&c, &bundle).is_err());
    }

    #[test]
    fn scope_parsing_handles_instances() {
        assert_eq!(split_scope("user"), ("user".to_string(), None));
        assert_eq!(
            split_scope("model:abc"),
            ("model".to_string(), Some("abc".to_string()))
        );
        assert!(is_valid_scope("user"));
        assert!(is_valid_scope("model:abc"));
        assert!(!is_valid_scope("nonsense"));
    }
}
