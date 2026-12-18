//! P3.2 B1：Agent Task IPC。薄封装，业务逻辑在 infra::task，复用 session/message 查询。

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::infra::activity;
use crate::infra::approval;
use crate::infra::checkpoint;
use crate::infra::db;
use crate::infra::file_changes;
use crate::infra::restore::{self, RestoreExecuteItem};
use crate::infra::task as task_repo;
use crate::state::AppState;
use crate::types::{
    ActivityPage, ApprovalPage, ApprovalStatus, FileChangePage, FileChangeRecord, FileOperation,
    RestoreExecution, RestorePreview, RestoreRecord, SessionConfig, TaskDetail, TaskStatus,
    TaskStatusView, TaskSummary,
};

/// 创建任务：会话 + 配置 + task 标识在同一事务中完成，不产生半成品普通会话。
#[tauri::command]
pub async fn task_create(
    state: State<'_, AppState>,
    goal: String,
    model_id: Option<String>,
    config: Option<SessionConfig>,
) -> AppResult<TaskSummary> {
    let goal = goal.trim().to_string();
    if goal.is_empty() {
        return Err(AppError::Config("任务目标不能为空".into()));
    }
    // model_id 权威：显式入参优先，否则取当前激活模型。
    let resolved_model = model_id
        .filter(|m| !m.trim().is_empty())
        .or_else(|| state.kv("active_model_id").ok().flatten());
    let db = state.db.clone();
    db::call_tx(&db, move |conn| {
        let cfg = config.unwrap_or_default();
        task_repo::create_task(conn, &goal, resolved_model.as_deref(), &cfg)
    })
    .await
}

/// 任务列表（分页）：普通聊天不混入。
#[tauri::command]
pub async fn task_list(
    state: State<'_, AppState>,
    query: Option<String>,
    status: Option<TaskStatus>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> AppResult<Vec<TaskSummary>> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        task_repo::list_tasks(
            conn,
            query.as_deref(),
            status,
            limit.unwrap_or(100),
            offset.unwrap_or(0),
        )
    })
    .await
}

/// 任务详情：目标/状态/目录/模型/权限 + 真实消息与执行轨迹（复用 session_detail）。
#[tauri::command]
pub async fn task_detail(
    state: State<'_, AppState>,
    task_id: String,
) -> AppResult<TaskDetail> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        task_repo::task_detail(conn, &task_id)?
            .ok_or_else(|| AppError::Config("任务不存在".into()))
    })
    .await
}

/// 轻量状态查询：供任务列表刷新/轮询。
#[tauri::command]
pub async fn task_status(
    state: State<'_, AppState>,
    task_id: String,
) -> AppResult<TaskStatusView> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        let summary = task_repo::get_task(conn, &task_id)?
            .ok_or_else(|| AppError::Config("任务不存在".into()))?;
        Ok(TaskStatusView {
            task_id: summary.id,
            status: summary.status,
            status_reason: summary.status_reason,
            status_updated_at: summary.status_updated_at,
            active_turn_id: summary.active_turn_id,
        })
    })
    .await
}

/// 继续执行入口：仅校验任务处于可继续状态并返回预填 prompt，
/// 不自动发送、不自动注入 CONTINUE_MARKER；用户在 UI 确认后走正常 chat_send。
#[tauri::command]
pub async fn task_continue(
    state: State<'_, AppState>,
    task_id: String,
) -> AppResult<TaskContinueView> {
    let db = state.db.clone();
    let tid = task_id.clone();
    let view = db::call(&db, move |conn| {
        let summary = task_repo::get_task(conn, &tid)?
            .ok_or_else(|| AppError::Config("任务不存在".into()))?;
        // 有活动 turn（running/waiting）时不可重复继续；门闩也会兜底。
        if matches!(summary.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
            return Err(AppError::Config(
                "任务仍在执行中，不能重复继续".into(),
            ));
        }
        Ok(summary)
    })
    .await?;

    // 同时检查后端门闩，避免状态尚未刷新时的重复执行。
    if let Some(active) = state.task_latches.active_turn(&task_id) {
        return Err(AppError::TaskBusy { turn_id: active });
    }

    Ok(TaskContinueView {
        task_id: view.id,
        status: view.status,
        // 前端把它作为输入框预填文本（含续跑标记），由用户确认后发送。
        continue_prompt: "\u{200B}foru:continue\u{200B}".to_string(),
    })
}

