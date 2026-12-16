//! 本地模型扫描：GGUF 单文件与 MLX 目录，识别量化与参数量（M2.1）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::Serialize;

use crate::error::{AppError, AppResult};
use crate::infra::db;
use crate::infra::fsutil::now_ms;
use crate::infra::store;
use crate::types::ModelRecord;

/// 多模态 GGUF 的视觉投影权重不能当独立聊天模型注册。
/// llama.cpp 需要 `--mmproj <file>` 单独加载它，扫描/导入/下载都要排除。
pub fn is_mmproj_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".gguf")
        && (lower.contains("mmproj") || lower.contains("projector"))
}

/// MTP / LoRA / imatrix 等附属权重同样不能单独当模型跑。
/// 它们会被下载器放进主模型的同一个目录，但扫描时绝不能注册成独立模型，
/// 否则模型列表里会多出一个加载不了的条目。
fn is_aux_weight_name(name: &str) -> bool {
    crate::engine::compat::is_special_weight(name)
}

/// 识别 `-00001-of-00002.gguf` 形式的 GGUF 分片文件。
/// 返回（去掉分片后缀的规范名、当前分片序号、分片总数）。
///
/// llama.cpp 按这套命名自动发现同目录的其余分片，因此一个完整分片集只能
/// 注册成一个模型：否则解析页、下载后模型库都会出现一排看似重复的权重。
pub fn gguf_split_info(name: &str) -> Option<(String, usize, usize)> {
    if !name.to_ascii_lowercase().ends_with(".gguf") {
        return None;
    }
    let lower = name[..name.len() - ".gguf".len()].to_ascii_lowercase();
    // 从末尾解析 `-00001-of-00002`：先拆总数，再拆序号，避免把 "of-00002"
    // 里的连字符误当成序号前导符。
    let (prefix, total_text) = lower.rsplit_once("-of-")?;
    let (stem, index_text) = prefix.rsplit_once('-')?;
    if index_text.is_empty()
        || index_text.len() > 5
        || total_text.is_empty()
        || total_text.len() > 5
        || !index_text.bytes().all(|b| b.is_ascii_digit())
        || !total_text.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let index: usize = index_text.parse().ok()?;
    let total: usize = total_text.parse().ok()?;
    if index == 0 || total < 2 || index > total {
        return None;
    }
    // 用原文件名截取规范名，保留大小写（UI 直接展示）。
    Some((name[..stem.len()].to_string(), index, total))
}

struct GgufSplitGroup<'a> {
    stem: String,
    /// 按分片序号排序；首片路径用于 llama.cpp 的 --model 参数。
    members: Vec<&'a LocalEntry>,
}

/// 把同一目录里集齐的 GGUF 分片归为一组。
/// 缺片或序号不连续时保持原样（逐文件展示），避免把不完整权重当成可运行模型。
fn gguf_split_groups(entries: &[LocalEntry]) -> Vec<GgufSplitGroup<'_>> {
    let mut acc: Vec<(String, usize, Vec<(usize, &LocalEntry)>)> = Vec::new();
    for entry in entries.iter().filter(|entry| {
        entry.is_file
            && entry.name.to_ascii_lowercase().ends_with(".gguf")
            && !is_mmproj_name(&entry.name)
            && !is_aux_weight_name(&entry.name)
    }) {
        let Some((stem, index, total)) = gguf_split_info(&entry.name) else {
            continue;
        };
        if let Some(found) = acc.iter_mut().find(|(name, count, _)| *name == stem && *count == total) {
            found.2.push((index, entry));
        } else {
            acc.push((stem, total, vec![(index, entry)]));
        }
    }
    acc.into_iter()
        .filter_map(|(stem, total, mut members)| {
            members.sort_by_key(|(index, _)| *index);
            let complete = members.len() == total
                && members.iter().enumerate().all(|(slot, (index, _))| *index == slot + 1);
            if !complete {
                return None;
            }
            Some(GgufSplitGroup {
                stem,
                members: members.into_iter().map(|(_, entry)| entry).collect(),
            })
        })
        .collect()
}

/// 目录里「一个主 GGUF（可能是完整分片集）+ 投影 GGUF」时，作为一个模型包展示。
/// 单独的完整分片集也算包：删除时要把所有分片一起回收。
/// 主模型的路径仍然是文件（不是目录），保证 llama.cpp 直接拿到 `--model`；
/// 投影文件由 manager::find_mmproj 在同一目录自动发现并追加 `--mmproj`。
struct GgufBundle<'a> {
    main: &'a LocalEntry,
    /// 主权重的全部文件：单文件只有一项，分片集则包含所有分片。
    members: Vec<&'a LocalEntry>,
    /// 展示名：分片集用去掉后缀的规范名，单文件保留原文件名。
    display_name: String,
    projectors: Vec<&'a LocalEntry>,
}

fn gguf_bundle_entries(entries: &[LocalEntry]) -> Option<GgufBundle<'_>> {
    let split_groups = gguf_split_groups(entries);
    let grouped_paths: HashSet<&Path> = split_groups
        .iter()
        .flat_map(|group| group.members.iter().map(|member| member.path.as_path()))
        .collect();
    let singles: Vec<&LocalEntry> = entries
        .iter()
        .filter(|entry| {
            entry.is_file
                && entry.name.to_ascii_lowercase().ends_with(".gguf")
                && !is_mmproj_name(&entry.name)
                && !is_aux_weight_name(&entry.name)
                && !grouped_paths.contains(entry.path.as_path())
        })
        .collect();
    // 多 quant 共存时不能擅自挑一个当主模型，否则另一个权重会被隐藏。
    // 一个完整分片集视为一个主模型。
    if split_groups.len() + singles.len() != 1 {
        return None;
    }
    let (main, members, display_name) = if let Some(group) = split_groups.first() {
        (
            group.members[0],
            group.members.clone(),
            format!("{}.gguf", group.stem),
        )
    } else {
        (singles[0], vec![singles[0]], singles[0].name.clone())
    };
    let projectors: Vec<&LocalEntry> = entries
        .iter()
        .filter(|entry| entry.is_file && is_mmproj_name(&entry.name))
        .collect();
    // 单个完整文件、无投影时不需要走「模型包」路径；分片集无论有没有投影都要成包。
    if projectors.is_empty() && split_groups.is_empty() {
        return None;
    }
    Some(GgufBundle { main, members, display_name, projectors })
}

/// 判断目录是否为「主 GGUF + mmproj」模型包；删除模型时可据此整包清理。
pub fn is_gguf_bundle_dir(dir: &Path) -> bool {
    dir.is_dir() && gguf_bundle_entries(&read_entries(dir)).is_some()
}

/// 下载完成后的一个可注册模型：路径指向首片（llama.cpp 据此发现其余分片），
/// 体积与展示名按整组计算。
pub struct GgufMainEntry {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
}

/// 目录里的主 GGUF 变体（排除视觉投影与 MTP / LoRA 等附属权重）。
///
/// 下载器把「主模型 + 视觉投影 / MTP」放进同一个目录后，用它决定注册哪些模型：
/// 一个完整分片集只注册一条记录，附属权重留在目录里但不会被当成独立模型。
pub fn gguf_main_entries(dir: &Path) -> Vec<GgufMainEntry> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let entries = read_entries(dir);
    let split_groups = gguf_split_groups(&entries);
    let grouped_paths: HashSet<&Path> = split_groups
        .iter()
        .flat_map(|group| group.members.iter().map(|member| member.path.as_path()))
        .collect();
    let mut out: Vec<GgufMainEntry> = split_groups
        .into_iter()
        .map(|group| GgufMainEntry {
            path: group.members[0].path.clone(),
            name: format!("{}.gguf", group.stem),
            size: group.members.iter().map(|member| member.size).sum(),
        })
        .collect();
    for entry in entries.iter().filter(|entry| {
        entry.is_file
            && entry.name.to_ascii_lowercase().ends_with(".gguf")
            && !is_mmproj_name(&entry.name)
            && !is_aux_weight_name(&entry.name)
            && !grouped_paths.contains(entry.path.as_path())
    }) {
        out.push(GgufMainEntry {
            path: entry.path.clone(),
            name: entry.name.clone(),
            size: entry.size,
        });
    }
    out
}

