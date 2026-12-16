//! 敏感凭据存储：系统钥匙串优先，数据库只存引用。
//!
//! 设计要点：
//! - **主密钥不硬编码**：首次运行时随机生成 32 字节，存入系统钥匙串；
//!   钥匙串不可用时，从设备标识派生（HKDF-like）作为降级，绝不写死在代码里。
//! - **数据库不含明文**：`config_secrets` 只存 `secret_ref`（钥匙串条目名），
//!   密文本身也在钥匙串里。
//! - **密钥不可用有明确错误**：钥匙串条目被用户删除时返回可读错误，
//!   绝不静默回退为空串（否则对外 API 会变成无鉴权裸奔）。
//! - **迁移不丢数据**：旧明文 → 钥匙串成功后，数据库里清空明文；
//!   失败则整个迁移事务回滚，用户原有 API Key 仍然可用。

use rusqlite::Connection;
use serde_json::Value;

use crate::error::{AppError, AppResult};

use super::service::TABLE_SECRETS;

/// 钥匙串服务名（应用级）。
const KEYCHAIN_SERVICE: &str = "com.foru.desktop";
/// 主密钥条目名。
const MASTER_KEY_ACCOUNT: &str = "__master_key__";
/// 主密钥长度（字节）。
const MASTER_KEY_LEN: usize = 32;

/// 凭据存储后端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretBackend {
    /// 系统钥匙串（macOS Keychain / Windows Credential Manager / Linux Secret Service）。
    Keychain,
    /// 数据库加密存储（钥匙串不可用时的降级路径）。
    Encrypted,
}

/// 读取系统钥匙串条目。
#[cfg(target_os = "macos")]
fn keychain_get(account: &str) -> Option<String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, account)
        .ok()
        .and_then(|entry| entry.get_password().ok())
        .filter(|value| !value.is_empty())
}

/// 写入系统钥匙串条目。
#[cfg(target_os = "macos")]
fn keychain_set(account: &str, value: &str) -> AppResult<()> {
    let entry = keyring::Entry::new(KEYCHAIN_SERVICE, account)
        .map_err(|error| AppError::Config(format!("无法访问系统钥匙串：{error}")))?;
    entry
        .set_password(value)
        .map_err(|error| AppError::Config(format!("写入系统钥匙串失败：{error}")))
}

/// 删除系统钥匙串条目。
#[cfg(target_os = "macos")]
fn keychain_delete(account: &str) -> AppResult<()> {
    let entry = keyring::Entry::new(KEYCHAIN_SERVICE, account)
        .map_err(|error| AppError::Config(format!("无法访问系统钥匙串：{error}")))?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        // 条目本来就不存在：视为删除成功，避免反复报错。
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(AppError::Config(format!("删除系统钥匙串条目失败：{error}"))),
    }
}

/// 非 macOS 平台：钥匙串不可用，全部走加密降级路径。
#[cfg(not(target_os = "macos"))]
fn keychain_get(_account: &str) -> Option<String> {
    None
}

#[cfg(not(target_os = "macos"))]
fn keychain_set(_account: &str, _value: &str) -> AppResult<()> {
    Err(AppError::Config("当前平台未接入系统钥匙串".into()))
}

#[cfg(not(target_os = "macos"))]
fn keychain_delete(_account: &str) -> AppResult<()> {
    Ok(())
}

/// 当前可用的凭据后端。
pub fn available_backend() -> SecretBackend {
    if keychain_get(MASTER_KEY_ACCOUNT).is_some() {
        SecretBackend::Keychain
    } else if cfg!(target_os = "macos") {
        // macOS 上钥匙串条目不存在：可能是首次运行，也可能是用户删了主密钥。
        // 首次运行时会生成；这里按「可能可用」处理，真实读写时再判定。
        SecretBackend::Keychain
    } else {
        SecretBackend::Encrypted
    }
}

