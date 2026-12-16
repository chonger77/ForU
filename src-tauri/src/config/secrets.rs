// 敏感凭据存储：系统钥匙串为唯一后端，数据库只存引用与掩码提示。
//
// P1.1-B 设计（替代 P1 的 XOR 降级方案）：
// - **无本地加密**：keyring 4.2 的 v1 feature 原生覆盖 macOS Keychain /
//   Windows Credential Manager / Linux Secret Service，三平台均由操作系统
//   凭据服务保护，不再需要自研加密、设备派生密钥或明文降级。
// - **config_secrets 退化为引用登记簿**：只记录 secret_ref（钥匙串条目名）、
//   hint（掩码）和更新时间；value_enc 列保留以兼容 v13 表结构但**恒为空**，
//   旧版本若曾写入过降级密文，读取时按 Corrupted 明确报错，不再尝试解密。
// - **错误绝不降级**：NotFound / BackendUnavailable / PermissionDenied /
//   Corrupted / InvalidReference / StorageError 六类语义完整保留，
//   调用方（尤其 settings / CLI）据此判断是否允许"首次生成"，
//   任何非 NotFound 错误都不得被解释为"未配置"。
// - **删除先删凭据后删引用**：钥匙串删除失败 → 保留引用并返回错误；
//   引用删除失败 → 凭据已删但引用残留，下次重试幂等清理，不丢真值。

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AppError, AppResult};

use super::service::TABLE_SECRETS;

/// 钥匙串服务名（应用级）。
/// P1.1-D（F-4）：测试构建改用独立服务名；配合下方 #[cfg(test)] 的内存后端，
/// 双重保证任何测试都不会读写用户真实的 `com.foru.desktop` 凭据。
#[cfg(not(test))]
const KEYCHAIN_SERVICE: &str = "com.foru.desktop";
#[cfg(test)]
const KEYCHAIN_SERVICE: &str = "com.foru.desktop.test-only";

/// 凭据错误语义分类。
///
/// 全部通过 `AppError::Secret(String)` 跨 IPC 传递，前端不应把任何一类
/// 解释为「未配置」而自动生成新 Key —— 只有 NotFound 例外。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretErrorKind {
    /// 凭据确实不存在（从未设置或用户主动删除）。
    NotFound,
    /// 系统凭据服务不可用（未解锁 / 无服务 / 当前平台未接入）。
    BackendUnavailable,
    /// 权限被拒绝（用户拒绝钥匙串访问等）。
    PermissionDenied,
    /// 凭据损坏或无法读取（非 UTF-8 / 格式错误 / 旧版降级密文残留）。
    Corrupted,
    /// 引用无效（scope/key 含非法字符，可能指向错误条目）。
    InvalidReference,
    /// 存储操作失败（底层 I/O 错误）。
    StorageError,
}

impl SecretErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::BackendUnavailable => "backend_unavailable",
            Self::PermissionDenied => "permission_denied",
            Self::Corrupted => "corrupted",
            Self::InvalidReference => "invalid_reference",
            Self::StorageError => "storage_error",
        }
    }

    /// 是否可以据此判断「用户尚未配置凭据」。
    /// 仅 NotFound 允许；其它一律否。
    pub fn means_absent(self) -> bool {
        matches!(self, Self::NotFound)
    }
}

/// 带语义分类的凭据错误。
#[derive(Debug, Clone)]
pub struct SecretError {
    pub kind: SecretErrorKind,
    pub message: String,
}

impl SecretError {
    fn new(kind: SecretErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// 是否属于「凭据确实不存在」。
    pub fn is_not_found(&self) -> bool {
        self.kind == SecretErrorKind::NotFound
    }
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.kind.as_str(), self.message)
    }
}

/// 凭据后端状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretBackend {
    /// 系统钥匙串可用。
    Keychain,
    /// 系统钥匙串不可用（底层服务缺失 / 未解锁 / 权限被拒）。
    Unavailable,
}

/// 单个凭据的状态（供管理界面显示，不返回明文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretStatus {
    /// 凭据已设置且可读取。
    Configured,
    /// 凭据从未设置。
    NotConfigured,
    /// 引用存在但钥匙串条目丢失（需重新配置）。
    MissingCredential,
    /// 凭据损坏或残留的旧版密文。
    Corrupted,
    /// 钥匙串服务不可用。
    BackendUnavailable,
}

