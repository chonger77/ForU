//! 运行时中心：引擎版本、安装/升级、国内外镜像源与外部服务探测。
//!
//! 这里的命令只做编排：配置存 KV，安装逻辑在 engine::registry，网络客户端复用 AppState。

use std::path::Path;
use tauri::ipc::Channel;
use tauri::State;

use crate::constants::RUNTIME_PROBE_TIMEOUT_SECS;
use crate::engine::registry;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::types::{
    ArchSupport, RuntimeConfig, RuntimeInfo, RuntimeInstallEvent, RuntimeVersionOption,
    ServiceProbeResult,
};

const RUNTIME_INFO: &[(&str, &str, &str, bool)] = &[
    ("llamacpp", "llama.cpp / llama-server", "bundled", true),
    ("mlx", "MLX (mlx-lm)", "python", true),
    ("mlx-vlm", "MLX-VLM（视觉与新架构后端）", "python", true),
    ("mistralrs", "mistral.rs", "bundled", true),
    ("onnx", "ONNX Runtime GenAI", "python", true),
    ("ollama", "Ollama 外部服务", "external", false),
];

/// 把 llama-server 的 `--version` 压成简短徽标文案。
/// `version: 1.0.0-dev (build 12728, commit ea7229481)` → `b12728 (1.0.0-dev)`。
///
/// 关键：探测失败时绝不能拿内置基线 tag 冒充实际版本。之前这样做让界面把
/// 实际运行的 b12728 显示成 b13358，用户以为已经升级成功，结果 Qwen4 继续
/// 报 unknown pre-tokenizer type。现在明确显示「版本未知」，并把构建号从任意
/// 输出行里提取（dyld 报错可能排在版本行前面）。
fn format_llamacpp_version(raw: &str) -> String {
    // 安装标记文件里就是 `b13358` 这种紧凑格式，原样返回即可。
    let trimmed = raw.trim();
    if trimmed.len() <= 16 && trimmed.starts_with('b') && trimmed[1..].chars().all(|c| c.is_ascii_digit()) {
        return trimmed.to_string();
    }
    let build = raw.lines().find_map(|line| {
        line.split("build")
            .nth(1)
            .and_then(|rest| rest.trim_start().split([',', ' ', ')']).next())
            .map(|v| v.trim_matches(|c: char| !c.is_ascii_digit()))
            .filter(|v| !v.is_empty())
    });
    let semver = raw.lines().find_map(|line| {
        line.trim()
            .strip_prefix("version:")
            .map(str::trim)
            .and_then(|v| v.split(' ').next())
            .filter(|v| !v.is_empty())
    });
    match (build, semver) {
        (Some(b), Some(s)) => format!("b{b} ({s})"),
        (Some(b), None) => format!("b{b}"),
        (None, Some(s)) => s.to_string(),
        (None, None) => "版本未知（未能读取二进制版本）".to_string(),
    }
}

/// 把 `ollama --version`（如 `ollama version is 0.12.6`）压成简短版本号 `0.12.6`，
/// 便于与上游 Release tag 比较；读不到数字版本时返回空串，让界面如实显示「版本未知」。
fn format_ollama_version(raw: &str) -> String {
    for token in raw.split_whitespace() {
        let clean = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
        let digits = clean.chars().filter(|c| c.is_ascii_digit()).count();
        if clean.contains('.')
            && digits >= 2
            && clean.chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            return clean.trim_matches('.').to_string();
        }
    }
    String::new()
}