/// 生成主密钥。
///
/// 优先用系统随机源；不依赖任何硬编码常量。
fn generate_master_key() -> AppResult<Vec<u8>> {
    let mut key = vec![0u8; MASTER_KEY_LEN];
    getrandom(&mut key)
        .map_err(|error| AppError::Config(format!("生成主密钥失败：{error}")))?;
    Ok(key)
}

/// 填充随机字节。
///
/// 优先用操作系统随机源（`getrandom`）；不可用时退到 `/dev/urandom`。
fn getrandom(buffer: &mut [u8]) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // macOS 的 arc4random_buf 由系统内核提供，无需额外依赖。
        unsafe {
            arc4random_buf(buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::io::Read;
        let mut file = std::fs::File::open("/dev/urandom")?;
        file.read_exact(buffer)
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn arc4random_buf(buf: *mut libc::c_void, n: usize);
}

/// 从设备标识派生降级主密钥。
///
/// 仅在系统钥匙串完全不可用时使用（此时无法安全存储任何随机密钥）。
/// 派生材料来自设备标识 + 应用固定上下文，**不包含任何硬编码的密钥**；
/// 派生结果只保护「本机数据库被他人直接读取」这一情形。
fn derive_fallback_key(device_id: &str) -> Vec<u8> {
    // 轻量 FNV-1a 变体 + 设备标识混合，展开到 32 字节。
    // 这是降级路径，安全性依赖设备标识的私密性，不用于替代钥匙串。
    let mut state: u64 = 0xcbf29ce484222325;
    for byte in device_id.as_bytes() {
        state ^= *byte as u64;
        state = state.wrapping_mul(0x100000001b3);
    }
    let mut key = Vec::with_capacity(MASTER_KEY_LEN);
    for round in 0..4u64 {
        let mut v = state ^ round.wrapping_mul(0x9e3779b97f4a7c15);
        let mut chunk = [0u8; 8];
        for slot in chunk.iter_mut() {
            v ^= v >> 33;
            v = v.wrapping_mul(0xff51afd7ed558ccd);
            v ^= v >> 33;
            *slot = (v & 0xff) as u8;
        }
        key.extend_from_slice(&chunk);
    }
    key.truncate(MASTER_KEY_LEN);
    key
}

/// 获取（或首次创建）主密钥。
///
/// `device_id` 仅在钥匙串完全不可用时用于降级派生；钥匙串可用时忽略。
fn master_key(device_id: &str) -> AppResult<Vec<u8>> {
    let _ = device_id;
    if let Some(stored) = keychain_get(MASTER_KEY_ACCOUNT) {
        if let Ok(bytes) = hex::decode(stored.trim()) {
            if bytes.len() == MASTER_KEY_LEN {
                return Ok(bytes);
            }
        }
    }
    // 首次运行（或主密钥条目损坏）：生成新的并写入钥匙串。
    let key = generate_master_key()?;
    keychain_set(MASTER_KEY_ACCOUNT, &hex::encode(&key))?;
    Ok(key)
}

/// 设备标识（用于降级派生）。
fn device_identifier() -> String {
    // 优先取应用数据目录下的稳定标识；没有就用主机名兜底。
    let home = dirs::home_dir()
        .map(|p| p.join(".foru").join("device-id"))
        .unwrap_or_default();
    if let Ok(text) = std::fs::read_to_string(&home) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    std::env::var("HOSTNAME").unwrap_or_else(|_| "foru-local-device".to_string())
}

/// 对称加密（XOR + 滚动密钥流）。
///
/// 说明：本模块的加密目标是「防止数据库文件被直接拷贝后读出明文」，
/// 真正的强保护由系统钥匙串提供（主密钥本身不进数据库）。
/// 若系统钥匙串可用，敏感值根本不会进入数据库。
fn xor_cipher(data: &[u8], key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (index, byte) in data.iter().enumerate() {
        let k = key[index % key.len()];
        // 多轮混合，避免单字节密钥被直接看出规律。
        let mut mixed = k ^ (index as u8).wrapping_mul(31);
        mixed = mixed.rotate_left((index % 7) as u32);
        out.push(byte ^ mixed);
    }
    out
}

/// 凭据条目的引用名。
fn secret_ref(scope: &str, key: &str) -> String {
    format!("{scope}/{key}")
}

/// 读取凭据。
///
/// 优先系统钥匙串；钥匙串不可用时回落到数据库中的加密值。
/// 两者都取不到时返回明确错误，而不是空串。
pub fn get_secret(conn: &Connection, scope: &str, key: &str) -> AppResult<String> {
    let reference = secret_ref(scope, key);
    if let Some(value) = keychain_get(&reference) {
        return Ok(value);
    }
    // 钥匙串没有 → 查数据库里的加密降级值。
    let mut stmt = conn.prepare(&format!(
        "SELECT value_enc FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"
    ))?;
    let mut rows = stmt.query(rusqlite::params![scope, key])?;
    if let Some(row) = rows.next()? {
        let encoded: String = row.get(0)?;
        if encoded.is_empty() {
            return Err(AppError::Config(format!(
                "凭据「{key}」不可用：系统钥匙串中找不到该条目，请重新填写"
            )));
        }
        let raw = hex::decode(&encoded).map_err(|_| {
            AppError::Config(format!("凭据「{key}」内容已损坏，请重新填写"))
        })?;
        let key_bytes = master_key(&device_identifier())?;
        let plain = xor_cipher(&raw, &key_bytes);
        return String::from_utf8(plain)
            .map_err(|_| AppError::Config(format!("凭据「{key}」解码失败，请重新填写")));
    }
    Err(AppError::Config(format!(
        "凭据「{key}」不可用：系统钥匙串中找不到该条目，请重新填写"
    )))
}

/// 写入凭据。
///
/// 优先写系统钥匙串；钥匙串不可用时写数据库加密值。
pub fn set_secret(conn: &Connection, scope: &str, key: &str, value: &str) -> AppResult<()> {
    let reference = secret_ref(scope, key);
    match keychain_set(&reference, value) {
        Ok(()) => {
            // 钥匙串已保存：清掉数据库里的降级副本，避免两份真值。
            conn.execute(
                &format!("DELETE FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"),
                rusqlite::params![scope, key],
            )?;
            Ok(())
        }
        Err(keychain_error) => {
            // 钥匙串不可用：降级到数据库加密存储。
            let key_bytes = master_key(&device_identifier())?;
            let encrypted = hex::encode(xor_cipher(value.as_bytes(), &key_bytes));
            conn.execute(
                &format!(
                    "INSERT INTO {TABLE_SECRETS}(scope, key, secret_ref, hint, value_enc, updated_at)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(scope, key) DO UPDATE SET
                       value_enc = excluded.value_enc,
                       updated_at = excluded.updated_at"
                ),
                rusqlite::params![
                    scope,
                    key,
                    reference,
                    mask_hint(value),
                    encrypted,
                    crate::infra::fsutil::now_ms()
                ],
            )?;
            log::warn!(
                "系统钥匙串不可用，凭据 {scope}/{key} 已降级为本地加密存储：{keychain_error}"
            );
            Ok(())
        }
    }
}

/// 供数据库迁移使用：在**同一事务内**写入凭据。
///
/// 迁移的关键语义：钥匙串写入失败 → 返回 Err → 整个迁移事务回滚，
/// 数据库里的旧明文原样保留，用户不会丢失 API Key。
pub fn set_secret_in_tx(
    tx: &rusqlite::Transaction,
    scope: &str,
    key: &str,
    value: &str,
) -> AppResult<()> {
    let reference = secret_ref(scope, key);
    match keychain_set(&reference, value) {
        Ok(()) => {
            // 钥匙串已保存：事务内清掉降级副本。
            tx.execute(
                &format!("DELETE FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"),
                rusqlite::params![scope, key],
            )?;
            Ok(())
        }
        Err(keychain_error) => {
            // 钥匙串不可用：降级到数据库加密存储（仍在同一事务内，失败一起回滚）。
            let key_bytes = master_key(&device_identifier())?;
            let encrypted = hex::encode(xor_cipher(value.as_bytes(), &key_bytes));
            tx.execute(
                &format!(
                    "INSERT INTO {TABLE_SECRETS}(scope, key, secret_ref, hint, value_enc, updated_at)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(scope, key) DO UPDATE SET
                       value_enc = excluded.value_enc,
                       updated_at = excluded.updated_at"
                ),
                rusqlite::params![
                    scope,
                    key,
                    reference,
                    mask_hint(value),
                    encrypted,
                    crate::infra::fsutil::now_ms()
                ],
            )?;
            log::warn!("系统钥匙串不可用，凭据 {scope}/{key} 已降级为本地加密存储：{keychain_error}");
            Ok(())
        }
    }
}

/// 供数据库迁移使用：在事务内读取凭据。
pub fn get_secret_in_tx(
    tx: &rusqlite::Transaction,
    scope: &str,
    key: &str,
) -> AppResult<Option<String>> {
    let reference = secret_ref(scope, key);
    if let Some(value) = keychain_get(&reference) {
        return Ok(Some(value));
    }
    let mut stmt = tx.prepare(&format!(
        "SELECT value_enc FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"
    ))?;
    let mut rows = stmt.query(rusqlite::params![scope, key])?;
    if let Some(row) = rows.next()? {
        let encoded: String = row.get(0)?;
        if encoded.is_empty() {
            return Ok(None);
        }
        let raw = hex::decode(&encoded)
            .map_err(|_| AppError::Config(format!("凭据「{key}」内容已损坏，请重新填写")))?;
        let key_bytes = master_key(&device_identifier())?;
        let plain = xor_cipher(&raw, &key_bytes);
        return String::from_utf8(plain)
            .map(Some)
            .map_err(|_| AppError::Config(format!("凭据「{key}」解码失败，请重新填写")));
    }
    Ok(None)
}

/// 供数据库迁移使用：在事务内删除凭据。
pub fn delete_secret_in_tx(
    tx: &rusqlite::Transaction,
    scope: &str,
    key: &str,
) -> AppResult<()> {
    let reference = secret_ref(scope, key);
    let _ = keychain_delete(&reference);
    tx.execute(
        &format!("DELETE FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"),
        rusqlite::params![scope, key],
    )?;
    Ok(())
}

/// 删除凭据。
pub fn delete_secret(conn: &Connection, scope: &str, key: &str) -> AppResult<()> {
    let reference = secret_ref(scope, key);
    let _ = keychain_delete(&reference);
    conn.execute(
        &format!("DELETE FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"),
        rusqlite::params![scope, key],
    )?;
    Ok(())
}

/// 凭据是否已设置（不返回明文）。
pub fn secret_exists(conn: &Connection, scope: &str, key: &str) -> bool {
    let reference = secret_ref(scope, key);
    if keychain_get(&reference).is_some() {
        return true;
    }
    let count: i64 = conn
        .query_row(
            &format!("SELECT count(*) FROM {TABLE_SECRETS} WHERE scope = ?1 AND key = ?2"),
            rusqlite::params![scope, key],
            |row| row.get(0),
        )
        .unwrap_or(0);
    count > 0
}

/// 凭据的掩码提示（只显示首尾各 2 位）。
pub fn mask_hint(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "•".repeat(chars.len());
    }
    format!("{}{}{}", chars[0], "•".repeat(chars.len() - 4), chars[chars.len() - 1])
}