/// 目录里的主 GGUF 路径（每个分片集只取首片）。
pub fn gguf_main_paths(dir: &Path) -> Vec<PathBuf> {
    gguf_main_entries(dir).into_iter().map(|entry| entry.path).collect()
}

/// 返回 GGUF 模型包中应随主模型一起删除的文件：主权重 + 同目录的投影权重。
/// 只返回明确识别的成员，绝不删除 README / 配置 / 其它分片等无关文件。
pub fn gguf_bundle_member_paths(dir: &Path) -> Vec<PathBuf> {
    if !dir.is_dir() {
        return Vec::new();
    }
    gguf_bundle_entries(&read_entries(dir))
        .map(|bundle| {
            let mut paths: Vec<PathBuf> = bundle.members.into_iter().map(|entry| entry.path.clone()).collect();
            paths.extend(bundle.projectors.into_iter().map(|entry| entry.path.clone()));
            paths
        })
        .unwrap_or_default()
}

/// 仅用于给模型卡片补一个「视觉」标记，不参与能力判定（能力仍以运行时探测为准）。
pub fn has_mmproj_for_file(path: &str) -> bool {
    let target = Path::new(path);
    if target.as_os_str().is_empty() {
        return false;
    }
    let dir = if target.is_dir() { target } else { target.parent().unwrap_or(target) };
    read_entries(dir)
        .iter()
        .any(|entry| entry.is_file && is_mmproj_name(&entry.name))
}

fn normalized_stem(name: &str) -> String {
    let stem = name.rsplit_once('.').map(|(left, _)| left).unwrap_or(name);
    let lower = stem.to_ascii_lowercase();
    lower
        .strip_prefix("mmproj-")
        .or_else(|| lower.strip_prefix("projector-"))
        .or_else(|| lower.strip_prefix("mtp-"))
        .unwrap_or(&lower)
        .to_string()
}

/// 去掉 `.gguf` 扩展名（大小写不敏感）；不是 GGUF 返回 None。
fn strip_gguf_suffix(name: &str) -> Option<&str> {
    name.to_ascii_lowercase()
        .ends_with(".gguf")
        .then(|| &name[..name.len() - ".gguf".len()])
}

/// 文件夹名：沿用「文件名去扩展名」并替换文件系统非法字符。
fn bundle_dir_name(stem: &str) -> String {
    stem.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_")
}

/// 把旧版本平铺在 models 根目录的 GGUF 收进各自的同名文件夹。
///
/// 新版本下载单文件 GGUF 时直接落到「文件名去扩展名」目录。历史版本平铺在根目录，
/// 这里做一次安全迁移，让每个模型都自成一个文件夹：
///   - 只处理位于根目录的主权重（mmproj / MTP / LoRA 等附属权重不单独成目录）；
///   - 同前缀高置信配对的附属权重随主模型一起移动，保持配套关系；
///   - 目标目录已存在同名文件时跳过，绝不覆盖用户文件；
///   - 匹配不唯一时保持原位（不猜测归属）。
pub fn group_legacy_gguf(root: &Path) -> AppResult<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    let entries = read_entries(root);
    let mains: Vec<&LocalEntry> = entries
        .iter()
        .filter(|entry| {
            entry.is_file
                && strip_gguf_suffix(&entry.name).is_some()
                && !is_mmproj_name(&entry.name)
                && !is_aux_weight_name(&entry.name)
                && entry.path.exists()
        })
        .collect();
    if mains.is_empty() {
        return Ok(0);
    }
    // 附属文件只在与某个主模型「唯一高置信」匹配时才跟随移动。
    let companions: Vec<&LocalEntry> = entries
        .iter()
        .filter(|entry| {
            entry.is_file
                && entry.name.to_ascii_lowercase().ends_with(".gguf")
                && (is_mmproj_name(&entry.name) || is_aux_weight_name(&entry.name))
                && entry.path.exists()
        })
        .collect();
    let companion_owner: Vec<Option<usize>> = companions
        .iter()
        .map(|companion| {
            let core = normalized_stem(&companion.name);
            let candidates: Vec<usize> = mains
                .iter()
                .enumerate()
                .filter(|(_, main)| {
                    let overlap = common_prefix_chars(&core, &normalized_stem(&main.name));
                    let threshold = core
                        .chars()
                        .count()
                        .min(normalized_stem(&main.name).chars().count())
                        * 6
                        / 10;
                    overlap >= 8 && overlap >= threshold
                })
                .map(|(index, _)| index)
                .collect();
            (candidates.len() == 1).then(|| candidates[0])
        })
        .collect();

    let mut moved = 0usize;
    let mut moved_mains: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for (index, main) in mains.iter().enumerate() {
        let Some(stem) = strip_gguf_suffix(&main.name) else { continue };
        let dir_name = bundle_dir_name(stem);
        if dir_name.trim().is_empty() {
            continue;
        }
        let dir = root.join(&dir_name);
        let main_dest = dir.join(&main.name);
        // 目标目录已有同名文件：视为同一模型的另一份副本，保持原样，绝不覆盖。
        if main_dest.exists() {
            continue;
        }
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        if std::fs::rename(&main.path, &main_dest).is_err() {
            let _ = std::fs::remove_dir(&dir);
            continue;
        }
        moved += 1;
        moved_mains.insert(index);
    }

    // 主模型成功迁移后，把它配对的附属权重一起搬进同一目录。
    for (companion, owner) in companions.iter().zip(companion_owner.iter()) {
        let Some(owner) = owner else { continue };
        if !moved_mains.contains(owner) {
            continue;
        }
        let Some(stem) = strip_gguf_suffix(&mains[*owner].name) else { continue };
        let dir = root.join(bundle_dir_name(stem));
        let dest = dir.join(&companion.name);
        if dest.exists() {
            continue;
        }
        if let Err(error) = std::fs::rename(&companion.path, &dest) {
            log::warn!("迁移附属权重失败：{}", error);
        }
    }
    Ok(moved)
}


fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars()
        .zip(b.chars())
        .take_while(|(left, right)| left == right)
        .count()
}

/// 把旧版本平铺在 models 根目录的 `mmproj-*` 与对应主模型收进同一个子目录。
/// 只整理能高置信配对的文件；匹配不上就保持原位（绝不相猜移动用户文件）。
pub fn group_legacy_mmproj(root: &Path) -> AppResult<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    let entries = read_entries(root);
    let mains: Vec<&LocalEntry> = entries
        .iter()
        .filter(|entry| {
            entry.is_file
                && entry.name.to_ascii_lowercase().ends_with(".gguf")
                && !is_mmproj_name(&entry.name)
                && !is_aux_weight_name(&entry.name)
                && entry.path.exists()
        })
        .collect();
    let projectors: Vec<&LocalEntry> = entries
        .iter()
        .filter(|entry| entry.is_file && is_mmproj_name(&entry.name) && entry.path.exists())
        .collect();
    if mains.is_empty() || projectors.is_empty() {
        return Ok(0);
    }

    // 先固定配对关系，再逐个移动：一个模型可能有两个投影文件，
    // 第二个投影仍需进入已经创建好的主模型目录。
    let pairs: Vec<(&LocalEntry, &LocalEntry)> = projectors
        .iter()
        .copied()
        .filter_map(|projector| {
            let projector_core = normalized_stem(&projector.name);
            // 只在高置信「唯一」配对时移动文件：若多个主模型（如不同量化）都达标，
            // max_by_key 在相同前缀下取最后一个且 read_dir 顺序不稳定，会把投影随机
            // 归到某个量化，结果不可预测且可能与已加载模型的 active_target 不符。
            // 多候选时保持原位，绝不擅自搬动用户文件。
            let mut candidates: Vec<(&LocalEntry, usize)> = mains
                .iter()
                .copied()
                .filter(|main| main.path.exists())
                .filter_map(|main| {
                    let overlap = common_prefix_chars(&projector_core, &normalized_stem(&main.name));
                    let threshold = projector_core
                        .chars()
                        .count()
                        .min(normalized_stem(&main.name).chars().count())
                        * 6
                        / 10;
                    (overlap >= 8 && overlap >= threshold).then_some((main, overlap))
                })
                .collect();
            if candidates.len() != 1 {
                return None;
            }
            let (main, _) = candidates.pop()?;
            Some((projector, main))
        })
        .collect();

    let mut moved = 0usize;
    for (projector, main) in pairs {
        let dir_name = main
            .name
            .strip_suffix(".gguf")
            .unwrap_or(&main.name)
            .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
        if dir_name.is_empty() {
            continue;
        }
        let dir = root.join(dir_name);
        std::fs::create_dir_all(&dir)?;
        let main_dest = dir.join(&main.name);
        let projector_dest = dir.join(&projector.name);
        if projector_dest.exists() {
            continue;
        }
        let mut main_moved_now = false;
        if !main_dest.exists() {
            if std::fs::rename(&main.path, &main_dest).is_err() {
                continue;
            }
            main_moved_now = true;
        }
        if let Err(error) = std::fs::rename(&projector.path, &projector_dest) {
            // 仅回滚本次刚移动的主文件，不能把上一轮已归组的主文件搬回去。
            if main_moved_now {
                let _ = std::fs::rename(&main_dest, &main.path);
            }
            log::warn!("整理视觉投影文件失败：{}", error);
            continue;
        }
        moved += 1;
    }
    Ok(moved)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedModel {
    pub id: String,
    pub name: String,
    pub path: String,
    pub format: String,
    pub quant: Option<String>,
    pub params_b: Option<f64>,
    pub size_bytes: i64,
}

