//! SHA-256 流式计算（不整文件读入内存）。

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult};

pub fn sha256_file_sync(path: &Path, mut on_progress: impl FnMut(u64)) -> AppResult<String> {
    let result = sha256_file_sync_inner(path, |read| {
        on_progress(read);
        false
    })?;
    Ok(result.expect("sha256_file_sync 的回调从不请求中止"))
}

/// 与 sha256_file_sync 相同，但进度回调返回 true 可随时中止哈希（用于校验中取消）。
/// 中止时返回 Ok(None)，已计算的部分哈希被丢弃。
pub fn sha256_file_sync_cancel(
    path: &Path,
    mut on_progress: impl FnMut(u64) -> bool,
) -> AppResult<Option<String>> {
    sha256_file_sync_inner(path, |read| on_progress(read))
}

/// 回调返回 true 表示请求中止（返回 Ok(None)）。
fn sha256_file_sync_inner(
    path: &Path,
    mut on_progress: impl FnMut(u64) -> bool,
) -> AppResult<Option<String>> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| AppError::Io(format!("打开 {} 失败: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut read_total: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        read_total += n as u64;
        if on_progress(read_total) {
            return Ok(None);
        }
    }
    Ok(Some(hex::encode(hasher.finalize())))
}

pub async fn sha256_file(path: std::path::PathBuf) -> AppResult<String> {
    tokio::task::spawn_blocking(move || sha256_file_sync(&path, |_| {}))
        .await
        .map_err(|e| AppError::Io(format!("哈希任务失败: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn hashes_known_content() {
        let dir = std::env::temp_dir().join(format!("llm-hash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        let mut f = std::fs::File::create(&file).unwrap();
        f.write_all(b"abc").unwrap();
        drop(f);
        let digest = sha256_file_sync(&file, |_| {}).unwrap();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