/// 取消正在执行的任务：按 active_turn_id 精确取消对应 turn。
/// 复用既有 chat_cancel 逻辑，由调用方传入 turn_id；这里提供按任务的便捷入口。
#[tauri::command]
pub async fn task_cancel(
    state: State<'_, AppState>,
    task_id: String,
) -> AppResult<Option<String>> {
    // 读取活动 turn，若门闩/状态都没有则在途不存在，幂等返回 None。
    let db = state.db.clone();
    let tid = task_id.clone();
    let active = db::call(&db, move |conn| {
        let summary = match task_repo::get_task(conn, &tid)? {
            Some(s) => s,
            None => return Ok(None),
        };
        if matches!(summary.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
            Ok(summary.active_turn_id)
        } else {
            Ok(None)
        }
    })
    .await?;

    let turn = active.or_else(|| state.task_latches.active_turn(&task_id));
    if let Some(ref turn_id) = turn {
        // 与 chat_cancel 完全一致：登记早到取消 + 触发对应令牌。
        if let Ok(mut turns) = state.cancelled_chat_turns.lock() {
            turns.insert(turn_id.clone());
        }
        if let Some(token) = state
            .chat_cancel_by_turn
            .lock()
            .ok()
            .and_then(|mut map| map.remove(turn_id))
        {
            token.cancel();
        }
    }
    Ok(turn)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskContinueView {
    pub task_id: String,
    pub status: TaskStatus,
    pub continue_prompt: String,
}

/// P3.2 B2：任务活动记录（游标分页）。
///
/// - 只按 `task_id`（= session_id）查询，不接受任意会话参数。
/// - 返回按时间**正序**（旧 → 新）的记录。
/// - `before` 为游标：传入上一页最早的记录 id，即可继续加载更早的记录。
/// - 非任务会话（普通聊天）一律报「任务不存在」：Activity IPC 不暴露普通会话数据。
#[tauri::command]
pub async fn task_activity_list(
    state: State<'_, AppState>,
    task_id: String,
    limit: Option<usize>,
    before: Option<String>,
) -> AppResult<ActivityPage> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        activity::list_for_session(conn, &tid, limit.unwrap_or(120), before.as_deref())?
            .ok_or_else(|| AppError::Config("任务不存在".into()))
    })
    .await
}

/// P3.2 B3：任务审批记录（游标分页）。
///
/// - 只按 `task_id`（= session_id）查询，不接受任意会话参数。
/// - `status` 可选过滤（pending/approved/rejected/cancelled/expired）；
///   `turn_id` 可选过滤，用于只看当前/指定轮次的审批。
/// - 返回按时间**正序**（旧 → 新）；`before` 为游标，用于加载更早记录。
/// - 非任务会话（普通聊天）一律报「任务不存在」：审批 IPC 不暴露普通会话数据，
///   防止越权访问。
#[tauri::command]
pub async fn task_approval_list(
    state: State<'_, AppState>,
    task_id: String,
    status: Option<ApprovalStatus>,
    turn_id: Option<String>,
    limit: Option<usize>,
    before: Option<String>,
) -> AppResult<ApprovalPage> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        approval::list_for_session(
            conn,
            &tid,
            status,
            turn_id.as_deref(),
            limit.unwrap_or(120),
            before.as_deref(),
        )?
        .ok_or_else(|| AppError::Config("任务不存在".into()))
    })
    .await
}

/// P3.2 B3：任务是否存在待处理审批（供任务详情头部徽标即时反馈）。
/// 非任务会话返回「任务不存在」，与普通聊天隔离。
#[tauri::command]
pub async fn task_approval_has_pending(
    state: State<'_, AppState>,
    task_id: String,
) -> AppResult<bool> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        let is_task: Option<i64> = conn
            .query_row("SELECT is_task FROM sessions WHERE id = ?1", [&tid], |r| {
                r.get(0)
            })
            .ok();
        if is_task != Some(1) {
            return Err(AppError::Config("任务不存在".into()));
        }
        approval::has_pending(conn, &tid)
    })
    .await
}

/// P3.2 B4：任务的文件变更历史。支持按文件路径 / 操作类型过滤 + 游标分页。
/// 非任务会话返回「任务不存在」，普通聊天无法越权读取文件变更。
#[tauri::command]
pub async fn task_file_change_list(
    state: State<'_, AppState>,
    task_id: String,
    file_path: Option<String>,
    operation: Option<FileOperation>,
    limit: Option<usize>,
    before: Option<String>,
) -> AppResult<FileChangePage> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        file_changes::list_for_session(
            conn,
            &tid,
            file_path.as_deref(),
            operation,
            limit.unwrap_or(120),
            before.as_deref(),
        )?
        .ok_or_else(|| AppError::Config("任务不存在".into()))
    })
    .await
}