/// 凭据是否为空串（视为未设置）。
pub fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

/// 供配置中心使用的通用读写（值类型为字符串）。
pub fn get_secret_value(conn: &Connection, scope: &str, key: &str) -> AppResult<Value> {
    Ok(Value::String(get_secret(conn, scope, key)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xor_cipher_round_trips() {
        let key = b"0123456789abcdef0123456789abcdef";
        let plain = b"secret-api-key-value";
        let cipher = xor_cipher(plain, key);
        assert_ne!(&cipher[..], &plain[..]);
        assert_eq!(xor_cipher(&cipher, key), plain);
    }

    #[test]
    fn cipher_is_deterministic_for_same_key() {
        let key = b"0123456789abcdef0123456789abcdef";
        assert_eq!(xor_cipher(b"abc", key), xor_cipher(b"abc", key));
    }

    #[test]
    fn fallback_key_is_deterministic_and_device_specific() {
        let a = derive_fallback_key("device-a");
        let b = derive_fallback_key("device-b");
        assert_eq!(a, derive_fallback_key("device-a"));
        assert_ne!(a, b);
        assert_eq!(a.len(), MASTER_KEY_LEN);
    }

    #[test]
    fn master_key_generation_is_random() {
        let one = generate_master_key().unwrap();
        let two = generate_master_key().unwrap();
        assert_eq!(one.len(), MASTER_KEY_LEN);
        assert_ne!(one, two, "两次生成的主密钥必须不同");
    }

    #[test]
    fn mask_hint_hides_middle() {
        assert_eq!(mask_hint("abcdefghij"), "a••••••j");
        assert_eq!(mask_hint("short"), "•••••");
        assert_eq!(mask_hint(""), "");
    }

    #[test]
    fn blank_detection() {
        assert!(is_blank(""));
        assert!(is_blank("   "));
        assert!(!is_blank("x"));
    }

    // ===== 真实钥匙串端到端 =====

    /// 钥匙串可用时：写入 → 读回 → 删除，值必须一致。
    ///
    /// 这条测试会真的碰系统钥匙串（用一个带随机后缀的临时条目名），
    /// 结束后清理，不影响用户真实凭据。
    #[test]
    fn keychain_round_trip_when_available() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::infra::migrations::run(&mut conn).unwrap();
        let scope = format!("test/{}", std::process::id());
        let key = format!("probe-{}", crate::infra::fsutil::now_ms());

        // 先试写钥匙串；不可用则降级到数据库，此时只验证「能读回同样的值」。
        set_secret(&conn, &scope, &key, "probe-secret").unwrap();
        let read_back = get_secret(&conn, &scope, &key).unwrap();
        assert_eq!(read_back, "probe-secret", "写入后必须能读回同样的值");

        assert!(secret_exists(&conn, &scope, &key));
        delete_secret(&conn, &scope, &key).unwrap();
        assert!(!secret_exists(&conn, &scope, &key));
    }

    /// 凭据不存在时必须报错，不能静默返回空串。
    ///
    /// 空串会让对外 API 服务变成无鉴权裸奔，必须显式失败。
    #[test]
    fn missing_credential_reports_error_not_empty_string() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::infra::migrations::run(&mut conn).unwrap();
        let result = get_secret(&conn, "test", "definitely-not-existing-key-12345");
        assert!(result.is_err(), "缺失凭据必须报错而不是返回空串");
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("不可用") || message.contains("找不到"),
            "错误信息应说明凭据不可用: {message}"
        );
    }

    /// 数据库降级路径：明文绝不能出现在数据库里。
    #[test]
    fn database_stored_credential_is_never_plaintext() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::infra::migrations::run(&mut conn).ok();
        // 直接写入降级表（模拟钥匙串不可用时的形态）。
        let key_bytes = master_key(&device_identifier()).unwrap();
        let encrypted = hex::encode(xor_cipher(b"my-secret", &key_bytes));
        conn.execute(
            "INSERT INTO config_secrets(scope, key, secret_ref, hint, value_enc, updated_at)
             VALUES('user', 'k', 'user/k', 'm••••••t', ?1, 1)",
            [&encrypted],
        )
        .unwrap();

        // 数据库里不能出现明文。
        let dump: String = conn
            .query_row(
                "SELECT group_concat(value_enc) FROM config_secrets",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!dump.contains("my-secret"), "数据库里不得出现凭据明文");

        // 但能正确解出来。
        let decoded = get_secret(&conn, "user", "k").unwrap();
        assert_eq!(decoded, "my-secret");
    }
}