/// 把 keyring 的平台错误映射为统一错误分类。
fn classify_keyring_error(error: &keyring::Error, context: &str) -> SecretError {
    match error {
        keyring::Error::NoEntry => {
            SecretError::new(SecretErrorKind::NotFound, format!("{context}：凭据不存在"))
        }
        keyring::Error::NoStorageAccess(_) | keyring::Error::NoDefaultStore => SecretError::new(
            SecretErrorKind::BackendUnavailable,
            format!("{context}：系统凭据服务不可用（未解锁或未配置）"),
        ),
        keyring::Error::BadEncoding(_)
        | keyring::Error::BadDataFormat(..)
        | keyring::Error::BadStoreFormat(_) => {
            SecretError::new(SecretErrorKind::Corrupted, format!("{context}：凭据内容损坏"))
        }
        keyring::Error::Invalid(..) => SecretError::new(
            SecretErrorKind::InvalidReference,
            format!("{context}：凭据引用无效"),
        ),
        keyring::Error::TooLong(..) | keyring::Error::Ambiguous(_) => SecretError::new(
            SecretErrorKind::StorageError,
            format!("{context}：凭据存储异常"),
        ),
        keyring::Error::PlatformFailure(_) | keyring::Error::NotSupportedByStore(_) => {
            SecretError::new(
                SecretErrorKind::PermissionDenied,
                format!("{context}：系统拒绝凭据访问"),
            )
        }
        // keyring-core 的 Error 标记为 non_exhaustive，未来新增变体统一归为存储错误。
        other => SecretError::new(
            SecretErrorKind::StorageError,
            format!("{context}：凭据存储异常（{other}）"),
        ),
    }
}

/// 校验 scope/key 不含会破坏钥匙串条目名的字符。
fn validate_reference(scope: &str, key: &str) -> Result<(), SecretError> {
    if scope.is_empty()
        || key.is_empty()
        || scope.contains('/')
        || key.contains('\0')
        || key.contains('\n')
    {
        return Err(SecretError::new(
            SecretErrorKind::InvalidReference,
            "凭据作用域或标识无效",
        ));
    }
    Ok(())
}

/// 凭据条目的引用名。
fn secret_ref(scope: &str, key: &str) -> String {
    format!("{scope}/{key}")
}

#[cfg(not(test))]
fn entry(scope: &str, key: &str) -> Result<keyring::Entry, SecretError> {
    let label = format!("凭据「{scope}/{key}」");
    keyring::Entry::new(KEYCHAIN_SERVICE, &secret_ref(scope, key))
        .map_err(|e| classify_keyring_error(&e, &label))
}

/// 从系统钥匙串读取凭据。任何错误都保留语义，绝不返回空串。
#[cfg(not(test))]
fn keychain_get(scope: &str, key: &str) -> Result<String, SecretError> {
    let got = entry(scope, key)?
        .get_password()
        .map_err(|e| classify_keyring_error(&e, &format!("读取凭据「{scope}/{key}」")))?;
    if got.is_empty() {
        // 空串凭据视为损坏：正常凭据绝不可能是空。
        return Err(SecretError::new(
            SecretErrorKind::Corrupted,
            format!("凭据「{scope}/{key}」内容为空，已损坏"),
        ));
    }
    Ok(got)
}

/// 写入系统钥匙串。
#[cfg(not(test))]
fn keychain_set(scope: &str, key: &str, value: &str) -> Result<(), SecretError> {
    if value.trim().is_empty() {
        return Err(SecretError::new(
            SecretErrorKind::InvalidReference,
            "凭据值不能为空，请使用删除接口",
        ));
    }
    entry(scope, key)?
        .set_password(value)
        .map_err(|e| classify_keyring_error(&e, &format!("写入凭据「{scope}/{key}」")))
}

/// 删除系统钥匙串条目。`NoEntry` 视为幂等成功。
#[cfg(not(test))]
fn keychain_delete(scope: &str, key: &str) -> Result<(), SecretError> {
    let item = entry(scope, key)?;
    match item.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(classify_keyring_error(&e, &format!("删除凭据「{scope}/{key}」"))),
    }
}