/// 从服务版本接口（如 Ollama `/api/version` 返回 `{"version":"0.12.6"}`）读取版本号。
fn parse_service_version(json: &serde_json::Value) -> String {
    json.get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// 组装单个运行时的展示信息。
///
/// 版本与体积来自 `registry::runtime_probe`（进程内缓存 + `spawn_blocking`），
/// 这里只 await，不在 tokio worker 线程上做同步重活。
async fn build_info(
    id: &str,
    name: &str,
    kind: &str,
    can_install: bool,
    data_dir: &Path,
) -> RuntimeInfo {
    let path = registry::runtime_path(id, data_dir);
    let installed = path.as_ref().map(|p| p.is_file()).unwrap_or(false);
    let probe = if installed {
        registry::runtime_probe(id, data_dir).await
    } else {
        registry::RuntimeProbe::default()
    };
    let note = match id {
        "llamacpp" if !installed => "未找到 llama-server。点「安装」可从 GitHub 一键下载官方预编译包；也可把自编译二进制放到 ~/.foru/runtime/llama/ 覆盖。".into(),
        "llamacpp" => "版本徽标优先显示实际二进制版本；读取失败会回退到安装/内置版本标记，二者都没有才写「版本未知」。Qwen4 需要 b12973+，点「升级」或展开「查看版本」安装 b13358。".into(),
        "ollama" if !installed => "未在 PATH 或常见安装位置找到 Ollama。安装后可用它运行 GGUF 模型。".into(),
        "ollama" if probe.install_method == "homebrew" => "外部服务：检测到 Homebrew 安装；点「通过 Homebrew 更新」会执行 brew update && brew upgrade ollama，并自动重启运行中的服务使新版本立即生效。".into(),
        "ollama" => "外部服务：点「更新到最新版」会按安装方式执行 ollama update / Homebrew 升级，并自动重启运行中的服务，失败时给出官网兜底入口。".into(),
        "mistralrs" if !installed => "首次选择 safetensors 模型时会自动下载预编译包。".into(),
        "mlx" if !installed => {
            "首次选择 MLX 模型时会自动创建 venv 并安装 mlx-lm；0.30+ 需要 Python 3.11+，版本过低时会自动重建 venv。"
                .into()
        }
        "mlx" => {
            let prefix = if probe.python_version.is_empty() {
                String::new()
            } else {
                format!("当前 venv Python {}；", probe.python_version)
            };
            // Git 分支版（如 0.1.dev1007+g<hash>）可能含稳定版没有的新架构支持，
            // 点「升级」装 PyPI 稳定版属于替换分支，要先提醒用户，避免误丢功能。
            let custom = probe.version.contains("dev") || probe.version.contains('+');
            let hint = if custom {
                "当前为 Git 开发版，升级到 PyPI 稳定版会替换该分支（可能丢失新架构支持）；如需保留请保持版本锁定。"
            } else {
                "升级时如低于 3.11 会自动重建；安装失败会显示 pip 的真实错误。"
            };
            format!("{prefix}{hint}")
        }
        "mlx-vlm" if !installed => {
            "视觉模型与 MiniCPM5 等新架构由它承载（需 0.8.4 及以上）；首次选择这类模型时会自动安装。"
                .into()
        }
        "mlx-vlm" => {
            let prefix = if probe.python_version.is_empty() {
                String::new()
            } else {
                format!("当前 venv Python {}；", probe.python_version)
            };
            format!(
                "{prefix}承载视觉模型（Qwen3-VL 等）与 mlx-lm 尚未实现的新架构（如 MiniCPM5 MoE）；\
                 与 MLX 共用同一个 venv，升级 mlx-vlm 会一并更新 mlx-lm。"
            )
        }
        "onnx" if !installed => "首次选择 ONNX GenAI 模型时会自动创建 venv 并安装（Python 3.10+）。".into(),
        "onnx" => {
            let prefix = if probe.python_version.is_empty() {
                String::new()
            } else {
                format!("当前 venv Python {}；", probe.python_version)
            };
            format!("{prefix}升级失败时会显示 pip 的真实错误，便于判断是版本还是镜像源问题。")
        }
        _ => String::new(),
    };
    // llama.cpp 的 --version 形如 `version: 1.0.0-dev (build 12728, commit ...)`。
    // 直接展示整行太长，提取成 `b12728 (1.0.0-dev)`；探测失败时明确写「版本未知」，
    // 不能拿内置基线冒充实际版本，否则用户会误以为新模型不支持是模型问题。
    let version = if id == "llamacpp" {
        let formatted = format_llamacpp_version(&probe.version);
        if formatted.contains("版本未知") {
            // 二进制探测失败时先读用户安装标记，再读随包内置标记，
            // 避免「明明有 llama-server 却说版本未知」。
            let mut tag = registry::llamacpp_installed_tag(data_dir);
            if tag.is_empty() {
                tag = registry::bundled_llamacpp_tag();
            }
            if tag.is_empty() {
                formatted
            } else {
                format_llamacpp_version(&tag)
            }
        } else {
            formatted
        }
    } else if id == "ollama" {
        format_ollama_version(&probe.version)
    } else {
        probe.version
    };
    RuntimeInfo {
        id: id.to_string(),
        name: name.to_string(),
        kind: kind.to_string(),
        installed,
        version,
        latest: String::new(),
        path: path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        size_bytes: probe.size_bytes,
        note,
        can_install,
        install_method: probe.install_method,
    }
}

#[tauri::command]
pub async fn runtime_list(state: State<'_, AppState>) -> AppResult<Vec<RuntimeInfo>> {
    let data_dir = state.paths.data_dir.clone();
    // 5 个运行时的探测互不依赖，并发执行：原本串行 N×(子进程 + 目录遍历)，
    // 现在只需等最慢的那一个。
    let infos = futures_util::future::join_all(RUNTIME_INFO.iter().map(
        |(id, name, kind, can_install)| {
            let data_dir = data_dir.clone();
            async move { build_info(*id, *name, *kind, *can_install, &data_dir).await }
        },
    ))
    .await;
    Ok(infos)
}

#[tauri::command]
pub async fn runtime_config_get(state: State<'_, AppState>) -> AppResult<RuntimeConfig> {
    let db = state.db.clone();
    let config = crate::infra::db::call(&db, move |conn| {
        Ok(registry::load_runtime_config(conn))
    })
    .await?;
    registry::set_runtime_config(config.clone());
    Ok(config)
}

#[tauri::command]
pub async fn runtime_config_set(
    state: State<'_, AppState>,
    config: RuntimeConfig,
) -> AppResult<RuntimeConfig> {
    let db = state.db.clone();
    let raw = serde_json::to_string(&config)?;
    crate::infra::db::call(&db, move |conn| {
        crate::infra::db::kv_set(conn, registry::RUNTIME_CONFIG_KEY, &raw)
    })
    .await?;
    registry::set_runtime_config(config.clone());
    Ok(config)
}

/// 在线检查上游版本。失败只留空串，界面显示"检查失败"，不误报"已是最新"。
#[tauri::command]
pub async fn runtime_check_updates(state: State<'_, AppState>) -> AppResult<Vec<RuntimeInfo>> {
    let data_dir = state.paths.data_dir.clone();
    let client = state.http.clone();
    let client_ref = &client;
    // 版本检查彼此独立（打 GitHub/PyPI，单个超时 8s），并发执行：
    // 原本 5 个串行最坏 40s，现在最坏 8s。单个失败仍只返回空串，不影响其它项。
    let infos = futures_util::future::join_all(RUNTIME_INFO.iter().map(
        |(id, name, kind, can_install)| {
            let data_dir = data_dir.clone();
            async move {
                let mut info = build_info(*id, *name, *kind, *can_install, &data_dir).await;
                info.latest = registry::check_latest(client_ref, id, &data_dir).await;
                info
            }
        },
    ))
    .await;
    let checked_at = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
    let db = state.db.clone();
    let raw = serde_json::to_string(&checked_at)?;
    crate::infra::db::call(&db, move |conn| {
        crate::infra::db::kv_set(conn, "runtime.last_check_at", &raw)
    })
    .await?;
    Ok(infos)
}

/// 拉取 llama.cpp 可安装的实时版本列表（GitHub releases.atom，10 分钟缓存）。
#[tauri::command]
pub async fn runtime_llamacpp_versions(
    state: State<'_, AppState>,
) -> AppResult<Vec<RuntimeVersionOption>> {
    Ok(registry::llamacpp_versions(&state.http).await)
}

/// 统一版本列表：所有可安装运行时都像 llama.cpp 一样展示实时可安装版本。
/// 失败返回空列表，由前端提示刷新/手动输入，不误报「已是最新」。
#[tauri::command]
pub async fn runtime_versions(
    state: State<'_, AppState>,
    id: String,
    force: Option<bool>,
) -> AppResult<Vec<RuntimeVersionOption>> {
    Ok(registry::runtime_versions(&state.http, &id, force.unwrap_or(false)).await)
}

/// 手动安装 / 升级运行时。version 为空表示使用配置里的默认版本。
/// on_event 推送真实下载进度，解决「点安装只转圈、不知在不在下载」的问题。
#[tauri::command]
pub async fn runtime_install(
    state: State<'_, AppState>,
    id: String,
    version: Option<String>,
    on_event: Channel<RuntimeInstallEvent>,
) -> AppResult<RuntimeInfo> {
    let data_dir = state.paths.data_dir.clone();
    let requested = version.filter(|v| !v.trim().is_empty());
    // 升级 Python 运行时可能重建 venv；先停掉正在使用该 venv 的 sidecar。
    // mlx-vlm 与 mlx-lm 共用同一个 venv，升级任一者都要停引擎。
    if matches!(id.as_str(), "mlx" | "mlx-vlm" | "mistralrs" | "onnx") {
        if let Err(error) = state.engine.stop().await {
            log::warn!("升级运行时前停止引擎失败: {error}");
        }
    }
    // 与 llama.cpp 一致：明确告知用户开始安装哪个版本；真正的阶段/进度由各安装器
    // 推送——pip 输出真实日志，GitHub 包逐字节报下载百分比，不再只有静止的转圈。
    // Ollama 由 update_ollama 按安装方式逐条推送真实策略（brew update / brew upgrade / ollama update），
    // 这里不再发笼统的「正在执行 ollama update」，避免 Homebrew 场景误导。
    if id != "llamacpp" && id != "ollama" {
        let _ = on_event.send(RuntimeInstallEvent::Starting {
            runtime_id: id.clone(),
            version: requested.clone().unwrap_or_else(|| "默认/最新".into()),
            message: "正在准备安装环境…".into(),
        });
    }
    let install_result: AppResult<()> = match id.as_str() {
        "mistralrs" => {
            registry::install_mistralrs(&data_dir, requested.as_deref(), true, Some(&on_event))
                .await
                .map(|_| ())
        }
        "mlx" => {
            registry::install_mlx(&data_dir, requested.as_deref(), true, Some(&on_event))
                .await
                .map(|_| ())
        }
        "mlx-vlm" => {
            // 版本留空时用运行时中心的锁定值；锁定值也为空则用内置下限。
            let pinned = requested.clone().or_else(|| {
                registry::runtime_config()
                    .read()
                    .ok()
                    .map(|c| c.mlx_vlm_version.trim().to_string())
                    .filter(|v| !v.is_empty())
            });
            let version = pinned.unwrap_or_else(|| crate::constants::MLX_VLM_VERSION.to_string());
            registry::install_mlx_vlm(&data_dir, &version, true, Some(&on_event))
                .await
                .map(|_| ())
        }
        "onnx" => {
            registry::install_onnx(&data_dir, requested.as_deref(), true, Some(&on_event))
                .await
                .map(|_| ())
        }
        "llamacpp" => {
            // 一键安装/升级到数据目录，resolve_binary 会优先于应用内置版本使用它。
            // 未指定版本时先查可安装的 nightly 版本：GitHub latest 可能是无二进制的
            // 源码标记 v1.1.1，直接拼资产名会 404；registry::check_latest 已把它过滤掉，
            // 查不到（离线/限流）时回退到 LLAMACPP_DEFAULT_TAG（已 >= b12973）。
            let version = match requested.as_deref() {
                Some(v) if !v.trim().is_empty() => v.trim().to_string(),
                _ => {
                    let latest = registry::check_latest(&state.http, "llamacpp", &data_dir).await;
                    if latest.is_empty() {
                        crate::constants::LLAMACPP_DEFAULT_TAG.to_string()
                    } else {
                        latest
                    }
                }
            };
            registry::install_llamacpp_with_progress(
                &data_dir,
                Some(&version),
                true,
                Some(&on_event),
            )
            .await
            .map(|_| ())
        }
        "ollama" => registry::update_ollama(&state.http, &data_dir, Some(&on_event)).await,
        _ => Err(AppError::Config(format!("未知运行时: {id}"))),
    };
    install_result.map_err(|e| {
        let _ = on_event.send(RuntimeInstallEvent::Failed {
            runtime_id: id.clone(),
            message: e.to_string(),
        });
        e
    })?;
    let (name, kind, can_install) = RUNTIME_INFO
        .iter()
        .find(|item| item.0 == id)
        .map(|item| (item.1, item.2, item.3))
        .ok_or_else(|| AppError::Config(format!("未知运行时: {id}")))?;
    let updated = build_info(&id, name, kind, can_install, &data_dir).await;
    if id != "llamacpp" {
        let _ = on_event.send(RuntimeInstallEvent::Done {
            runtime_id: id.clone(),
            version: updated.version.clone(),
        });
    }
    Ok(updated)
}

/// 查询本机 MLX 运行时支持的模型架构，并标出每个架构由哪个后端承载。
///
/// 目的：让「我这个模型到底能不能跑、要装哪个运行时」在界面里当场可查，
/// 而不是等加载失败才从报错里猜。数据直接来自运行时的 models 目录，
/// 与真实加载路径用的是同一套判定（`mlx_lm.models.X` / `mlx_vlm.models.X`）。
#[tauri::command]
pub async fn runtime_arch_support(state: State<'_, AppState>) -> AppResult<Vec<ArchSupport>> {
    let data_dir = state.paths.data_dir.clone();
    // 两个 models 目录的遍历是同步 IO（还要 stat 上千个条目），放到 blocking 池里，
    // 否则会占住 tokio worker，拖慢同线程上的下载进度与聊天流。
    let (lm, vlm) = tokio::task::spawn_blocking(move || {
        (
            registry::mlx_supported_model_types(&data_dir, "mlx_lm"),
            registry::mlx_supported_model_types(&data_dir, "mlx_vlm"),
        )
    })
    .await
    .map_err(|e| AppError::Engine(format!("读取架构支持失败: {e}")))?;
    let mut names: Vec<String> = lm.iter().chain(vlm.iter()).cloned().collect();
    names.sort();
    names.dedup();
    Ok(names
        .into_iter()
        .map(|model_type| {
            let mlx_lm = lm.iter().any(|name| name == &model_type);
            let mlx_vlm = vlm.iter().any(|name| name == &model_type);
            // 两者都实现时默认 mlx-lm（纯文本更快更稳）；视觉模型由引擎按
            // config.json 的 vision_config 自动改走 mlx-vlm。
            let backend = if mlx_lm {
                "mlx-lm"
            } else if mlx_vlm {
                "mlx-vlm"
            } else {
                "unsupported"
            };
            ArchSupport {
                model_type,
                mlx_lm,
                mlx_vlm,
                backend: backend.to_string(),
                vlm_only: !mlx_lm && mlx_vlm,
            }
        })
        .collect())
}

/// 外部服务连通性探测，让用户在界面里直接判断「连不上」是端口问题还是没启动。
#[tauri::command]
pub async fn runtime_probe_service(
    state: State<'_, AppState>,
    id: String,
) -> AppResult<ServiceProbeResult> {
    let (url, models_path) = match id.as_str() {
        "ollama" => ("http://127.0.0.1:11434/api/tags", "models"),
        "openai" => ("http://127.0.0.1:1234/v1/models", "data"),
        _ => {
            return Ok(ServiceProbeResult {
                id,
                reachable: false,
                model_count: 0,
                version: String::new(),
                message: "不支持探测该服务".into(),
            })
        }
    };
    // 复用 AppState 的共享客户端（连接池与 rustls 连接器常驻），
    // 不再每次探活都新建一个客户端、丢掉连接池。
    let client = state.http.clone();
    // 共享客户端没有整体超时（下载大文件需要长连接），这里按请求加超时。
    match client
        .get(url)
        .timeout(std::time::Duration::from_secs(RUNTIME_PROBE_TIMEOUT_SECS))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let count = resp
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|v| v.get(models_path).and_then(|m| m.as_array()).map(|a| a.len()))
                .unwrap_or(0) as i64;
            // Ollama 运行中版本走 /api/version：即使 CLI 不在 PATH，也能如实展示当前版本。
            let version = if id == "ollama" {
                match client
                    .get("http://127.0.0.1:11434/api/version")
                    .timeout(std::time::Duration::from_secs(RUNTIME_PROBE_TIMEOUT_SECS))
                    .send()
                    .await
                {
                    Ok(resp) => match resp.json::<serde_json::Value>().await {
                        Ok(json) => parse_service_version(&json),
                        Err(_) => String::new(),
                    },
                    Err(_) => String::new(),
                }
            } else {
                String::new()
            };
            let message = if version.is_empty() {
                format!("连接正常，发现 {count} 个模型")
            } else {
                format!("连接正常 · v{version} · 发现 {count} 个模型")
            };
            Ok(ServiceProbeResult {
                id,
                reachable: true,
                model_count: count,
                version,
                message,
            })
        }
        Ok(resp) => Ok(ServiceProbeResult {
            id,
            reachable: false,
            model_count: 0,
            version: String::new(),
            message: format!("服务返回 HTTP {}", resp.status()),
        }),
        Err(e) => Ok(ServiceProbeResult {
            id,
            reachable: false,
            model_count: 0,
            version: String::new(),
            message: format!("连接失败: {e}。请确认服务已启动且监听 127.0.0.1"),
        }),
    }
}

