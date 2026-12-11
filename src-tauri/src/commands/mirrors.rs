//! 「网络与换源」IPC 命令：参数校验与编排，逻辑在 infra/mirrors。

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::State;

use crate::error::{AppError, AppResult};
use crate::infra::{db, mirrors};
use crate::state::AppState;

static MIRROR_WRITE_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static PROBE_CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();

fn mirror_write_lock() -> &'static tokio::sync::Mutex<()> {
    MIRROR_WRITE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn probe_client() -> AppResult<&'static reqwest::Client> {
    match PROBE_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(8))
            .user_agent(crate::constants::USER_AGENT)
            .build()
            .map_err(|error| error.to_string())
    }) {
        Ok(client) => Ok(client),
        Err(error) => Err(AppError::Http(format!("测速客户端初始化失败: {error}"))),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorBootstrap {
    catalog: mirrors::MirrorCatalog,
    status: mirrors::MirrorStatus,
    cache: Option<mirrors::MirrorCacheInfo>,
    cache_error: String,
}

#[tauri::command]
pub fn mirror_catalog() -> mirrors::MirrorCatalog {
    mirrors::catalog()
}

#[tauri::command]
pub async fn mirror_bootstrap(state: State<'_, AppState>) -> AppResult<MirrorBootstrap> {
    let db = state.db.clone();
    let home = dirs::home_dir().ok_or_else(|| AppError::Config("无法定位用户主目录".into()))?;
    let data_dir = state.paths.data_dir.clone();
    let snapshot_task = db::call(&db, move |conn| Ok(mirrors::load_status_snapshot(conn)));
    let cache_task = tokio::task::spawn_blocking(mirrors::cache_scan);
    let (snapshot, cache) = tokio::join!(snapshot_task, cache_task);
    let snapshot = snapshot?;
    let status = tokio::task::spawn_blocking(move || mirrors::status_system(&snapshot, &home, &data_dir))
        .await
        .map_err(|e| AppError::Config(format!("读取系统换源状态失败: {e}")))??;
    let (cache, cache_error) = match cache {
        Ok(Ok(cache)) => (Some(cache), String::new()),
        Ok(Err(error)) => (None, error.to_string()),
        Err(error) => (None, format!("扫描缓存失败: {error}")),
    };
    Ok(MirrorBootstrap {
        catalog: mirrors::catalog(),
        status,
        cache,
        cache_error,
    })
}

#[tauri::command]
pub async fn mirror_config_get(state: State<'_, AppState>) -> AppResult<mirrors::MirrorConfig> {
    let db = state.db.clone();
    db::call(&db, |conn| Ok(mirrors::load_config(conn))).await
}

#[tauri::command]
pub async fn mirror_status(state: State<'_, AppState>) -> AppResult<mirrors::MirrorStatus> {
    let db = state.db.clone();
    let snapshot = db::call(&db, |conn| Ok(mirrors::load_status_snapshot(conn))).await?;
    let home = dirs::home_dir().ok_or_else(|| AppError::Config("无法定位用户主目录".into()))?;
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || mirrors::status_system(&snapshot, &home, &data_dir))
        .await
        .map_err(|e| AppError::Config(format!("读取系统换源状态失败: {e}")))?
}

#[tauri::command]
pub async fn mirror_plan(
    state: State<'_, AppState>,
    config: mirrors::MirrorConfig,
) -> AppResult<mirrors::MirrorPlan> {
    let home = dirs::home_dir().ok_or_else(|| AppError::Config("无法定位用户主目录".into()))?;
    let data_dir = state.paths.data_dir.clone();
    tokio::task::spawn_blocking(move || mirrors::build_plan(&config, &home, &data_dir))
        .await
        .map_err(|e| AppError::Config(format!("生成换源计划失败: {e}")))?
}

#[tauri::command]
pub async fn mirror_apply(
    state: State<'_, AppState>,
    config: mirrors::MirrorConfig,
) -> AppResult<mirrors::MirrorApplyResult> {
    let _guard = mirror_write_lock().lock().await;
    let home = dirs::home_dir().ok_or_else(|| AppError::Config("无法定位用户主目录".into()))?;
    let data_dir = state.paths.data_dir.clone();
    let files = tokio::task::spawn_blocking({
        let config = config.clone();
        move || mirrors::apply_files(&config, &home, &data_dir)
    })
    .await
    .map_err(|e| AppError::Config(format!("写入换源配置失败: {e}")))??;

    let db = state.db.clone();
    db::call(&db, move |conn| mirrors::persist_apply(conn, &config, &files)).await
}

