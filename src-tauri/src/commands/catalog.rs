//! 在线模型目录与外部服务控制命令。

use std::collections::HashSet;

use tauri::{AppHandle, State};

use crate::engine::{catalog, compat};
use crate::engine::services;
use crate::error::AppResult;
use crate::infra::url_parse;
use crate::state::AppState;
use crate::types::{OnlineModel, RepoFileDetail, ResolvedModel, ServiceStatus};

#[tauri::command]
pub async fn catalog_search(
    state: State<'_, AppState>,
    query: String,
    source: Option<String>,
    page: Option<u32>,
) -> AppResult<Vec<OnlineModel>> {
    let source = source.unwrap_or_else(|| "both".into());
    // 用户在网络设置里配了代理时，目录请求改走代理客户端。
    let http = catalog::http_with_proxy(&state.http);
    catalog::search(&http, &query, &source, page.unwrap_or(1).max(1)).await
}

#[tauri::command]
pub async fn catalog_gguf_files(
    state: State<'_, AppState>,
    repo: String,
    source: Option<String>,
) -> AppResult<Vec<String>> {
    let http = catalog::http_with_proxy(&state.http);
    catalog::gguf_files(&http, &repo, &source.unwrap_or_else(|| "hf".into())).await
}

/// 解析结果里的可下载文件：引擎认识的格式只列权重变体；
/// 不认识的格式保留仓库全部原始文件，让「仅下载」路径仍然可用。
fn downloadable_variants(
    files: &[String],
    detected: (&'static str, Vec<String>),
) -> (&'static str, Vec<String>) {
    let (format, variants) = detected;
    if variants.is_empty() && !files.is_empty() {
        (format, files.to_vec())
    } else {
        (format, variants)
    }
}

/// 把完整的 GGUF 分片集归为单个可选变体。
///
/// HF 上同一量化常被拆成 `-00001-of-00002.gguf` / `-00002-of-00002.gguf`，
/// 旧逻辑按文件逐条列出，用户会看到两行同名量化、体积各算一半，勾选时还容易
/// 只下其中一片。这里按「目录 + 去掉分片后缀的规范名 + 分片总数」归组，
/// 只有序号连续且集齐所有分片时才合并；缺片的仓库仍逐文件展示。
/// 返回的顺序与原始 variants 中首次出现的位置一致。
fn group_gguf_variants(
    variants: &[String],
    sizes: &[Option<u64>],
) -> (Vec<String>, Vec<Vec<String>>, Vec<Option<u64>>) {
    let mut acc: Vec<(String, usize, Vec<(usize, usize, String)>)> = Vec::new();
    for (position, path) in variants.iter().enumerate() {
        let name = path.rsplit('/').next().unwrap_or(path);
        let Some((stem, index, total)) = crate::infra::scanner::gguf_split_info(name) else {
            continue;
        };
        let dir = &path[..path.len() - name.len()];
        let key = format!("{dir}|{stem}");
        if let Some(found) = acc.iter_mut().find(|(key_found, total_found, _)| {
            *key_found == key && *total_found == total
        }) {
            found.2.push((index, position, path.clone()));
        } else {
            acc.push((key, total, vec![(index, position, path.clone())]));
        }
    }

    let mut complete: Vec<(usize, Vec<String>, Vec<usize>)> = Vec::new();
    for (_, total, mut members) in acc {
        members.sort_by_key(|(index, _, _)| *index);
        let full = members.len() == total
            && members
                .iter()
                .enumerate()
                .all(|(slot, (index, _, _))| *index == slot + 1);
        if !full {
            continue;
        }
        complete.push((
            members[0].1,
            members.iter().map(|(_, _, path)| path.clone()).collect(),
            members.iter().map(|(_, position, _)| *position).collect(),
        ));
    }
    complete.sort_by_key(|(first, _, _)| *first);
    let grouped_positions: HashSet<usize> = complete
        .iter()
        .flat_map(|(_, _, positions)| positions.iter().copied())
        .collect();

    let mut representatives = Vec::with_capacity(variants.len());
    let mut groups: Vec<Vec<String>> = Vec::with_capacity(variants.len());
    let mut group_sizes = Vec::with_capacity(variants.len());
    for (position, path) in variants.iter().enumerate() {
        if let Some((_, files, positions)) = complete.iter().find(|(first, _, _)| *first == position) {
            let size = if positions.iter().all(|index| sizes[*index].is_some()) {
                Some(positions.iter().map(|index| sizes[*index].unwrap_or(0)).sum())
            } else {
                None
            };
            representatives.push(files[0].clone());
            groups.push(files.clone());
            group_sizes.push(size);
        } else if !grouped_positions.contains(&position) {
            representatives.push(path.clone());
            groups.push(vec![path.clone()]);
            group_sizes.push(sizes[position]);
        }
    }
    (representatives, groups, group_sizes)
}

/// 粘贴模型链接 → 解析出来源/仓库/文件，列出可下载变体并判定本机是否支持。
/// 只做元数据查询，不下载权重；下载由 download_start 完成。
#[tauri::command]
pub async fn catalog_resolve(
    state: State<'_, AppState>,
    url: String,
) -> AppResult<ResolvedModel> {
    let parsed = url_parse::parse(&url)?;
    let http = catalog::http_with_proxy(&state.http);
    let http = &http;

    // 文件列表与 config.json 并行拉取：架构预检只多一个几 KB 的请求，
    // 不把「解析」按钮的等待时间翻倍。config 拉取失败会被忽略，不阻断下载。
    let (entries_result, config) = tokio::join!(
        async {
            // 通用直链（未知平台）：不依赖任何平台 tree API，直接用 URL 末段文件。
            // 这让未来出现的新模型平台只要提供文件直链就能被解析下载。
            if parsed.source == "direct" {
                match parsed.file.as_ref() {
                    Some(file) => Ok(vec![catalog::RepoFile::path_only(file.clone())]),
                    None => Err(crate::error::AppError::Download(
                        "无法从直链解析出文件名，请确认链接指向具体模型文件".into(),
                    )),
                }
            } else {
                match catalog::repo_files(
                    http,
                    &parsed.repo,
                    &parsed.source,
                    &parsed.revision,
                )
                .await
                {
                    Ok(entries) => Ok(entries),
                    Err(error) => {
                        // tree 列举失败时，如果用户已粘贴具体文件，仍允许继续下载。
                        if let Some(file) = parsed.file.as_ref() {
                            Ok(vec![catalog::RepoFile::path_only(file.clone())])
                        } else {
                            Err(error)
                        }
                    }
                }
            }
        },
        async {
            if parsed.source == "direct" {
                None
            } else {
                catalog::fetch_model_config(
                    http,
                    &parsed.repo,
                    &parsed.source,
                    &parsed.revision,
                )
                .await
            }
        }
    );
    let entries = entries_result?;
    let files: Vec<String> = entries.iter().map(|entry| entry.path.clone()).collect();

    let (format, mut variants) = if let Some(file) = parsed.file.as_ref() {
        (compat::format_of_file(file), vec![file.clone()])
    } else {
        downloadable_variants(&files, compat::detect_repo_format(&files))
    };
    // MTP / LoRA / imatrix 长得和主模型一样（同样是 .gguf），但不能单独聊天。
    // 把它们从可选模型里摘掉，否则会混在主模型列表里被当成模型下载；
    // 它们仍会出现在文件明细里，可以单独「仅下载」。
    // 只处理 gguf：safetensors / onnx 是整目录 bundle，少一个文件就拼不出模型。
    if parsed.file.is_none() && format == "gguf" {
        let runnable: Vec<String> = variants
            .iter()
            .filter(|path| !compat::is_special_weight(path))
            .cloned()
            .collect();
        if !runnable.is_empty() && runnable.len() != variants.len() {
            variants = runnable;
        }
    }
    // GGUF 仓库里 mmproj 常按字母序排在权重前面，默认选中会下到投影文件。
    variants.sort_by_key(|path| crate::infra::scanner::is_mmproj_name(path));
    let has_mmproj = variants
        .iter()
        .any(|path| crate::infra::scanner::is_mmproj_name(path));
    let arch_info = config.as_ref().map(compat::ModelArchInfo::from_json);
    let (mut supported, mut reason) = compat::support(format, state.hw.apple_silicon);
    if !supported && !variants.is_empty() {
        reason = "本软件无法运行该格式，但仍可用下方「仅下载原始文件」把仓库文件高速下载到本地，供其它工具使用。".into();
    }
    if supported && has_mmproj {
        reason.push_str(
            "；检测到 mmproj 视觉投影文件（传图必需，下方提供一键下载）",
        );
    }
    // 架构级预检：像 mistral_contrastive 这种对比式嵌入模型，格式完全合法，
    // 但两个引擎都加载不了。必须在下载前告诉用户，而不是下载几 GB 后才报错。
    if let Some(issue) = compat::arch_issue(format, arch_info.as_ref()) {
        supported = false;
        reason = issue;
    }
    // variants 可能只包含 bundle 子集，按路径查回体积，保证与 files 严格一一对应。
    let mut file_sizes: Vec<Option<u64>> = variants
        .iter()
        .map(|variant| {
            entries
                .iter()
                .find(|entry| entry.path == *variant)
                .and_then(|entry| entry.size_bytes)
        })
        .collect();

    // GGUF 分片归组：一个量化档位（含 N 个分片）只占一个变体，
    // 体积按整组相加，下载时再把 file_groups[i] 里的分片全部取回同一目录。
    let (grouped_variants, file_groups, grouped_sizes) = if format == "gguf" {
        group_gguf_variants(&variants, &file_sizes)
    } else {
        (
            variants.clone(),
            variants.iter().map(|path| vec![path.clone()]).collect(),
            file_sizes.clone(),
        )
    };
    variants = grouped_variants;
    file_sizes = grouped_sizes;

    // 运行难度预估（类似 LM Studio）：GGUF 的每个变体是独立权重，逐个评估；
    // MLX / safetensors / ONNX 是多分片目录，分片相加后作为一份权重整体评估。
    let is_bundle = matches!(format, "mlx" | "safetensors" | "onnx");
    let bundle_weight_bytes: u64 = if is_bundle {
        file_sizes
            .iter()
            .zip(variants.iter())
            .filter(|(_, path)| compat::is_weight_file(path.as_str()))
            .filter_map(|(size, _)| *size)
            .sum()
    } else {
        0
    };
    let fitness: Vec<_> = variants
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let weight_bytes = if is_bundle {
                bundle_weight_bytes
            } else {
                file_sizes[index].unwrap_or(0)
            };
            crate::platform::assess_fit(weight_bytes, &state.hw)
        })
        .collect();

    // 下载列表按体积从小到大排列（未知体积排最后）。fileSizes / fitness 与
    // files 一一对应，必须同步重排，否则「适配度」会错位到别的文件上。
    let mut order: Vec<usize> = (0..variants.len()).collect();
    order.sort_by_key(|&index| (file_sizes[index].is_none(), file_sizes[index].unwrap_or(0)));
    let variants: Vec<String> = order.iter().map(|&index| variants[index].clone()).collect();
    let file_sizes: Vec<Option<u64>> = order.iter().map(|&index| file_sizes[index]).collect();
    let fitness: Vec<_> = order.iter().map(|&index| fitness[index].clone()).collect();
    let file_groups: Vec<Vec<String>> = order.iter().map(|&index| file_groups[index].clone()).collect();

    // 主模型推荐：量化档位优先 + 体积，跳过明显放不下的变体（投影不算主模型）。
    let mut runnable_indices: Vec<usize> = variants
        .iter()
        .enumerate()
        .filter(|(_, path)| !crate::infra::scanner::is_mmproj_name(path))
        .map(|(index, _)| index)
        .filter(|&index| {
            fitness
                .get(index)
                .map(|fit| fit.level != "impossible")
                .unwrap_or(true)
        })
        .collect();
    if runnable_indices.is_empty() {
        runnable_indices = variants
            .iter()
            .enumerate()
            .filter(|(_, path)| !crate::infra::scanner::is_mmproj_name(path))
            .map(|(index, _)| index)
            .collect();
    }
    // bundle（MLX / safetensors / ONNX）是整目录下载，没有「选哪个文件」的概念。
    let recommended_main_index = if is_bundle {
        None
    } else {
        runnable_indices.into_iter().min_by_key(|&index| {
            (
                main_quant_rank(quant_of(&variants[index])),
                file_sizes[index].unwrap_or(u64::MAX),
            )
        })
    };
    let recommended_main = recommended_main_index.map(|index| variants[index].clone());

    // 仓库全部文件（含配置、文档、MTP 等）的用途说明，按体积从小到大。
    let mut file_details: Vec<RepoFileDetail> = entries
        .iter()
        .filter(|entry| !entry.path.ends_with('/'))
        .map(|entry| {
            let info = compat::classify_file(&entry.path);
            // 投影 / 草稿权重同样显示量化说明：BF16 与 F16 体积一样时用户需要知道区别。
            let detail = match info.role {
                compat::FileRole::Projector | compat::FileRole::Draft => {
                    compat::quant_guidance(&entry.path)
                        .map(|note| format!("{}；{note}", info.detail))
                        .unwrap_or(info.detail)
                }
                _ => info.detail,
            };
            RepoFileDetail {
                path: entry.path.clone(),
                size_bytes: entry.size_bytes,
                role: info.role,
                label: info.label.to_string(),
                detail,
                runnable: info.runnable,
                recommended: false,
            }
        })
        .collect();
    file_details
        .sort_by_key(|detail| (detail.size_bytes.is_none(), detail.size_bytes.unwrap_or(0)));

    // MTP 草稿推荐 Q8_0（体积约为 16 位的一半，加速效果接近）；
    // 视觉投影推荐 F16（与 BF16 体积几乎一致，工具链兼容性更广）。
    let recommended_draft = file_details
        .iter()
        .filter(|detail| detail.role == compat::FileRole::Draft)
        .min_by_key(|detail| {
            (
                draft_quant_rank(quant_of(&detail.path)),
                detail.size_bytes.unwrap_or(u64::MAX),
            )
        })
        .map(|detail| detail.path.clone());
    let recommended_projector = file_details
        .iter()
        .filter(|detail| detail.role == compat::FileRole::Projector)
        .min_by_key(|detail| {
            (
                projector_rank(&detail.path),
                detail.size_bytes.unwrap_or(u64::MAX),
            )
        })
        .map(|detail| detail.path.clone());
    // 推荐的如果是分片变体，组内每个分片都标「推荐」，明细页不会只标其中一片。
    let recommended_group_files: HashSet<String> = recommended_main_index
        .and_then(|index| file_groups.get(index))
        .map(|files| files.iter().cloned().collect())
        .unwrap_or_default();
    for detail in &mut file_details {
        detail.recommended = recommended_group_files.contains(&detail.path)
            || recommended_draft.as_deref() == Some(detail.path.as_str())
            || recommended_projector.as_deref() == Some(detail.path.as_str());
    }
    let recommendation = build_recommendation(
        &variants,
        &file_sizes,
        recommended_main.as_deref(),
        recommended_draft.as_deref(),
        recommended_projector.as_deref(),
    );

    Ok(ResolvedModel {
        origin_url: Some(url),
        source: parsed.source,
        repo: parsed.repo,
        revision: parsed.revision,
        // 默认选中推荐的主模型，而不是排序后的第一个（可能是不合适的量化）。
        file: recommended_main.or_else(|| variants.first().cloned()),
        files: variants,
        file_groups,
        file_sizes,
        fitness,
        file_details,
        format: format.to_string(),
        supported,
        reason,
        recommendation,
        direct_url: parsed.direct_url,
        prefer_mirror: parsed.prefer_mirror,
    })
}