/// 递归扫描模型目录（最大深度 4，跳过隐藏目录）。
pub fn scan_models(root: &Path) -> AppResult<Vec<ScannedModel>> {
    let mut out = Vec::new();
    if !root.exists() {
        return Ok(out);
    }
    walk(root, root, 0, &mut out)?;
    out.sort_by_cached_key(|item| item.name.to_lowercase());
    Ok(out)
}

struct LocalEntry {
    path: PathBuf,
    name: String,
    is_dir: bool,
    is_file: bool,
    size: u64,
}

fn read_entries(dir: &Path) -> Vec<LocalEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        log::warn!("跳过不可读目录 {}", dir.display());
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            // 用 metadata() 而非 file_type()：HF 缓存（huggingface_hub / hf download）
            // 的 snapshot 目录里 config.json 与 .safetensors 都是指向 blobs/ 的符号链接，
            // file_type() 会把它们识别为 symlink（既非 file 也非 dir），导致 bundle 检测失败。
            // metadata() 跟随符号链接，得到目标文件的真实类型与大小。
            let meta = std::fs::metadata(entry.path()).ok()?;
            let size = if meta.is_file() { meta.len() } else { 0 };
            Some(LocalEntry {
                path: entry.path(),
                name: entry.file_name().to_string_lossy().into_owned(),
                is_dir: meta.is_dir(),
                is_file: meta.is_file(),
                size,
            })
        })
        .collect()
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<ScannedModel>) -> AppResult<()> {
    if depth > 4 {
        return Ok(());
    }
    let entries = read_entries(dir);

    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("本地模型")
        .to_string();
    // GGUF 模型包：主权重 + 视觉投影只展示为一张卡片，路径指向主权重，
    // 投影留在同目录供 llama.cpp 自动追加 --mmproj。
    if let Some(bundle) = gguf_bundle_entries(&entries) {
        let size: u64 = bundle.members.iter()
            .chain(bundle.projectors.iter())
            .map(|entry| entry.size)
            .sum();
        out.push(ScannedModel {
            id: format!("local:{}", bundle.display_name),
            name: bundle.display_name.clone(),
            path: bundle.main.path.to_string_lossy().to_string(),
            format: "gguf".to_string(),
            quant: infer_quant(&bundle.display_name),
            params_b: infer_params(&bundle.display_name),
            size_bytes: size as i64,
        });
        return Ok(());
    }

    let format = bundle_format_named(&name, &entries);
    if let Some(format) = format {
        let size = entries_size(&entries);
        out.push(ScannedModel {
            id: format!("local:{}", relative_id(root, dir)),
            quant: infer_quant(&name),
            params_b: infer_params(&name),
            name,
            path: dir.to_string_lossy().to_string(),
            format: format.to_string(),
            size_bytes: size as i64,
        });
        return Ok(());
    }

    // 完整分片集：先按组注册一条模型，后面逐文件遍历时跳过这些分片。
    // 路径指向首片，llama.cpp 会按 `-0000N-of-` 命名自动加载同目录其余分片。
    let split_groups = gguf_split_groups(&entries);
    let grouped_paths: HashSet<&Path> = split_groups
        .iter()
        .flat_map(|group| group.members.iter().map(|member| member.path.as_path()))
        .collect();
    for group in &split_groups {
        let main = group.members[0];
        let display_name = format!("{}.gguf", group.stem);
        out.push(ScannedModel {
            id: format!("local:{}", relative_id(root, &main.path)),
            quant: infer_quant(&display_name),
            params_b: infer_params(&display_name),
            name: display_name,
            path: main.path.to_string_lossy().to_string(),
            format: "gguf".to_string(),
            size_bytes: group.members.iter().map(|member| member.size).sum::<u64>() as i64,
        });
    }

    for entry in &entries {
        if entry.name.starts_with('.') || grouped_paths.contains(entry.path.as_path()) {
            continue;
        }
        if entry.is_dir {
            // 不跟随符号链接目录，避免 HF 缓存 blob 软链或用户自建环导致无限递归。
            // snapshot 内的权重文件本身是软链，但 snapshot 目录是真实目录，不受影响。
            let is_symlink = std::fs::symlink_metadata(&entry.path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if is_symlink {
                continue;
            }
            walk(root, &entry.path, depth + 1, out)?;
        } else if entry.is_file
            && entry.name.to_ascii_lowercase().ends_with(".gguf")
            && !is_mmproj_name(&entry.name)
            && !is_aux_weight_name(&entry.name)
        {
            out.push(ScannedModel {
                id: format!("local:{}", relative_id(root, &entry.path)),
                quant: infer_quant(&entry.name),
                params_b: infer_params(&entry.name),
                name: entry.name.clone(),
                path: entry.path.to_string_lossy().to_string(),
                format: "gguf".to_string(),
                size_bytes: entry.size as i64,
            });
        }
    }
    Ok(())
}

fn bundle_format_entries(entries: &[LocalEntry]) -> Option<&'static str> {
    let has_config = entries
        .iter()
        .any(|entry| entry.name == "config.json" && entry.is_file);
    let has_genai_config = entries
        .iter()
        .any(|entry| entry.name == "genai_config.json" && entry.is_file);
    let has_onnx = entries.iter().any(|entry| {
        let name = entry.name.to_ascii_lowercase();
        entry.is_file && name.starts_with("model") && name.ends_with(".onnx")
    });
    if has_genai_config && has_onnx {
        return Some("onnx");
    }
    let has_weights = entries.iter().any(|entry| {
        entry.is_file
            && (entry.name.to_ascii_lowercase().ends_with(".safetensors")
                || entry.name.to_ascii_lowercase().ends_with(".npz"))
    });
    if !has_config || !has_weights {
        return None;
    }
    Some(if entries.iter().any(|entry| {
        entry.is_file && entry.name.to_ascii_lowercase().ends_with(".npz")
    }) {
        "mlx"
    } else {
        "safetensors"
    })
}

fn has_mlx_quantization(entries: &[LocalEntry]) -> bool {
    let Some(config) = entries
        .iter()
        .find(|entry| entry.name == "config.json" && entry.is_file)
    else {
        return false;
    };
    let Ok(config) = std::fs::read_to_string(&config.path) else {
        return false;
    };
    let Ok(config) = serde_json::from_str::<serde_json::Value>(&config) else {
        return false;
    };
    config
        .get("quantization")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|quantization| {
            quantization
                .get("bits")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
                > 0
                && quantization
                    .get("group_size")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0)
                    > 0
        })
}

