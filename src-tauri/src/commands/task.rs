//! P3.2 B1：Agent Task IPC。薄封装，业务逻辑在 infra::task，复用 session/message 查询。

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::infra::db;
use crate::infra::task as task_repo;
use crate::state::AppState;
use crate::types::{SessionConfig, TaskDetail, TaskStatus, TaskStatusView, TaskSummary};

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