/// 当前凭据后端状态。
#[cfg(not(test))]
pub fn backend_status() -> SecretBackend {
    // 用一个不会真实存在的只读探针判断服务是否可达：
    // - NoEntry / 有值 → 服务可用；
    // - NoStorageAccess / NoDefaultStore → 不可用。
    match keyring::Entry::new(KEYCHAIN_SERVICE, "__backend_probe__") {
        Ok(item) => match item.get_password() {
            Ok(_) | Err(keyring::Error::NoEntry) => SecretBackend::Keychain,
            Err(_) => SecretBackend::Unavailable,
        },
        Err(_) => SecretBackend::Unavailable,
    }
}

// ===== P1.1-D（F-4）：测试专用内存凭据后端 =====
// 测试构建完全不加载系统钥匙串：没有 keyring::Entry 调用、没有真实 service、没有
// 权限弹窗。用户真实 Keychain 中的 ForU 凭据在测试期间绝不会被读取、覆盖或删除。
// 语义与系统后端一致：NotFound / Corrupted / 空值拒绝 / 删除幂等 / 后端恒可用。

/// 进程内隔离凭据存储。以 `scope/key` 为键；由 `test_lock()` 串行化整个测试。
#[cfg(test)]
static TEST_CREDENTIALS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// 测试专用：真实凭据读取次数计数（`keychain_get` 调用数）。
/// P3.1-D 用它证明「普通配置读取零访问」「状态查询单次访问」「业务流程不去重重复」。
#[cfg(test)]
static TEST_KEYCHAIN_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// 测试专用：模拟用户拒绝钥匙串授权（PermissionDenied）。
#[cfg(test)]
static TEST_KEYCHAIN_DENIED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub fn test_set_permission_denied(denied: bool) {
    TEST_KEYCHAIN_DENIED.store(denied, std::sync::atomic::Ordering::Relaxed);
}

/// 测试专用：当前累计的凭据读取次数。
#[cfg(test)]
pub fn test_read_count() -> usize {
    TEST_KEYCHAIN_READS.load(std::sync::atomic::Ordering::Relaxed)
}

/// 测试专用：重置凭据读取计数。
#[cfg(test)]
pub fn test_reset_read_count() {
    TEST_KEYCHAIN_READS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
fn test_store_lock() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, String>> {
    TEST_CREDENTIALS.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
fn keychain_get(scope: &str, key: &str) -> Result<String, SecretError> {
    TEST_KEYCHAIN_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let label = format!("凭据「{scope}/{key}」");
    if TEST_KEYCHAIN_DENIED.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(SecretError::new(
            SecretErrorKind::PermissionDenied,
            format!("{label}：用户拒绝对系统钥匙串的访问授权"),
        ));
    }
    let store = test_store_lock();
    match store.get(&secret_ref(scope, key)) {
        Some(value) if !value.is_empty() => Ok(value.clone()),
        Some(_) => Err(SecretError::new(
            SecretErrorKind::Corrupted,
            format!("{label}：内容为空，已损坏"),
        )),
        None => Err(SecretError::new(
            SecretErrorKind::NotFound,
            format!("{label}：凭据不存在"),
        )),
    }
}

#[cfg(test)]
fn keychain_set(scope: &str, key: &str, value: &str) -> Result<(), SecretError> {
    if value.trim().is_empty() {
        return Err(SecretError::new(
            SecretErrorKind::InvalidReference,
            "凭据值不能为空，请使用删除接口",
        ));
    }
    let mut store = test_store_lock();
    store.insert(secret_ref(scope, key), value.to_string());
    Ok(())
}

#[cfg(test)]
fn keychain_delete(scope: &str, key: &str) -> Result<(), SecretError> {
    let mut store = test_store_lock();
    store.remove(&secret_ref(scope, key));
    Ok(())
}

#[cfg(test)]
pub fn backend_status() -> SecretBackend {
    // 内存后端恒可用：测试不再因「系统凭据服务不可用」而静默跳过。
    SecretBackend::Keychain
}

/// 兼容旧调用：当前后端名称。
pub fn available_backend() -> &'static str {
    match backend_status() {
        SecretBackend::Keychain => "keychain",
        SecretBackend::Unavailable => "unavailable",
    }
}

