//! M2.2 下载命令。

use tauri::ipc::Channel;
use tauri::State;

use crate::engine::registry;
use crate::error::{AppError, AppResult};
use crate::infra::downloader::{self, DownloadEvent, DownloadRequest};
use crate::state::AppState;

#[tauri::command]
pub async fn download_start(
    state: State<'_, AppState>,
    req: DownloadRequest,
    on_event: Channel<DownloadEvent>,
) -> AppResult<String> {
    // 「仅下载」文件落到独立目录，既不进模型库也不被扫描器识别为模型。
    let root = if req.download_only { state.downloads_dir() } else { state.models_dir() };
    state.downloads.start(
        state.http.clone(),
        state.db.clone(),
        root,
        req,
        on_event,
    )
}

#[tauri::command]
pub async fn download_cancel(state: State<'_, AppState>, task_id: String) -> AppResult<bool> {
    Ok(state.downloads.cancel(&task_id))
}

/// 下载中心的磁盘概览：让用户在下载前就知道放不放得下。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadDiskSpace {
    pub models_dir: String,
    pub models_free_bytes: Option<u64>,
    pub downloads_dir: String,
    pub downloads_free_bytes: Option<u64>,
}

#[tauri::command]
pub async fn download_disk_space(state: State<'_, AppState>) -> AppResult<DownloadDiskSpace> {
    let models = state.models_dir();
    let downloads = state.downloads_dir();
    Ok(DownloadDiskSpace {
        models_dir: models.to_string_lossy().to_string(),
        models_free_bytes: downloader::available_disk_bytes(&models),
        downloads_dir: downloads.to_string_lossy().to_string(),
        downloads_free_bytes: downloader::available_disk_bytes(&downloads),
    })
}

/// 删除任务留下的未完成文件（`.part` / `.part.segN` / `.segmeta` / `.src`）。
///
/// 任务仍在运行时先取消并等它退出下载池，否则下载循环会在文件删完之后继续把字节
/// 写回去。已下载完成的模型文件不动。
#[tauri::command]
pub async fn download_purge(
    state: State<'_, AppState>,
    task_id: String,
    file_name: String,
    download_only: Option<bool>,
) -> AppResult<()> {
    // 防止路径穿越：只接受文件名，不接受任何路径分隔符。
    let name = file_name.trim();
    if name.is_empty() || name == ".." || name.contains('/') || name.contains('\\') {
        return Ok(());
    }
    state.downloads.cancel(&task_id);
    state
        .downloads
        .wait_gone(&task_id, std::time::Duration::from_secs(10))
        .await;
    let root = if download_only.unwrap_or(false) { state.downloads_dir() } else { state.models_dir() };
    downloader::purge_task_files(&root, name).await;
    Ok(())
}

#[tauri::command]
pub async fn download_pause(state: State<'_, AppState>, task_id: String) -> AppResult<bool> {
    Ok(state.downloads.pause(&task_id))
}

#[tauri::command]
pub async fn download_resume(state: State<'_, AppState>, task_id: String) -> AppResult<bool> {
    Ok(state.downloads.resume(&task_id))
}

#[tauri::command]
pub async fn download_active(state: State<'_, AppState>) -> AppResult<Vec<serde_json::Value>> {
    Ok(state.downloads.active())
}

#[tauri::command]
pub async fn download_catalog(state: State<'_, AppState>) -> AppResult<serde_json::Value> {
    let recommended = registry::recommend(&state.hw);
    Ok(serde_json::json!({
        "catalog": registry::catalog(),
        "recommendedId": recommended.id,
        "usableGb": state.hw.usable_memory_bytes as f64 / 1024.0 / 1024.0 / 1024.0,
    }))
}

#[tauri::command]
pub async fn download_models_dir(state: State<'_, AppState>) -> AppResult<String> {
    Ok(state.models_dir().to_string_lossy().to_string())
}

/// 仅下载模式的目标目录，供 UI 直接展示完整路径。
#[tauri::command]
pub async fn download_downloads_dir(state: State<'_, AppState>) -> AppResult<String> {
    Ok(state.downloads_dir().to_string_lossy().to_string())
}

/// 读取未完成下载在磁盘上的实际字节数。重启恢复任务时用它校正续传偏移，
/// 避免快照里的进度与磁盘实际长度不一致导致 Range 起点错误。
///
/// 必须把 `.part.segN` 分段一起算上：大文件走分段并发时根本没有 `.part`，
/// 只看 `.part` 会把几 GB 的已下进度读成 0。bundle 任务则累加子目录里的残留。
#[tauri::command]
pub async fn download_part_size(
    state: State<'_, AppState>,
    file_name: String,
    download_only: Option<bool>,
) -> AppResult<u64> {
    // 防止路径穿越：只接受文件名，不接受任何路径分隔符。
    if file_name.contains('/') || file_name.contains('\\') || file_name == ".." {
        return Ok(0);
    }
    let root = if download_only.unwrap_or(false) { state.downloads_dir() } else { state.models_dir() };
    let target = root.join(&file_name);
    // bundle 任务的 file_name 就是子目录名；单文件 GGUF 任务则位于同名子目录中。
    // 旧版平铺任务回退到根目录，保证重启后仍能读到已下进度。
    let dir = if target.is_dir() {
        target
    } else if download_only.unwrap_or(false) {
        root.clone()
    } else {
        downloader::single_file_work_dir(&root, &file_name)
    };
    let is_dir_task = dir != root;
    let prefix = if is_dir_task { String::new() } else { format!("{file_name}.part") };
    let mut total = 0u64;
    let mut entries = match tokio::fs::read_dir(&dir).await {
        Ok(entries) => entries,
        Err(_) => return Ok(0),
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_partial = if prefix.is_empty() {
            name.ends_with(".part") || name.contains(".part.seg")
        } else {
            name == prefix || name.starts_with(&format!("{prefix}.seg"))
        };
        if !is_partial {
            continue;
        }
        if let Ok(meta) = entry.metadata().await {
            if meta.is_file() {
                total += meta.len();
            }
        }
    }
    Ok(total)
}

#[tauri::command]
pub async fn download_open_dir(state: State<'_, AppState>) -> AppResult<()> {
    std::process::Command::new("/usr/bin/open")
        .arg(state.models_dir())
        .spawn()
        .map_err(|e| AppError::Io(format!("打开模型目录失败: {e}")))?;
    Ok(())
}

/// 打开某个下载任务的目标目录：bundle 任务打开它的模型子目录，单文件任务打开 models 根目录。
///
/// file_name 只接受单层名称（与 download_part_size 同样的路径穿越防护），
/// 目录不存在时退回 models 根目录，保证失败/取消的任务也能查看残留文件。
#[tauri::command]
pub async fn download_open_task_dir(
    state: State<'_, AppState>,
    file_name: String,
    download_only: Option<bool>,
) -> AppResult<()> {
    let root = if download_only.unwrap_or(false) { state.downloads_dir() } else { state.models_dir() };
    let name = file_name.trim();
    let safe = !name.is_empty() && name != ".." && !name.contains('/') && !name.contains('\\');
    let target = if safe {
        let candidate = root.join(name);
        let candidate = if candidate.is_dir() {
            candidate
        } else if download_only.unwrap_or(false) {
            root.clone()
        } else {
            downloader::single_file_work_dir(&root, name)
        };
        if candidate.is_dir() { candidate } else { root.clone() }
    } else {
        root.clone()
    };
    std::process::Command::new("/usr/bin/open")
        .arg(target)
        .spawn()
        .map_err(|e| AppError::Io(format!("打开下载目录失败: {e}")))?;
    Ok(())
}
