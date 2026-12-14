//! 工作区检查点（Codex 式时间线回退）。
//!
//! 与工具级单文件备份互补：
//! - `backup_file` 只覆盖写工具返回里带 backup 的文件，shell / MCP 工具的写入无从追溯；
//! - 检查点在「本回合第一次写操作前」对整个工作区的文本文件做一次轻量快照，
//!   用户可以一键把工作区整体回退到任意检查点，且完全不依赖 Git。
//!
//! 存储：每个检查点一个 JSON 文件，落在 `~/.foru/checkpoints/<session>/`；
//! 按会话做环形裁剪，避免无限占用磁盘。快照只含文本文件且有数量/体积上限。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

/// 单个检查点最多快照的文本文件数。
const CHECKPOINT_MAX_FILES: usize = 1200;
/// 单个文件超过该大小就跳过（避免把日志/大 JSON 塞进快照）。
const CHECKPOINT_FILE_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// 单个检查点的正文总预算。
const CHECKPOINT_TOTAL_BYTES: usize = 16 * 1024 * 1024;
/// 每个会话保留的检查点数；超出后删除最旧的。
const CHECKPOINT_KEEP: usize = 12;

/// 快照里的单个文件：相对路径（正斜杠）+ 文本内容。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointFile {
    pub path: String,
    pub content: String,
}

/// 一条检查点元数据（列表接口返回，不带正文以控制体积）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointMeta {
    pub id: String,
    pub session_id: String,
    /// 触发这次修改的用户消息（截断后的短标签）。
    pub label: String,
    pub created_at_ms: i64,
    pub file_count: usize,
    pub bytes: usize,
    /// 文件数或体积触顶时为真：回退只能恢复被快照到的部分。
    pub truncated: bool,
}

/// 完整检查点（落盘 + 回退时使用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    #[serde(flatten)]
    pub meta: CheckpointMeta,
    pub files: Vec<CheckpointFile>,
}

/// 回退结果。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointRestore {
    /// 从快照恢复的文件数。
    pub restored: usize,
    /// 快照后新增、因不在快照中而被删除的文件数。
    pub removed: usize,
    pub errors: Vec<String>,
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn checkpoint_dir(data_dir: &Path, session_id: &str) -> PathBuf {
    data_dir.join("checkpoints").join(session_id)
}

fn file_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn short_label(raw: &str) -> String {
    let clean = raw.replace(['\n', '\r', '\t'], " ").trim().to_string();
    if clean.chars().count() <= 60 {
        clean
    } else {
        format!("{}…", clean.chars().take(59).collect::<String>())
    }
}

/// 收集工作区里的文本文件及其内容，受文件数/大小预算约束。
/// 与 workspace 的清单共用同一套排除规则，避免把 node_modules 等塞进快照。
pub fn snapshot_text_files(
    root: &Path,
    extra_excludes: &str,
) -> (Vec<CheckpointFile>, bool, usize) {
    let entries = crate::infra::workspace::text_snapshot_entries(root, extra_excludes);
    let mut files = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;
    for rel in entries {
        if files.len() >= CHECKPOINT_MAX_FILES || total >= CHECKPOINT_TOTAL_BYTES {
            truncated = true;
            break;
        }
        let abs = root.join(&rel);
        let Ok(meta) = std::fs::metadata(&abs) else {
            continue;
        };
        if meta.len() > CHECKPOINT_FILE_MAX_BYTES {
            truncated = true;
            continue;
        }
        let Ok(bytes) = std::fs::read(&abs) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        total = total.saturating_add(text.len());
        files.push(CheckpointFile { path: rel, content: text });
    }
    (files, truncated, total)
}

/// 创建一个检查点。应在写工具执行前调用（调用方负责判断本回合是否含写操作）。
/// 返回 None 表示工作区没有可快照的文本文件。
pub fn create(
    data_dir: &Path,
    session_id: &str,
    root: &Path,
    extra_excludes: &str,
    label: &str,
) -> AppResult<Option<Checkpoint>> {
    let (files, truncated, bytes) = snapshot_text_files(root, extra_excludes);
    if files.is_empty() {
        return Ok(None);
    }
    let id = format!(
        "cp-{}-{}",
        now_ms(),
        ID_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let checkpoint = Checkpoint {
        meta: CheckpointMeta {
            id: id.clone(),
            session_id: session_id.to_string(),
            label: short_label(label),
            created_at_ms: now_ms(),
            file_count: files.len(),
            bytes,
            truncated,
        },
        files,
    };
    let dir = checkpoint_dir(data_dir, session_id);
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!("{id}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(&checkpoint).map_err(|e| AppError::Config(e.to_string()))?)?;
    std::fs::rename(&tmp, file_path(&dir, &id))?;
    // 环形裁剪：只保留最近 N 个，防止长会话无限占用磁盘。
    prune(&dir)?;
    Ok(Some(checkpoint))
}

/// 列出某会话的检查点（最新在前，不含正文）。
pub fn list(data_dir: &Path, session_id: &str) -> AppResult<Vec<CheckpointMeta>> {
    let dir = checkpoint_dir(data_dir, session_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(cp) = serde_json::from_slice::<Checkpoint>(&bytes) {
                out.push(cp.meta);
            }
        }
    }
    out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    Ok(out)
}

/// 读取单个完整检查点。
pub fn load(data_dir: &Path, session_id: &str, id: &str) -> AppResult<Checkpoint> {
    // id 由服务端生成（cp-<时间戳>-<序号>），这里仍做字符白名单，
    // 防止路径穿越（不允许 / \ 与 ..）。
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || !id.starts_with("cp-")
    {
        return Err(AppError::Config("检查点 id 非法".into()));
    }
    let path = file_path(&checkpoint_dir(data_dir, session_id), id);
    let bytes = std::fs::read(&path)
        .map_err(|_| AppError::Config("检查点不存在或已过期".into()))?;
    serde_json::from_slice(&bytes).map_err(|e| AppError::Config(format!("检查点损坏：{e}")))
}

/// 删除一个检查点。
pub fn delete(data_dir: &Path, session_id: &str, id: &str) -> AppResult<bool> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(AppError::Config("检查点 id 非法".into()));
    }
    let path = file_path(&checkpoint_dir(data_dir, session_id), id);
    if !path.is_file() {
        return Ok(false);
    }
    Ok(std::fs::remove_file(path).is_ok())
}

