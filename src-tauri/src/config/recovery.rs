//! 凭据恢复包（P1.1-C.4）。
//!
//! 安全设计审查：`docs/P1.1-C.4-恢复包安全设计审查.md`（已通过）。
//!
//! - KDF：ring 的 PBKDF2-HMAC-SHA256，600,000 迭代，每包随机 16 字节 salt。
//! - AEAD：ring 的 AES-256-GCM，每条随机 12 字节 nonce，AAD 绑定 ref + kind。
//! - 随机数：ring 的 SystemRandom（操作系统 CSPRNG）。
//! - 无自制密码学；无设备 ID / HOSTNAME 参与密钥派生；
//!   密码不写包、不写日志、不写临时文件；明文凭据仅在内存中流转。
//!
//! 旧版明文兼容导出不实现（见审查文档 §7）。

use std::num::NonZeroU32;

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

/// 恢复包格式版本。
pub const FORMAT_VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"FORUCRED";
const KDF_ALGORITHM: &str = "pbkdf2-hmac-sha256";
const KDF_ITERATIONS: u32 = 600_000;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
/// 恢复密码最小长度（前端也校验）。
pub const MIN_PASSWORD_LEN: usize = 8;

/// 恢复包错误码（对外只返回码，不泄露凭据或密码信息）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryError {
    InvalidPasswordOrTampered,
    PackageCorrupted,
    FormatVersionUnsupported,
    InvalidFormat,
    PasswordTooShort,
    BackendUnavailable,
    Conflict,
}

impl RecoveryError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidPasswordOrTampered => "invalid_password_or_tampered",
            Self::PackageCorrupted => "package_corrupted",
            Self::FormatVersionUnsupported => "format_version_unsupported",
            Self::InvalidFormat => "invalid_format",
            Self::PasswordTooShort => "password_too_short",
            Self::BackendUnavailable => "backend_unavailable",
            Self::Conflict => "credential_conflict",
        }
    }
    fn into_app(self) -> AppError {
        AppError::Config(self.as_str().into())
    }
}

/// 一条加密的凭据条目。ref/kind 不加密但被 AAD 认证。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryEntry {
    /// 凭据引用（如 user/apiKey、provider/xxx）。
    pub secret_ref: String,
    /// 凭据类别：user_api_key / cli_api_key / provider。
    pub kind: String,
    /// 随机 nonce（hex）。
    pub nonce: String,
    /// AES-256-GCM 密封结果：密文 || 16 字节 tag（base64）。
    pub ciphertext: String,
}

/// 恢复包（可序列化为 JSON 文件）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryPackage {
    pub magic: String,
    pub format_version: u32,
    pub created_at: i64,
    pub app_version: String,
    pub kdf: String,
    pub kdf_iterations: u32,
    pub salt: String,
    pub entries: Vec<RecoveryEntry>,
    /// 规范化元数据 + 条目的 SHA-256（hex），用于结构完整性校验。
    pub checksum: String,
}

