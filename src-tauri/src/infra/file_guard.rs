//! 外部编辑冲突保护。
//!
//! 编码 Agent 的典型事故：读了 `src/a.ts` → 用户在编辑器里改了几行 → Agent 按旧内容
//! 写回，用户的改动无声消失。这里在 Agent 读取文件时记下指纹，写入前再比对一次；
//! 若期间文件被外部改动，就拒绝这次写入并让模型重新读取最新内容。
//!
//! 状态只存活在内存、按绝对路径索引，不落盘、不收集正文；进程重启后自然清空。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

/// 最多记住多少个文件指纹，防止长会话无限增长。
const MAX_TRACKED: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Fingerprint {
    len: u64,
    modified_ns: u128,
}

fn fingerprints() -> &'static Mutex<HashMap<PathBuf, Fingerprint>> {
    static STORE: OnceLock<Mutex<HashMap<PathBuf, Fingerprint>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified_ns = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(Fingerprint { len: meta.len(), modified_ns })
}

/// 记住文件此刻的状态。文件不存在时清除旧记录（视为「尚未创建」）。
pub fn observe(path: &Path) {
    let Ok(mut store) = fingerprints().lock() else {
        return;
    };
    match fingerprint(path) {
        Some(fp) => {
            if !store.contains_key(path) && store.len() >= MAX_TRACKED {
                // HashMap 无顺序，删掉任意一个旧条目即可；指纹只用于冲突提示，
                // 漏掉一个最旧文件远好过无限占用内存。
                if let Some(key) = store.keys().next().cloned() {
                    store.remove(&key);
                }
            }
            store.insert(path.to_path_buf(), fp);
        }
        None => {
            store.remove(path);
        }
    }
}

/// 写入前检查：从未读过（没有记录）时放行；读过但文件已变化时返回可执行的提示。
pub fn check(path: &Path) -> Result<(), String> {
    let saved = {
        let Ok(store) = fingerprints().lock() else {
            return Ok(());
        };
        store.get(path).cloned()
    };
    let Some(saved) = saved else {
        return Ok(());
    };
    if fingerprint(path).as_ref() == Some(&saved) {
        return Ok(());
    }
    let name = path
        .file_name()
        .and_then(|item| item.to_str())
        .unwrap_or("该文件");
    Err(format!(
        "文件 {name} 在智能体上次读取后已被外部修改（内容或时间戳变化）。为避免覆盖你的改动，本次写入已跳过；请先重新读取该文件，再基于最新版本修改。"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "foru-file-guard-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.rs");
        std::fs::write(&path, "fn main() {}\n").unwrap();
        path
    }

    #[test]
    fn detects_external_changes_and_accepts_after_reobserve() {
        let path = temp_file("changed");
        // 没观测过时一律放行。
        assert!(check(&path).is_ok());
        observe(&path);
        assert!(check(&path).is_ok());

        std::fs::write(&path, "fn main() { println!(\"user edit\"); }\n").unwrap();
        let error = check(&path).unwrap_err();
        assert!(error.contains("a.rs"));
        assert!(error.contains("外部修改"));

        // 重新读取（observe）后恢复放行。
        observe(&path);
        assert!(check(&path).is_ok());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn detects_external_deletion() {
        let path = temp_file("deleted");
        observe(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(check(&path).is_err());
        // 文件不存在时 observe 会清掉记录，之后新建同路径不再误报。
        observe(&path);
        assert!(check(&path).is_ok());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