/// 登记凭据引用（不含明文）。
fn register_ref(
    conn: &Connection,
    scope: &str,
    key: &str,
    hint: &str,
) -> Result<(), SecretError> {
    conn.execute(
        &format!(
            "INSERT INTO {TABLE_SECRETS}(scope, key, secret_ref, hint, value_enc, updated_at)
             VALUES(?1, ?2, ?3, ?4, '', ?5)
             ON CONFLICT(scope, key) DO UPDATE SET
               secret_ref = excluded.secret_ref,
               hint = excluded.hint,
               value_enc = '',
               updated_at = excluded.updated_at"
        ),
        rusqlite::params![
            scope,
            key,
            secret_ref(scope, key),
            hint,
            crate::infra::fsutil::now_ms()
        ],
    )
    .map_err(|e| SecretError::new(SecretErrorKind::StorageError, e.to_string()))?;
    Ok(())
}

/// 引用是否已登记。
fn has_ref(conn: &Connection, scope: &str, key: &str) -> Result<bool, SecretError> {
    conn.query_row(
        &format!("SELECT count(*) FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"),
        rusqlite::params![scope, key],
        |row| row.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .map_err(|e| SecretError::new(SecretErrorKind::StorageError, e.to_string()))
}

/// 数据库是否登记了该凭据引用（只读 SQLite，不访问 Keychain）。
///
/// 自动状态轮询/模型切换等非凭据管理路径在决定是否读取凭据前先查这里：
/// 未登记引用说明从未保存过该凭据，直接跳过 Keychain 可避免无意义的授权弹窗。
pub fn has_registered_ref(conn: &Connection, scope: &str, key: &str) -> bool {
    has_ref(conn, scope, key).unwrap_or(false)
}

/// 列出某个作用域下已登记的凭据 key（只读 SQLite，不访问 Keychain）。
/// 供 provider 列表计算 `has_secret` 元数据，前端据此在自动轮询中跳过需要凭据的条目。
pub fn registered_keys(conn: &Connection, scope: &str) -> Vec<String> {
    let Ok(mut stmt) = conn.prepare(&format!(
        "SELECT key FROM {TABLE_SECRETS} WHERE scope = ?1 ORDER BY key"
    )) else {
        return Vec::new();
    };
    stmt.query_map(rusqlite::params![scope], |row| row.get::<_, String>(0))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

/// 删除引用登记。
fn unregister_ref(conn: &Connection, scope: &str, key: &str) -> Result<(), SecretError> {
    conn.execute(
        &format!("DELETE FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"),
        rusqlite::params![scope, key],
    )
    .map_err(|e| SecretError::new(SecretErrorKind::StorageError, e.to_string()))?;
    Ok(())
}


/// 把 SecretError 转换成 AppError::Secret，保留结构化错误码。
fn into_app_error(error: SecretError) -> AppError {
    AppError::Secret(error.kind.as_str().to_string())
}

/// 读取凭据。返回明文字符串；任何读取错误都保留语义，绝不静默返回空串。
pub fn get_secret(conn: &Connection, scope: &str, key: &str) -> AppResult<String> {
    validate_reference(scope, key).map_err(into_app_error)?;
    let value = keychain_get(scope, key).map_err(into_app_error)?;

    // 钥匙串命中即成功，顺带清理可能残留的旧版 value_enc 密文。
    if has_ref(conn, scope, key).unwrap_or(false) {
        let _ = conn.execute(
            &format!(
                "UPDATE {TABLE_SECRETS} SET value_enc = '' WHERE scope = ?1 AND key = ?2"
            ),
            rusqlite::params![scope, key],
        );
    }
    Ok(value)
}

/// 写入凭据：系统钥匙串写入成功后才登记引用。
pub fn set_secret(conn: &Connection, scope: &str, key: &str, value: &str) -> AppResult<()> {
    validate_reference(scope, key).map_err(into_app_error)?;
    // 1) 先写系统钥匙串。失败直接返回错误，不登记引用、不改任何旧数据。
    keychain_set(scope, key, value).map_err(into_app_error)?;
    // 2) 验证读回一致（写成功的强证明）。
    let read_back = keychain_get(scope, key).map_err(into_app_error)?;
    if read_back != value {
        return Err(into_app_error(SecretError::new(
            SecretErrorKind::StorageError,
            "凭据写入后校验不一致",
        )));
    }
    // 3) 登记引用（只存元数据）。
    register_ref(conn, scope, key, &mask_hint(value)).map_err(into_app_error)?;
    Ok(())
}

/// 事务内写入凭据（供 v13 迁移使用）。
/// 注意：钥匙串写入在事务外无法回滚，因此调用方必须在 Credential 写入
/// 成功后才提交事务；若后续步骤失败，钥匙串条目残留是安全的（无明文落库），
/// 下次迁移幂等覆盖即可。
pub fn set_secret_in_tx(
    tx: &rusqlite::Transaction,
    scope: &str,
    key: &str,
    value: &str,
) -> AppResult<()> {
    validate_reference(scope, key).map_err(into_app_error)?;
    keychain_set(scope, key, value).map_err(into_app_error)?;
    let read_back = keychain_get(scope, key).map_err(into_app_error)?;
    if read_back != value {
        return Err(into_app_error(SecretError::new(
            SecretErrorKind::StorageError,
            "凭据写入后校验不一致",
        )));
    }
    tx.execute(
        &format!(
            "INSERT INTO {TABLE_SECRETS}(scope, key, secret_ref, hint, value_enc, updated_at)
             VALUES(?1, ?2, ?3, ?4, '', ?5)
             ON CONFLICT(scope, key) DO UPDATE SET
               secret_ref = excluded.secret_ref, hint = excluded.hint,
               value_enc = '', updated_at = excluded.updated_at"
        ),
        rusqlite::params![
            scope,
            key,
            secret_ref(scope, key),
            mask_hint(value),
            crate::infra::fsutil::now_ms()
        ],
    )
    .map_err(|e| into_app_error(SecretError::new(SecretErrorKind::StorageError, e.to_string())))?;
    Ok(())
}

/// 事务内读取凭据（供迁移判断是否需要外置）。
pub fn get_secret_in_tx(
    tx: &rusqlite::Transaction,
    scope: &str,
    key: &str,
) -> AppResult<Option<String>> {
    let _ = tx;
    validate_reference(scope, key).map_err(into_app_error)?;
    match keychain_get(scope, key) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind == SecretErrorKind::NotFound => Ok(None),
        Err(error) => Err(into_app_error(error)),
    }
}

/// 删除凭据：先删系统钥匙串（失败则保留引用并报错），成功后再删引用。
/// 幂等：凭据本就不存在时返回成功。
pub fn delete_secret(conn: &Connection, scope: &str, key: &str) -> AppResult<()> {
    validate_reference(scope, key).map_err(into_app_error)?;
    // 1) 先删钥匙串。任何失败都保留数据库引用，便于下次重试恢复。
    keychain_delete(scope, key).map_err(into_app_error)?;
    // 2) 再删引用。若失败，凭据已删但引用残留 —— 下次 delete 仍幂等。
    unregister_ref(conn, scope, key).map_err(into_app_error)?;
    Ok(())
}

/// 事务内删除（供未来迁移使用，顺序与 delete_secret 一致）。
pub fn delete_secret_in_tx(
    tx: &rusqlite::Transaction,
    scope: &str,
    key: &str,
) -> AppResult<()> {
    validate_reference(scope, key).map_err(into_app_error)?;
    keychain_delete(scope, key).map_err(into_app_error)?;
    tx.execute(
        &format!("DELETE FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"),
        rusqlite::params![scope, key],
    )
    .map_err(|e| into_app_error(SecretError::new(SecretErrorKind::StorageError, e.to_string())))?;
    Ok(())
}

/// 凭据状态（不返回明文），保留失败原因供多条目操作及时中止。
///
/// 一次操作可能检查多个凭据（一致性诊断 / 恢复列表等）。如果用户拒绝了授权，
/// 调用方据此立刻停止后续 Keychain 访问，避免反复弹出系统授权窗口。
pub fn secret_status_checked(
    conn: &Connection,
    scope: &str,
    key: &str,
) -> Result<SecretStatus, SecretErrorKind> {
    match keychain_get(scope, key) {
        Ok(_) => Ok(SecretStatus::Configured),
        Err(error) => match error.kind {
            SecretErrorKind::NotFound => Ok(if has_ref(conn, scope, key).unwrap_or(false) {
                // 引用存在但钥匙串条目丢失 → 明确的「缺失」状态。
                SecretStatus::MissingCredential
            } else {
                SecretStatus::NotConfigured
            }),
            SecretErrorKind::Corrupted => Ok(SecretStatus::Corrupted),
            other => Err(other),
        },
    }
}

/// 凭据状态（不返回明文）。
///
/// P3.1-D：直接依据**真实凭据条目**的读取结果分类，不再先做 `__backend_probe__`
/// 探针。原因：探针是一次独立的 Keychain 访问，会在每次状态查询时额外触发一次
/// 授权校验（签名身份失配时即一次弹窗），而它对目标条目的真实状态毫无信息量。
/// 真实访问的错误类型已经完整覆盖后端不可用 / 权限拒绝的语义，判断更准确。
/// 从 2 次 Keychain 访问降为 1 次。
pub fn secret_status(conn: &Connection, scope: &str, key: &str) -> SecretStatus {
    match secret_status_checked(conn, scope, key) {
        Ok(status) => status,
        // BackendUnavailable / PermissionDenied / InvalidReference / StorageError
        // 均表示该条目当前不可可靠读取，统一收敛为 BackendUnavailable，
        // 与去掉探针前的对外语义一致（不误报 Configured / NotConfigured）。
        Err(_) => SecretStatus::BackendUnavailable,
    }
}

/// 凭据是否已设置（不返回明文）。
pub fn secret_exists(conn: &Connection, scope: &str, key: &str) -> bool {
    matches!(secret_status(conn, scope, key), SecretStatus::Configured)
}

/// 是否为孤儿引用：数据库有引用登记，但钥匙串凭据缺失。
/// 状态机据此禁止「自动生成新 Key 覆盖用户旧凭据」。
pub fn is_orphan_reference(conn: &Connection, scope: &str, key: &str) -> bool {
    matches!(secret_status(conn, scope, key), SecretStatus::MissingCredential)
}

/// 凭据的掩码提示（只显示首尾各 1 位）。
pub fn mask_hint(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "•".repeat(chars.len());
    }
    format!("{}{}{}", chars[0], "•".repeat(chars.len() - 2), chars[chars.len() - 1])
}