fn bundle_format_named(name: &str, entries: &[LocalEntry]) -> Option<&'static str> {
    let format = bundle_format_entries(entries)?;
    let name_is_mlx = name
        .to_ascii_lowercase()
        .split(['-', '_', ' '])
        .any(|part| part == "mlx");
    Some(if format == "safetensors" && (name_is_mlx || has_mlx_quantization(entries)) {
        "mlx"
    } else {
        format
    })
}

fn entries_size(entries: &[LocalEntry]) -> u64 {
    entries_size_inner(entries, 0, &mut Vec::new())
}

/// 递归统计目录体积。read_entries 用 metadata 跟随符号链接，因此指向祖先的
/// 符号链接目录会让朴素递归无限深入直至栈溢出。这里用深度上限 + 访问路径栈
/// 双重防护：深度超限或遇到环（canonicalize 后已在栈中）即跳过该子树。
fn entries_size_inner(entries: &[LocalEntry], depth: usize, visited: &mut Vec<PathBuf>) -> u64 {
    const MAX_DEPTH: usize = 16;
    if depth >= MAX_DEPTH {
        return 0;
    }
    entries
        .iter()
        .map(|entry| {
            if entry.is_file {
                entry.size
            } else if entry.is_dir {
                let canonical = std::fs::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone());
                if visited.contains(&canonical) {
                    return 0;
                }
                visited.push(canonical);
                let nested = read_entries(&entry.path);
                let size = entries_size_inner(&nested, depth + 1, visited);
                visited.pop();
                size
            } else {
                0
            }
        })
        .sum()
}

fn relative_id(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// 判重用：跟随符号链接后统一路径分隔符，确保同一物理文件只对应一条模型记录。
/// 历史版本曾用「相对路径」和「纯文件名」两套 ID 注册同一个 GGUF，导致模型卡片重复。
fn path_identity(path: &str) -> String {
    let original = Path::new(path);
    let resolved = original.canonicalize().unwrap_or_else(|_| original.to_path_buf());
    resolved.to_string_lossy().replace('\\', "/")
}

pub fn is_mlx_bundle(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let entries = read_entries(dir);
    let has_config = entries
        .iter()
        .any(|entry| entry.name == "config.json" && entry.is_file);
    let has_weights = entries.iter().any(|entry| {
        entry.is_file
            && (entry.name.to_ascii_lowercase().ends_with(".safetensors")
                || entry.name.to_ascii_lowercase().ends_with(".npz"))
    });
    has_config && has_weights
}

pub fn is_onnx_bundle(dir: &Path) -> bool {
    dir.is_dir() && bundle_format_entries(&read_entries(dir)) == Some("onnx")
}

pub fn bundle_format(name: &str, dir: &Path) -> &'static str {
    bundle_format_named(name, &read_entries(dir)).unwrap_or("mlx")
}

pub fn dir_size(dir: &Path) -> u64 {
    entries_size(&read_entries(dir))
}

pub fn infer_quant(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    // 注意：量化名本身可能含下划线（Q4_K_M），不能按 '_' 切分。
    for token in upper.split(['.', '-', ' ']) {
        let token = token.trim();
        if token.len() < 3 {
            continue;
        }
        let is_quant = (token.starts_with('Q') && token[1..].chars().next().is_some_and(|c| c.is_ascii_digit()))
            || token.starts_with("IQ")
            || matches!(token, "F16" | "BF16" | "F32" | "FP16");
        if is_quant {
            return Some(token.to_string());
        }
    }
    None
}

pub fn infer_params(name: &str) -> Option<f64> {
    let lower = name.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'b' {
                if let Ok(value) = lower[start..i].parse::<f64>() {
                    if value > 0.1 && value < 2000.0 {
                        return Some(value);
                    }
                }
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        i += 1;
    }
    None
}

/// Hugging Face 本地缓存根目录（兼容 `hf download` / `huggingface_hub` 默认布局）。
/// 支持 `HF_HOME` 与 `HF_HUB_CACHE` 环境变量，默认 `~/.cache/huggingface/hub`。
pub fn hf_cache_root() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("HF_HUB_CACHE") {
        if !custom.trim().is_empty() {
            return Some(PathBuf::from(custom));
        }
    }
    if let Ok(home) = std::env::var("HF_HOME") {
        if !home.trim().is_empty() {
            return Some(PathBuf::from(home).join("hub"));
        }
    }
    dirs::home_dir().map(|home| home.join(".cache/huggingface/hub"))
}

/// 将 HF 缓存目录名 `models--<org>--<repo>` 解析为 `<org>/<repo>`。
///
/// 只在第一个 `--` 处切分：仓库名本身含 `--` 时保持原样，
/// 避免把 `models--org--repo--v2` 误读成 `org/repo/v2`。
pub fn hf_repo_from_cache_dir(dir_name: &str) -> Option<String> {
    let rest = dir_name.strip_prefix("models--")?;
    let (org, repo) = rest.split_once("--")?;
    if org.is_empty() || repo.is_empty() {
        return None;
    }
    Some(format!("{org}/{repo}"))
}

