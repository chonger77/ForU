//! MCP 服务器配置与健康状态的 IPC 命令。
//! 模型只能调用已发现的工具，不能增删服务器——配置入口仅对前端用户开放。

use tauri::State;

use crate::error::AppResult;
use crate::infra::mcp::{self, McpServerConfig, McpServerStatus, McpToolInfo};
use crate::state::AppState;

#[tauri::command]
pub async fn mcp_list_servers(state: State<'_, AppState>) -> AppResult<Vec<McpServerConfig>> {
    mcp::set_data_dir(&state.paths.data_dir);
    mcp::load_config()
}

#[tauri::command]
pub async fn mcp_save_servers(
    state: State<'_, AppState>,
    servers: Vec<McpServerConfig>,
) -> AppResult<Vec<McpServerStatus>> {
    mcp::set_data_dir(&state.paths.data_dir);
    mcp::save_config(&servers)?;
    mcp::refresh().await
}

#[tauri::command]
pub async fn mcp_refresh(state: State<'_, AppState>) -> AppResult<Vec<McpServerStatus>> {
    mcp::set_data_dir(&state.paths.data_dir);
    mcp::refresh().await
}

#[tauri::command]
pub fn mcp_statuses(state: State<'_, AppState>) -> Vec<McpServerStatus> {
    mcp::set_data_dir(&state.paths.data_dir);
    mcp::cached_statuses()
}

#[tauri::command]
pub fn mcp_tools(state: State<'_, AppState>) -> Vec<McpToolInfo> {
    mcp::set_data_dir(&state.paths.data_dir);
    mcp::cached_tools()
}