#[tauri::command]
pub async fn mirror_restore(state: State<'_, AppState>) -> AppResult<Vec<mirrors::MirrorAction>> {
    let _guard = mirror_write_lock().lock().await;
    let db = state.db.clone();
    let entry = db::call(&db, |conn| mirrors::latest_restore(conn)).await?;
    let entry_id = entry.id.clone();
    let home = dirs::home_dir().ok_or_else(|| AppError::Config("无法定位用户主目录".into()))?;
    let data_dir = state.paths.data_dir.clone();
    let actions = tokio::task::spawn_blocking(move || mirrors::restore_files(&entry, &home, &data_dir))
        .await
        .map_err(|e| AppError::Config(format!("回滚换源配置失败: {e}")))??;
    db::call(&db, move |conn| mirrors::mark_restored(conn, &entry_id)).await?;
    Ok(actions)
}

fn safe_probe_url(raw: &str) -> AppResult<String> {
    let url = reqwest::Url::parse(raw).map_err(|_| AppError::Config("测速地址格式无效".into()))?;
    match url.scheme() {
        "http" | "https" => Ok(raw.to_string()),
        _ => Err(AppError::Config("测速地址只允许 http/https".into())),
    }
}

#[tauri::command]
pub async fn mirror_probe(urls: Vec<String>) -> AppResult<Vec<mirrors::MirrorProbeResult>> {
    if urls.len() > 24 {
        return Err(AppError::Config("一次最多测速 24 个地址".into()));
    }
    let client = probe_client()?.clone();
    let tasks = urls.into_iter().map(|raw| {
        let client = client.clone();
        async move {
            let started = Instant::now();
            let url = match safe_probe_url(&raw) {
                Ok(url) => url,
                Err(error) => {
                    return mirrors::MirrorProbeResult {
                        url: raw,
                        ok: false,
                        latency_ms: 0,
                        status: 0,
                        error: error.to_string(),
                    }
                }
            };
            match client.get(&url).send().await {
                Ok(response) => {
                    let latency = started.elapsed().as_millis() as u64;
                    let status = response.status();
                    let code = status.as_u16();
                    let ok = status.is_success() || status.is_redirection();
                    mirrors::MirrorProbeResult {
                        url,
                        ok,
                        latency_ms: latency,
                        status: code,
                        error: if ok { String::new() } else { format!("HTTP {code}") },
                    }
                }
                Err(error) => mirrors::MirrorProbeResult {
                    url,
                    ok: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    status: 0,
                    error: error.to_string(),
                },
            }
        }
    });
    Ok(futures_util::future::join_all(tasks).await)
}

#[tauri::command]
pub async fn mirror_cache_scan() -> AppResult<mirrors::MirrorCacheInfo> {
    tokio::task::spawn_blocking(mirrors::cache_scan)
        .await
        .map_err(|e| AppError::Config(format!("扫描缓存失败: {e}")))?
}

#[tauri::command]
pub async fn mirror_cache_clean(include_downloads: bool) -> AppResult<Vec<mirrors::MirrorAction>> {
    tokio::task::spawn_blocking(move || mirrors::cache_clean(include_downloads))
        .await
        .map_err(|e| AppError::Config(format!("清理缓存失败: {e}")))?
}

#[tauri::command]
pub async fn mirror_export_script(
    state: State<'_, AppState>,
    config: mirrors::MirrorConfig,
    path: String,
) -> AppResult<()> {
    let target = PathBuf::from(path);
    if target.is_dir() {
        return Err(AppError::Config("请选择文件而不是目录".into()));
    }
    let home = dirs::home_dir().ok_or_else(|| AppError::Config("无法定位用户主目录".into()))?;
    let data_dir = state.paths.data_dir.clone();
    let script = tokio::task::spawn_blocking(move || mirrors::build_plan(&config, &home, &data_dir).map(|p| p.preview))
        .await
        .map_err(|e| AppError::Config(format!("生成脚本失败: {e}")))??;
    tokio::task::spawn_blocking(move || std::fs::write(target, script))
        .await
        .map_err(|e| AppError::Config(format!("写入脚本失败: {e}")))??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::safe_probe_url;

    #[test]
    fn probe_only_allows_http_https() {
        assert!(safe_probe_url("https://example.com").is_ok());
        assert!(safe_probe_url("file:///etc/passwd").is_err());
    }
}
