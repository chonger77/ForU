//! M2.x 模型库命令。

use std::path::{Path, PathBuf};

use tauri::State;

use crate::engine::registry::{self, CatalogModel};
use crate::error::{AppError, AppResult};
use crate::infra::db;
use crate::infra::fsutil::now_ms;
use crate::infra::scanner;
use crate::infra::store;
use crate::state::AppState;
use crate::types::ModelRecord;

#[tauri::command]
pub async fn model_list(state: State<'_, AppState>) -> AppResult<Vec<ModelRecord>> {
    let db = state.db.clone();
    db::call(&db, move |conn| {
        // 历史版本把 mmproj 误注册成独立模型；读取时顺手清理，重启即生效。
        store::purge_projector_records(conn)?;
        store::list_models(conn)
    })
    .await
}

#[tauri::command]
pub async fn model_scan(state: State<'_, AppState>) -> AppResult<Vec<ModelRecord>> {
    let db = state.db.clone();
    let models_dir = state.models_dir();
    // FS 遍历（整个模型目录 + HF 缓存）放到锁外，避免扫描期间所有 DB 命令排队。
    // 扫描纯读磁盘，不碰 DB；只有最后的批量 upsert 需要在锁内完成。
    let scanned = tokio::task::spawn_blocking(move || {
        // 历史版本把主模型和投影平铺在 models 根目录；先把能可靠配对的
        // mmproj 收进主模型子目录，再扫描，避免两张卡片/两个下载项。
        match scanner::group_legacy_mmproj(&models_dir) {
            Ok(0) => {}
            Ok(n) => log::info!("已整理 {n} 组视觉投影文件到对应模型目录"),
            Err(error) => log::warn!("整理视觉投影文件失败：{}", error.message()),
        }
        // 旧版本把 GGUF 直接平铺在模型根目录；统一收进各自的模型文件夹，
        // 与新版下载布局一致，删除时也能整目录回收。
        match scanner::group_legacy_gguf(&models_dir) {
            Ok(0) => {}
            Ok(n) => log::info!("已把 {n} 个平铺的 GGUF 模型整理进独立文件夹"),
            Err(error) => log::warn!("整理平铺 GGUF 失败：{}", error.message()),
        }
        scanner::scan_default_and_hf(&models_dir)
    })
    .await
    .map_err(|e| AppError::Config(format!("模型扫描任务失败: {e}")))??;
    db::call(&db, move |conn| scanner::sync_from_scanned(conn, &scanned)).await
}

#[tauri::command]
pub async fn model_catalog() -> AppResult<Vec<CatalogModel>> {
    Ok(registry::catalog())
}

#[tauri::command]
pub async fn model_recommend(state: State<'_, AppState>) -> AppResult<serde_json::Value> {
    let recommended = registry::recommend(&state.hw);
    Ok(serde_json::json!({
        "recommended": recommended,
        "usableGb": state.hw.usable_memory_bytes as f64 / 1024.0 / 1024.0 / 1024.0,
        "recommendedTierGb": state.hw.recommended_tier_gb,
        "totalGb": state.hw.total_memory_bytes as f64 / 1024.0 / 1024.0 / 1024.0,
    }))
}

#[tauri::command]
pub async fn model_import(state: State<'_, AppState>, path: String) -> AppResult<ModelRecord> {
    let target = PathBuf::from(&path);
    if !target.exists() {
        return Err(AppError::Config(format!("路径不存在: {path}")));
    }
    if target.is_dir() {
        if !scanner::is_mlx_bundle(&target) && !scanner::is_onnx_bundle(&target) {
            return Err(AppError::Config(
                "该目录不是可识别的模型（需要 config.json + safetensors，或 genai_config.json + model*.onnx）".into(),
            ));
        }
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("本地模型")
            .to_string();
        let format = if scanner::is_onnx_bundle(&target) {
            "onnx".to_string()
        } else {
            scanner::bundle_format(&name, &target).to_string()
        };
        let record = ModelRecord {
            id: format!("local:{name}"),
            source: "local".into(),
            path: Some(target.to_string_lossy().to_string()),
            quant: scanner::infer_quant(&name),
            params_b: scanner::infer_params(&name),
            format,
            size_bytes: Some(scanner::dir_size(&target) as i64),
            sha256: None,
            added_at: now_ms(),
            has_projector: scanner::has_mmproj_for_file(&target.to_string_lossy()),
            repo: None,
            origin_url: None,
            name,
        };
        let db = state.db.clone();
        let out = record.clone();
        db::call(&db, move |conn| store::upsert_model(conn, &out)).await?;
        return Ok(record);
    }

    let sha = crate::infra::hash::sha256_file(target.clone()).await?;
    let db = state.db.clone();
    db::call(&db, move |conn| {
        scanner::register_single_file(conn, &target, Some(sha))
    })
    .await
}