/// P3.2 B4：任务是否已有文件变更记录（供详情头部徽标）。
#[tauri::command]
pub async fn task_file_change_has_changes(
    state: State<'_, AppState>,
    task_id: String,
) -> AppResult<bool> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        let is_task: Option<i64> = conn
            .query_row("SELECT is_task FROM sessions WHERE id = ?1", [&tid], |r| r.get(0))
            .ok();
        if is_task != Some(1) {
            return Err(AppError::Config("任务不存在".into()));
        }
        file_changes::has_changes(conn, &tid)
    })
    .await
}

/// P3.2 B4 / B6 预留：某文件最近一次 Agent 精确写入后的 after_hash。
/// 三方 Hash 比较（Checkpoint A / Agent 写入 B / 工作区实时 C）的 B 值来源。
#[tauri::command]
pub async fn task_file_change_latest_hash(
    state: State<'_, AppState>,
    task_id: String,
    file_path: String,
) -> AppResult<Option<String>> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        let is_task: Option<i64> = conn
            .query_row("SELECT is_task FROM sessions WHERE id = ?1", [&tid], |r| r.get(0))
            .ok();
        if is_task != Some(1) {
            return Err(AppError::Config("任务不存在".into()));
        }
        file_changes::latest_after_hash(conn, &tid, &file_path)
    })
    .await
}

/// P3.2 B4 / B6 预留：某文件的 before/after hash 历史序列（最近在前）。
#[tauri::command]
pub async fn task_file_change_history(
    state: State<'_, AppState>,
    task_id: String,
    file_path: String,
    limit: Option<usize>,
) -> AppResult<Vec<FileChangeRecord>> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        let is_task: Option<i64> = conn
            .query_row("SELECT is_task FROM sessions WHERE id = ?1", [&tid], |r| r.get(0))
            .ok();
        if is_task != Some(1) {
            return Err(AppError::Config("任务不存在".into()));
        }
        file_changes::history_hashes(conn, &tid, &file_path, limit.unwrap_or(50))
    })
    .await
}

// ==================== P3.2 B5：文件差异（Diff）====================

/// P3.2 B5：某任务的差异摘要列表（游标分页，时间正序）。
/// 只按 task_id 查询并校验 is_task=1；普通会话无法越权读取。
#[tauri::command]
pub async fn task_file_diff_list(
    state: State<'_, AppState>,
    task_id: String,
    file_path: Option<String>,
    limit: Option<usize>,
    before: Option<String>,
) -> AppResult<Vec<crate::types::FileDiffSummary>> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        let is_task: Option<i64> = conn
            .query_row("SELECT is_task FROM sessions WHERE id = ?1", [&tid], |r| r.get(0))
            .ok();
        if is_task != Some(1) {
            return Err(AppError::Config("任务不存在".into()));
        }
        // 先取变更记录（权威 hash + 元信息），再按 change_id 取差异摘要。
        let page = file_changes::list(
            conn,
            &tid,
            file_path.as_deref(),
            None,
            limit.unwrap_or(120),
            before.as_deref(),
        )?;
        let mut out = Vec::with_capacity(page.items.len());
        for change in &page.items {
            let detail = crate::infra::file_diff::get_detail(conn, change)?;
            out.push(detail.summary);
        }
        Ok(out)
    })
    .await
}

