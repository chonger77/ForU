//! git worktree 的 IPC 命令：任务隔离目录的创建、切换、合并与清理。
//! 所有路径都由「会话的原始工作区 + 受控任务名」推导，前端不能传绝对路径。

use std::path::PathBuf;

use serde_json::{Value, json};
use tauri::State;

use crate::error::{AppError, AppResult};
use crate::infra::{db, store, worktree};
use crate::infra::worktree::{WorktreeInfo, WorktreeOutcome};
use crate::state::AppState;
use crate::types::SessionConfig;

async fn session_config(state: &AppState, session_id: &str) -> AppResult<(SessionConfig, PathBuf)> {
    let db = state.db.clone();
    let sid = session_id.to_string();
    let config = db::call(&db, move |conn| store::get_session_config(conn, &sid)).await?;
    let root = PathBuf::from(config.workspace_path.trim());
    if !root.is_dir() {
        return Err(AppError::Config(
            "本会话还没有可用的工作区，请先在右栏选择项目文件夹".into(),
        ));
    }
    Ok((config, root))
}

async fn set_active(state: &AppState, session_id: &str, mut config: SessionConfig, name: &str) -> AppResult<()> {
    config.active_worktree = name.trim().to_string();
    let db = state.db.clone();
    let sid = session_id.to_string();
    db::call(&db, move |conn| store::set_session_config(conn, &sid, &config)).await
}