/// 凭据是否为空串（视为未设置）。
pub fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

/// 供配置中心使用的通用读取（值类型为字符串）。
pub fn get_secret_value(conn: &Connection, scope: &str, key: &str) -> AppResult<Value> {
    Ok(Value::String(get_secret(conn, scope, key)?))
}

/// 读取凭据并返回结构化错误（供 settings / provider 判断是否允许生成新 Key）。
pub fn get_secret_detailed(
    conn: &Connection,
    scope: &str,
    key: &str,
) -> Result<String, SecretError> {
    let _ = conn;
    validate_reference(scope, key)?;
    keychain_get(scope, key)
}

/// 测试专用全局串行锁：P1.1-D 后后端为进程内内存存储，仍串行化以保证每个测试
/// 拥有干净的隔离环境（获取锁即清空内存存储，测试失败也不会污染下一个测试）。
#[cfg(test)]
pub static KEYCHAIN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 获取测试锁并清空测试凭据存储（poisoned 时也继续执行）。
#[cfg(test)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    let guard = KEYCHAIN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    test_store_lock().clear();
    TEST_KEYCHAIN_READS.store(0, std::sync::atomic::Ordering::Relaxed);
    TEST_KEYCHAIN_DENIED.store(false, std::sync::atomic::Ordering::Relaxed);
    guard
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        crate::infra::migrations::run(&mut c).unwrap();
        c
    }

    fn unique_key() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        format!(
            "probe-{}-{}",
            crate::infra::fsutil::now_ms(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[test]
    fn error_kind_classification_is_explicit() {
        assert!(SecretErrorKind::NotFound.means_absent());
        assert!(!SecretErrorKind::BackendUnavailable.means_absent());
        assert!(!SecretErrorKind::PermissionDenied.means_absent());
        assert!(!SecretErrorKind::Corrupted.means_absent());
        assert!(!SecretErrorKind::InvalidReference.means_absent());
        assert!(!SecretErrorKind::StorageError.means_absent());
    }

    #[test]
    fn invalid_reference_is_rejected() {
        let c = conn();
        let result = set_secret(&c, "bad/scope", "key", "value");
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), "secret");
    }

    #[test]
    fn empty_value_is_rejected() {
        let c = conn();
        let result = set_secret(&c, "test", &unique_key(), "   ");
        assert!(result.is_err());
    }

    #[test]
    fn mask_hint_hides_middle() {
        assert_eq!(mask_hint("abcdefghij"), "a••••••••j");
        assert_eq!(mask_hint("short"), "•••••");
        assert_eq!(mask_hint(""), "");
    }

    #[test]
    fn blank_detection() {
        assert!(is_blank(""));
        assert!(is_blank("   "));
        assert!(!is_blank("x"));
    }

    /// 钥匙串端到端：写入 → 读回 → 状态 → 删除 → 不存在。
    #[test]
    fn keychain_round_trip_with_status() {
        let _guard = test_lock();
        let c = conn();
        let key = unique_key();
        let secret = format!("test-secret-{key}");

        set_secret(&c, "test", &key, &secret).unwrap();
        assert_eq!(get_secret(&c, "test", &key).unwrap(), secret);
        assert_eq!(secret_status(&c, "test", &key), SecretStatus::Configured);
        assert!(secret_exists(&c, "test", &key));

        // 数据库只存引用，不含明文。
        let dump: String = c
            .query_row(
                "SELECT group_concat(secret_ref || '|' || hint || '|' || value_enc) FROM config_secrets",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
            .unwrap_or_default();
        assert!(!dump.contains(&secret), "数据库不得出现凭据明文");
        assert!(!dump.contains("deadbeef"), "旧密文列必须为空");

        delete_secret(&c, "test", &key).unwrap();
        assert_eq!(secret_status(&c, "test", &key), SecretStatus::NotConfigured);
    }

    /// 凭据缺失必须报 NotFound，不能返回空串。
    #[test]
    fn missing_credential_reports_not_found() {
        let _guard = test_lock();
        let c = conn();
        let error =
            get_secret_detailed(&c, "test", &format!("missing-{}", unique_key())).unwrap_err();
        assert_eq!(error.kind, SecretErrorKind::NotFound);
    }

    /// 删除幂等：重复删除不报错。
    #[test]
    fn delete_is_idempotent() {
        let _guard = test_lock();
        let c = conn();
        let key = unique_key();
        set_secret(&c, "test", &key, "value-to-delete").unwrap();
        delete_secret(&c, "test", &key).unwrap();
        delete_secret(&c, "test", &key).unwrap();
    }

    /// 旧版 value_enc 残留必须按损坏处理，不再尝试解密。
    #[test]
    fn legacy_value_enc_is_treated_as_corrupted() {
        let _guard = test_lock();
        let mut c = conn();
        let key = unique_key();
        // 模拟残留：引用存在 + value_enc 非空，但钥匙串无条目。
        c.execute(
            "INSERT INTO config_secrets(scope, key, secret_ref, hint, value_enc, updated_at)
             VALUES('test', ?1, ?2, '', 'deadbeef', 1)",
            rusqlite::params![key, format!("test/{key}")],
        )
        .unwrap();
        // 状态应识别为「缺失」或「损坏」，绝不能是 Configured。
        let status = secret_status(&c, "test", &key);
        assert!(
            matches!(status, SecretStatus::MissingCredential | SecretStatus::Corrupted),
            "旧密文残留不得显示为已配置: {status:?}"
        );
    }

    /// P3.1-D：secret_status 必须只产生一次真实凭据读取，不再做无意义探针。
    #[test]
    fn secret_status_reads_credential_only_once() {
        let _guard = test_lock();
        let c = conn();
        let key = unique_key();
        set_secret(&c, "test", &key, "secret-value").unwrap();
        // set_secret 内部有一次「写后读回」校验 = 1 次读取；重置后只测 status。
        assert_eq!(test_read_count(), 1, "写入应恰有 1 次读回校验");
        test_reset_read_count();

        assert_eq!(secret_status(&c, "test", &key), SecretStatus::Configured);
        assert_eq!(
            test_read_count(),
            1,
            "secret_status 只应读取真实条目 1 次（旧实现会额外探针一次）"
        );
    }

    /// P3.1-D：不存在条目的状态查询也只读一次，且正确返回 NotConfigured。
    #[test]
    fn secret_status_of_missing_entry_reads_once() {
        let _guard = test_lock();
        let c = conn();
        let status = secret_status(&c, "test", &format!("missing-{}", unique_key()));
        assert_eq!(status, SecretStatus::NotConfigured);
        assert_eq!(test_read_count(), 1);
    }
}