/// P3.2 B5：单条变更的完整差异（hunks + 当前文件一致性）。
/// change 必须属于 task_id 且任务隔离校验通过。
#[tauri::command]
pub async fn task_file_diff_detail(
    state: State<'_, AppState>,
    task_id: String,
    change_id: String,
) -> AppResult<crate::types::FileDiffDetail> {
    let db = state.db.clone();
    let tid = task_id.clone();
    let cid = change_id.clone();
    let mut detail = db::call(&db, move |conn| {
        let is_task: Option<i64> = conn
            .query_row("SELECT is_task FROM sessions WHERE id = ?1", [&tid], |r| r.get(0))
            .ok();
        if is_task != Some(1) {
            return Err(AppError::Config("任务不存在".into()));
        }
        let change = crate::infra::file_changes::get(conn, &cid)?
            .ok_or_else(|| AppError::Config("文件变更记录不存在".into()))?;
        if change.session_id != tid {
            return Err(AppError::Config("该变更不属于此任务".into()));
        }
        crate::infra::file_diff::get_detail(conn, &change)
    })
    .await?;

    // 与「Agent 最后一次写入」的 after_hash 比对，才能反映用户在最后一次写入后是否又改动过。
    let db2 = state.db.clone();
    let tid2 = task_id.clone();
    let fp = detail.summary.file_path.clone();
    let latest = db::call(&db2, move |conn| {
        crate::infra::file_changes::latest_after_hash(conn, &tid2, &fp)
    })
    .await
    .unwrap_or(None);
    let expected = if latest.is_some() {
        latest
    } else {
        detail.summary.after_hash.clone()
    };

    let config_db = state.db.clone();
    let tid3 = task_id.clone();
    let (workspace_path, active_worktree, workspace_excludes) = db::call(&config_db, move |conn| {
        let config = crate::infra::store::get_session_config(conn, &tid3)?;
        Ok::<_, AppError>((
            config.workspace_path,
            config.active_worktree,
            crate::commands::settings::load_config(conn).agent_excluded_dirs,
        ))
    })
    .await?;

    let data_dir = state.paths.data_dir.clone();
    let file_path = detail.summary.file_path.clone();
    let expected_hash = expected.clone();
    detail.current = tokio::task::spawn_blocking(move || {
        let abs = resolve_diff_target(
            &data_dir,
            &workspace_path,
            &active_worktree,
            &workspace_excludes,
            &file_path,
        );
        crate::infra::file_diff::compare_current(abs.as_deref(), expected_hash.as_deref())
    })
    .await
    .unwrap_or_else(|_| crate::types::FileCurrentState {
        state: crate::infra::file_diff::current::READ_ERROR.into(),
        current_hash: None,
        expected_hash: expected.clone(),
        note: "当前文件比对任务失败".into(),
    });

    Ok(detail)
}

/// P3.2 B5：直接查询某文件「当前工作区 vs Agent 最后一次写入」的一致性。
#[tauri::command]
pub async fn task_file_diff_current(
    state: State<'_, AppState>,
    task_id: String,
    file_path: String,
) -> AppResult<crate::types::FileCurrentState> {
    let db = state.db.clone();
    let tid = task_id.clone();
    let fp = file_path.clone();
    let (expected, workspace_path, active_worktree, workspace_excludes) = db::call(&db, move |conn| {
        let is_task: Option<i64> = conn
            .query_row("SELECT is_task FROM sessions WHERE id = ?1", [&tid], |r| r.get(0))
            .ok();
        if is_task != Some(1) {
            return Err(AppError::Config("任务不存在".into()));
        }
        let expected = crate::infra::file_changes::latest_after_hash(conn, &tid, &fp)?;
        let config = crate::infra::store::get_session_config(conn, &tid)?;
        Ok::<_, AppError>((
            expected,
            config.workspace_path,
            config.active_worktree,
            crate::commands::settings::load_config(conn).agent_excluded_dirs,
        ))
    })
    .await?;

    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let abs = resolve_diff_target(
            &data_dir, &workspace_path, &active_worktree, &workspace_excludes, &file_path,
        );
        Ok(crate::infra::file_diff::compare_current(abs.as_deref(), expected.as_deref()))
    })
    .await
    .map_err(|e| AppError::Io(format!("当前文件比对任务失败: {e}")))?
}

/// 把任务会话配置里的工作区根 + 变更记录里的相对路径解析为绝对路径。
/// 只读解析，不 canonicalize 到工作区外；无工作区时返回 None。
fn resolve_diff_target(
    data_dir: &std::path::Path,
    workspace_path: &str,
    active_worktree: &str,
    _extra_excludes: &str,
    rel: &str,
) -> Option<std::path::PathBuf> {
    let configured = std::path::PathBuf::from(workspace_path.trim());
    if configured.as_os_str().is_empty() {
        return None;
    }
    let root = crate::infra::worktree::resolve_workspace_root(&configured, active_worktree, data_dir)
        .ok()?;
    let rel = rel.trim();
    if rel.is_empty() {
        return None;
    }
    // 与 Workspace::resolve 一致地拒绝绝对路径与 ..，防止路径穿越。
    let candidate = std::path::Path::new(rel);
    if candidate.is_absolute()
        || candidate.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)))
    {
        return None;
    }
    Some(root.join(candidate))
}

// ==================== P3.2 B6：Safe Restore 安全恢复 ====================

/// 解析任务工作区根目录（只读解析，不产生文件读写）。
fn task_restore_root(
    data_dir: &std::path::Path,
    workspace_path: &str,
    active_worktree: &str,
) -> Option<std::path::PathBuf> {
    let configured = std::path::PathBuf::from(workspace_path.trim());
    if configured.as_os_str().is_empty() {
        return None;
    }
    crate::infra::worktree::resolve_workspace_root(&configured, active_worktree, data_dir).ok()
}