/// 扫描 HF 缓存中由 `hf download` 落盘的模型快照。
///
/// `hf download org/repo` 会把文件写到 `hub/models--org--repo/snapshots/<sha>/`，
/// 其中的权重是软链（已由 read_entries 跟随解析）。这里把每个仓库的最新 snapshot
/// 伪装成一个普通本地模型目录，因此可以直接用同一套 MLX / ONNX / GGUF 加载链路。
/// 只取 refs/main 指向的快照，避免同一仓库多个历史提交在模型库里重复出现。
pub fn scan_hf_cache() -> Vec<ScannedModel> {
    let Some(root) = hf_cache_root() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        if !entry.path().is_dir() {
            continue;
        }
        // `models--lmstudio-community--gemma-4-12B-it-MLX-4bit` → `lmstudio-community/gemma-4-12B-it-MLX-4bit`
        // 只在 org/repo 的分隔符处切一次，仓库名里的 `--` 不能当路径分隔符。
        let Some(repo) = hf_repo_from_cache_dir(&dir_name) else {
            continue;
        };
        let commit = std::fs::read_to_string(entry.path().join("refs/main"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(commit) = commit else {
            continue;
        };
        let snapshot = entry.path().join("snapshots").join(&commit);
        if !snapshot.is_dir() {
            continue;
        }
        let entries = read_entries(&snapshot);
        let Some(format) = bundle_format_named(&repo, &entries) else {
            continue;
        };
        out.push(ScannedModel {
            id: format!("local:hf:{}", repo),
            name: repo.clone(),
            path: snapshot.to_string_lossy().to_string(),
            format: format.to_string(),
            quant: infer_quant(&repo),
            params_b: infer_params(&repo),
            size_bytes: entries_size(&entries) as i64,
        });
    }
    out.sort_by_cached_key(|item| item.name.to_lowercase());
    out
}

/// 扫描并返回可供模型库展示的所有本地模型：默认模型目录 + HF 缓存。
/// 按 id 去重（默认目录优先），保证同一模型不会因两处布局出现两行。
pub fn scan_default_and_hf(root: &Path) -> AppResult<Vec<ScannedModel>> {
    let mut out = scan_models(root)?;
    let mut seen: std::collections::HashSet<String> =
        out.iter().map(|item| item.id.clone()).collect();
    for item in scan_hf_cache() {
        if seen.insert(item.id.clone()) {
            out.push(item);
        }
    }
    out.sort_by_cached_key(|item| item.name.to_lowercase());
    Ok(out)
}

/// 扫描并同步进 models 表（保留已有 sha256）。
/// 注意：此函数把 FS 遍历和写库放在一起，供 CLI 使用；GUI 命令应走
/// `scan_default_and_hf`（锁外）+ `sync_from_scanned`（锁内）分离路径，
/// 避免整个文件系统遍历期间持有 DB 全局锁、阻塞所有 DB 命令。
pub fn sync(conn: &Connection, root: &Path) -> AppResult<Vec<ModelRecord>> {
    let scanned = scan_default_and_hf(root)?;
    sync_from_scanned(conn, &scanned)
}

/// 只做 DB 写：把已扫描结果批量 upsert 进 models 表（保留已有 sha256），并清理失效记录。
/// 调用方可在锁外完成耗时的 FS 遍历后，仅在锁内调用本函数。
pub fn sync_from_scanned(conn: &Connection, scanned: &[ScannedModel]) -> AppResult<Vec<ModelRecord>> {
    let existing = store::list_models(conn)?;
    let existing_by_id: HashMap<&str, &ModelRecord> =
        existing.iter().map(|model| (model.id.as_str(), model)).collect();
    // 历史版本的 ID 规则与现在不同（曾用模型目录相对路径，现在统一用主文件名），
    // 同一物理文件因此可能留下两条记录。以本次扫描为准：记录每个扫描结果对应的
    // 规范路径，清理阶段据此删除指向同一文件的旧 ID。
    let mut scanned_id_by_path: HashMap<String, &str> = scanned
        .iter()
        .map(|item| (path_identity(&item.path), item.id.as_str()))
        .collect();
    // 分片组只保留首片路径，但旧版本把每个分片都注册成了独立模型，
    // 且它们的文件都还在。把同组其它分片也映射到保留记录，才能清掉历史重复卡片。
    for item in scanned.iter().filter(|item| item.format == "gguf") {
        let path = Path::new(&item.path);
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some((stem, _, total)) = gguf_split_info(name) else {
            continue;
        };
        let Some(dir) = path.parent() else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if let Some((candidate_stem, index, candidate_total)) = gguf_split_info(&file_name) {
                if candidate_stem == stem && candidate_total == total && index > 0 {
                    let identity = path_identity(&entry.path().to_string_lossy());
                    scanned_id_by_path.entry(identity).or_insert(item.id.as_str());
                }
            }
        }
    }
    // 迁移把模型文件移进子目录后，旧记录的路径失效。按文件名建立唯一映射，
    // 若迁移后的文件只有一个同名结果，就把「使用中」改指到新记录，
    // 避免重启后模型已迁移成功、界面却显示为未选择模型。
    let mut scanned_id_by_basename: HashMap<String, Option<&str>> = HashMap::new();
    for item in scanned {
        if let Some(base) = Path::new(&item.path).file_name().map(|n| n.to_string_lossy().into_owned()) {
            scanned_id_by_basename
                .entry(base)
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| Some(item.id.as_str()));
        }
    }
    let scanned_ids: std::collections::HashSet<&str> =
        scanned.iter().map(|item| item.id.as_str()).collect();
    let mut sha_by_path: HashMap<String, String> = HashMap::new();
    for model in &existing {
        if let (Some(path), Some(sha)) = (model.path.as_deref(), model.sha256.as_deref()) {
            sha_by_path
                .entry(path_identity(path))
                .or_insert_with(|| sha.to_string());
        }
    }
    for item in scanned {
        let old = existing_by_id.get(item.id.as_str());
        // 同一文件的旧 ID 记录可能持有 sha256；删重前继承，避免校验信息丢失。
        let old_sha = old
            .and_then(|model| model.sha256.clone())
            .or_else(|| sha_by_path.get(&path_identity(&item.path)).cloned());
        // 扫描会重写整条记录；来源元数据必须显式保留，否则用户重启后
        // 又只剩文件名，认不出模型来自哪个仓库。
        let repo = old
            .and_then(|model| model.repo.clone())
            .or_else(|| item.id.strip_prefix("local:hf:").map(str::to_string));
        let origin_url = old.and_then(|model| model.origin_url.clone());
        let record = ModelRecord {
            id: item.id.clone(),
            source: "local".to_string(),
            path: Some(item.path.clone()),
            quant: item.quant.clone(),
            params_b: item.params_b,
            format: item.format.clone(),
            size_bytes: Some(item.size_bytes),
            sha256: old_sha,
            added_at: now_ms(),
            has_projector: has_mmproj_for_file(&item.path),
            name: repo.clone().unwrap_or_else(|| item.name.clone()),
            repo,
            origin_url,
        };
        store::upsert_model(conn, &record)?;
    }
    // 清理失效记录（不删除用户文件）。
    //
    // 判定依据是「path 指向的文件/目录是否还存在」，而不是 source：
    // 下载完成的记录 source='download'，文件被用户手动删除/移动后若不清理，
    // 会一直留在模型库与选择器里；点选时 llama-server 拿到空路径直接退出，
    // 表现为「未在输出中报告监听端口」这种难以定位的错误。
    // 对没有 path 的记录（如某些外部 provider 占位）保持不动，避免误删。
    for old in &existing {
        // 本次扫描入库的记录一定是权威版本，跳过后续清理。
        if scanned_ids.contains(old.id.as_str()) {
            continue;
        }
        let basename = old
            .path
            .as_deref()
            .and_then(|p| Path::new(p).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // 历史版本曾把 mmproj 注册为独立聊天模型；即使文件仍在也必须清除，
        // 否则用户扫描后仍会看到「Gemma + mmproj」两张卡片。
        if is_mmproj_name(&basename) {
            store::delete_model(conn, &old.id)?;
            continue;
        }
        let path_missing = old.path.as_deref().map(|p| !Path::new(p).exists()).unwrap_or(false);
        if path_missing {
            // 文件被迁移进子目录（同名唯一）时，保持当前加载的模型指向不变。
            if let Some(Some(new_id)) = scanned_id_by_basename.get(&basename) {
                if db::kv_get(conn, "active_model_id")?.as_deref() == Some(old.id.as_str()) {
                    db::kv_set(conn, "active_model_id", new_id)?;
                }
            }
            store::delete_model(conn, &old.id)?;
            continue;
        }
        // 同一文件被旧版用另一套 ID 注册过：文件仍在，路径判失效删不掉，
        // 于是模型库里出现「纯文件名 + 完整仓库名」两张卡片。这里按规范路径
        // 识别并删除旧 ID，保留本次扫描/下载统一后的记录。
        let kept_id = old
            .path
            .as_deref()
            .and_then(|p| scanned_id_by_path.get(&path_identity(p)))
            .copied();
        if let Some(kept_id) = kept_id {
            // 若用户当时加载的正是旧 ID，改指向保留的记录，避免「使用中」丢失。
            if db::kv_get(conn, "active_model_id")?.as_deref() == Some(old.id.as_str()) {
                db::kv_set(conn, "active_model_id", kept_id)?;
            }
            log::info!("清理重复的模型记录 {}，保留 {}", old.id, kept_id);
            store::delete_model(conn, &old.id)?;
        }
    }
    store::list_models(conn)
}

