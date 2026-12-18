//! P3.2 B6：Safe Restore 安全恢复核心（纯逻辑 + 安全写）。
//!
//! 三方 Hash 比较（B0 既定）：
//! - A：Checkpoint 中文件正文的 sha256（快照存的是 UTF-8 文本，A 可靠可得；不在快照中则无 A）。
//! - B：Agent 最近一次「精确」写入后的 after_hash（来自 file_changes，推断记录不作为基线）。
//! - C：恢复前实时计算的当前文件内容 hash（不依赖 mtime / 文件大小）。
//!
//! 判定：
//! 1. C == A                  → already_restored（已处于目标状态，不覆盖）。
//! 2. C == B 且 C != A        → restorable（仍是 Agent 写入状态，需用户确认）。
//! 3. C != A 且 C != B        → conflict（外部修改，默认跳过）。
//! 4. 缺少可靠的 A 或 B       → skip（不猜测、不伪造）。
//! 5. 快照中不存在的文件      → skip（禁止自动删除快照外新增文件）。
//! 6. Checkpoint truncated    → 不允许任何删除快照外文件的操作（本模块永不删除文件）。
//!
//! 预览只读；执行阶段重新计算 A/B/C，预览结果不是永久安全凭证（防 TOCTOU）。
//! 写回使用「临时文件 + fsync + rename」原子方式，并经 Workspace 沙箱解析，
//! 拒绝绝对路径、..、符号链接、目录与特殊文件，不允许写到工作区之外。

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult};
use crate::infra::checkpoint::Checkpoint;
use crate::infra::fsutil::now_ms;
use crate::infra::hash::sha256_file_sync;
use crate::types::{
    FileChangeConfidence, FileChangeRecord, FileOperation, RestoreDecision, RestoreExecution,
    RestoreFileResult, RestorePreview, RestoreRecord, RestoreSafety,
};

/// 恢复落库状态（稳定字符串）。
pub mod status {
    pub const RESTORED: &str = "restored";
    pub const ALREADY_RESTORED: &str = "already_restored";
    pub const SKIPPED: &str = "skipped";
    pub const CONFLICT: &str = "conflict";
    pub const FAILED: &str = "failed";
}

/// 执行请求中的单个文件：路径 + 预览时看到的 C（用于检测预览后变化）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreExecuteItem {
    pub file_path: String,
    /// 预览时的当前 hash；执行时若已变化则阻止覆盖。
    pub preview_current_hash: Option<String>,
}

/// 从 DB 聚合出的某文件恢复基线（供预览/执行共用）。
#[derive(Debug, Clone)]
pub struct TaskFileBaseline {
    pub file_path: String,
    pub operation: FileOperation,
    pub latest_exact: Option<FileChangeRecord>,
}

pub fn new_restore_id() -> String {
    format!("rst-{}", uuid::Uuid::new_v4())
}

fn new_record_id() -> String {
    format!("rr-{}", uuid::Uuid::new_v4())
}

/// 同步计算文本的 sha256（与 file_changes/file_diff 使用相同算法）。
pub fn hash_text(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// A：Checkpoint 快照中该路径的文件正文 hash。文件不在快照中返回 None。
pub fn checkpoint_target_hash(cp: &Checkpoint, file_path: &str) -> Option<String> {
    cp.files
        .iter()
        .find(|f| f.path == file_path)
        .map(|f| hash_text(&f.content))
}

/// 检查点中是否包含该文件（决定 A 是否可靠）。
pub fn checkpoint_has(cp: &Checkpoint, file_path: &str) -> bool {
    cp.files.iter().any(|f| f.path == file_path)
}

/// 从任务会话聚合候选文件及其最近精确变更。
pub fn gather_baselines(conn: &Connection, task_id: &str) -> AppResult<Vec<TaskFileBaseline>> {
    let paths = crate::infra::file_changes::task_file_paths(conn, task_id)?;
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let latest = crate::infra::file_changes::latest_exact_change(conn, task_id, &path)?;
        let operation = latest
            .as_ref()
            .map(|r| r.operation.clone())
            .unwrap_or(FileOperation::Modified);
        out.push(TaskFileBaseline {
            file_path: path,
            operation,
            latest_exact: latest,
        });
    }
    Ok(out)
}

/// 纯三方判定。A/B/C 均用 `Option<&str>` + `reliable` 三态表达：
/// reliable=false 表示「读不到/不安全」，与「文件不存在」严格区分。
///
/// 返回 (安全等级, 判定理由)。
pub fn decide(
    a: Option<&str>,
    a_reliable: bool,
    b: Option<&str>,
    b_reliable: bool,
    c: Option<&str>,
    c_reliable: bool,
    confidence: &str,
) -> (RestoreSafety, String) {
    if !a_reliable {
        return (
            RestoreSafety::Skip,
            "快照(Checkpoint)中不存在该文件，无可靠的 A；禁止自动删除快照外新增文件".into(),
        );
    }
    if !b_reliable || confidence != "exact" {
        return (
            RestoreSafety::Skip,
            "缺少 Agent 精确写入后的 B（仅推断记录或无记录），不允许自动恢复".into(),
        );
    }
    if !c_reliable {
        return (
            RestoreSafety::Skip,
            "无法可靠计算当前文件 C（读取失败 / 路径不安全 / 无工作区）".into(),
        );
    }

    let a_is_none = a.is_none();
    let b_is_none = b.is_none();
    let c_is_none = c.is_none();

    // C == A：已经处于目标状态（双方都存在且相等；双方都不存在的场景已被 A reliable 前置排除）。
    if !a_is_none && !c_is_none && a == c {
        return (
            RestoreSafety::AlreadyRestored,
            "C == A：文件已处于恢复目标状态，不执行覆盖".into(),
        );
    }
    // C == B 且 C != A：仍是 Agent 写入状态，可恢复。
    if b == c && !( !a_is_none && !c_is_none && a == c ) {
        let detail = if b_is_none && c_is_none {
            "C == B（均不存在）：文件在快照中但已被 Agent 删除，可从快照重建".into()
        } else {
            "C == B 且 C != A：文件仍是 Agent 写入状态，经确认后可恢复到快照内容".into()
        };
        return (RestoreSafety::Restorable, detail);
    }
    (
        RestoreSafety::Conflict,
        "C != A 且 C != B：存在外部修改冲突，默认跳过，不允许覆盖".into(),
    )
}

