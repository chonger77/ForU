//! M5.3 诊断导出与自检；导出前经 §13 脱敏。

use serde::Serialize;
use tauri::State;

use crate::engine::manager::EngineStatus;
use crate::error::AppResult;
use crate::infra::db;
use crate::infra::redact::redact;
use crate::infra::store;
use crate::platform::HardwareProfile;
use crate::state::AppState;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckItem {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfCheck {
    pub generated_at: String,
    pub app_version: String,
    pub arch: String,
    pub hw: HardwareProfile,
    pub data_dir: String,
    pub db_ok: bool,
    pub sessions: i64,
    pub messages: i64,
    pub models: i64,
    pub engine: EngineStatus,
    pub ollama_available: bool,
    pub lmstudio_available: bool,
    pub logs: Vec<String>,
    pub checks: Vec<CheckItem>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsExport {
    pub path: String,
    pub preview: String,
}

async fn collect(state: &AppState) -> AppResult<SelfCheck> {
    let db_handle = state.db.clone();
    let (sessions, messages, models, db_ok) = db::call(&db_handle, move |conn| {
        conn.execute_batch("BEGIN IMMEDIATE; COMMIT;")?;
        let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
        let messages = store::message_count(conn)?;
        let models = store::list_models(conn)?.len() as i64;
        Ok((sessions, messages, models, true))
    })
    .await
    .unwrap_or((0, 0, 0, false));

    let ollama_base = format!("http://127.0.0.1:{}", crate::constants::OLLAMA_PORT);
    let lmstudio_base = format!("http://127.0.0.1:{}", crate::constants::LMSTUDIO_PORT);
    // 两个本机服务的探活互不依赖，并发执行：原本串行最坏 2×1.2s，现在最坏 1.2s。
    // 单个服务不可达仍然只表现为 false，不影响另一个的结论。
    let (ollama_available, lmstudio_available) = tokio::join!(
        crate::engine::ollama::OllamaAdapter::ping(&state.http, &ollama_base),
        async {
            state
                .http
                .get(format!("{lmstudio_base}/v1/models"))
                .timeout(std::time::Duration::from_millis(1200))
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false)
        },
    );

    let engine = state.engine.status();
    let models_dir = state.models_dir();
    let mut checks = vec![
        CheckItem {
            name: "数据库可写".into(),
            ok: db_ok,
            detail: state.paths.db_path.to_string_lossy().to_string(),
        },
        CheckItem {
            name: "模型目录".into(),
            ok: models_dir.exists(),
            detail: models_dir.to_string_lossy().to_string(),
        },
        CheckItem {
            name: "推理引擎".into(),
            ok: engine.state == "ready",
            detail: format!("{} / {}", engine.state, engine.message.clone().unwrap_or_default()),
        },
        CheckItem {
            name: "Apple Silicon".into(),
            ok: state.hw.apple_silicon,
            detail: state.hw.arch.clone(),
        },
        CheckItem {
            name: "本机 Ollama".into(),
            ok: ollama_available,
            detail: ollama_base,
        },
        CheckItem {
            name: "本机 LM Studio".into(),
            ok: lmstudio_available,
            detail: lmstudio_base,
        },
    ];
    checks.sort_by(|a, b| b.ok.cmp(&a.ok));

    Ok(SelfCheck {
        generated_at: chrono::Local::now().to_rfc3339(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        arch: std::env::consts::ARCH.to_string(),
        hw: state.hw.clone(),
        data_dir: state.paths.data_dir.to_string_lossy().to_string(),
        db_ok,
        sessions,
        messages,
        models,
        engine,
        ollama_available,
        lmstudio_available,
        logs: state.engine.log_tail(),
        checks,
    })
}

#[tauri::command]
pub async fn diagnostics_selfcheck(state: State<'_, AppState>) -> AppResult<SelfCheck> {
    collect(&state).await
}

#[tauri::command]
pub async fn diagnostics_export(state: State<'_, AppState>) -> AppResult<DiagnosticsExport> {
    let report = collect(&state).await?;
    let body = serde_json::to_string_pretty(&report)?;
    let header = format!(
        "ForU 诊断包\n生成时间: {}\n版本: {}\n\n",
        report.generated_at, report.app_version
    );
    let redacted = redact(&format!("{header}{body}"));
    let file_name = format!(
        "diagnostics-{}.txt",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    let path = state.paths.diagnostics_dir.join(file_name);
    std::fs::write(&path, &redacted)?;
    let preview: String = redacted.chars().take(4000).collect();
    Ok(DiagnosticsExport {
        path: path.to_string_lossy().to_string(),
        preview,
    })
}

/// 在文件管理器中定位已导出的诊断包。只接受 diagnostics 目录内的文件，防止任意路径打开。
#[tauri::command]
pub async fn diagnostics_reveal_export(state: State<'_, AppState>, path: String) -> AppResult<()> {
    let root = state.paths.diagnostics_dir.canonicalize()?;
    let target = std::path::PathBuf::from(path.trim()).canonicalize()?;
    if !target.starts_with(&root) || !target.is_file() {
        return Err(crate::error::AppError::Config("只能定位本应用导出的诊断包".into()));
    }
    #[cfg(target_os = "macos")]
    std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(target)
        .spawn()
        .map_err(|e| crate::error::AppError::Io(format!("打开 Finder 失败: {e}")))?;
    #[cfg(target_os = "windows")]
    std::process::Command::new("explorer")
        .arg("/select,")
        .arg(target)
        .spawn()
        .map_err(|e| crate::error::AppError::Io(format!("打开资源管理器失败: {e}")))?;
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    std::process::Command::new("xdg-open")
        .arg(root)
        .spawn()
        .map_err(|e| crate::error::AppError::Io(format!("打开文件管理器失败: {e}")))?;
    Ok(())
}

#[tauri::command]
pub async fn diagnostics_logs(state: State<'_, AppState>) -> AppResult<Vec<String>> {
    let mut logs = state.engine.log_tail();
    if logs.is_empty() {
        logs.push("暂无引擎日志".into());
    }
    Ok(logs.iter().map(|line| redact(line)).collect())
}

/// 最近 50 轮请求的诊断记录（内存、脱敏，不含聊天正文）。
/// 用于核对"软件实际请求"与终端基准的差异（行为模式、参数、system/工具注入、TTFT 等）。
#[tauri::command]
pub async fn diagnostics_traces(state: State<'_, AppState>) -> AppResult<Vec<crate::state::RequestTrace>> {
    Ok(state.traces.list())
}
