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

/// 模型能力档案：静态能力（视觉 / MTP 加速 / 工具）+ 推荐量化 + 机器适配评分。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfile {
    pub model_id: String,
    /// 同目录存在 mmproj 视觉投影。
    pub vision: bool,
    /// 同目录存在 MTP / 草稿权重，加载时会启用投机解码。
    pub mtp: bool,
    /// 工具调用是否已实测支持；None = 尚未实测（只有加载过的模型才有结论）。
    pub tools: Option<bool>,
    pub tools_note: String,
    /// 结合本机可用内存给出的推荐量化；无法推断时为 None。
    pub recommended_quant: Option<String>,
    /// 0-100 的适配分：越高越轻松。
    pub fit_score: u32,
    /// easy / comfortable / tight / impossible
    pub fit_level: String,
    pub fit_label: String,
    pub fit_detail: String,
}

/// 各量化档位每 10 亿参数约占用的 GB（含少量元数据开销）。
fn quant_gb_per_billion(quant: &str) -> f64 {
    let q = quant.to_ascii_uppercase();
    if q.contains("Q8") {
        1.06
    } else if q.contains("Q6") {
        0.84
    } else if q.contains("Q5") {
        0.75
    } else if q.contains("Q4") {
        0.62
    } else if q.contains("Q3") {
        0.50
    } else if q.contains("Q2") {
        0.40
    } else if q.contains("F32") {
        4.0
    } else {
        2.0
    }
}

/// 在可用内存的 70% 预算内，挑能放下的最高质量量化。
fn recommend_quant(params_b: f64, usable_gb: f64) -> String {
    let budget = usable_gb * 0.7;
    for quant in ["Q8_0", "Q6_K", "Q5_K_M", "Q4_K_M", "Q3_K_M", "Q2_K"] {
        if params_b * quant_gb_per_billion(quant) <= budget {
            return quant.to_string();
        }
    }
    "Q2_K".to_string()
}

/// 判断主模型同目录是否有 MTP / 草稿权重（与加载器的投机解码判定一致）。
fn has_draft_weight(model: &ModelRecord) -> bool {
    let Some(path) = model.path.as_deref().filter(|value| !value.is_empty()) else {
        return false;
    };
    let target = Path::new(path);
    let dir = if target.is_dir() {
        target.to_path_buf()
    } else {
        match target.parent() {
            Some(parent) => parent.to_path_buf(),
            None => return false,
        }
    };
    let own = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name == own || !name.ends_with(".gguf") {
            continue;
        }
        let tokens: Vec<&str> = name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|token| !token.is_empty())
            .collect();
        if tokens.iter().any(|token| *token == "mtp" || *token == "draft") {
            return true;
        }
    }
    false
}