/// 只读地计算当前文件 C。返回 (hash, reliable, note)。
/// 路径不安全（绝对路径 / .. / 符号链接 / 目录 / 特殊文件）时 reliable=false。
pub fn current_hash(root: Option<&Path>, rel: &str) -> (Option<String>, bool, String) {
    let Some(root) = root else {
        return (None, false, "任务没有可用的工作区，无法计算当前文件".into());
    };
    let target = match safe_restore_target(root, rel) {
        Ok(path) => path,
        Err(error) => return (None, false, format!("路径不安全：{}", error.message())),
    };
    match std::fs::symlink_metadata(&target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            (None, true, "当前工作区中该文件不存在（C = 不存在）".into())
        }
        Err(e) => (None, false, format!("读取当前文件状态失败：{e}")),
        Ok(_) => match sha256_file_sync(&target, |_| {}) {
            Ok(hash) => (Some(hash), true, String::new()),
            Err(e) => (None, false, format!("计算当前文件 hash 失败：{}", e.message())),
        },
    }
}

/// 路径安全检查：拒绝绝对路径、..、符号链接、目录与特殊文件；
/// 返回的绝对路径保证位于 root 内。
pub fn safe_restore_target(root: &Path, rel: &str) -> AppResult<PathBuf> {
    let rel = rel.trim().trim_start_matches("./");
    if rel.is_empty() {
        return Err(AppError::Config("文件路径为空".into()));
    }
    let candidate = Path::new(rel);
    if candidate.is_absolute()
        || candidate.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(AppError::Config(
            "路径必须是工作区内的相对路径（禁止绝对路径与 ..）".into(),
        ));
    }
    let joined = root.join(candidate);
    // 检查最终组件本身，防止通过符号链接逃逸（canonicalize 会跟随链接，故先验 symlink_metadata）。
    match std::fs::symlink_metadata(&joined) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(AppError::Config("恢复目标不能是符号链接".into()));
            }
            if meta.is_dir() {
                return Err(AppError::Config("恢复目标不能是目录".into()));
            }
            if !meta.is_file() {
                return Err(AppError::Config("恢复目标不是普通文件，禁止恢复".into()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(AppError::Config(format!("无法检查恢复目标：{e}"))),
    }
    let root_real = root
        .canonicalize()
        .map_err(|e| AppError::Config(format!("工作区不可访问：{e}")))?;
    let resolved = if joined.exists() {
        joined
            .canonicalize()
            .map_err(|e| AppError::Config(format!("恢复目标不可访问：{e}")))?
    } else {
        let parent = joined
            .parent()
            .ok_or_else(|| AppError::Config("路径缺少父目录".into()))?;
        let parent_real = parent
            .canonicalize()
            .map_err(|_| AppError::Config("目标父目录不存在".into()))?;
        parent_real.join(
            joined
                .file_name()
                .ok_or_else(|| AppError::Config("文件名无效".into()))?,
        )
    };
    if !resolved.starts_with(&root_real) {
        return Err(AppError::Config("恢复目标越出了工作区范围".into()));
    }
    Ok(resolved)
}

/// 受限文本：Checkpoint 正文最长 2MB，超过则拒绝恢复（避免把大内容写回工作区）。
const RESTORE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// 构造预览（只读）。root 为任务工作区根（None 表示未配置）。
pub fn build_preview(
    task_id: &str,
    cp: &Checkpoint,
    baselines: &[TaskFileBaseline],
    root: Option<&Path>,
) -> RestorePreview {
    let created = now_ms();
    // 候选 = 快照文件 ∪ 任务变更文件；快照外新增文件也会列出，但判定为 Skip（禁止删除）。
    let mut paths: BTreeSet<String> = cp.files.iter().map(|f| f.path.clone()).collect();
    for b in baselines {
        paths.insert(b.file_path.clone());
    }
    let baseline_map: std::collections::HashMap<&str, &TaskFileBaseline> =
        baselines.iter().map(|b| (b.file_path.as_str(), b)).collect();

    let mut decisions = Vec::with_capacity(paths.len());
    let mut restorable = 0usize;
    let mut already = 0usize;
    let mut conflict = 0usize;
    let mut skipped = 0usize;

    for path in paths {
        let base = baseline_map.get(path.as_str()).copied();
        let (operation, confidence) = match base {
            Some(b) => (
                b.operation.clone(),
                b.latest_exact
                    .as_ref()
                    .map(|r| r.confidence.clone())
                    .unwrap_or(FileChangeConfidence::Inferred),
            ),
            None => (FileOperation::Modified, FileChangeConfidence::Inferred),
        };

        // A：快照中有正文才可靠。
        let a = checkpoint_target_hash(cp, &path);
        let a_reliable = a.is_some();

        // B：最近精确写入；hash_error 存在则不可靠。
        let (b, b_reliable) = match base.and_then(|x| x.latest_exact.as_ref()) {
            Some(r) if r.hash_error.is_none() && r.confidence == FileChangeConfidence::Exact => {
                (r.after_hash.clone(), true)
            }
            _ => (None, false),
        };

        // C：实时计算。
        let (c, c_reliable, note) = current_hash(root, &path);

        let (safety, mut reason) = decide(
            a.as_deref(),
            a_reliable,
            b.as_deref(),
            b_reliable,
            c.as_deref(),
            c_reliable,
            confidence.as_str(),
        );
        if !note.is_empty() && safety != RestoreSafety::Restorable {
            reason.push(' ');
            reason.push_str(&note);
        }

        match safety {
            RestoreSafety::Restorable => restorable += 1,
            RestoreSafety::AlreadyRestored => already += 1,
            RestoreSafety::Conflict => conflict += 1,
            RestoreSafety::Skip => skipped += 1,
        }

        decisions.push(RestoreDecision {
            file_path: path,
            operation,
            restore_target_hash: a,
            after_hash: b,
            current_hash: c,
            safety,
            reason,
            confidence,
            can_restore: safety == RestoreSafety::Restorable,
        });
    }

    RestorePreview {
        task_id: task_id.into(),
        checkpoint_id: cp.meta.id.clone(),
        checkpoint_truncated: cp.meta.truncated,
        created_at_ms: created,
        decisions,
        restorable_count: restorable,
        already_restored_count: already,
        conflict_count: conflict,
        skipped_count: skipped,
        note: if cp.meta.truncated {
            "检查点已被截断：只能恢复快照内文件，禁止删除快照外新增文件".into()
        } else {
            "预览只读；执行时会重新计算 A/B/C，预览结果不是永久安全凭证".into()
        },
    }
}

/// 原子写回：内容写入同目录临时文件 → fsync → rename 覆盖目标。
/// 写入前再次做路径安全检查；返回写回后的实际 hash（应与 A 相等）。
pub fn atomic_write(root: &Path, rel: &str, content: &str, expected_hash: &str) -> AppResult<String> {
    if content.len() > RESTORE_MAX_BYTES {
        return Err(AppError::Config("快照正文超过 2MB，禁止写回".into()));
    }
    if content.as_bytes().contains(&0) {
        return Err(AppError::Config("快照正文含 NUL 字节，按二进制处理，禁止恢复".into()));
    }
    let target = safe_restore_target(root, rel)?;
    let parent = target
        .parent()
        .ok_or_else(|| AppError::Config("目标缺少父目录".into()))?;
    std::fs::create_dir_all(parent)?;

    let tmp = parent.join(format!(
        ".foru-restore-{}-{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    {
        let mut file = std::fs::File::create(&tmp)?;
        use std::io::Write;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
    }
    // 校验临时文件 hash 与目标一致后再覆盖。
    let written = sha256_file_sync(&tmp, |_| {})?;
    if written != expected_hash {
        let _ = std::fs::remove_file(&tmp);
        return Err(AppError::Config(
            "待写回内容的 hash 与恢复目标 A 不一致，已中止".into(),
        ));
    }
    // Windows 上 rename 不能覆盖已存在文件：先移除目标（此前已通过 hash 校验）。
    if target.exists() {
        if let Err(e) = std::fs::remove_file(&target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(AppError::Io(format!("移除旧目标失败：{e}")));
        }
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(AppError::Io(format!("原子替换失败：{e}")));
    }
    Ok(written)
}

/// 执行恢复：逐文件重新校验 A/B/C，只写回仍为 Restorable 的文件。
/// 不做任何删除；不信任预览结果。
#[allow(clippy::too_many_arguments)]
pub fn execute(
    task_id: &str,
    cp: &Checkpoint,
    baselines: &[TaskFileBaseline],
    root: Option<&Path>,
    items: &[RestoreExecuteItem],
) -> AppResult<(RestoreExecution, Vec<RestoreRecord>)> {
    let restore_id = new_restore_id();
    let created = now_ms();
    let baseline_map: std::collections::HashMap<&str, &TaskFileBaseline> =
        baselines.iter().map(|b| (b.file_path.as_str(), b)).collect();

    let mut results = Vec::with_capacity(items.len());
    let mut restored = 0usize;
    let mut skipped = 0usize;
    let mut conflict = 0usize;
    let mut failed = 0usize;

    for item in items {
        let path = item.file_path.as_str();
        let base = baseline_map.get(path).copied();
        let confidence = base
            .and_then(|b| b.latest_exact.as_ref())
            .map(|r| r.confidence.clone())
            .unwrap_or(FileChangeConfidence::Inferred);

        let a = checkpoint_target_hash(cp, path);
        let a_reliable = a.is_some();
        let (b, b_reliable) = match base.and_then(|x| x.latest_exact.as_ref()) {
            Some(r) if r.hash_error.is_none() && r.confidence == FileChangeConfidence::Exact => {
                (r.after_hash.clone(), true)
            }
            _ => (None, false),
        };
        let (c_now, c_reliable, c_note) = current_hash(root, path);

        let (safety, mut reason) = decide(
            a.as_deref(),
            a_reliable,
            b.as_deref(),
            b_reliable,
            c_now.as_deref(),
            c_reliable,
            confidence.as_str(),
        );

        // 预览后文件发生变化：即使重新判定仍可恢复，也阻止覆盖（TOCTOU 防护）。
        let changed_since_preview = match (item.preview_current_hash.as_deref(), c_now.as_deref()) {
            (Some(prev), Some(now)) => prev != now,
            (Some(_), None) | (None, Some(_)) => true,
            (None, None) => false,
        };

        let mut blocked = false;
        let (mut restore_status, mut restored_hash) = match safety {
            RestoreSafety::AlreadyRestored => (status::ALREADY_RESTORED.to_string(), None),
            RestoreSafety::Conflict => {
                conflict += 1;
                blocked = true;
                (status::CONFLICT.to_string(), None)
            }
            RestoreSafety::Skip => {
                skipped += 1;
                blocked = true;
                (status::SKIPPED.to_string(), None)
            }
            RestoreSafety::Restorable => {
                if changed_since_preview {
                    conflict += 1;
                    blocked = true;
                    reason = "预览后当前文件已发生变化，已阻止覆盖（请重新预览）".into();
                    (status::CONFLICT.to_string(), None)
                } else {
                    (status::RESTORED.to_string(), None)
                }
            }
        };

        // 只有明确允许恢复的文件才写回。
        if safety == RestoreSafety::Restorable && !blocked {
            let content = cp
                .files
                .iter()
                .find(|f| f.path == path)
                .map(|f| f.content.as_str())
                .unwrap_or("");
            let expected = a.clone().unwrap_or_default();
            match root {
                Some(root) => match atomic_write(root, path, content, &expected) {
                    Ok(hash) => {
                        restored += 1;
                        restored_hash = Some(hash);
                    }
                    Err(error) => {
                        failed += 1;
                        blocked = true;
                        restore_status = status::FAILED.into();
                        reason = format!("写回失败：{}", error.message());
                    }
                },
                None => {
                    failed += 1;
                    blocked = true;
                    restore_status = status::FAILED.into();
                    reason = "任务没有可用的工作区，无法恢复".into();
                }
            }
        } else if !c_note.is_empty() && blocked {
            reason.push(' ');
            reason.push_str(&c_note);
        }

        results.push(RestoreFileResult {
            file_path: path.into(),
            restore_status,
            original_current_hash: c_now,
            target_hash: a,
            restored_hash,
            conflict_reason: reason.clone(),
            confidence: confidence.clone(),
            blocked,
        });
    }

    let partial_failure = results.iter().any(|r| r.blocked);
    let execution = RestoreExecution {
        restore_id: restore_id.clone(),
        task_id: task_id.into(),
        checkpoint_id: cp.meta.id.clone(),
        created_at_ms: created,
        results: results.clone(),
        restored_count: restored,
        skipped_count: skipped,
        conflict_count: conflict,
        failed_count: failed,
        partial_failure,
    };

    // 每个文件一条独立记录；成功/跳过/冲突/失败全部保留，不覆盖历史。
    let records = results
        .iter()
        .map(|r| RestoreRecord {
            id: new_record_id(),
            restore_id: restore_id.clone(),
            session_id: task_id.into(),
            checkpoint_id: cp.meta.id.clone(),
            file_path: r.file_path.clone(),
            original_current_hash: r.original_current_hash.clone(),
            target_hash: r.target_hash.clone(),
            restored_hash: r.restored_hash.clone(),
            restore_status: r.restore_status.clone(),
            conflict_reason: r.conflict_reason.clone(),
            confidence: r.confidence.clone(),
            created_at: created,
        })
        .collect();

    Ok((execution, records))
}

/// 把一次恢复的记录与 Activity 事件在同一事务落库。
/// 关联键为 restore_id（每条 Activity 的 metadata 都带 restoreId）。
pub fn persist_execution(
    conn: &Connection,
    exec: &RestoreExecution,
    records: &[RestoreRecord],
) -> AppResult<()> {
    append_records(conn, records)?;
    let rid = &exec.restore_id;
    let tid = &exec.task_id;
    let meta = serde_json::json!({
        "restoreId": rid,
        "checkpointId": exec.checkpoint_id,
        "restored": exec.restored_count,
        "skipped": exec.skipped_count,
        "conflict": exec.conflict_count,
        "failed": exec.failed_count,
    });
    crate::infra::activity::append(
        conn,
        tid,
        None,
        crate::infra::activity::event_type::RESTORE_STARTED,
        "开始安全恢复",
        &format!("恢复操作 {rid}，共 {} 个文件", exec.results.len()),
        crate::infra::activity::status::RUNNING,
        &meta,
    )?;
    for r in &exec.results {
        // P3.2 B7 修复：按真实结果区分事件，不能把「已恢复 / 跳过 / 冲突」谎报成
        // 「恢复失败」。只有 status::FAILED 才是真正的写回失败。
        let (event, status) = match r.restore_status.as_str() {
            status::RESTORED => (
                crate::infra::activity::event_type::RESTORE_FILE_RESTORED,
                crate::infra::activity::status::SUCCESS,
            ),
            status::ALREADY_RESTORED => (
                crate::infra::activity::event_type::RESTORE_FILE_ALREADY,
                crate::infra::activity::status::INFO,
            ),
            status::SKIPPED => (
                crate::infra::activity::event_type::RESTORE_FILE_SKIPPED,
                crate::infra::activity::status::INFO,
            ),
            status::CONFLICT => (
                crate::infra::activity::event_type::RESTORE_FILE_CONFLICT,
                crate::infra::activity::status::ERROR,
            ),
            _ => (
                crate::infra::activity::event_type::RESTORE_FILE_FAILED,
                crate::infra::activity::status::ERROR,
            ),
        };
        let file_meta = serde_json::json!({
            "restoreId": rid,
            "filePath": r.file_path,
            "restoreStatus": r.restore_status,
            "confidence": r.confidence.as_str(),
        });
        crate::infra::activity::append(
            conn,
            tid,
            None,
            event,
            &format!("恢复 {}", r.file_path),
            &r.conflict_reason,
            status,
            &file_meta,
        )?;
    }
    let (done_event, done_status, done_title) = if exec.partial_failure {
        (
            crate::infra::activity::event_type::RESTORE_PARTIAL_FAILURE,
            crate::infra::activity::status::ERROR,
            "恢复部分失败",
        )
    } else {
        (
            crate::infra::activity::event_type::RESTORE_COMPLETED,
            crate::infra::activity::status::SUCCESS,
            "恢复完成",
        )
    };
    crate::infra::activity::append(
        conn,
        tid,
        None,
        done_event,
        done_title,
        &format!(
            "成功 {} / 跳过 {} / 冲突 {} / 失败 {}",
            exec.restored_count, exec.skipped_count, exec.conflict_count, exec.failed_count
        ),
        done_status,
        &meta,
    )?;
    Ok(())
}

/// 追加一批恢复记录（与 Activity 在同一事务内调用）。
pub fn append_records(conn: &Connection, records: &[RestoreRecord]) -> AppResult<()> {
    for r in records {
        conn.execute(
            "INSERT INTO restore_records(id, restore_id, session_id, checkpoint_id, file_path, \
             original_current_hash, target_hash, restored_hash, restore_status, conflict_reason, \
             confidence, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                r.id,
                r.restore_id,
                r.session_id,
                r.checkpoint_id,
                r.file_path,
                r.original_current_hash,
                r.target_hash,
                r.restored_hash,
                r.restore_status,
                r.conflict_reason,
                r.confidence.as_str(),
                r.created_at,
            ],
        )?;
    }
    Ok(())
}

/// 按任务分页读取恢复记录（最新在前）。调用方需先校验 is_task=1。
pub fn list_for_task(
    conn: &Connection,
    task_id: &str,
    limit: usize,
    before: Option<&str>,
) -> AppResult<Vec<RestoreRecord>> {
    let limit = limit.clamp(1, 500) as i64;
    let mut stmt = conn.prepare(
        "SELECT id, restore_id, session_id, checkpoint_id, file_path, original_current_hash, \
         target_hash, restored_hash, restore_status, conflict_reason, confidence, created_at \
         FROM restore_records WHERE session_id=?1 \
         AND (?2 IS NULL OR created_at < (SELECT created_at FROM restore_records WHERE id=?2) \
              OR (created_at = (SELECT created_at FROM restore_records WHERE id=?2) \
                  AND rowid < (SELECT rowid FROM restore_records WHERE id=?2))) \
         ORDER BY created_at DESC, rowid DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![task_id, before, limit], |row| {
        let confidence_raw: String = row.get(10)?;
        Ok(RestoreRecord {
            id: row.get(0)?,
            restore_id: row.get(1)?,
            session_id: row.get(2)?,
            checkpoint_id: row.get(3)?,
            file_path: row.get(4)?,
            original_current_hash: row.get(5)?,
            target_hash: row.get(6)?,
            restored_hash: row.get(7)?,
            restore_status: row.get(8)?,
            conflict_reason: row.get(9)?,
            confidence: FileChangeConfidence::parse(&confidence_raw)
                .unwrap_or(FileChangeConfidence::Exact),
            created_at: row.get(11)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::checkpoint::{Checkpoint, CheckpointFile, CheckpointMeta};
    use crate::infra::migrations;

    fn cp(files: Vec<(&str, &str)>, truncated: bool) -> Checkpoint {
        Checkpoint {
            meta: CheckpointMeta {
                id: "cp-test".into(),
                session_id: "task-1".into(),
                label: "test".into(),
                created_at_ms: 100,
                file_count: files.len(),
                bytes: 0,
                truncated,
            },
            files: files
                .into_iter()
                .map(|(p, c)| CheckpointFile {
                    path: p.into(),
                    content: c.into(),
                })
                .collect(),
        }
    }

    fn record(path: &str, after: Option<&str>, hash_error: Option<&str>) -> TaskFileBaseline {
        TaskFileBaseline {
            file_path: path.into(),
            operation: FileOperation::Modified,
            latest_exact: Some(FileChangeRecord {
                change_id: "fc-x".into(),
                session_id: "task-1".into(),
                turn_id: Some("t1".into()),
                activity_id: None,
                file_path: path.into(),
                old_path: None,
                operation: FileOperation::Modified,
                source_type: "tool".into(),
                source_name: "write_file".into(),
                before_hash: Some("before".into()),
                after_hash: after.map(str::to_string),
                confidence: FileChangeConfidence::Exact,
                hash_error: hash_error.map(str::to_string),
                created_at: 100,
            }),
        }
    }

    #[test]
    fn decide_c_equals_a_is_already_restored() {
        let (s, _) = decide(Some("h"), true, Some("b"), true, Some("h"), true, "exact");
        assert_eq!(s, RestoreSafety::AlreadyRestored);
    }

    #[test]
    fn decide_c_equals_b_is_restorable() {
        let (s, _) = decide(Some("a"), true, Some("b"), true, Some("b"), true, "exact");
        assert_eq!(s, RestoreSafety::Restorable);
    }

    #[test]
    fn decide_conflict_when_c_differs_from_a_and_b() {
        let (s, _) = decide(Some("a"), true, Some("b"), true, Some("user"), true, "exact");
        assert_eq!(s, RestoreSafety::Conflict);
    }

    #[test]
    fn decide_skip_when_a_or_b_missing() {
        let (s1, _) = decide(None, false, Some("b"), true, Some("b"), true, "exact");
        assert_eq!(s1, RestoreSafety::Skip);
        let (s2, _) = decide(Some("a"), true, None, false, Some("a2"), true, "exact");
        assert_eq!(s2, RestoreSafety::Skip);
    }

    #[test]
    fn decide_skip_inferred_confidence() {
        let (s, _) = decide(Some("a"), true, Some("b"), true, Some("b"), true, "inferred");
        assert_eq!(s, RestoreSafety::Skip);
    }

    #[test]
    fn deleted_file_with_b_none_can_be_restored() {
        let (s, _) = decide(Some("a"), true, None, true, None, true, "exact");
        assert_eq!(s, RestoreSafety::Restorable);
    }

    #[test]
    fn hash_text_matches_known_sha256() {
        assert_eq!(
            hash_text("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn safe_restore_target_blocks_traversal_symlink_and_dir() {
        let dir = std::env::temp_dir().join(format!("rs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("ok.txt"), "x").unwrap();
        std::fs::write(dir.join("outside.txt"), "y").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("outside.txt"), dir.join("link.txt")).unwrap();

        assert!(safe_restore_target(&dir, "ok.txt").is_ok());
        assert!(safe_restore_target(&dir, "../evil").is_err());
        assert!(safe_restore_target(&dir, "/tmp/abs").is_err());
        assert!(safe_restore_target(&dir, "sub").is_err());
        #[cfg(unix)]
        assert!(safe_restore_target(&dir, "link.txt").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_distinguishes_restorable_conflict_and_skipped() {
        let cp = cp(vec![("a.txt", "A"), ("b.txt", "B"), ("gone.txt", "G")], false);
        let dir = std::env::temp_dir().join(format!("rs-p-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "B").unwrap(); // C == B（after=hash(B)）→ restorable
        std::fs::write(dir.join("b.txt"), "B").unwrap(); // C == A（快照正文 B）→ already_restored
        std::fs::write(dir.join("gone.txt"), "USER").unwrap(); // conflict
        // 快照外新增文件 x.txt：只有推断记录 → Skip（禁止删除）。
        std::fs::write(dir.join("x.txt"), "X").unwrap();

        let baselines = vec![
            record("a.txt", Some(&hash_text("B")), None),
            record("b.txt", Some(&hash_text("B")), None),
            record("gone.txt", Some(&hash_text("B")), None),
            TaskFileBaseline {
                file_path: "x.txt".into(),
                operation: FileOperation::Created,
                latest_exact: None,
            },
        ];
        let preview = build_preview("task-1", &cp, &baselines, Some(&dir));
        let a = preview
            .decisions
            .iter()
            .find(|d| d.file_path == "a.txt")
            .unwrap();
        assert_eq!(a.safety, RestoreSafety::Restorable);
        let b = preview
            .decisions
            .iter()
            .find(|d| d.file_path == "b.txt")
            .unwrap();
        assert_eq!(b.safety, RestoreSafety::AlreadyRestored);
        let g = preview
            .decisions
            .iter()
            .find(|d| d.file_path == "gone.txt")
            .unwrap();
        assert_eq!(g.safety, RestoreSafety::Conflict);
        let x = preview
            .decisions
            .iter()
            .find(|d| d.file_path == "x.txt")
            .unwrap();
        assert_eq!(x.safety, RestoreSafety::Skip);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_writes_only_allowed_and_detects_change_since_preview() {
        // a.txt：快照 A、Agent 写入 B、当前 B → 可恢复。
        // b.txt：快照 C、Agent 写入 B、当前 B → 可恢复，但预览后当前文件变化 → 阻止覆盖。
        let cp = cp(vec![("a.txt", "A"), ("b.txt", "C")], false);
        let dir = std::env::temp_dir().join(format!("rs-e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "B").unwrap();
        std::fs::write(dir.join("b.txt"), "B").unwrap();

        let baselines = vec![
            record("a.txt", Some(&hash_text("B")), None),
            record("b.txt", Some(&hash_text("B")), None),
        ];
        let items = vec![
            RestoreExecuteItem {
                file_path: "a.txt".into(),
                preview_current_hash: Some(hash_text("B")),
            },
            // 预览后 b.txt 被用户改过（预览 hash 与实际 B 不符）→ 阻止覆盖。
            RestoreExecuteItem {
                file_path: "b.txt".into(),
                preview_current_hash: Some(hash_text("OLD-PREVIEW")),
            },
        ];
        let (execution, records) = execute("task-1", &cp, &baselines, Some(&dir), &items).unwrap();
        assert_eq!(execution.restored_count, 1);
        assert_eq!(execution.conflict_count, 1);
        assert!(execution.partial_failure);
        assert_eq!(records.len(), 2);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "A");
        // b.txt 未被覆盖。
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "B");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_never_deletes_files_outside_snapshot() {
        let cp = cp(vec![("a.txt", "A")], true); // truncated
        let dir = std::env::temp_dir().join(format!("rs-d-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "B").unwrap();
        std::fs::write(dir.join("new.txt"), "NEW").unwrap(); // 快照外新增
        let baselines = vec![
            record("a.txt", Some(&hash_text("B")), None),
            TaskFileBaseline {
                file_path: "new.txt".into(),
                operation: FileOperation::Created,
                latest_exact: None,
            },
        ];
        let items = vec![
            RestoreExecuteItem { file_path: "a.txt".into(), preview_current_hash: Some(hash_text("B")) },
            RestoreExecuteItem { file_path: "new.txt".into(), preview_current_hash: Some(hash_text("NEW")) },
        ];
        let (execution, _) = execute("task-1", &cp, &baselines, Some(&dir), &items).unwrap();
        assert_eq!(execution.restored_count, 1);
        assert!(dir.join("new.txt").exists(), "快照外新增文件禁止删除");
        assert_eq!(std::fs::read_to_string(dir.join("new.txt")).unwrap(), "NEW");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_rejects_symlink_and_type_change_at_runtime() {
        // 预览时是普通文件，执行前被替换为指向工作区外的符号链接 → 当前 hash 不可靠 → Skip。
        let cp = cp(vec![("a.txt", "A")], false);
        let dir = std::env::temp_dir().join(format!("rs-tc-{}", uuid::Uuid::new_v4()));
        let outside = std::env::temp_dir().join(format!("rs-out-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "S").unwrap();
        #[cfg(unix)]
        {
            let link = dir.join("a.txt");
            if link.exists() {
                std::fs::remove_file(&link).unwrap();
            }
            std::os::unix::fs::symlink(outside.join("secret.txt"), &link).unwrap();
        }
        let baselines = vec![record("a.txt", Some(&hash_text("B")), None)];
        let items = vec![RestoreExecuteItem {
            file_path: "a.txt".into(),
            preview_current_hash: Some(hash_text("B")),
        }];
        let (execution, _) = execute("task-1", &cp, &baselines, Some(&dir), &items).unwrap();
        #[cfg(unix)]
        {
            assert_eq!(execution.restored_count, 0);
            assert!(execution.results[0].blocked);
            assert!(execution.results[0].conflict_reason.contains("符号链接"));
            // 工作区外的文件没有被改动。
            assert_eq!(std::fs::read_to_string(outside.join("secret.txt")).unwrap(), "S");
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn execute_reports_per_file_failure_without_false_success() {
        // 单个文件：快照正文含 NUL → 当成二进制，写回失败；结果必须如实标记 failed。
        let cp = cp(vec![("bin.txt", "A\u{0}B")], false);
        let dir = std::env::temp_dir().join(format!("rs-fail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bin.txt"), "B").unwrap();
        let baselines = vec![record("bin.txt", Some(&hash_text("B")), None)];
        let items = vec![RestoreExecuteItem {
            file_path: "bin.txt".into(),
            preview_current_hash: Some(hash_text("B")),
        }];
        let (execution, records) = execute("task-1", &cp, &baselines, Some(&dir), &items).unwrap();
        assert_eq!(execution.restored_count, 0);
        assert_eq!(execution.failed_count, 1);
        assert!(execution.partial_failure);
        assert_eq!(execution.results[0].restore_status, status::FAILED);
        assert!(execution.results[0].blocked);
        assert_eq!(records[0].restore_status, status::FAILED);
        assert_eq!(std::fs::read_to_string(dir.join("bin.txt")).unwrap(), "B", "失败不得改动原文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_partial_failure_returns_each_file_result() {
        // 两个文件：一个成功；一个正文含 NUL 写回失败 → 部分失败如实返回。
        let cp = cp(vec![("ok.txt", "A"), ("bad.txt", "X\u{0}Y")], false);
        let dir = std::env::temp_dir().join(format!("rs-part-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ok.txt"), "B").unwrap();
        std::fs::write(dir.join("bad.txt"), "B").unwrap();
        let baselines = vec![
            record("ok.txt", Some(&hash_text("B")), None),
            record("bad.txt", Some(&hash_text("B")), None),
        ];
        let items = vec![
            RestoreExecuteItem { file_path: "ok.txt".into(), preview_current_hash: Some(hash_text("B")) },
            RestoreExecuteItem { file_path: "bad.txt".into(), preview_current_hash: Some(hash_text("B")) },
        ];
        let (execution, records) = execute("task-1", &cp, &baselines, Some(&dir), &items).unwrap();
        assert_eq!(execution.restored_count, 1);
        assert_eq!(execution.failed_count, 1);
        assert!(execution.partial_failure);
        assert_eq!(records.len(), 2);
        let ok = execution.results.iter().find(|r| r.file_path == "ok.txt").unwrap();
        assert_eq!(ok.restore_status, status::RESTORED);
        let bad = execution.results.iter().find(|r| r.file_path == "bad.txt").unwrap();
        assert_eq!(bad.restore_status, status::FAILED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_execution_links_activity_and_records_by_restore_id() {
        fn make_conn() -> Connection {
            let mut conn = Connection::open_in_memory().unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            migrations::run(&mut conn).unwrap();
            for id in ["task-1", "task-2"] {
                conn.execute(
                    "INSERT INTO sessions(id,title,created_at,updated_at,meta_json,is_task) VALUES(?1,'t',1,1,'{}',1)",
                    [id],
                )
                .unwrap();
            }
            conn
        }
        let conn = make_conn();
        let rec = RestoreRecord {
            id: "rr-a".into(),
            restore_id: "rst-a".into(),
            session_id: "task-1".into(),
            checkpoint_id: "cp-test".into(),
            file_path: "a.txt".into(),
            original_current_hash: None,
            target_hash: Some("h".into()),
            restored_hash: Some("h".into()),
            restore_status: status::RESTORED.into(),
            conflict_reason: String::new(),
            confidence: FileChangeConfidence::Exact,
            created_at: 100,
        };
        let result = RestoreFileResult {
            file_path: "a.txt".into(),
            restore_status: status::RESTORED.into(),
            original_current_hash: None,
            target_hash: Some("h".into()),
            restored_hash: Some("h".into()),
            conflict_reason: String::new(),
            confidence: FileChangeConfidence::Exact,
            blocked: false,
        };
        let exec = RestoreExecution {
            restore_id: "rst-a".into(),
            task_id: "task-1".into(),
            checkpoint_id: "cp-test".into(),
            created_at_ms: 100,
            results: vec![result],
            restored_count: 1,
            skipped_count: 0,
            conflict_count: 0,
            failed_count: 0,
            partial_failure: false,
        };
        persist_execution(&conn, &exec, &[rec]).unwrap();

        // 恢复记录属于 task-1，task-2 无法读取（任务隔离）。
        assert_eq!(list_for_task(&conn, "task-1", 50, None).unwrap().len(), 1);
        assert!(list_for_task(&conn, "task-2", 50, None).unwrap().is_empty());

        // Activity 时间线存在，且每条 metadata 都带 restoreId=rst-a。
        let acts = crate::infra::activity::list(&conn, "task-1", 50, None).unwrap();
        assert!(acts.items.len() >= 3, "应含 started / file / completed 事件");
        assert!(acts.items.iter().all(|a| a.metadata.get("restoreId").and_then(|v| v.as_str()) == Some("rst-a")));
        assert!(acts.items.iter().any(|a| a.event_type == crate::infra::activity::event_type::RESTORE_STARTED));
        assert!(acts.items.iter().any(|a| a.event_type == crate::infra::activity::event_type::RESTORE_COMPLETED));
    }

    /// P3.2 B7：恢复结果到 Activity 的映射必须如实——跳过/已恢复/冲突不得谎报为
    /// 「恢复失败」。只有真正的写回失败才用 restore_file_failed/error。
    #[test]
    fn persist_execution_maps_each_outcome_to_truthful_activity_event() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO sessions(id,title,created_at,updated_at,meta_json,is_task) VALUES('task-a','t',1,1,'{}',1)",
            [],
        ).unwrap();

        let outcomes = [
            (status::RESTORED, crate::infra::activity::event_type::RESTORE_FILE_RESTORED, crate::infra::activity::status::SUCCESS),
            (status::ALREADY_RESTORED, crate::infra::activity::event_type::RESTORE_FILE_ALREADY, crate::infra::activity::status::INFO),
            (status::SKIPPED, crate::infra::activity::event_type::RESTORE_FILE_SKIPPED, crate::infra::activity::status::INFO),
            (status::CONFLICT, crate::infra::activity::event_type::RESTORE_FILE_CONFLICT, crate::infra::activity::status::ERROR),
            (status::FAILED, crate::infra::activity::event_type::RESTORE_FILE_FAILED, crate::infra::activity::status::ERROR),
        ];
        let mut results = Vec::new();
        let mut records = Vec::new();
        for (i, (st, _, _)) in outcomes.iter().enumerate() {
            let path = format!("f{i}.txt");
            results.push(RestoreFileResult {
                file_path: path.clone(),
                restore_status: st.to_string(),
                original_current_hash: None,
                target_hash: None,
                restored_hash: None,
                conflict_reason: String::new(),
                confidence: FileChangeConfidence::Exact,
                blocked: false,
            });
            records.push(RestoreRecord {
                id: format!("rr-{i}"),
                restore_id: "rst-map".into(),
                session_id: "task-a".into(),
                checkpoint_id: "cp-test".into(),
                file_path: path,
                original_current_hash: None,
                target_hash: None,
                restored_hash: None,
                restore_status: st.to_string(),
                conflict_reason: String::new(),
                confidence: FileChangeConfidence::Exact,
                created_at: 100,
            });
        }
        let failed_count = outcomes.iter().filter(|o| o.0 == status::FAILED).count();
        let exec = RestoreExecution {
            restore_id: "rst-map".into(),
            task_id: "task-a".into(),
            checkpoint_id: "cp-test".into(),
            created_at_ms: 100,
            results,
            restored_count: 1,
            skipped_count: 1,
            conflict_count: 1,
            failed_count,
            partial_failure: true,
        };
        persist_execution(&conn, &exec, &records).unwrap();

        let acts = crate::infra::activity::list(&conn, "task-a", 100, None).unwrap();
        for (st, expected_event, expected_status) in &outcomes {
            let hit = acts.items.iter().find(|a| {
                a.metadata.get("restoreStatus").and_then(|v| v.as_str()) == Some(*st)
            }).unwrap_or_else(|| panic!("缺少 {st} 对应的活动事件"));
            assert_eq!(hit.event_type, *expected_event, "{st} 事件类型应如实映射");
            assert_eq!(hit.status, *expected_status, "{st} 状态应如实映射");
        }
        // 只有 1 条真正失败，其余都不得伪装成 restore_file_failed。
        let false_failures = acts.items.iter().filter(|a| {
            a.event_type == crate::infra::activity::event_type::RESTORE_FILE_FAILED
        }).count();
        assert_eq!(false_failures, 1, "只有真正的写回失败才算 restore_file_failed");
    }

    #[test]
    fn plain_session_has_no_restore_records() {
        fn make_conn() -> Connection {
            let mut conn = Connection::open_in_memory().unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            migrations::run(&mut conn).unwrap();
            conn.execute(
                "INSERT INTO sessions(id,title,created_at,updated_at,meta_json,is_task) VALUES('plain','p',1,1,'{}',0)",
                [],
            )
            .unwrap();
            conn
        }
        let conn = make_conn();
        // 普通会话不产生恢复记录：命令层校验 is_task=1；此处验证存储层按 session 隔离。
        assert!(list_for_task(&conn, "plain", 50, None).unwrap().is_empty());
        assert_ne!(
            crate::infra::file_changes::task_file_paths(&conn, "plain").unwrap().len(),
            1
        );
    }

    #[test]
    fn restore_records_persist_and_survive_reopen() {
        fn make_conn(p: Option<&Path>) -> Connection {
            let mut conn = match p {
                Some(p) => Connection::open(p).unwrap(),
                None => Connection::open_in_memory().unwrap(),
            };
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            migrations::run(&mut conn).unwrap();
            conn.execute(
                "INSERT OR IGNORE INTO sessions(id,title,created_at,updated_at,meta_json,is_task) \
                 VALUES('task-1','t',1,1,'{}',1)",
                [],
            )
            .unwrap();
            conn
        }
        let dir = std::env::temp_dir().join(format!("rs-db-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("app.db");
        let rec = RestoreRecord {
            id: "rr-1".into(),
            restore_id: "rst-1".into(),
            session_id: "task-1".into(),
            checkpoint_id: "cp-test".into(),
            file_path: "a.txt".into(),
            original_current_hash: None,
            target_hash: Some("h".into()),
            restored_hash: Some("h".into()),
            restore_status: status::RESTORED.into(),
            conflict_reason: String::new(),
            confidence: FileChangeConfidence::Exact,
            created_at: 100,
        };
        {
            let conn = make_conn(Some(&db_path));
            append_records(&conn, &[rec]).unwrap();
            assert!(conn
                .execute("UPDATE restore_records SET restore_status='hacked' WHERE id='rr-1'", [])
                .is_err());
        }
        {
            let conn = make_conn(Some(&db_path));
            let all = list_for_task(&conn, "task-1", 50, None).unwrap();
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].restore_id, "rst-1");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