pub fn register_single_file(conn: &Connection, path: &Path, sha256: Option<String>) -> AppResult<ModelRecord> {
    if !path.exists() {
        return Err(AppError::Config(format!("文件不存在: {}", path.display())));
    }
    let meta = std::fs::metadata(path)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model.gguf")
        .to_string();
    if !name.to_ascii_lowercase().ends_with(".gguf") {
        return Err(AppError::Config(
            "目前仅支持导入 .gguf 文件或包含 config.json 的 MLX 目录".into(),
        ));
    }
    if is_mmproj_name(&name) {
        return Err(AppError::Config(
            "这是多模态投影文件（mmproj），不是可聊天模型。请把它与主模型 .gguf 放在同一目录，应用会自动配套加载。".into(),
        ));
    }
    let record = ModelRecord {
        id: format!("local:{}", name),
        source: "local".to_string(),
        path: Some(path.to_string_lossy().to_string()),
        quant: infer_quant(&name),
        params_b: infer_params(&name),
        format: "gguf".to_string(),
        size_bytes: Some(meta.len() as i64),
        sha256,
        added_at: now_ms(),
        has_projector: has_mmproj_for_file(&path.to_string_lossy()),
        repo: None,
        origin_url: None,
        name,
    };
    store::upsert_model(conn, &record)?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gguf_split_info_recognizes_only_complete_split_tokens() {
        assert_eq!(
            gguf_split_info("model-IQ2_XXS-00001-of-00002.gguf"),
            Some(("model-IQ2_XXS".into(), 1, 2))
        );
        assert_eq!(gguf_split_info("model-Q4_K_M.gguf"), None);
        assert_eq!(gguf_split_info("model-00003-of-00002.gguf"), None);
        assert_eq!(gguf_split_info("model-00001-of-00002.safetensors"), None);
    }

    #[test]
    fn split_gguf_shards_scan_as_one_model() {
        let root = std::env::temp_dir().join(format!("foru-gguf-split-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let first = root.join("model-IQ2_XXS-00001-of-00002.gguf");
        let second = root.join("model-IQ2_XXS-00002-of-00002.gguf");
        std::fs::write(&first, vec![0u8; 31]).unwrap();
        std::fs::write(&second, vec![0u8; 11]).unwrap();

        let models = scan_models(&root).unwrap();
        assert_eq!(models.len(), 1, "一组完整分片只能展示为一张模型卡片");
        assert_eq!(models[0].name, "model-IQ2_XXS.gguf");
        assert_eq!(models[0].path, first.to_string_lossy(), "路径指向首片供 llama.cpp 自动发现");
        assert_eq!(models[0].size_bytes, 42, "体积必须是所有分片之和");
        assert!(is_gguf_bundle_dir(&root));
        assert_eq!(gguf_bundle_member_paths(&root).len(), 2);
        assert_eq!(gguf_main_paths(&root), vec![first]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn split_gguf_with_projector_still_registers_one_model() {
        let root = std::env::temp_dir().join(format!("foru-gguf-split-proj-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("model-IQ2_XXS-00001-of-00002.gguf"), vec![0u8; 31]).unwrap();
        std::fs::write(root.join("model-IQ2_XXS-00002-of-00002.gguf"), vec![0u8; 11]).unwrap();
        std::fs::write(root.join("mmproj-model-f16.gguf"), vec![0u8; 7]).unwrap();

        let models = scan_models(&root).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].size_bytes, 49);
        assert_eq!(gguf_bundle_member_paths(&root).len(), 3);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sync_removes_legacy_split_shard_records() {
        use crate::infra::migrations;
        use rusqlite::Connection;

        let root = std::env::temp_dir().join(format!("foru-gguf-split-sync-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let shard1 = "model-IQ2_XXS-00001-of-00002.gguf";
        let shard2 = "model-IQ2_XXS-00002-of-00002.gguf";
        std::fs::write(root.join(shard1), vec![0u8; 31]).unwrap();
        std::fs::write(root.join(shard2), vec![0u8; 11]).unwrap();

        let mut conn = Connection::open_in_memory().unwrap();
        migrations::run(&mut conn).unwrap();
        for name in [shard1, shard2] {
            store::upsert_model(&conn, &ModelRecord {
                id: format!("local:{name}"),
                source: "local".into(),
                path: Some(root.join(name).to_string_lossy().to_string()),
                quant: Some("IQ2_XXS".into()),
                params_b: None,
                format: "gguf".into(),
                size_bytes: Some(31),
                sha256: None,
                added_at: now_ms(),
                name: name.to_string(),
                has_projector: false,
                repo: None,
                origin_url: None,
            }).unwrap();
        }

        let scanned = scan_models(&root).unwrap();
        let models = sync_from_scanned(&conn, &scanned).unwrap();
        assert_eq!(models.len(), 1, "历史遗留的两张分片卡片应合并成一条");
        assert_eq!(models[0].size_bytes, Some(42));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn incomplete_split_shards_are_not_merged() {
        let root = std::env::temp_dir().join(format!("foru-gguf-partial-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("model-00001-of-00003.gguf"), vec![0u8; 3]).unwrap();

        let models = scan_models(&root).unwrap();
        assert_eq!(models.len(), 1);
        assert!(!is_gguf_bundle_dir(&root), "缺片目录不应被当成完整模型包");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn hf_repo_from_cache_dir_splits_only_the_repo_separator() {
        assert_eq!(
            hf_repo_from_cache_dir("models--lmstudio-community--gemma-4-12B-it-MLX-4bit"),
            Some("lmstudio-community/gemma-4-12B-it-MLX-4bit".into())
        );
        // 仓库名自身含 `--` 时必须保留，不能被误拆成多级路径。
        assert_eq!(
            hf_repo_from_cache_dir("models--org--repo--with--dashes"),
            Some("org/repo--with--dashes".into())
        );
        assert_eq!(hf_repo_from_cache_dir("models--org"), None);
        assert_eq!(hf_repo_from_cache_dir("snapshots"), None);
    }

    #[test]
    fn scan_bundle_reuses_entries_and_does_not_descend_into_it() {
        let root = std::env::temp_dir().join(format!("foru-scan-bundle-{}", uuid::Uuid::new_v4()));
        let bundle = root.join("Qwen3-4B-MLX");
        let nested = bundle.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(bundle.join("config.json"), b"{}").unwrap();
        std::fs::write(bundle.join("model.safetensors"), vec![0u8; 11]).unwrap();
        std::fs::write(bundle.join("weights.npz"), vec![0u8; 13]).unwrap();
        std::fs::write(nested.join("nested-Q4_K_M.gguf"), vec![0u8; 17]).unwrap();
        std::fs::write(root.join(".hidden/hidden-Q4_K_M.gguf"), vec![0u8; 19]).unwrap();
        std::fs::write(root.join("visible-Q4_K_M.GGUF"), vec![0u8; 23]).unwrap();

        let models = scan_models(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(models.len(), 2);
        let mlx = models.iter().find(|model| model.format == "mlx").unwrap();
        assert_eq!(mlx.name, "Qwen3-4B-MLX");
        assert_eq!(mlx.size_bytes, 11 + 13 + 17 + 2);
        let gguf = models.iter().find(|model| model.format == "gguf").unwrap();
        assert_eq!(gguf.name, "visible-Q4_K_M.GGUF");
        assert_eq!(gguf.size_bytes, 23);
    }

    /// 主模型与 MTP 草稿权重下载到同一个目录后，只能注册主模型：
    /// MTP 不能单独运行，出现在模型列表里只会是一个加载不了的条目。
    #[test]
    fn aux_weights_in_model_dir_are_not_registered_as_models() {
        let root = std::env::temp_dir().join(format!("foru-scan-aux-{}", uuid::Uuid::new_v4()));
        let dir = root.join("Mellum2.1-12B-A2.5B-Instruct-Q6_K");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Mellum2.1-12B-A2.5B-Instruct-Q6_K.gguf"), vec![0u8; 31]).unwrap();
        std::fs::write(dir.join("mtp-Mellum2.1-12B-A2.5B-Instruct-BF16.gguf"), vec![0u8; 17]).unwrap();

        let models = scan_models(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(models.len(), 1, "MTP 权重不能被注册成模型：{models:?}");
        assert_eq!(models[0].name, "Mellum2.1-12B-A2.5B-Instruct-Q6_K.gguf");
        assert_eq!(models[0].size_bytes, 31);
    }

    /// 主模型 + 投影 + MTP 同目录时仍要识别成「主模型 + 视觉投影」模型包。
    #[test]
    fn aux_weights_do_not_break_gguf_bundle_detection() {
        let root = std::env::temp_dir().join(format!("foru-scan-aux-bundle-{}", uuid::Uuid::new_v4()));
        let dir = root.join("vision-model");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("vision-model-Q4_K_M.gguf"), vec![0u8; 29]).unwrap();
        std::fs::write(dir.join("mmproj-vision-model-f16.gguf"), vec![0u8; 11]).unwrap();
        std::fs::write(dir.join("mtp-vision-model-Q4_K_M.gguf"), vec![0u8; 13]).unwrap();

        let models = scan_models(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(models.len(), 1, "应作为一个模型包：{models:?}");
        assert_eq!(models[0].name, "vision-model-Q4_K_M.gguf");
        assert_eq!(models[0].size_bytes, 29 + 11);
    }

    #[test]
    fn distinguishes_mlx_safetensors_and_onnx_bundles() {        let root = std::env::temp_dir().join(format!("foru-scan-formats-{}", uuid::Uuid::new_v4()));
        for (name, config, weights) in [
            ("mlx", "config.json", "weights.npz"),
            ("safetensors", "config.json", "model.safetensors"),
            ("onnx", "genai_config.json", "model.onnx"),
        ] {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(config), b"{}").unwrap();
            std::fs::write(dir.join(weights), vec![0u8; 7]).unwrap();
        }

        let models = scan_models(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(models.len(), 3);
        for format in ["mlx", "safetensors", "onnx"] {
            let model = models.iter().find(|model| model.format == format).unwrap();
            assert_eq!(model.size_bytes, 2 + 7);
        }
    }

    #[test]
    fn detects_mlx_quantized_safetensors_from_config() {
        let root = std::env::temp_dir().join(format!("foru-scan-mlx-config-{}", uuid::Uuid::new_v4()));
        for (name, config) in [
            (
                "quantized-model",
                r#"{"quantization":{"bits":4,"group_size":64}}"#,
            ),
            (
                "standard-model",
                r#"{"quantization_config":{"load_in_4bit":true,"bnb_4bit_quant_type":"nf4"}}"#,
            ),
            ("Model-MLX-bf16", "{}"),
        ] {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("config.json"), config).unwrap();
            std::fs::write(dir.join("model.safetensors"), vec![0u8; 7]).unwrap();
        }

        let models = scan_models(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        for (name, expected) in [
            ("quantized-model", "mlx"),
            ("standard-model", "safetensors"),
            ("Model-MLX-bf16", "mlx"),
        ] {
            let model = models.iter().find(|model| model.name == name).unwrap();
            assert_eq!(model.format, expected, "{name} 应识别为 {expected}");
        }
    }

    #[test]
    fn infers_quant_and_params() {
        assert_eq!(
            infer_quant("Qwen3-4B-Instruct-Q4_K_M.gguf").as_deref(),
            Some("Q4_K_M")
        );
        assert_eq!(infer_params("Qwen3-4B-Instruct-Q4_K_M.gguf"), Some(4.0));
        assert_eq!(infer_quant("Llama-3.2-3B-Instruct-8bit"), None);
    }

    #[test]
    fn sync_removes_stale_download_records_with_missing_files() {
        use crate::infra::{migrations, store};
        use crate::types::ModelRecord;
        use rusqlite::Connection;

        let mut conn = Connection::open_in_memory().unwrap();
        migrations::run(&mut conn).unwrap();

        // 模拟用户场景：下载完成的记录（source='download'），但文件已被删除。
        let stale = ModelRecord {
            id: "local:Hy-MT3-7B-Q4_K_M.gguf".into(),
            source: "download".into(),
            path: Some("/nonexistent/definitely/missing/Hy-MT3-7B-Q4_K_M.gguf".into()),
            quant: Some("Q4_K_M".into()),
            params_b: Some(7.0),
            format: "gguf".into(),
            size_bytes: Some(5_145_531_232),
            sha256: None,
            added_at: 1,
            has_projector: false,
            repo: None,
            origin_url: None,
            name: "Hy-MT3-7B-Q4_K_M.gguf".into(),
        };
        store::upsert_model(&conn, &stale).unwrap();
        assert_eq!(store::list_models(&conn).unwrap().len(), 1);

        // 用一个临时的空目录作为扫描根：扫不到任何真实模型。
        let temp_root = std::env::temp_dir().join(format!("foru-sync-stale-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_root);
        let result = sync(&conn, &temp_root).unwrap();
        let _ = std::fs::remove_dir_all(&temp_root);

        // 失效的 download 记录应被清理；扫描根里没有模型，但 HF 缓存可能带来真实
        // 模型（开发环境），所以只断言那条失效记录不在结果里，而非结果必为空。
        assert!(
            !result.iter().any(|m| m.id == stale.id),
            "失效的 download 记录应被清理"
        );
    }

    #[test]
    fn sync_keeps_download_records_whose_files_still_exist() {
        use crate::infra::{migrations, store};
        use crate::types::ModelRecord;
        use rusqlite::Connection;

        let mut conn = Connection::open_in_memory().unwrap();
        migrations::run(&mut conn).unwrap();

        let temp_root = std::env::temp_dir().join(format!("foru-sync-live-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_root);
        let live_path = temp_root.join("Real-Model-Q4_K_M.gguf");
        std::fs::write(&live_path, b"GGUF").unwrap();
        let id = format!("local:{}", live_path.file_name().unwrap().to_str().unwrap());

        let record = ModelRecord {
            id: id.clone(),
            source: "download".into(),
            path: Some(live_path.to_string_lossy().to_string()),
            quant: None,
            params_b: None,
            format: "gguf".into(),
            size_bytes: Some(4),
            sha256: None,
            added_at: 1,
            has_projector: false,
            repo: None,
            origin_url: None,
            name: "Real-Model-Q4_K_M.gguf".into(),
        };
        store::upsert_model(&conn, &record).unwrap();
        let result = sync(&conn, &temp_root).unwrap();
        let _ = std::fs::remove_dir_all(&temp_root);

        assert!(result.iter().any(|m| m.id == id), "文件仍在的记录不应被删除");
    }

    #[test]
    fn sync_removes_legacy_duplicate_record_for_same_gguf_file() {
        // 复现用户截图里的场景：同一个 GGUF 同时存在「纯文件名」与
        // 「子目录/文件名」两套 ID，扫描后必须只保留一张卡片。
        use crate::infra::{db, migrations, store};
        use crate::types::ModelRecord;
        use rusqlite::Connection;

        let root = std::env::temp_dir().join(format!("foru-sync-dup-{}", uuid::Uuid::new_v4()));
        let dir = root.join("Ornith-1.5-9B-uncensored.Q4_K_M");
        std::fs::create_dir_all(&dir).unwrap();
        let main = "Ornith-1.5-9B-uncensored.Q4_K_M.gguf";
        let projector = "Ornith-1.5-9B-uncensored.mmproj-f16.gguf";
        std::fs::write(dir.join(main), vec![0u8; 23]).unwrap();
        std::fs::write(dir.join(projector), vec![0u8; 11]).unwrap();

        let main_path = dir.join(main).to_string_lossy().to_string();
        let new_id = format!("local:{main}");
        let legacy_id = format!("local:{}/{}", dir.file_name().unwrap().to_str().unwrap(), main);

        let mut conn = Connection::open_in_memory().unwrap();
        migrations::run(&mut conn).unwrap();
        // 旧 ID 的记录带着 sha256 与来源信息（模拟下载落库的结果）。
        store::upsert_model(&conn, &ModelRecord {
            id: legacy_id.clone(),
            source: "download".into(),
            path: Some(main_path.clone()),
            quant: Some("Q4_K_M".into()),
            params_b: Some(9.0),
            format: "gguf".into(),
            size_bytes: Some(23),
            sha256: Some("abc123".into()),
            added_at: 1,
            has_projector: true,
            repo: Some("mradermacher/Ornith-1.5-9B-uncensored-GGUF".into()),
            origin_url: None,
            name: main.into(),
        }).unwrap();
        // 现行 ID 的记录（扫描/新下载器会生成这一条）。
        store::upsert_model(&conn, &ModelRecord {
            id: new_id.clone(),
            source: "local".into(),
            path: Some(main_path),
            quant: Some("Q4_K_M".into()),
            params_b: Some(9.0),
            format: "gguf".into(),
            size_bytes: Some(34),
            sha256: None,
            added_at: 2,
            has_projector: true,
            repo: None,
            origin_url: None,
            name: main.into(),
        }).unwrap();
        db::kv_set(&conn, "active_model_id", &legacy_id).unwrap();

        let scanned = scan_models(&root).unwrap();
        assert_eq!(scanned.len(), 1, "主模型 + 投影只能扫到一个模型");
        let models = sync_from_scanned(&conn, &scanned).unwrap();

        assert_eq!(models.len(), 1, "同一文件的两条历史记录应合并为一条");
        assert_eq!(models[0].id, new_id);
        assert_eq!(models[0].size_bytes, Some(34), "体积应是主模型 + 投影之和");
        assert_eq!(models[0].sha256.as_deref(), Some("abc123"), "sha256 应从旧记录继承");
        assert_eq!(
            db::kv_get(&conn, "active_model_id").unwrap().as_deref(),
            Some(new_id.as_str()),
            "若加载的是旧 ID，应改指向保留的记录"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn symlinked_snapshot_files_are_detected_as_mlx_bundle() {
        // 复现 hf download 的布局：snapshot 内全部是指向 blobs 的符号链接。
        let base = std::env::temp_dir().join(format!("foru-hf-symlink-{}", uuid::Uuid::new_v4()));
        let blobs = base.join("blobs");
        let snap = base.join("snapshots/fake-commit");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::write(
            blobs.join("config.json"),
            r#"{"quantization":{"bits":4,"group_size":64},"model_type":"test"}"#,
        )
        .unwrap();
        std::fs::write(blobs.join("weights.safetensors"), b"stub").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(blobs.join("config.json"), snap.join("config.json")).unwrap();
            symlink(blobs.join("weights.safetensors"), snap.join("weights.safetensors")).unwrap();
        }
        #[cfg(not(unix))]
        {
            std::fs::copy(blobs.join("config.json"), snap.join("config.json")).unwrap();
            std::fs::copy(blobs.join("weights.safetensors"), snap.join("weights.safetensors")).unwrap();
        }

        assert!(is_mlx_bundle(&snap), "软链文件应被识别为 MLX bundle");
        let entries = read_entries(&snap);
        assert!(entries.iter().any(|e| e.name == "config.json" && e.is_file));
        let size = entries_size(&entries);
        assert!(size > 0, "软链应计入真实文件大小");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_hf_cache_recognizes_downloaded_repo() {
        // 在临时 HF_HOME 下构造 models--org--repo/snapshots/<sha> 布局，
        // 并验证能识别 repo 名、量化信息与实际权重路径。
        let base = std::env::temp_dir().join(format!("foru-hf-cache-{}", uuid::Uuid::new_v4()));
        let repo_dir = base.join("models--lmstudio-community--gemma-4-12B-it-MLX-4bit");
        let snap = repo_dir.join("snapshots/f45bda5639cf187cd5f127a5484813f5f1e3a6ad");
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::create_dir_all(repo_dir.join("refs")).unwrap();
        std::fs::write(repo_dir.join("refs/main"), b"f45bda5639cf187cd5f127a5484813f5f1e3a6ad\n").unwrap();
        std::fs::write(
            snap.join("config.json"),
            r#"{"quantization":{"bits":4,"group_size":64},"model_type":"gemma4"}"#,
        )
        .unwrap();
        std::fs::write(snap.join("model.safetensors"), b"stub-weight").unwrap();

        let result = {
            // scan_hf_cache 读取 HF_HUB_CACHE；测试内用互斥锁避免并发测试互相遮蔽环境变量。
            static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _guard = ENV_LOCK.lock().unwrap();
            unsafe {
                std::env::set_var("HF_HUB_CACHE", &base);
            }
            let out = scan_hf_cache();
            unsafe {
                std::env::remove_var("HF_HUB_CACHE");
            }
            out
        };
        let _ = std::fs::remove_dir_all(&base);

        let model = result
            .iter()
            .find(|m| m.name == "lmstudio-community/gemma-4-12B-it-MLX-4bit")
            .expect("应识别 hf download 的模型");
        assert_eq!(model.format, "mlx");
        assert!(model.path.ends_with("f45bda5639cf187cd5f127a5484813f5f1e3a6ad"));
        assert!(model.size_bytes > 0);
    }

    #[test]
    fn gguf_bundle_is_one_model_and_projector_is_not_standalone() {
        let root = std::env::temp_dir().join(format!("foru-gguf-bundle-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Gemma-4B-Q4_K_M.gguf"), vec![0u8; 31]).unwrap();
        std::fs::write(root.join("mmproj-Gemma-4B-f16.gguf"), vec![0u8; 11]).unwrap();

        let models = scan_models(&root).unwrap();
        assert_eq!(models.len(), 1, "主模型和视觉投影只能展示为一张卡片");
        assert_eq!(models[0].name, "Gemma-4B-Q4_K_M.gguf");
        assert_eq!(models[0].size_bytes, 42);
        assert!(has_mmproj_for_file(&models[0].path));
        assert!(is_gguf_bundle_dir(&root));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn group_legacy_mmproj_moves_pair_into_one_directory() {
        use crate::infra::{migrations, store};
        use rusqlite::Connection;

        let root = std::env::temp_dir().join(format!("foru-mmproj-regroup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let main = "Gemma-4-E4B-Uncensored-HauhauCS-Aggressive-IQ3_M.gguf";
        let projector = "mmproj-Gemma-4-E4B-Uncensored-HauhauCS-Aggressive-f16.gguf";
        std::fs::write(root.join(main), vec![0u8; 23]).unwrap();
        std::fs::write(root.join(projector), vec![0u8; 17]).unwrap();

        let mut conn = Connection::open_in_memory().unwrap();
        migrations::run(&mut conn).unwrap();
        store::upsert_model(&conn, &ModelRecord {
            id: format!("local:{projector}"),
            source: "local".into(),
            path: Some(root.join(projector).to_string_lossy().to_string()),
            quant: Some("F16".into()),
            params_b: None,
            format: "gguf".into(),
            size_bytes: Some(17),
            sha256: None,
            added_at: 1,
            has_projector: false,
            repo: None,
            origin_url: None,
            name: projector.into(),
        }).unwrap();

        assert_eq!(group_legacy_mmproj(&root).unwrap(), 1);
        let dir = root.join(main.trim_end_matches(".gguf"));
        assert!(dir.join(main).is_file());
        assert!(dir.join(projector).is_file(), "投影文件应跟随主模型进入子目录");

        let scanned = scan_models(&root).unwrap();
        sync_from_scanned(&conn, &scanned).unwrap();
        let models = store::list_models(&conn).unwrap();
        assert_eq!(models.len(), 1, "旧的 mmproj 独立记录必须被清理");
        assert!(models[0].has_projector);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn group_legacy_gguf_moves_loose_model_and_companions_into_own_folder() {
        let root = std::env::temp_dir().join(format!("foru-gguf-regroup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let main = "Spark-X2.6-4B-Q4_K_M.gguf";
        let projector = "mmproj-Spark-X2.6-4B-f16.gguf";
        let mtp = "mtp-Spark-X2.6-4B-Q4_K_M.gguf";
        std::fs::write(root.join(main), vec![0u8; 31]).unwrap();
        std::fs::write(root.join(projector), vec![0u8; 11]).unwrap();
        std::fs::write(root.join(mtp), vec![0u8; 13]).unwrap();

        assert_eq!(group_legacy_gguf(&root).unwrap(), 1);
        let dir = root.join("Spark-X2.6-4B-Q4_K_M");
        assert!(dir.join(main).is_file());
        assert!(dir.join(projector).is_file(), "配套投影应跟随主模型");
        assert!(dir.join(mtp).is_file(), "配套 MTP 权重应跟随主模型");
        assert!(!root.join(main).exists());

        // 扫描后仍只注册主模型，配套文件不会变成独立条目。
        let models = scan_models(&root).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].size_bytes, 42);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn group_legacy_gguf_never_overwrites_existing_folder() {
        let root = std::env::temp_dir().join(format!("foru-gguf-no-overwrite-{}", uuid::Uuid::new_v4()));
        let dir = root.join("Spark-X2.6-4B-Q4_K_M");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Spark-X2.6-4B-Q4_K_M.gguf"), vec![0u8; 7]).unwrap();
        std::fs::write(root.join("Spark-X2.6-4B-Q4_K_M.gguf"), vec![0u8; 31]).unwrap();

        assert_eq!(group_legacy_gguf(&root).unwrap(), 0);
        assert!(root.join("Spark-X2.6-4B-Q4_K_M.gguf").is_file(), "不得覆盖已有文件");
        assert_eq!(std::fs::read(dir.join("Spark-X2.6-4B-Q4_K_M.gguf")).unwrap(), vec![0u8; 7]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
