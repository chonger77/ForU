//! LSP 服务器配置的 IPC 命令。模型只能使用已启用的服务器，不能新增/修改配置。

use tauri::State;

use crate::error::AppResult;
use crate::infra::lsp::{self, LspServerConfig, LspServerStatus};
use crate::state::AppState;

#[tauri::command]
pub async fn lsp_list_servers(state: State<'_, AppState>) -> AppResult<Vec<LspServerConfig>> {
    lsp::set_data_dir(&state.paths.data_dir);
    lsp::load_config()
}

#[tauri::command]
pub async fn lsp_save_servers(
    state: State<'_, AppState>,
    servers: Vec<LspServerConfig>,
) -> AppResult<Vec<LspServerStatus>> {
    lsp::set_data_dir(&state.paths.data_dir);
    lsp::save_config(&servers)?;
    lsp::refresh_statuses().await
}

#[tauri::command]
pub async fn lsp_refresh(state: State<'_, AppState>) -> AppResult<Vec<LspServerStatus>> {
    lsp::set_data_dir(&state.paths.data_dir);
    lsp::refresh_statuses().await
}

#[tauri::command]
pub fn lsp_statuses(state: State<'_, AppState>) -> Vec<LspServerStatus> {
    lsp::set_data_dir(&state.paths.data_dir);
    lsp::cached_statuses()
}