/// 供 Agent 工具循环调用：统一把 worktree 工具名映射到 IPC 背后的同一套逻辑。
pub async fn agent_call(
    state: &AppState,
    session_id: &str,
    tool: &str,
    args: &Value,
) -> AppResult<(Value, String)> {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let (config, root) = session_config(state, session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    let summary_text = |outcome: &WorktreeOutcome| {
        if outcome.output.trim().is_empty() {
            outcome.message.clone()
        } else {
            format!("{}\n{}", outcome.message, outcome.output)
        }
    };
    match tool {
        "worktree_list" => {
            let items = tokio::task::spawn_blocking(move || worktree::list(&root, &data_dir))
                .await
                .map_err(|e| AppError::Config(format!("读取 worktree 失败：{e}")))??;
            let summary = if items.is_empty() {
                "当前仓库还没有隔离工作目录。".to_string()
            } else {
                items
                    .iter()
                    .map(|item| {
                        format!(
                            "{} → {}（{}，{}）{}",
                            item.name,
                            item.path,
                            if item.branch.is_empty() { "detached" } else { &item.branch },
                            item.status,
                            if item.active { " ← 当前会话" } else { "" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok((json!({ "worktrees": items }), summary))
        }
        "worktree_status" => {
            let value = tokio::task::spawn_blocking(move || {
                worktree::status(&root, &data_dir, (!name.is_empty()).then_some(name.as_str()))
            })
            .await
            .map_err(|e| AppError::Config(format!("读取 worktree 状态失败：{e}")))??;
            Ok((value.clone(), value.to_string()))
        }
        "worktree_diff" => {
            if name.is_empty() {
                return Err(AppError::Config("请提供要对比的隔离目录名 name".into()));
            }
            let target = name.clone();
            let outcome =
                tokio::task::spawn_blocking(move || worktree::diff(&root, &data_dir, &target))
                    .await
                    .map_err(|e| AppError::Config(format!("读取 worktree 差异失败：{e}")))??;
            Ok((json!({ "name": name, "output": outcome.output }), summary_text(&outcome)))
        }
        "worktree_create" => {
            if name.is_empty() {
                return Err(AppError::Config("请提供新隔离目录名 name".into()));
            }
            let base = args
                .get("base")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let activate = args.get("activate").and_then(Value::as_bool).unwrap_or(false);
            let target = name.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                worktree::create(&root, &data_dir, &target, &base)
            })
            .await
            .map_err(|e| AppError::Config(format!("创建 worktree 失败：{e}")))??;
            if outcome.ok && activate {
                set_active(state, session_id, config, &name).await?;
            }
            Ok((json!({ "name": name, "worktree": outcome.worktree }), summary_text(&outcome)))
        }
        "worktree_switch" => {
            if name.is_empty() {
                return Err(AppError::Config("请提供要切换到的隔离目录名 name".into()));
            }
            let target = name.clone();
            let item = tokio::task::spawn_blocking(move || worktree::list(&root, &data_dir))
                .await
                .map_err(|e| AppError::Config(format!("读取 worktree 失败：{e}")))?
                .map(|items| items.into_iter().find(|item| item.name == target))?
                .ok_or_else(|| AppError::Config(format!("找不到隔离目录「{name}」")))?;
            set_active(state, session_id, config, &name).await?;
            let message = format!(
                "本会话已切换到隔离目录 {name}（{}）。后续读写与命令都会落在这个目录。",
                item.path
            );
            Ok((json!({ "name": name, "worktree": item }), message))
        }
        "worktree_merge" | "worktree_remove" => {
            if name.is_empty() {
                return Err(AppError::Config("请提供隔离目录名 name".into()));
            }
            let delete_branch = args
                .get("deleteBranch")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let merge = tool == "worktree_merge";
            let target = name.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                if merge {
                    worktree::merge(&root, &data_dir, &target, delete_branch)
                } else {
                    worktree::remove(&root, &data_dir, &target, delete_branch)
                }
            })
            .await
            .map_err(|e| AppError::Config(format!("worktree 操作失败：{e}")))??;
            if !merge && outcome.ok && config.active_worktree == name {
                set_active(state, session_id, config, "").await?;
            }
            Ok((json!({ "name": name, "output": outcome.output }), summary_text(&outcome)))
        }
        _ => Err(AppError::Config(format!("未知的 worktree 工具：{tool}"))),
    }
}

#[tauri::command]
pub async fn worktree_list(
    state: State<'_, AppState>,
    session_id: String,
) -> AppResult<Vec<WorktreeInfo>> {
    let (_config, root) = session_config(&state, &session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || worktree::list(&root, &data_dir))
        .await
        .map_err(|e| AppError::Config(format!("读取 worktree 列表失败：{e}")))?
}

#[tauri::command]
pub async fn worktree_status(
    state: State<'_, AppState>,
    session_id: String,
    name: Option<String>,
) -> AppResult<Value> {
    let (_config, root) = session_config(&state, &session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || worktree::status(&root, &data_dir, name.as_deref()))
        .await
        .map_err(|e| AppError::Config(format!("读取 worktree 状态失败：{e}")))?
}

#[tauri::command]
pub async fn worktree_diff(
    state: State<'_, AppState>,
    session_id: String,
    name: String,
) -> AppResult<WorktreeOutcome> {
    let (_config, root) = session_config(&state, &session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || worktree::diff(&root, &data_dir, &name))
        .await
        .map_err(|e| AppError::Config(format!("读取 worktree 差异失败：{e}")))?
}

#[tauri::command]
pub async fn worktree_create(
    state: State<'_, AppState>,
    session_id: String,
    name: String,
    base: Option<String>,
    activate: Option<bool>,
) -> AppResult<WorktreeOutcome> {
    let (config, root) = session_config(&state, &session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    let name_for_task = name.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        worktree::create(&root, &data_dir, &name_for_task, base.as_deref().unwrap_or(""))
    })
    .await
    .map_err(|e| AppError::Config(format!("创建 worktree 失败：{e}")))??;
    if outcome.ok && activate.unwrap_or(false) {
        set_active(&state, &session_id, config, &name).await?;
    }
    Ok(outcome)
}

#[tauri::command]
pub async fn worktree_switch(
    state: State<'_, AppState>,
    session_id: String,
    name: String,
) -> AppResult<WorktreeOutcome> {
    let (config, root) = session_config(&state, &session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    let target = name.clone();
    let item = tokio::task::spawn_blocking(move || worktree::list(&root, &data_dir))
        .await
        .map_err(|e| AppError::Config(format!("读取 worktree 列表失败：{e}")))?
        .map(|items| items.into_iter().find(|item| item.name == target))?
        .ok_or_else(|| AppError::Config(format!("找不到隔离目录「{name}」")))?;
    set_active(&state, &session_id, config, &name).await?;
    Ok(WorktreeOutcome {
        ok: true,
        message: format!(
            "本会话已切换到隔离目录 {name}（{}）。后续读取/写入/运行命令都会落在这个目录。",
            item.path
        ),
        output: String::new(),
        worktree: Some(item),
    })
}

#[tauri::command]
pub async fn worktree_merge(
    state: State<'_, AppState>,
    session_id: String,
    name: String,
    delete_branch: Option<bool>,
) -> AppResult<WorktreeOutcome> {
    let (_config, root) = session_config(&state, &session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        worktree::merge(&root, &data_dir, &name, delete_branch.unwrap_or(false))
    })
    .await
    .map_err(|e| AppError::Config(format!("合并 worktree 失败：{e}")))?
}

#[tauri::command]
pub async fn worktree_remove(
    state: State<'_, AppState>,
    session_id: String,
    name: String,
    delete_branch: Option<bool>,
) -> AppResult<WorktreeOutcome> {
    let (config, root) = session_config(&state, &session_id).await?;
    let data_dir = state.paths.data_dir.clone();
    let target = name.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        worktree::remove(&root, &data_dir, &target, delete_branch.unwrap_or(false))
    })
    .await
    .map_err(|e| AppError::Config(format!("删除 worktree 失败：{e}")))??;
    if outcome.ok && config.active_worktree == name {
        set_active(&state, &session_id, config, "").await?;
    }
    Ok(outcome)
}