/// 待导出的凭据条目（明文仅在内存）。
#[derive(Debug, Clone)]
pub struct CredentialToExport {
    pub secret_ref: String,
    pub kind: String,
    pub value: String,
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn hex_decode(s: &str) -> Result<Vec<u8>, RecoveryError> {
    if s.len() % 2 != 0 {
        return Err(RecoveryError::PackageCorrupted);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16).ok_or(RecoveryError::PackageCorrupted)?;
        let lo = (pair[1] as char).to_digit(16).ok_or(RecoveryError::PackageCorrupted)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn derive_key(password: &str, salt: &[u8]) -> AppResult<[u8; KEY_LEN]> {
    let iterations = NonZeroU32::new(KDF_ITERATIONS)
        .ok_or_else(|| RecoveryError::InvalidFormat.into_app())?;
    let mut key = [0u8; KEY_LEN];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        iterations,
        salt,
        password.as_bytes(),
        &mut key,
    );
    Ok(key)
}

/// 计算包的校验和：对除 checksum 以外的规范化字段做 SHA-256。
/// 使用 serde_json 的确定性顺序（BTreeMap 特性不适用这里，字段是固定结构，
/// 顺序固定），因此同一包内容得到同一校验和。
fn compute_checksum(pkg: &RecoveryPackage) -> AppResult<String> {
    use sha2::{Digest, Sha256};
    let canonical = serde_json::json!({
        "magic": pkg.magic,
        "formatVersion": pkg.format_version,
        "createdAt": pkg.created_at,
        "appVersion": pkg.app_version,
        "kdf": pkg.kdf,
        "kdfIterations": pkg.kdf_iterations,
        "salt": pkg.salt,
        "entries": pkg.entries.iter().map(|e| serde_json::json!({
            "secretRef": e.secret_ref,
            "kind": e.kind,
            "nonce": e.nonce,
            "ciphertext": e.ciphertext,
        })).collect::<Vec<_>>(),
    });
    let bytes = serde_json::to_vec(&canonical).map_err(|e| AppError::Config(e.to_string()))?;
    let digest = Sha256::digest(&bytes);
    Ok(hex_encode(&digest))
}

/// AAD：绑定格式版本 + 引用 + 类别，防止条目被调换或移植到其它引用。
fn aad_for(secret_ref: &str, kind: &str) -> Vec<u8> {
    let mut aad = Vec::new();
    aad.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    aad.extend_from_slice(secret_ref.as_bytes());
    aad.push(0);
    aad.extend_from_slice(kind.as_bytes());
    aad
}

/// 创建一个加密恢复包。密码仅用于本次派生，不写入包、不缓存。
pub fn create_package(
    credentials: &[CredentialToExport],
    password: &str,
    app_version: &str,
) -> AppResult<RecoveryPackage> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(RecoveryError::PasswordTooShort.into_app());
    }
    let rng = SystemRandom::new();
    let mut salt = [0u8; SALT_LEN];
    rng.fill(&mut salt)
        .map_err(|_| RecoveryError::InvalidFormat.into_app())?;
    let key_bytes = derive_key(password, &salt)?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
        .map_err(|_| RecoveryError::InvalidFormat.into_app())?;
    let key = LessSafeKey::new(unbound);

    let mut entries = Vec::with_capacity(credentials.len());
    for cred in credentials {
        if cred.value.trim().is_empty() {
            continue;
        }
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rng.fill(&mut nonce_bytes)
            .map_err(|_| RecoveryError::InvalidFormat.into_app())?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);

        // 明文放入可变缓冲，加密后原地追加 tag；结束时清零。
        let mut plaintext = cred.value.as_bytes().to_vec();
        key.seal_in_place_append_tag(nonce, Aad::from(aad_for(&cred.secret_ref, &cred.kind)), &mut plaintext)
            .map_err(|_| RecoveryError::InvalidFormat.into_app())?;
        let ciphertext_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            &plaintext,
        );
        plaintext.fill(0);

        entries.push(RecoveryEntry {
            secret_ref: cred.secret_ref.clone(),
            kind: cred.kind.clone(),
            nonce: hex_encode(&nonce_bytes),
            ciphertext: ciphertext_b64,
        });
    }

    let mut pkg = RecoveryPackage {
        magic: String::from_utf8_lossy(MAGIC).to_string(),
        format_version: FORMAT_VERSION,
        created_at: crate::infra::fsutil::now_ms(),
        app_version: app_version.to_string(),
        kdf: KDF_ALGORITHM.to_string(),
        kdf_iterations: KDF_ITERATIONS,
        salt: hex_encode(&salt),
        entries,
        checksum: String::new(),
    };
    pkg.checksum = compute_checksum(&pkg)?;
    Ok(pkg)
}