/// 目录里是否只剩下「不能独立运行的配套文件」（mmproj / MTP / LoRA / 断点残留）。
/// 删除主模型后据此回收整个模型文件夹；只要还有可运行模型或其他文件就返回 false。
fn only_companion_weights(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut any = false;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_companion = name.to_ascii_lowercase().ends_with(".gguf")
            && (scanner::is_mmproj_name(&name) || crate::engine::compat::is_special_weight(&name));
        let is_partial = name.ends_with(".part")
            || name.contains(".part.seg")
            || name.ends_with(".part.src")
            || name.ends_with(".foru-backup");
        if entry.path().is_dir() || !(is_companion || is_partial) {
            return false;
        }
        any = true;
    }
    any
}

#[tauri::command]
pub async fn model_delete(
    state: State<'_, AppState>,
    model_id: String,
    delete_file: Option<bool>,
) -> AppResult<()> {
    // 删除的若是当前正在使用的模型，必须卸载引擎并清除持久化目标：
    // 否则内存里的 adapter 还在，对话会继续用它；或下次发消息被 ensure_ready
    // 拿旧 active_target 重新加载一个已被删除的模型。
    let is_active = state
        .kv("active_model_id")
        .ok()
        .flatten()
        .map(|id| id == model_id)
        .unwrap_or(false);

    let db = state.db.clone();
    let models_dir = state.models_dir();
    let delete_id = model_id.clone();
    db::call(&db, move |conn| {
        if let Some(model) = store::get_model(conn, &delete_id)? {
            if delete_file.unwrap_or(false) {
                if let Some(path) = model.path.as_deref() {
                    let target = Path::new(path);
                    if target.starts_with(&models_dir) {
                        // GGUF 模型包：只删主权重与同目录的投影权重，绝不整目录删除。
                        // 目录里可能有 README/配置/其它分片等用户文件，remove_dir_all
                        // 会一并抹掉，造成不可逆的数据丢失。
                        let package_dir = target
                            .parent()
                            .filter(|parent| scanner::is_gguf_bundle_dir(parent));
                        if let Some(dir) = package_dir {
                            for member in scanner::gguf_bundle_member_paths(dir) {
                                if member.is_file() {
                                    std::fs::remove_file(&member)?;
                                }
                            }
                            // 目录已被清空则顺带移除空壳；仍有其它文件则保留。
                            let _ = std::fs::remove_dir(dir);
                        } else if target.is_dir() {
                            // MLX / ONNX bundle：目录内容整体属于该模型，整目录删除。
                            std::fs::remove_dir_all(target)?;
                        } else if target.exists() {
                            std::fs::remove_file(target)?;
                            // 每个模型独立成文件夹时，删掉最后一个模型后父目录会变空；
                            // 只回收空目录，仍有其它文件（配置/附属权重）则保留。
                            if let Some(parent) = target.parent() {
                                if parent != models_dir.as_path() && parent.starts_with(&models_dir) {
                                    // 目录里只剩配套权重（mmproj / MTP / LoRA / 断点残留）时，
                                    // 它们无法独立运行，随主模型一起回收，避免留下空壳文件夹。
                                    if only_companion_weights(parent) {
                                        std::fs::remove_dir_all(parent)?;
                                    } else {
                                        let _ = std::fs::remove_dir(parent);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            store::delete_model(conn, &delete_id)?;
        }
        Ok(())
    })
    .await?;

    if is_active {
        state.engine.unload().await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn model_reveal(state: State<'_, AppState>, model_id: String) -> AppResult<()> {
    let db = state.db.clone();
    let path = db::call(&db, move |conn| {
        Ok(store::get_model(conn, &model_id)?.and_then(|m| m.path))
    })
    .await?;
    let Some(path) = path else {
        return Err(AppError::Config("该模型没有本地文件".into()));
    };
    std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .spawn()
        .map_err(|e| AppError::Io(format!("打开 Finder 失败: {e}")))?;
    Ok(())
}

#[tauri::command]
pub async fn model_external(state: State<'_, AppState>) -> AppResult<serde_json::Value> {
    let ollama_base = format!("http://127.0.0.1:{}", crate::constants::OLLAMA_PORT);
    let lmstudio_base = format!("http://127.0.0.1:{}", crate::constants::LMSTUDIO_PORT);
    // 两个本机服务的探活互不依赖，并发执行：原本串行最坏 2×1.2s，现在最坏 1.2s。
    // 单个服务不可达仍然只表现为 false，不影响另一个的结论。
    let (ollama_ok, lmstudio_ok) = tokio::join!(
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

    let ollama_models = if ollama_ok {
        let adapter = crate::engine::ollama::OllamaAdapter::new(
            state.http.clone(),
            ollama_base,
            String::new(),
        );
        use crate::engine::adapter::EngineAdapter;
        adapter.list_models().await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let lmstudio_models = if lmstudio_ok {
        let adapter = crate::engine::openai_compat::OpenAiCompat::new(
            state.http.clone(),
            lmstudio_base,
            None,
            String::new(),
            "LM Studio",
        );
        use crate::engine::adapter::EngineAdapter;
        adapter.list_models().await.unwrap_or_default()
    } else {
        Vec::new()
    };

    Ok(serde_json::json!({
        "ollamaAvailable": ollama_ok,
        "lmstudioAvailable": lmstudio_ok,
        "ollama": ollama_models,
        "lmstudio": lmstudio_models,
    }))
}
