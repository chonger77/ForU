//! 模型服务商管理命令：预设列表、自定义配置、一键拉取模型、服务启停。

use tauri::{AppHandle, State};

use crate::engine::providers;
use crate::error::AppResult;
use crate::state::AppState;
use crate::types::{ModelRecord, ProviderConfig, ProviderServiceStatus};

#[tauri::command]
pub async fn provider_list(state: State<'_, AppState>) -> AppResult<Vec<ProviderConfig>> {
    providers::list(&state.db).await
}

#[tauri::command]
pub async fn provider_save(
    state: State<'_, AppState>,
    config: ProviderConfig,
) -> AppResult<Vec<ProviderConfig>> {
    providers::save(&state.db, config).await
}

#[tauri::command]
pub async fn provider_delete(
    state: State<'_, AppState>,
    id: String,
) -> AppResult<Vec<ProviderConfig>> {
    providers::delete(&state.db, &id).await
}

/// 从 Secret Service 注入真实密钥后再执行需要鉴权的操作。
/// 前端传来的 config.api_key 恒为空（脱敏），绝不信任；密钥只从后端取。
async fn auth_config(state: &AppState, config: ProviderConfig) -> AppResult<ProviderConfig> {
    providers::hydrate(&state.db, config).await
}

/// 一键拉取该服务商本地已部署的模型列表（不写库，仅返回供 UI 选择）。
#[tauri::command]
pub async fn provider_models(
    state: State<'_, AppState>,
    config: ProviderConfig,
) -> AppResult<Vec<ModelRecord>> {
    let config = auth_config(&state, config).await?;
    providers::fetch_models(&state.http, &config).await
}

/// 查询服务商运行状态。
///
/// 这是启动/页面初始化与后台定时轮询都会自动调用的高频路径，**绝不读取凭据**：
/// 不使用 `auth_config`/`hydrate`，只做无需密钥（或 401/403 视为可达）的健康探测，
/// 避免普通页面打开、前台恢复或轮询时反复触发 Keychain 授权弹窗。
#[tauri::command]
pub async fn provider_service_status(
    state: State<'_, AppState>,
    config: ProviderConfig,
) -> AppResult<ProviderServiceStatus> {
    Ok(providers::service_status(&state.http, &state.services, &config).await)
}

#[tauri::command]
pub async fn provider_service_start(
    state: State<'_, AppState>,
    app: AppHandle,
    config: ProviderConfig,
) -> AppResult<ProviderServiceStatus> {
    let config = auth_config(&state, config).await?;
    providers::service_start(&state.http, &state.services, &app, &config).await
}

#[tauri::command]
pub async fn provider_service_stop(
    state: State<'_, AppState>,
    config: ProviderConfig,
) -> AppResult<ProviderServiceStatus> {
    // 若当前引擎正绑定到这个服务商，先重置引擎状态，避免停止后界面仍显示已失效的加载模型。
    let expected = format!("provider:{}", config.id);
    let bound = state
        .engine
        .status()
        .backend
        .as_deref()
        .map(|b| b == expected.as_str())
        .unwrap_or(false);
    if bound {
        if let Err(error) = state.engine.stop().await {
            log::warn!("停止服务商 {} 时重置引擎状态失败：{error}", config.id);
        }
    }
    let config = auth_config(&state, config).await?;
    providers::service_stop(&state.http, &state.services, &config).await
}