/// 从文件名推断量化标识（与模型库 scanner 使用同一套规则）。
fn quant_of(path: &str) -> Option<String> {
    crate::infra::scanner::infer_quant(path)
}

/// 主模型的量化偏好：通用场景 Q4_K_M 体积/质量最均衡；16 位更适合转换或小模型。
fn main_quant_rank(quant: Option<String>) -> u8 {
    match quant.as_deref() {
        Some("Q4_K_M") => 0,
        Some("Q5_K_M") => 1,
        Some("Q4_K_S") => 2,
        Some("Q5_K_S") => 3,
        Some("Q6_K") => 4,
        Some("Q8_0") => 5,
        Some("Q3_K_M") => 6,
        Some("F16") => 7,
        Some("BF16") => 8,
        Some(_) => 9,
        None => 10,
    }
}

/// 草稿模型的量化偏好：体积和速度优先，Q8_0 通常是最佳平衡。
fn draft_quant_rank(quant: Option<String>) -> u8 {
    match quant.as_deref() {
        Some("Q8_0") => 0,
        Some("Q4_K_M") => 1,
        Some("Q6_K") => 2,
        Some("Q5_K_M") => 3,
        Some("F16") => 4,
        Some("BF16") => 5,
        Some(_) => 6,
        None => 7,
    }
}