/// 读取任务的会话配置（工作区路径 + worktree）并校验 is_task=1。
fn task_workspace_config(
    conn: &rusqlite::Connection,
    task_id: &str,
) -> AppResult<(String, String)> {
    let is_task: Option<i64> = conn
        .query_row("SELECT is_task FROM sessions WHERE id = ?1", [task_id], |r| r.get(0))
        .ok();
    if is_task != Some(1) {
        return Err(AppError::Config("任务不存在".into()));
    }
    let config = crate::infra::store::get_session_config(conn, task_id)?;
    Ok((config.workspace_path, config.active_worktree))
}

/// P3.2 B6：恢复预览（只读，不修改任何文件）。
/// 三方 Hash 的安全判定完全在服务端完成；前端只展示结果。
#[tauri::command]
pub async fn task_restore_preview(
    state: State<'_, AppState>,
    task_id: String,
    checkpoint_id: String,
) -> AppResult<RestorePreview> {
    let db = state.db.clone();
    let tid = task_id.clone();
    // DB：校验任务 + 聚合基线 + 会话工作区配置（经 spawn_blocking，不阻塞 poll 线程）。
    let (baselines, workspace_path, active_worktree) = db::call(&db, move |conn| {
        let (wp, wt) = task_workspace_config(conn, &tid)?;
        let baselines = restore::gather_baselines(conn, &tid)?;
        Ok::<_, AppError>((baselines, wp, wt))
    })
    .await?;

    let data_dir = state.paths.data_dir.clone();
    let root = task_restore_root(&data_dir, &workspace_path, &active_worktree);
    let sid = task_id.clone();
    let cid = checkpoint_id.clone();
    // 文件 I/O（读取 Checkpoint + 实时计算 C）在阻塞线程池执行。
    tokio::task::spawn_blocking(move || {
        let cp = checkpoint::load(&data_dir, &sid, &cid)?;
        Ok(restore::build_preview(&sid, &cp, &baselines, root.as_deref()))
    })
    .await
    .map_err(|e| AppError::Io(format!("恢复预览任务失败: {e}")))?
}

/// P3.2 B6：执行恢复。用户确认后再次执行安全检查（不信任预览结果），
/// 只恢复明确允许的文件；记录 + Activity 在同一事务中落库。
#[tauri::command]
pub async fn task_restore_execute(
    state: State<'_, AppState>,
    task_id: String,
    checkpoint_id: String,
    items: Vec<RestoreExecuteItem>,
) -> AppResult<RestoreExecution> {
    let db = state.db.clone();
    let tid = task_id.clone();
    let (baselines, workspace_path, active_worktree) = db::call(&db, move |conn| {
        let (wp, wt) = task_workspace_config(conn, &tid)?;
        let baselines = restore::gather_baselines(conn, &tid)?;
        Ok::<_, AppError>((baselines, wp, wt))
    })
    .await?;

    let data_dir = state.paths.data_dir.clone();
    let root = task_restore_root(&data_dir, &workspace_path, &active_worktree);
    let sid = task_id.clone();
    let cid = checkpoint_id.clone();
    // 文件读写（Checkpoint 读取 + 三方 hash + 原子写回）全部在阻塞线程池。
    let (execution, records) = tokio::task::spawn_blocking(move || {
        let cp = checkpoint::load(&data_dir, &sid, &cid)?;
        restore::execute(&sid, &cp, &baselines, root.as_deref(), &items)
    })
    .await
    .map_err(|e| AppError::Io(format!("恢复执行任务失败: {e}")))??;

    // 恢复记录 + Activity 时间线在同一事务落库；失败不影响已返回的执行结果真实性。
    let db2 = state.db.clone();
    let exec = execution.clone();
    let _ = db::call_tx(&db2, move |conn| restore::persist_execution(conn, &exec, &records)).await;

    Ok(execution)
}

/// P3.2 B6：读取任务的恢复历史记录（游标分页，最新在前）。
#[tauri::command]
pub async fn task_restore_history(
    state: State<'_, AppState>,
    task_id: String,
    limit: Option<usize>,
    before: Option<String>,
) -> AppResult<Vec<RestoreRecord>> {
    let db = state.db.clone();
    let tid = task_id.clone();
    db::call(&db, move |conn| {
        let is_task: Option<i64> = conn
            .query_row("SELECT is_task FROM sessions WHERE id = ?1", [&tid], |r| r.get(0))
            .ok();
        if is_task != Some(1) {
            return Err(AppError::Config("任务不存在".into()));
        }
        restore::list_for_task(conn, &tid, limit.unwrap_or(120), before.as_deref())
    })
    .await
}