/// 清空某会话的全部检查点。
pub fn clear(data_dir: &Path, session_id: &str) -> AppResult<usize> {
    let dir = checkpoint_dir(data_dir, session_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(0);
    };
    let mut n = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") && std::fs::remove_file(path).is_ok() {
            n += 1;
        }
    }
    Ok(n)
}

fn prune(dir: &Path) -> AppResult<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let mut files: Vec<(i64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let mtime = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        files.push((mtime, path));
    }
    if files.len() <= CHECKPOINT_KEEP {
        return Ok(());
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in files.into_iter().skip(CHECKPOINT_KEEP) {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

/// 把工作区回退到指定检查点：恢复快照文件，删除快照之后新增的文本文件。
/// 所有路径都经 workspace 沙箱解析；写回时沿用 workspace 的备份机制，可再次撤销。
pub fn restore(
    ws: &crate::infra::workspace::Workspace,
    cp: &Checkpoint,
) -> AppResult<CheckpointRestore> {
    let mut outcome = CheckpointRestore::default();
    let snapshot_paths: std::collections::HashSet<&str> =
        cp.files.iter().map(|f| f.path.as_str()).collect();

    // 快照里存在的文件：写回（自动备份当前内容）。
    for file in &cp.files {
        match crate::infra::workspace::write_file(ws, &file.path, &file.content) {
            Ok(_) => outcome.restored += 1,
            Err(error) => outcome.errors.push(format!("{}：{}", file.path, error.message())),
        }
    }

    // 当前工作区里存在、但快照中没有的文本文件：视为检查点后新增，删除（带备份）。
    let current = crate::infra::workspace::text_snapshot_entries(&ws.root, &ws.extra_excludes);
    for rel in current {
        if snapshot_paths.contains(rel.as_str()) {
            continue;
        }
        match crate::infra::workspace::delete_file(ws, &rel) {
            Ok(_) => outcome.removed += 1,
            Err(error) => outcome.errors.push(format!("{}：{}", rel, error.message())),
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "foru-checkpoint-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("README.md"), "# Demo\n").unwrap();
        dir
    }

    #[test]
    fn create_list_load_and_delete_roundtrip() {
        let data = temp_dir("data");
        let work = temp_dir("work");
        let excludes = "";
        let cp = create(&data, "s1", &work, &excludes, "帮我改一下 main").unwrap().unwrap();
        assert!(cp.meta.label.starts_with("帮我改一下"));
        assert!(cp.meta.file_count >= 2);
        assert!(!cp.meta.truncated);

        let items = list(&data, "s1").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, cp.meta.id);

        let loaded = load(&data, "s1", &cp.meta.id).unwrap();
        assert_eq!(loaded.files.len(), cp.meta.file_count);

        assert!(delete(&data, "s1", &cp.meta.id).unwrap());
        assert!(list(&data, "s1").unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn restore_reverts_edits_and_removes_new_files() {
        let data = temp_dir("data2");
        let work = temp_dir("work2");
        let excludes = "";
        let cp = create(&data, "s2", &work, &excludes, "改之前").unwrap().unwrap();

        // 修改已有文件 + 新增一个文件 + 删除一个文件。
        std::fs::write(work.join("src/main.rs"), "fn main() { println!(\"changed\"); }\n").unwrap();
        std::fs::write(work.join("src/extra.rs"), "pub fn extra() {}\n").unwrap();
        std::fs::remove_file(work.join("README.md")).unwrap();

        let ws = crate::infra::workspace::Workspace {
            root: work.clone(),
            permission: crate::infra::workspace::AgentPermission::Full,
            max_files: 500,
            max_read_bytes: 1024 * 1024,
            max_shell_secs: 10,
            extra_excludes: String::new(),
            backup_dir: data.join("backups").join("s2"),
        };
        let outcome = restore(&ws, &cp).unwrap();
        assert!(outcome.restored >= 2, "outcome={outcome:?}");
        assert!(outcome.errors.is_empty(), "outcome={outcome:?}");
        assert_eq!(
            std::fs::read_to_string(work.join("src/main.rs")).unwrap(),
            "fn main() {}\n"
        );
        assert_eq!(
            std::fs::read_to_string(work.join("README.md")).unwrap(),
            "# Demo\n"
        );
        assert!(!work.join("src/extra.rs").exists(), "新增文件应被删除");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn reject_path_traversal_id() {
        let data = temp_dir("data3");
        assert!(load(&data, "s", "../evil").is_err());
        assert!(delete(&data, "s", "a/b").is_err());
        let _ = std::fs::remove_dir_all(&data);
    }
}