/// 视觉投影偏好：F16 与 BF16 体积几乎一致，F16 的兼容性更广。
fn projector_rank(path: &str) -> u8 {
    match quant_of(path).as_deref() {
        Some("F16") => 0,
        Some("BF16") => 1,
        Some("Q8_0") => 2,
        _ => 3,
    }
}

fn human_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (MB * 1024.0))
    } else {
        format!("{:.1} MB", bytes as f64 / MB)
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// 生成可直接展示的下载建议：推荐哪个文件、为什么，以及 BF16 / F16 的区别。
fn build_recommendation(
    variants: &[String],
    sizes: &[Option<u64>],
    main: Option<&str>,
    draft: Option<&str>,
    projector: Option<&str>,
) -> Option<String> {
    let mut tips: Vec<String> = Vec::new();
    if let Some(path) = main {
        let quant = quant_of(path).unwrap_or_else(|| "该量化".into());
        let size = variants
            .iter()
            .position(|variant| variant == path)
            .and_then(|index| sizes.get(index).copied().flatten())
            .map(human_bytes)
            .unwrap_or_else(|| "体积未知".into());
        tips.push(format!("主模型推荐 {quant}（{size}）：体积与质量最均衡"));
        let has_f16 = variants
            .iter()
            .any(|variant| quant_of(variant).as_deref() == Some("F16"));
        let has_bf16 = variants
            .iter()
            .any(|variant| quant_of(variant).as_deref() == Some("BF16"));
        if has_f16 && has_bf16 {
            tips.push(
                "F16 与 BF16 体积几乎相同、精度基本等价：优先 F16（工具链兼容性更广）".into(),
            );
        }
    }
    if let Some(path) = draft {
        tips.push(format!(
            "MTP 草稿推荐 {}：体积更小、加速效果接近；勾选后会与主模型放进同一模型目录，加载时自动尝试启用（不支持则回退普通模式）",
            basename(path)
        ));
    }
    if let Some(path) = projector {
        tips.push(format!(
            "视觉投影推荐 {}：传图必需，需与主模型放在同一目录",
            basename(path)
        ));
    }
    if tips.is_empty() {
        None
    } else {
        Some(tips.join("；"))
    }
}

/// 检查仓库文件是否已存在于本地模型目录（按文件名匹配，扫描两层子目录）。
/// 重新解析同一地址时，前端据此把「已下载 / 手动放入」的文件都标成已下载，
/// 不再依赖下载任务记录或数据库里的模型名。
#[tauri::command]
pub async fn catalog_local_hits(
    state: State<'_, AppState>,
    files: Vec<String>,
) -> AppResult<Vec<String>> {
    let models_dir = state.models_dir();
    let hits = tokio::task::spawn_blocking(move || {
        let mut names: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut dirs = vec![models_dir];
        // 布局约定：models/<bundle 目录>/<文件>。扫根目录 + 一层子目录即可覆盖。
        for _ in 0..2 {
            let mut next = Vec::new();
            for dir in dirs {
                let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        next.push(path);
                    } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        names.insert(name.to_ascii_lowercase());
                    }
                }
            }
            dirs = next;
        }
        files
            .into_iter()
            .filter(|file| {
                file.rsplit('/')
                    .next()
                    .map(|base| names.contains(&base.to_ascii_lowercase()))
                    .unwrap_or(false)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| crate::error::AppError::Download(format!("本地文件检查失败：{e}")))?;
    Ok(hits)
}

#[tauri::command]
pub async fn service_status(    state: State<'_, AppState>,
    kind: String,
) -> AppResult<ServiceStatus> {
    Ok(services::status(&kind, &state.http, &state.services).await)
}

#[tauri::command]
pub async fn service_start(
    state: State<'_, AppState>,
    app: AppHandle,
    kind: String,
) -> AppResult<ServiceStatus> {
    services::start(&kind, &state.http, &state.services, &app).await
}

#[tauri::command]
pub async fn service_stop(
    state: State<'_, AppState>,
    kind: String,
) -> AppResult<ServiceStatus> {
    // 先停止引擎并卸载本机持有的模型（此时服务仍在，unload 请求可达），
    // 再停服务。否则服务停掉后 engine.status 仍是 ready + 旧模型名，
    // 前端输入框/模型菜单会继续显示一个已经不存在的加载模型。
    if let Err(error) = state.engine.stop().await {
        log::warn!("停止服务 {kind} 时重置引擎状态失败：{error}");
    }
    services::stop(&kind, &state.http, &state.services).await
}

/// 校验嵌入模型是否可被本机 Ollama 实际调用（POST /api/embed）。
/// 返回可读的结果描述；不抛错，便于 UI 直接展示。
#[tauri::command]
pub async fn embedding_check(state: State<'_, AppState>, model: String) -> AppResult<String> {
    let model = model.trim().to_string();
    if model.is_empty() {
        return Ok("请输入嵌入模型名称".into());
    }
    let url = format!(
        "http://127.0.0.1:{}/api/embed",
        crate::constants::OLLAMA_PORT
    );
    let body = serde_json::json!({ "model": model, "input": " embedding probe " });
    match state
        .http
        .post(&url)
        .json(&body)
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
    {
        Err(e) => Ok(format!("无法连接本机 Ollama（{e}）。请先启动 Ollama 服务。")),
        Ok(resp) if !resp.status().is_success() => {
            let status = resp.status();
            let detail = resp.text().await.unwrap_or_default();
            let detail = detail.chars().take(200).collect::<String>();
            Ok(format!("模型「{model}」调用失败（HTTP {status}）：{detail}"))
        }
        Ok(resp) => match resp.json::<serde_json::Value>().await {
            Ok(value) => {
                let dim = value
                    .get("embeddings")
                    .and_then(|v| v.get(0))
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                if dim > 0 {
                    Ok(format!("模型「{model}」可用，向量维度 {dim}"))
                } else {
                    Ok(format!("模型「{model}」返回了空向量，请检查模型是否有效"))
                }
            }
            Err(e) => Ok(format!("模型「{model}」响应解析失败：{e}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_recommendation, downloadable_variants, draft_quant_rank, group_gguf_variants,
        main_quant_rank,
    };

    #[test]
    fn gguf_shards_become_one_variant_with_all_files_and_total_size() {
        // 仅测试夹具：产品逻辑按文件名模式通用归组，不含任何硬编码模型名。
        let variants = vec![
            "UD-IQ2_XXS/model-IQ2_XXS-00001-of-00002.gguf".to_string(),
            "UD-IQ2_XXS/model-IQ2_XXS-00002-of-00002.gguf".to_string(),
            "UD-Q4_K_M/model-Q4_K_M.gguf".to_string(),
        ];
        let sizes = vec![Some(100), Some(20), Some(60)];
        let (representatives, groups, group_sizes) = group_gguf_variants(&variants, &sizes);

        assert_eq!(representatives, vec![variants[0].clone(), variants[2].clone()]);
        assert_eq!(groups[0], vec![variants[0].clone(), variants[1].clone()]);
        assert_eq!(groups[1], vec![variants[2].clone()]);
        assert_eq!(group_sizes, vec![Some(120), Some(60)]);
    }

    #[test]
    fn recommendation_prefers_balanced_quant_and_explains_f16_bf16() {
        let variants = vec![
            "m-Q8_0.gguf".to_string(),
            "m-F16.gguf".to_string(),
            "m-BF16.gguf".to_string(),
        ];
        let sizes = vec![Some(465), Some(861), Some(861)];
        let text =
            build_recommendation(&variants, &sizes, Some("m-Q8_0.gguf"), None, None).unwrap();
        assert!(text.contains("Q8_0"));
        assert!(text.contains("F16 与 BF16"), "必须解释两者区别：{text}");

        // 主模型通用首选 Q4_K_M；草稿模型首选更小更快的 Q8_0。
        assert_eq!(main_quant_rank(Some("Q4_K_M".into())), 0);
        assert_eq!(draft_quant_rank(Some("Q8_0".into())), 0);
    }

    #[test]
    fn unknown_format_keeps_raw_files_for_download_only() {
        let files = vec![
            "README.md".to_string(),
            "model-00001-of-00002.bin".to_string(),
            "config.json".to_string(),
        ];
        let (format, variants) = downloadable_variants(&files, ("unknown", Vec::new()));
        assert_eq!(format, "unknown");
        assert_eq!(variants, files, "引擎不支持时仍要保留原始文件供仅下载使用");
    }

    #[test]
    fn known_format_keeps_only_weight_variants() {
        let files = vec![
            "README.md".to_string(),
            "model.Q4_K_M.gguf".to_string(),
            "mmproj-model.gguf".to_string(),
        ];
        let (format, variants) = downloadable_variants(
            &files,
            ("gguf", vec!["model.Q4_K_M.gguf".to_string(), "mmproj-model.gguf".to_string()]),
        );
        assert_eq!(format, "gguf");
        assert_eq!(variants.len(), 2);
        assert!(!variants.iter().any(|f| f.ends_with("README.md")));
    }
}
