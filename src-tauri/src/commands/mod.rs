//! IPC 命令：只做参数校验与编排，业务逻辑在 engine / infra。

pub mod catalog;
pub mod chat;
pub mod cli;
pub mod config;
pub mod diagnostics;
pub mod download;
pub mod hw;
pub mod library;
pub mod lsp;
pub mod mcp;
pub mod mirrors;
pub mod model;
pub mod providers;
pub mod runtime;
pub mod session;
pub mod settings;
pub mod task;
pub mod worktree;
pub mod workspace;
use tauri::State;

use crate::engine::adapter::Capabilities;
use crate::engine::manager::{EngineStatus, ServicePhase, SwitchTarget};
use crate::engine::probe;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::types::ModelRecord;

#[tauri::command]
pub fn ping() -> &'static str {
    "pong"
}

#[tauri::command]
pub fn open_external_url(url: String) -> AppResult<()> {
    let target = external_http_url(&url)?;
    #[cfg(target_os = "macos")]
    let launched = std::process::Command::new("open").arg(target).spawn();
    #[cfg(target_os = "windows")]
    let launched = std::process::Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler")
        .arg(target)
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let launched = std::process::Command::new("xdg-open").arg(target).spawn();
    launched.map_err(|e| AppError::Io(format!("打开链接失败: {e}")))?;
    Ok(())
}

/// 只放行 http/https，避免把 file://、javascript: 等交给系统处理器。
fn external_http_url(raw: &str) -> AppResult<&str> {
    let url = raw.trim();
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| AppError::Config("链接格式无效".into()))?;
    match parsed.scheme() {
        "http" | "https" => Ok(url),
        _ => Err(AppError::Config("只允许打开 http/https 链接".into())),
    }
}

#[tauri::command]
pub async fn engine_status(state: State<'_, AppState>) -> AppResult<EngineStatus> {
    Ok(state.engine.status())
}

#[tauri::command]
pub async fn engine_switch(
    state: State<'_, AppState>,
    target: SwitchTarget,
) -> AppResult<EngineStatus> {
    if target.model_id.trim().is_empty() {
        return Err(AppError::Config("缺少模型 id".into()));
    }
    state.engine.switch(target).await
}

/// 读取模型真实的上下文窗口（MLX / mlx-vlm / ONNX 由 config.json 决定）。
/// 仅用于加载弹窗展示；读不到时返回 None，前端按「自动」处理。
#[tauri::command]
pub fn model_max_context(path: String) -> AppResult<Option<u64>> {
    Ok(crate::engine::manager::max_context_from_config(&path))
}

#[tauri::command]
pub async fn engine_stop(state: State<'_, AppState>) -> AppResult<()> {
    // 用户主动卸载：停引擎并清除持久化目标，避免下次发消息被 ensure_ready 自动重载。
    // 注意与空闲自动卸载（lib.rs 调用 stop()）区分：后者保留目标以便下次对话恢复。
    state.engine.unload().await
}

/// 一键关停的模型部分：停当前引擎 + 回收所有本应用残留推理进程。
///
/// 与 engine_stop 的区别：后者只处理 EngineManager 当前槽位里的 sidecar；
/// watchdog 重建、单 pid 文件覆盖、多实例（GUI / CLI serve）遗留的进程都拿不到。
/// 返回被回收的残留进程数量，便于前端提示用户。
#[tauri::command]
pub async fn engine_stop_all(state: State<'_, AppState>) -> AppResult<usize> {
    // 先回收残留进程：这才是「一键关停」的主要目的（watchdog 重建、多实例
    // 遗留的进程都拿不到）。不能因为当前槽位的卸载失败就跳过回收——残留
    // 进程照样占着几 GB 内存。
    let unload_result = state.engine.unload().await;
    let reaped = crate::engine::reaper::reap_all_owned(&state.paths.data_dir);
    unload_result?;
    Ok(reaped)
}

/// 主动诊断服务/模型细分状态（安装、启动、连接、模型驻留）。
/// 只在用户点刷新或诊断中心加载时调用，带 1.2s 健康检查超时。
#[tauri::command]
pub async fn engine_diagnose_phase(state: State<'_, AppState>) -> AppResult<ServicePhase> {
    Ok(state.engine.diagnose_phase().await)
}

#[tauri::command]
pub async fn engine_list_models(state: State<'_, AppState>) -> AppResult<Vec<ModelRecord>> {
    Ok(state.engine.list_backend_models().await)
}

#[tauri::command]
pub async fn engine_logs(state: State<'_, AppState>) -> AppResult<Vec<String>> {
    Ok(state.engine.log_tail())
}

#[tauri::command]
pub async fn engine_probe(state: State<'_, AppState>) -> AppResult<Capabilities> {
    let engine = state.engine.clone();
    let token = engine.probe_token();
    // 探测请求与用户对话共用单槽位：llama-server --parallel 1 / MLX 都不适合
    // 让 dummy 探测请求与真实推理并发，否则首字延迟飙升甚至触发 Compute error。
    let _chat_guard = engine.acquire_chat().await;
    // 等锁期间模型可能已经切换。
    if engine.probe_token() != token {
        return Ok(engine.status().capabilities);
    }
    let adapter = engine
        .adapter()
        .await
        .ok_or_else(|| AppError::Engine("尚未启动推理引擎".into()))?;
    let caps = probe::probe(adapter.as_ref()).await;
    // 探测最长 25s，期间用户可能切换模型。旧引擎的结论绝不能写进新模型的
    // 缓存键、也不能覆盖新模型的 capabilities（此前会导致 B 模型显示 A 的能力）。
    if engine.probe_token() != token {
        return Ok(engine.status().capabilities);
    }
    // 复用与 switch 一致的缓存键（set_capabilities 内部按 v4 键持久化），
    // 并把结果同步到状态/事件/活跃引擎。旧回退分支写的是无人读取的 v3 键，
    // 探测结果既不生效也不持久，已移除。
    let updated = engine.set_capabilities(caps).await?;
    Ok(updated.capabilities)
}

#[tauri::command]
pub async fn engine_set_capabilities(
    state: State<'_, AppState>,
    mut caps: Capabilities,
) -> AppResult<EngineStatus> {
    // 用户手动开关能力：只改「当前是否启用」，不动探测结论。
    // model_tools 保留引擎已记录的「模型是否支持工具调用」，否则 UI 会把
    // 「用户关掉了工具」误显示成「模型不支持工具」。
    caps.model_tools = state.engine.capabilities().model_tools;
    state.engine.set_capabilities(caps).await
}

#[cfg(test)]
mod tests {
    use super::external_http_url;

    #[test]
    fn external_link_only_allows_http_https() {
        assert_eq!(external_http_url("  https://example.com/a?b=1  ").unwrap(), "https://example.com/a?b=1");
        assert!(external_http_url("http://localhost:8080").is_ok());
        assert!(external_http_url("file:///etc/passwd").is_err());
        assert!(external_http_url("javascript:alert(1)").is_err());
        assert!(external_http_url("not a url").is_err());
    }
}