/// 序列化恢复包为 JSON 字节（供写入用户选定文件）。
pub fn serialize_package(pkg: &RecoveryPackage) -> AppResult<Vec<u8>> {
    serde_json::to_vec_pretty(pkg).map_err(|e| AppError::Config(e.to_string()))
}

/// 解析并校验恢复包结构（不解密）。
pub fn parse_package(bytes: &[u8]) -> AppResult<RecoveryPackage> {
    let pkg: RecoveryPackage =
        serde_json::from_slice(bytes).map_err(|_| RecoveryError::PackageCorrupted.into_app())?;
    if pkg.magic.as_bytes() != MAGIC {
        return Err(RecoveryError::InvalidFormat.into_app());
    }
    if pkg.format_version != FORMAT_VERSION {
        return Err(RecoveryError::FormatVersionUnsupported.into_app());
    }
    if pkg.kdf != KDF_ALGORITHM {
        return Err(RecoveryError::InvalidFormat.into_app());
    }
    let expected = compute_checksum(&pkg)?;
    if expected != pkg.checksum {
        return Err(RecoveryError::PackageCorrupted.into_app());
    }
    Ok(pkg)
}

/// 解密恢复包中的全部条目。返回 (secret_ref, kind, 明文值)。
/// 密码错误 / 密文篡改 → `invalid_password_or_tampered`；不部分返回。
pub fn decrypt_package(pkg: &RecoveryPackage, password: &str) -> AppResult<Vec<(String, String, String)>> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(RecoveryError::PasswordTooShort.into_app());
    }
    let salt = hex_decode(&pkg.salt).map_err(|e| e.into_app())?;
    if salt.len() != SALT_LEN {
        return Err(RecoveryError::PackageCorrupted.into_app());
    }
    let iterations = NonZeroU32::new(pkg.kdf_iterations)
        .ok_or_else(|| RecoveryError::InvalidFormat.into_app())?;
    let mut key_bytes = [0u8; KEY_LEN];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        iterations,
        &salt,
        password.as_bytes(),
        &mut key_bytes,
    );
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
        .map_err(|_| RecoveryError::InvalidFormat.into_app())?;
    let key = LessSafeKey::new(unbound);

    let mut out = Vec::with_capacity(pkg.entries.len());
    for entry in &pkg.entries {
        let nonce_bytes = hex_decode(&entry.nonce).map_err(|e| e.into_app())?;
        if nonce_bytes.len() != NONCE_LEN {
            return Err(RecoveryError::PackageCorrupted.into_app());
        }
        let nonce = Nonce::assume_unique_for_key({
            let mut arr = [0u8; NONCE_LEN];
            arr.copy_from_slice(&nonce_bytes);
            arr
        });
        let mut buf = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &entry.ciphertext,
        )
        .map_err(|_| RecoveryError::PackageCorrupted.into_app())?;
        let plain = key
            .open_in_place(nonce, Aad::from(aad_for(&entry.secret_ref, &entry.kind)), &mut buf)
            .map_err(|_| RecoveryError::InvalidPasswordOrTampered.into_app())?;
        let value = String::from_utf8(plain.to_vec())
            .map_err(|_| RecoveryError::InvalidPasswordOrTampered.into_app())?;
        if value.trim().is_empty() {
            return Err(RecoveryError::PackageCorrupted.into_app());
        }
        buf.fill(0);
        out.push((entry.secret_ref.clone(), entry.kind.clone(), value));
    }
    // 密钥材料清零。
    key_bytes.fill(0);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_credentials() -> Vec<CredentialToExport> {
        vec![
            CredentialToExport {
                secret_ref: "user/apiKey".into(),
                kind: "user_api_key".into(),
                value: "sk-test-user-key-1234567890".into(),
            },
            CredentialToExport {
                secret_ref: "user/cliApiKey".into(),
                kind: "cli_api_key".into(),
                value: "cli-test-key-abcdef".into(),
            },
            CredentialToExport {
                secret_ref: "provider/probe".into(),
                kind: "provider".into(),
                value: "sk-test-provider-key".into(),
            },
        ]
    }

    #[test]
    fn round_trip_with_correct_password() {
        let pkg = create_package(&sample_credentials(), "correct-password", "1.0.0").unwrap();
        let bytes = serialize_package(&pkg).unwrap();
        let parsed = parse_package(&bytes).unwrap();
        let decrypted = decrypt_package(&parsed, "correct-password").unwrap();
        assert_eq!(decrypted.len(), 3);
        assert_eq!(decrypted[0].2, "sk-test-user-key-1234567890");
        assert_eq!(decrypted[1].2, "cli-test-key-abcdef");
        assert_eq!(decrypted[2].2, "sk-test-provider-key");
    }

    #[test]
    fn wrong_password_is_rejected() {
        let pkg = create_package(&sample_credentials(), "correct-password", "1.0.0").unwrap();
        let err = decrypt_package(&pkg, "wrong-password").unwrap_err();
        assert_eq!(err.kind(), "config");
        assert!(err.message().contains(RecoveryError::InvalidPasswordOrTampered.as_str()));
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let mut pkg = create_package(&sample_credentials(), "correct-password", "1.0.0").unwrap();
        // 篡改密文后重算校验和（模拟攻击者同时改校验和），仍应被 GCM tag 拒绝。
        let mut bytes = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &pkg.entries[0].ciphertext,
        ).unwrap();
        bytes[0] ^= 0xFF;
        pkg.entries[0].ciphertext = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD, &bytes,
        );
        pkg.checksum = compute_checksum(&pkg).unwrap();
        let err = decrypt_package(&pkg, "correct-password").unwrap_err();
        assert!(err.message().contains(RecoveryError::InvalidPasswordOrTampered.as_str()));
    }

    #[test]
    fn corrupted_file_is_rejected() {
        let err = parse_package(b"not a json").unwrap_err();
        assert!(err.message().contains(RecoveryError::PackageCorrupted.as_str()));
    }

    #[test]
    fn format_version_is_checked() {
        let mut pkg = create_package(&sample_credentials(), "correct-password", "1.0.0").unwrap();
        pkg.format_version = 999;
        let err = parse_package(&serialize_package(&pkg).unwrap()).unwrap_err();
        assert!(err.message().contains(RecoveryError::FormatVersionUnsupported.as_str()));
    }

    #[test]
    fn short_password_is_rejected() {
        let err = create_package(&sample_credentials(), "short", "1.0.0").unwrap_err();
        assert!(err.message().contains(RecoveryError::PasswordTooShort.as_str()));
    }

    /// 恢复包中不得出现任何明文凭据。
    #[test]
    fn package_contains_no_plaintext() {
        let pkg = create_package(&sample_credentials(), "correct-password", "1.0.0").unwrap();
        let bytes = serialize_package(&pkg).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("sk-test-user-key-1234567890"));
        assert!(!text.contains("cli-test-key-abcdef"));
        assert!(!text.contains("sk-test-provider-key"));
    }

    /// 把一条的密文挪到另一条的引用下必须被 AAD 拒绝（防止条目被移植）。
    /// 注意：连同 ref/kind 一起整体交换条目是合法的（元组自洽），不是攻击。
    #[test]
    fn swapped_ciphertext_between_refs_is_rejected() {
        let mut pkg = create_package(&sample_credentials(), "correct-password", "1.0.0").unwrap();
        let c0 = pkg.entries[0].ciphertext.clone();
        pkg.entries[0].ciphertext = pkg.entries[1].ciphertext.clone();
        pkg.entries[1].ciphertext = c0;
        pkg.checksum = compute_checksum(&pkg).unwrap();
        let err = decrypt_package(&pkg, "correct-password").unwrap_err();
        assert!(err.message().contains(RecoveryError::InvalidPasswordOrTampered.as_str()));
    }
}