/// 自动重启运行中的 Ollama 服务，使已升级的本机 CLI 立即生效。
/// 用于「本机 CLI 已是新版、但服务接口仍回报旧版本」的场景（例如用户在终端更新过 Ollama）。
#[tauri::command]
pub async fn runtime_restart_service(
    state: State<'_, AppState>,
    id: String,
    on_event: Channel<RuntimeInstallEvent>,
) -> AppResult<ServiceProbeResult> {
    if id != "ollama" {
        return Err(AppError::Config(format!("不支持自动重启该服务: {id}")));
    }
    let data_dir = state.paths.data_dir.clone();
    registry::restart_ollama_service(&state.http, &data_dir, Some(&on_event)).await?;
    let _ = on_event.send(RuntimeInstallEvent::Done {
        runtime_id: id.clone(),
        version: String::new(),
    });
    runtime_probe_service(state, id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_catalog_has_expected_ids() {
        let ids: Vec<&str> = RUNTIME_INFO.iter().map(|item| item.0).collect();
        assert_eq!(
            ids,
            vec!["llamacpp", "mlx", "mlx-vlm", "mistralrs", "onnx", "ollama"]
        );
        // llama.cpp 必须可由应用内一键安装，否则用户无法自助更新内置版本。
        let llamacpp = RUNTIME_INFO.iter().find(|item| item.0 == "llamacpp").unwrap();
        assert!(llamacpp.3, "llama.cpp 应支持应用内安装/升级");
        assert!(RUNTIME_INFO.iter().any(|item| !item.3));
    }

    #[test]
    fn format_llamacpp_version_shows_short_badge_and_never_empty() {
        assert_eq!(
            format_llamacpp_version("version: 1.0.0-dev (build 12728, commit ea7229481)"),
            "b12728 (1.0.0-dev)"
        );
        assert_eq!(format_llamacpp_version("version: 1.0.0-dev (build 13000)"), "b13000 (1.0.0-dev)");
        assert_eq!(
            format_llamacpp_version("dyld: Library not loaded\nsome output\nversion: 1.0.0-dev (build 13100)"),
            "b13100 (1.0.0-dev)"
        );
        // 探测失败必须如实显示未知：拿 b13358 冒充实际 b12728 会掩盖引擎过旧。
        assert_eq!(format_llamacpp_version(""), "版本未知（未能读取二进制版本）");
        // 安装时写入的 version.txt 是紧凑的 bNNNN，必须原样识别而非落回「版本未知」。
        assert_eq!(format_llamacpp_version("b13358"), "b13358");
        assert_eq!(format_llamacpp_version("b13358\n"), "b13358");
    }

    #[test]
    fn format_ollama_version_extracts_semver_and_never_fakes_it() {
        assert_eq!(format_ollama_version("ollama version is 0.12.6"), "0.12.6");
        assert_eq!(format_ollama_version("ollama version 0.11.0"), "0.11.0");
        assert_eq!(format_ollama_version("ollama version is 0.40.19"), "0.40.19");
        assert_eq!(format_ollama_version(""), "");
        assert_eq!(format_ollama_version("ollama version unknown"), "");
    }

    #[test]
    fn parse_service_version_reads_api_version_json() {
        let json = serde_json::json!({"version": "0.12.6"});
        assert_eq!(parse_service_version(&json), "0.12.6");
        assert_eq!(parse_service_version(&serde_json::json!({})), "");
    }
}