/// 生成全部本机模型的能力档案。工具能力只有已加载模型有实测结论，
/// 其余标注「加载后实测」——不臆测支持与否。
#[tauri::command]
pub async fn model_profiles(state: State<'_, AppState>) -> AppResult<Vec<ModelProfile>> {
    let db = state.db.clone();
    let models = db::call(&db, move |conn| store::list_models(conn)).await?;
    let usable_gb = state.hw.usable_memory_bytes as f64 / 1024.0 / 1024.0 / 1024.0;
    let capabilities = state.engine.capabilities();
    let active_id = state.engine.status().model_id;
    let profiles = tokio::task::spawn_blocking(move || {
        models
            .into_iter()
            .map(|model| {
                let is_active = active_id.as_deref() == Some(model.id.as_str());
                let tools = if is_active {
                    Some(capabilities.model_tools || capabilities.tools)
                } else {
                    None
                };
                let size_gb = model.size_bytes.unwrap_or(0).max(0) as f64 / 1024.0 / 1024.0 / 1024.0;
                // 运行时开销（KV 缓存 / 计算图 / 临时缓冲）按权重的 18% 估算。
                let required_gb = if size_gb > 0.0 { size_gb * 1.18 } else { 0.0 };
                let ratio = if usable_gb > 0.0 { required_gb / usable_gb } else { 0.0 };
                let (level, label) = if required_gb <= 0.0 {
                    ("unknown", "未知")
                } else if ratio <= 0.5 {
                    ("easy", "轻松运行")
                } else if ratio <= 0.75 {
                    ("comfortable", "空间合适")
                } else if ratio <= 0.95 {
                    ("tight", "比较吃紧")
                } else {
                    ("impossible", "可能放不下")
                };
                let fit_score = if required_gb <= 0.0 {
                    0
                } else {
                    (100.0 - ratio * 80.0).clamp(5.0, 98.0).round() as u32
                };
                let fit_detail = if required_gb <= 0.0 {
                    "文件体积未知，无法估算内存占用".to_string()
                } else {
                    format!(
                        "约需 {:.1} GB（含运行时开销），本机可用 {:.1} GB",
                        required_gb, usable_gb
                    )
                };
                let recommended_quant = model
                    .params_b
                    .filter(|value| *value > 0.0)
                    .map(|params| recommend_quant(params, usable_gb))
                    .filter(|quant| model.quant.as_deref() != Some(quant.as_str()));
                ModelProfile {
                    model_id: model.id.clone(),
                    vision: model.has_projector,
                    mtp: has_draft_weight(&model),
                    tools,
                    tools_note: if tools.is_some() {
                        "已实测".to_string()
                    } else {
                        "加载后实测".to_string()
                    },
                    recommended_quant,
                    fit_score,
                    fit_level: level.to_string(),
                    fit_label: label.to_string(),
                    fit_detail,
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| AppError::Config(format!("生成模型档案失败: {e}")))?;
    Ok(profiles)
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

/// 是否是可随主模型一并删除的配套文件：MTP / LoRA 等附属权重、视觉投影，
/// 以及下载断点留下的 `.part` / `.part.segN` / `.part.segmeta` / `.part.src` / `.foru-backup`。
fn is_companion_or_partial(name: &str) -> bool {
    let is_companion = name.to_ascii_lowercase().ends_with(".gguf")
        && (scanner::is_mmproj_name(name) || crate::engine::compat::is_special_weight(name));
    let is_partial = name.ends_with(".part")
        || name.contains(".part.seg")
        || name.ends_with(".part.src")
        || name.ends_with(".foru-backup");
    is_companion || is_partial
}

/// 删除主权重后回收模型目录：清掉残留的配套文件，再尝试移除空壳目录。
///
/// 主模型文件可能带一整个「包」：视觉投影、MTP/LoRA 附属权重，以及下载中断留下的
/// 分段残留。它们都不能独立运行，必须随主模型一起清掉，否则留下无法使用的孤儿文件。
///
/// 安全边界：
/// - 目录里若还有其它可独立运行的主 GGUF（多 quant 共存），投影等配套可能被它共享，
///   一律不动，避免删掉别的模型还在用的文件。
/// - 目录专属当前模型时只删识别出的配套/残留文件；README / 配置等用户文件保持不动，
///   绝不整目录 `remove_dir_all`。
fn cleanup_model_dir(dir: &Path) -> AppResult<()> {
    let entries: Vec<_> = match std::fs::read_dir(dir) {
        Ok(entries) => entries.flatten().collect(),
        Err(_) => return Ok(()),
    };
    let has_other_main = entries.iter().any(|entry| {
        let path = entry.path();
        if !path.is_file() {
            return false;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        name.to_ascii_lowercase().ends_with(".gguf") && !is_companion_or_partial(&name)
    });
    if has_other_main {
        return Ok(());
    }
    for entry in entries {
        let path = entry.path();
        if path.is_file() && is_companion_or_partial(&entry.file_name().to_string_lossy()) {
            std::fs::remove_file(path)?;
        }
    }
    // 配套文件清掉后目录已空则移除；仍有其它文件（README/配置）时保留。
    let _ = std::fs::remove_dir(dir);
    Ok(())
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
                            // 主权重 + 同目录投影权重一起删（投影不单独注册，是包的成员）。
                            for member in scanner::gguf_bundle_member_paths(dir) {
                                if member.is_file() {
                                    std::fs::remove_file(&member)?;
                                }
                            }
                            // 再清掉剩下的 MTP / LoRA 附属权重与下载断点残留，
                            // 然后回收空目录；README / 配置等用户文件保持不动。
                            cleanup_model_dir(dir)?;
                        } else if target.is_dir() {
                            // MLX / ONNX bundle：目录内容整体属于该模型，整目录删除。
                            std::fs::remove_dir_all(target)?;
                        } else if target.exists() {
                            std::fs::remove_file(target)?;
                            // 每个模型独立成文件夹时，配套文件（mmproj / MTP / LoRA /
                            // 断点残留）无法独立运行，随主模型一起回收。README / 配置等
                            // 用户文件保留，不碰 models 根目录本身。
                            if let Some(parent) = target.parent() {
                                if parent != models_dir.as_path() && parent.starts_with(&models_dir) {
                                    cleanup_model_dir(parent)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("foru-model-delete-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 删除主模型后（主权重已被删），同目录的 MTP / 下载断点残留必须一并清理，
    /// 不留孤儿文件。
    #[test]
    fn cleanup_removes_companions_and_partial_downloads() {
        let dir = temp_dir("companions");
        // 主权重此刻已被 model_delete 删除，目录里只剩配套文件。
        std::fs::write(dir.join("mtp-model-Q4_K_M.gguf"), vec![0u8; 3]).unwrap();
        std::fs::write(dir.join("model-Q4_K_M.gguf.part"), vec![0u8; 2]).unwrap();
        std::fs::write(dir.join("model-Q4_K_M.gguf.part.seg0"), vec![0u8; 2]).unwrap();
        std::fs::write(dir.join("model-Q4_K_M.gguf.part.src"), vec![0u8; 2]).unwrap();

        cleanup_model_dir(&dir).unwrap();

        assert!(!dir.join("mtp-model-Q4_K_M.gguf").exists(), "MTP 附属权重应随主模型删除");
        assert!(!dir.join("model-Q4_K_M.gguf.part").exists(), "断点残留应清理");
        assert!(!dir.join("model-Q4_K_M.gguf.part.seg0").exists(), "分段残留应清理");
        assert!(!dir.join("model-Q4_K_M.gguf.part.src").exists(), "来源残留应清理");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 视觉投影要一起清掉，但 README / 配置等用户文件必须保留。
    #[test]
    fn cleanup_removes_projector_but_keeps_user_files() {
        let dir = temp_dir("keep-user-files");
        std::fs::write(dir.join("mmproj-model-f16.gguf"), vec![0u8; 3]).unwrap();
        std::fs::write(dir.join("README.md"), b"notes").unwrap();
        std::fs::write(dir.join("config.json"), b"{}").unwrap();

        cleanup_model_dir(&dir).unwrap();

        assert!(!dir.join("mmproj-model-f16.gguf").exists(), "投影应随主模型删除");
        assert!(dir.join("README.md").is_file(), "README 是用户文件，不能删");
        assert!(dir.join("config.json").is_file(), "配置是用户文件，不能删");
        assert!(dir.is_dir(), "目录里有用户文件时不回收目录");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 多 quant 共存时目录不属于单一模型：任何配套文件都不能动（投影可能被其它 quant 使用）。
    #[test]
    fn cleanup_keeps_companions_when_other_main_weights_exist() {
        let dir = temp_dir("multi-quant");
        std::fs::write(dir.join("model-Q8_0.gguf"), vec![0u8; 9]).unwrap();
        std::fs::write(dir.join("mmproj-model-f16.gguf"), vec![0u8; 3]).unwrap();
        std::fs::write(dir.join("mtp-model-Q8_0.gguf"), vec![0u8; 3]).unwrap();

        cleanup_model_dir(&dir).unwrap();

        assert!(dir.join("model-Q8_0.gguf").is_file());
        assert!(dir.join("mmproj-model-f16.gguf").is_file(), "多 quant 时投影可能被共享，不能删");
        assert!(dir.join("mtp-model-Q8_0.gguf").is_file(), "多 quant 时附属权重可能被共享，不能删");
        std::fs::remove_dir_all(&dir).ok();
    }
}
