//! 模型服务商注册中心：内置预设 + 用户自定义（OpenAI 兼容 / Ollama 协议）。
//!
//! - 配置存于 KV（`providers`），API Key 存系统钥匙串（P1.1-B 起）。
//! - **前端永不持有真实 API Key**：`list` 返回的 config.api_key 恒为空；
//!   需要鉴权的操作（拉取模型 / 健康检查 / 服务启停）由命令层调用 `hydrate`
//!   按 provider id 从 Secret Service 取回密钥，仅在内存中注入。
//! - 「一键拉取」通过各协议的模型列表接口在应用内读取本机已部署模型。
//! - 服务启停复用 `ServicePool` 精确管理本应用 spawn 的进程，避免误杀外部服务。

use std::process::{Command, Stdio};
use std::time::Duration;

use reqwest::Client;
use serde_json::Value;
use tauri::{AppHandle, Emitter};

use crate::config::secrets::{self, SecretErrorKind};
use crate::error::{AppError, AppResult};
use crate::infra::db::{self, Db};
use crate::infra::fsutil::now_ms;
use crate::types::{ModelRecord, ProviderConfig, ProviderServiceStatus};

use super::services::ServicePool;

pub const PROVIDERS_KEY: &str = "providers";
/// Provider 凭据在 Secret Service 中的作用域，条目名为 provider/{id}。
pub const PROVIDER_SCOPE: &str = "provider";

/// 内置服务商预设。用户可在设置中覆盖其 base_url / api_key / 启动命令。
pub fn presets() -> Vec<ProviderConfig> {
    let now = now_ms();
    let base = |id: &str, name: &str, preset: &str, protocol: &str, url: &str, models: &str, health: &str, start: &str| {
        ProviderConfig {
            id: id.into(),
            name: name.into(),
            preset: preset.into(),
            protocol: protocol.into(),
            base_url: url.into(),
            api_key: String::new(),
            models_path: models.into(),
            health_path: health.into(),
            start_cmd: start.into(),
            stop_cmd: String::new(),
            builtin: true,
            configured: false,
            has_secret: false,
            created_at: now,
        }
    };
    vec![
        base("ollama", "Ollama", "ollama", "ollama", "http://127.0.0.1:11434", "/api/tags", "/api/tags", "ollama serve"),
        base("lmstudio", "LM Studio", "lmstudio", "openai", "http://127.0.0.1:1234", "/v1/models", "/v1/models", "lms server start"),
        base("vllm", "vLLM", "vllm", "openai", "http://127.0.0.1:8000", "/v1/models", "/health", "python -m vllm.entrypoints.openai.api_server --model <模型路径或ID>"),
        base("llamacpp", "llama.cpp Server", "llamacpp", "openai", "http://127.0.0.1:8080", "/v1/models", "/health", "llama-server -m <GGUF 路径> --port 8080"),
        base("localai", "LocalAI", "localai", "openai", "http://127.0.0.1:8081", "/v1/models", "/readyz", "local-ai"),
        base("mlx", "MLX LM Studio", "mlx", "openai", "http://127.0.0.1:8082", "/v1/models", "/v1/models", "python -m mlx_lm.server --port 8082"),
        base("jan", "Jan", "jan", "openai", "http://127.0.0.1:1337", "/v1/models", "/v1/models", ""),
        base("gpt4all", "GPT4All", "gpt4all", "openai", "http://127.0.0.1:4891", "/v1/models", "/v1/models", ""),
        // 说明：不再内置指向 11434/v1 的「OpenAI 兼容网关」预设——它与 Ollama 是同一
        // 服务，启动时会被重复探测。需要 OpenAI 兼容端点时用「自定义服务商」按需添加。
    ]
}

/// 读取用户自定义/覆盖的服务商配置（**不含密钥**）。
///
/// KV 里的 `api_key` 一律不信任、不加载：
/// - P1.1-B 起密钥只存 Secret Service；
/// - 万一旧库 KV 残留明文，也在读取时清空，避免流入前端或日志。
/// 需要密钥的鉴权操作请调用 `hydrate`。
pub async fn load_custom(db: &Db) -> AppResult<Vec<ProviderConfig>> {
    let raw: Option<String> = db::call(db, |conn| db::kv_get(conn, PROVIDERS_KEY)).await?;
    match raw {
        Some(text) => {
            let mut parsed: Vec<ProviderConfig> = serde_json::from_str(&text).unwrap_or_default();
            for config in &mut parsed {
                config.configured = true;
                // 强制剥离：KV 中的任何 api_key 都不再作为凭据来源。
                config.api_key = String::new();
            }
            Ok(parsed)
        }
        None => Ok(Vec::new()),
    }
}

/// 保存配置到 KV。调用方保证传入项 api_key 已清空（本函数再做一次兜底剥离）。
async fn save_custom(db: &Db, items: &[ProviderConfig]) -> AppResult<()> {
    let sanitized: Vec<ProviderConfig> = items
        .iter()
        .cloned()
        .map(|mut c| {
            c.api_key = String::new();
            c
        })
        .collect();
    let value = serde_json::to_string(&sanitized)?;
    db::call(db, move |conn| db::kv_set(conn, PROVIDERS_KEY, &value)).await
}

/// 按 provider id 从 Secret Service 取回真实密钥，注入到 config 内存中。
///
/// 仅供 Rust 内部鉴权操作使用（拉取模型 / 服务启停 / 切换服务商模型），
/// 返回值**绝不能**传给前端 IPC。
/// - 未登记引用的 provider（如 Ollama / LM Studio 等本地服务）→ 直接返回，零 Keychain 访问。
/// - 凭据不存在 → api_key 留空（该 provider 未配置密钥，属正常）。
/// - 后端不可用 / 凭据损坏 / 权限拒绝 → 返回明确错误，绝不静默当空密钥处理。
pub async fn hydrate(db: &Db, mut config: ProviderConfig) -> AppResult<ProviderConfig> {
    if config.id.trim().is_empty() {
        return Ok(config);
    }
    let id = config.id.clone();
    let stored = db::call(db, move |conn| {
        // 先只读 SQLite 判断是否曾保存过该 provider 的凭据；未登记引用时绝不访问 Keychain，
        // 避免本地模型切换/状态探测反复触发系统授权弹窗。
        if !secrets::has_registered_ref(conn, PROVIDER_SCOPE, &id) {
            return Ok(None);
        }
        match secrets::get_secret_detailed(conn, PROVIDER_SCOPE, &id) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.kind == SecretErrorKind::NotFound => Ok(None),
            Err(error) => Err(AppError::Secret(error.kind.as_str().to_string())),
        }
    })
    .await?;
    if let Some(key) = stored {
        config.api_key = key;
    }
    Ok(config)
}

/// 合并内置预设与用户配置：用户项按 id 覆盖内置项。
/// `has_secret` 仅依据 SQLite 引用登记计算（不访问 Keychain），供前端自动轮询跳过需要凭据的条目。
pub async fn list(db: &Db) -> AppResult<Vec<ProviderConfig>> {
    let custom = load_custom(db).await?;
    let refs = db::call(db, |conn| {
        Ok(secrets::registered_keys(conn, PROVIDER_SCOPE))
    })
    .await?;
    let mut map: Vec<ProviderConfig> = presets();
    for c in custom {
        if let Some(existing) = map.iter_mut().find(|p| p.id == c.id) {
            *existing = c;
        } else {
            map.push(c);
        }
    }
    for cfg in &mut map {
        cfg.has_secret = refs.iter().any(|key| key == &cfg.id);
    }
    Ok(map)
}

/// 校验自定义 provider 的 base_url：只允许 http/https 且有主机名。
/// 防止 file://、gopher:// 等被 reqwest 解析后外发到意外目标，
/// 也避免缺少主机名导致运行期拼接出无效 URL。
pub fn validate_base_url(raw: &str) -> AppResult<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::Config("API 地址不能为空".into()));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| AppError::Config(format!("API 地址不是合法 URL：{trimmed}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::Config(format!(
            "API 地址仅支持 http/https，当前为 {}",
            parsed.scheme()
        )));
    }
    if parsed.host_str().map_or(true, str::is_empty) {
        return Err(AppError::Config("API 地址缺少主机名".into()));
    }
    Ok(())
}

/// 保存（新增或更新）一个服务商配置。
///
/// 密钥处理顺序（保证新旧一致、失败不留半截）：
/// 1. 若提交了新的 api_key → 先写 Secret Service 并校验读回；
/// 2. 成功后才保存配置到 KV（KV 内 api_key 恒为空）；
/// 3. 若提交空 api_key → 视为「清空密钥」，删除对应凭据条目。
/// 任何一步失败都返回错误，不动其它数据。
pub async fn save(db: &Db, config: ProviderConfig) -> AppResult<Vec<ProviderConfig>> {
    if config.id.trim().is_empty() {
        return Err(AppError::Config("服务商 ID 不能为空".into()));
    }
    validate_base_url(&config.base_url)?;

    let id = config.id.clone();
    let new_key = config.api_key.trim().to_string();

    // 1) 先处理密钥：写入成功（或明确删除）后才动配置。
    if new_key.is_empty() {
        // 用户清空密钥：删除凭据。NotFound 视为幂等成功。
        let delete_id = id.clone();
        db::call(db, move |conn| {
            match secrets::delete_secret(conn, PROVIDER_SCOPE, &delete_id) {
                Ok(()) => Ok(()),
                Err(AppError::Secret(ref code)) if code == SecretErrorKind::NotFound.as_str() => {
                    Ok(())
                }
                Err(error) => Err(error),
            }
        })
        .await?;
    } else {
        // 写入新密钥（内部已校验读回一致）。
        let key_to_store = new_key.clone();
        let store_id = id.clone();
        db::call(db, move |conn| {
            secrets::set_secret(conn, PROVIDER_SCOPE, &store_id, &key_to_store)?;
            // P1.1-C：用户主动保存 provider 密钥后，推进迁移记录为已完成。
            let _ = crate::config::migration::mark_recovered(conn, PROVIDER_SCOPE, &store_id);
            Ok(())
        })
        .await?;
    }

    // 2) 保存配置（剥离 api_key）。
    let mut custom = load_custom(db).await?;
    let mut config = config;
    config.api_key = String::new();
    config.configured = true;
    if let Some(existing) = custom.iter_mut().find(|p| p.id == config.id) {
        *existing = config;
    } else {
        custom.push(config);
    }
    save_custom(db, &custom).await?;
    list(db).await
}

/// 删除服务商配置（内置项仅恢复默认，不真正删除）。
/// 同时清理对应凭据条目；NotFound 视为幂等成功。
pub async fn delete(db: &Db, id: &str) -> AppResult<Vec<ProviderConfig>> {
    // 先删凭据（失败则中止，避免留下孤儿密钥）；再删配置。
    let secret_id = id.to_string();
    let del_id = secret_id.clone();
    db::call(db, move |conn| {
        match secrets::delete_secret(conn, PROVIDER_SCOPE, &del_id) {
            Ok(()) => Ok(()),
            Err(AppError::Secret(ref code)) if code == SecretErrorKind::NotFound.as_str() => Ok(()),
            Err(error) => Err(error),
        }
    })
    .await?;
    let mut custom = load_custom(db).await?;
    custom.retain(|p| p.id != id);
    save_custom(db, &custom).await?;
    list(db).await
}

/// 按 id 查找服务商配置（含内置预设）。
#[allow(dead_code)]
pub async fn find(db: &Db, id: &str) -> AppResult<Option<ProviderConfig>> {
    Ok(list(db).await?.into_iter().find(|p| p.id == id))
}

fn auth(client: &Client, url: &str, key: &str) -> reqwest::RequestBuilder {
    let mut req = client.get(url);
    if !key.trim().is_empty() {
        req = req.bearer_auth(key.trim());
    }
    req
}

/// 一键拉取该服务商本地部署的模型列表。
pub async fn fetch_models(http: &Client, config: &ProviderConfig) -> AppResult<Vec<ModelRecord>> {
    let base = config.base_url.trim_end_matches('/');
    let path = if config.models_path.starts_with('/') {
        config.models_path.clone()
    } else {
        format!("/{}", config.models_path)
    };
    let url = format!("{base}{path}");
    let resp = auth(http, &url, &config.api_key)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| AppError::Engine(format!("连接 {} 失败：{e}（请确认服务已启动且地址正确）", config.name)))?;
    if !resp.status().is_success() {
        return Err(AppError::Engine(format!(
            "{} 返回 HTTP {}，请检查 API 地址与密钥",
            config.name,
            resp.status()
        )));
    }
    let value: Value = resp.json().await.map_err(|e| AppError::Engine(format!("解析模型列表失败：{e}")))?;

    let mut out: Vec<ModelRecord> = Vec::new();
    if config.protocol == "ollama" {
        if let Some(models) = value.get("models").and_then(|v| v.as_array()) {
            for item in models {
                let name = item
                    .get("name")
                    .or_else(|| item.get("model"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if name.is_empty() {
                    continue;
                }
                let size = item.get("size").and_then(|v| v.as_u64());
                let details = item.get("details");
                let quant = details
                    .and_then(|d| d.get("quantization_level"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let params = details
                    .and_then(|d| d.get("parameter_size"))
                    .and_then(|v| v.as_str())
                    .and_then(parse_params);
                out.push(ModelRecord {
                    id: format!("{}:{}", config.id, name),
                    source: config.id.clone(),
                    path: None,
                    quant,
                    params_b: params,
                    format: "ollama".into(),
                    size_bytes: size.map(|v| v as i64),
                    sha256: None,
                    added_at: now_ms(),
                    has_projector: false,
                    repo: None,
                    origin_url: None,
                    name,
                });
            }
        }
    } else if let Some(data) = value.get("data").and_then(|v| v.as_array()) {
        for item in data {
            let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if id.is_empty() {
                continue;
            }
            out.push(ModelRecord {
                id: format!("{}:{}", config.id, id),
                source: config.id.clone(),
                path: None,
                quant: None,
                params_b: None,
                format: "openai".into(),
                size_bytes: None,
                sha256: None,
                added_at: now_ms(),
                has_projector: false,
                repo: None,
                origin_url: None,
                name: id,
            });
        }
    }
    Ok(out)
}

fn parse_params(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    let num = lower.trim_end_matches('b').trim();
    num.parse::<f64>().ok()
}

/// 健康检查：判断服务商本地服务是否在运行。
///
/// 自动状态轮询没有密钥也不会访问 Keychain；服务返回 401/403 说明服务本身可达，
/// 同样视为运行中（避免为了探活而读取真实凭据）。
pub async fn healthy(http: &Client, config: &ProviderConfig) -> bool {
    let base = config.base_url.trim_end_matches('/');
    let path = if config.health_path.starts_with('/') {
        config.health_path.clone()
    } else {
        format!("/{}", config.health_path)
    };
    let url = format!("{base}{path}");
    match auth(http, &url, &config.api_key)
        .timeout(Duration::from_secs(2))
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            status.is_success() || matches!(status.as_u16(), 401 | 403)
        }
        Err(_) => false,
    }
}

pub async fn service_status(
    http: &Client,
    pool: &ServicePool,
    config: &ProviderConfig,
) -> ProviderServiceStatus {
    let running = healthy(http, config).await;
    let owned = pool.has(&config.id);
    let can_start = !config.start_cmd.trim().is_empty();
    let message = if running {
        if owned {
            "服务运行中（由本应用启动）".into()
        } else {
            "服务运行中（外部启动）".into()
        }
    } else if can_start {
        "服务未运行，可在此一键启动".into()
    } else {
        "服务未运行；该服务商需在应用外自行启动".into()
    };
    let installed = super::services::is_installed(&config.id);
    ProviderServiceStatus {
        id: config.id.clone(),
        running,
        can_start,
        owned,
        installed,
        models_loaded: false,
        message,
    }
}

/// 在应用内启动服务商服务。start_cmd 通过 shell 执行，进程由 ServicePool 持有。
pub async fn service_start(
    http: &Client,
    pool: &ServicePool,
    app: &AppHandle,
    config: &ProviderConfig,
) -> AppResult<ProviderServiceStatus> {
    if healthy(http, config).await {
        return Ok(service_status(http, pool, config).await);
    }
    if config.start_cmd.trim().is_empty() {
        return Err(AppError::Config(format!(
            "「{}」没有配置启动命令，请在模型库的配置中填写后再启动",
            config.name
        )));
    }
    let _ = app.emit(
        "service:status",
        serde_json::json!({ "kind": config.id, "phase": "starting" }),
    );

    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = Command::new("cmd");
        c.args(["/C", &config.start_cmd]);
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut command = {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(&config.start_cmd);
        c
    };
    // 注入增强 PATH：GUI 启动时继承的 PATH 不含 Homebrew 等目录，
    // 否则预设的 `ollama serve` / `lms server start` 会找不到 CLI。
    let child = command
        .env("PATH", super::services::augmented_path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| AppError::Engine(format!("启动命令执行失败：{e}")))?;
    pool.insert(&config.id, child);

    // 轮询健康检查，最多 12 秒。
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    loop {
        if healthy(http, config).await {
            break;
        }
        if std::time::Instant::now() >= deadline {
            return Err(AppError::Engine(format!(
                "「{}」已执行启动命令，但服务未在 12 秒内就绪。请检查命令与端口配置。",
                config.name
            )));
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    Ok(service_status(http, pool, config).await)
}

/// 停止服务商服务：卸载驻留模型 → 终止本应用进程 → 停止外部（终端/GUI）服务进程。
///
/// 对内置 ollama/lmstudio 预设，即使服务由外部启动，用户主动点停止也视为授权，
/// 会尝试终止进程；卸载模型始终先执行，确保内存/显存释放。
pub async fn service_stop(
    http: &Client,
    pool: &ServicePool,
    config: &ProviderConfig,
) -> AppResult<ProviderServiceStatus> {
    let mut unload_failures: Vec<String> = Vec::new();
    if config.protocol == "ollama" {
        let base = config.base_url.trim_end_matches('/');
        match crate::engine::ollama::OllamaAdapter::unload_all(http, base).await {
            Ok(report) => unload_failures = report.failures,
            // 连驻留模型列表都查不到：不能报「已释放」。
            Err(err) => unload_failures = vec![err.message().to_string()],
        }
    }
    // 内置服务：终止外部进程（终端启动 / GUI 守护进程）。
    if matches!(config.id.as_str(), "ollama" | "lmstudio") {
        let _ = super::services::terminate_external(&config.id);
    }
    // 自定义停止命令（可选）。
    if !config.stop_cmd.trim().is_empty() {
        #[cfg(target_os = "windows")]
        let _ = Command::new("cmd").args(["/C", &config.stop_cmd]).env("PATH", super::services::augmented_path()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        #[cfg(not(target_os = "windows"))]
        let _ = Command::new("/bin/sh").arg("-c").arg(&config.stop_cmd).env("PATH", super::services::augmented_path()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }
    pool.stop(&config.id);
    let mut st = service_status(http, pool, config).await;
    // 卸载失败必须让用户看见：服务停了，但权重还占着内存。
    if !unload_failures.is_empty() {
        st.message = format!(
            "{}；但 {} 个驻留模型卸载失败：{}（权重可能仍占用内存）",
            st.message,
            unload_failures.len(),
            unload_failures.join("；")
        );
    }
    Ok(st)
}

#[cfg(test)]
mod secret_tests {
    use super::*;
    use crate::config::secrets::{self, SecretBackend};
    use std::sync::{Arc, Mutex};

    fn test_db() -> Db {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::infra::migrations::run(&mut conn).unwrap();
        Arc::new(Mutex::new(conn))
    }

    fn fake_config(id: &str, api_key: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            name: format!("Test {id}"),
            preset: "custom".into(),
            protocol: "openai".into(),
            base_url: "http://127.0.0.1:9999".into(),
            api_key: api_key.into(),
            models_path: "/v1/models".into(),
            health_path: "/health".into(),
            start_cmd: String::new(),
            stop_cmd: String::new(),
            builtin: false,
            configured: true,
            has_secret: false,
            created_at: now_ms(),
        }
    }

    fn keychain_ready() -> bool {
        secrets::backend_status() == SecretBackend::Keychain
    }

    fn cleanup(id: &str) {
        if let Ok(conn) = rusqlite::Connection::open_in_memory() {
            let _ = secrets::delete_secret(&conn, PROVIDER_SCOPE, id);
        }
    }

    /// 保存后：KV 不含明文，list 返回值 api_key 恒空。
    #[tokio::test]
    async fn save_strips_key_from_config_and_list() {
        let _guard = crate::config::secrets::test_lock();
        if !keychain_ready() { return; }
        let db = test_db();
        let id = format!("probe-save-{}", now_ms());
        let key = format!("sk-test-{}", id);

        let list = save(&db, fake_config(&id, &key)).await.unwrap();
        let saved = list.iter().find(|p| p.id == id).unwrap();
        assert!(saved.api_key.is_empty(), "列表不得返回真实密钥");

        // KV 里也不得有明文。
        let raw = db::call(&db, |c| db::kv_get(c, PROVIDERS_KEY)).await.unwrap().unwrap();
        assert!(!raw.contains(&key), "KV 不得出现密钥明文: {raw}");

        cleanup(&id);
    }

    /// hydrate 能从 Secret Service 回读密钥，且出错语义保留。
    #[tokio::test]
    async fn hydrate_restores_key_from_secret_service() {
        let _guard = crate::config::secrets::test_lock();
        if !keychain_ready() { return; }
        let db = test_db();
        let id = format!("probe-hydrate-{}", now_ms());
        let key = format!("sk-test-{}", id);

        save(&db, fake_config(&id, &key)).await.unwrap();
        let hydrated = hydrate(&db, fake_config(&id, "")).await.unwrap();
        assert_eq!(hydrated.api_key, key, "hydrate 必须回读密钥");

        // 未配置的 provider → 空密钥（NotFound 不算错误）。
        let absent = hydrate(&db, fake_config(&format!("{id}-absent"), "")).await.unwrap();
        assert!(absent.api_key.is_empty());

        cleanup(&id);
    }

    /// 多个 Provider 密钥相互独立。
    #[tokio::test]
    async fn multiple_providers_have_independent_secrets() {
        let _guard = crate::config::secrets::test_lock();
        if !keychain_ready() { return; }
        let db = test_db();
        let base = now_ms();
        let id_a = format!("probe-a-{base}");
        let id_b = format!("probe-b-{base}");
        let key_a = format!("sk-A-{base}");
        let key_b = format!("sk-B-{base}");

        save(&db, fake_config(&id_a, &key_a)).await.unwrap();
        save(&db, fake_config(&id_b, &key_b)).await.unwrap();

        assert_eq!(hydrate(&db, fake_config(&id_a, "")).await.unwrap().api_key, key_a);
        assert_eq!(hydrate(&db, fake_config(&id_b, "")).await.unwrap().api_key, key_b);

        cleanup(&id_a);
        cleanup(&id_b);
    }

    /// 修改 provider 密钥：新旧一致，旧值被替换。
    #[tokio::test]
    async fn updating_provider_key_replaces_old() {
        let _guard = crate::config::secrets::test_lock();
        if !keychain_ready() { return; }
        let db = test_db();
        let id = format!("probe-update-{}", now_ms());
        let key1 = format!("sk-old-{id}");
        let key2 = format!("sk-new-{id}");

        save(&db, fake_config(&id, &key1)).await.unwrap();
        save(&db, fake_config(&id, &key2)).await.unwrap();
        assert_eq!(hydrate(&db, fake_config(&id, "")).await.unwrap().api_key, key2);

        cleanup(&id);
    }

    /// 删除 provider：凭据一并清理。
    #[tokio::test]
    async fn delete_removes_secret() {
        let _guard = crate::config::secrets::test_lock();
        if !keychain_ready() { return; }
        let db = test_db();
        let id = format!("probe-del-{}", now_ms());
        let key = format!("sk-test-{id}");

        save(&db, fake_config(&id, &key)).await.unwrap();
        delete(&db, &id).await.unwrap();

        // 删除后 hydrate 应拿不到密钥。
        let hydrated = hydrate(&db, fake_config(&id, "")).await.unwrap();
        assert!(hydrated.api_key.is_empty(), "删除后凭据应被清理");
        cleanup(&id);
    }

    /// 配置与凭据不一致：KV 残留明文也不作为凭据来源。
    #[tokio::test]
    async fn kv_plaintext_is_never_used_as_credential() {
        let _guard = crate::config::secrets::test_lock();
        if !keychain_ready() { return; }
        let db = test_db();
        let id = format!("probe-legacy-{id_placeholder}", id_placeholder = now_ms());
        let fake_plain = format!("sk-legacy-{id}");

        // 模拟旧库：KV 里残留明文，但 Secret Service 无条目。
        let mut cfg = fake_config(&id, &fake_plain);
        cfg.api_key = fake_plain.clone();
        let arr = serde_json::to_string(&[cfg]).unwrap();
        let arr_move = arr.clone();
        db::call(&db, move |c| db::kv_set(c, PROVIDERS_KEY, &arr_move)).await.unwrap();

        // load_custom 必须剥离明文；hydrate 也拿不到。
        let loaded = load_custom(&db).await.unwrap();
        assert!(loaded[0].api_key.is_empty(), "KV 明文不得流入配置");
        let hydrated = hydrate(&db, fake_config(&id, "")).await.unwrap();
        assert!(hydrated.api_key.is_empty(), "无 secret 条目时不得用 KV 明文");
        cleanup(&id);
    }

    fn migrated_conn() -> rusqlite::Connection {
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        crate::infra::migrations::run(&mut c).unwrap();
        c
    }

    /// 普通页面/本地模型路径：未登记凭据引用的 provider 绝不应访问 Keychain。
    #[tokio::test]
    async fn hydrate_without_reference_reads_zero_keychain() {
        let _guard = crate::config::secrets::test_lock();
        let db = test_db();
        // 放一个真实凭据，证明计数只有在真正读取时才会增加。
        let id = format!("probe-zero-hydrate-{}", now_ms());
        let seed = migrated_conn();
        secrets::set_secret(&seed, PROVIDER_SCOPE, &id, "sk-other").ok();
        secrets::test_reset_read_count();

        // 本地服务商（ollama / 未配置自定义）都没有登记引用。
        for local_id in ["ollama", "lmstudio", &id] {
            let hydrated = hydrate(&db, fake_config(local_id, "")).await.unwrap();
            assert!(hydrated.api_key.is_empty());
        }
        assert_eq!(
            secrets::test_read_count(),
            0,
            "未登记引用的 provider 不得访问 Keychain"
        );
    }

    /// provider_list 仅用 SQLite 引用元数据标记 has_secret，不读取 Keychain。
    #[tokio::test]
    async fn list_marks_has_secret_without_reading_keychain() {
        let _guard = crate::config::secrets::test_lock();
        let db = test_db();
        let id = format!("probe-list-secret-{}", now_ms());
        let seed = migrated_conn();
        secrets::set_secret(&seed, PROVIDER_SCOPE, &id, "sk-list").ok();
        secrets::test_reset_read_count();
        let listed = list(&db).await.unwrap();
        assert_eq!(secrets::test_read_count(), 0, "provider_list 不得读取 Keychain");
        let entry = listed.iter().find(|p| p.id == "ollama").unwrap();
        assert!(!entry.has_secret, "本地未登记凭据的 provider has_secret 应为 false");
        let secret_ref = format!("provider/{id}");
        let id_for_db = id.clone();
        let cfg_raw = serde_json::to_string(&[fake_config(&id, "")]).unwrap();
        db::call(&db, move |c| {
            db::kv_set(c, PROVIDERS_KEY, &cfg_raw)?;
            c.execute(
                "INSERT INTO config_secrets(scope,key,secret_ref,hint,value_enc,updated_at) VALUES('provider',?1,?2,'','',1)",
                rusqlite::params![id_for_db, secret_ref],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        secrets::test_reset_read_count();
        let listed = list(&db).await.unwrap();
        assert_eq!(secrets::test_read_count(), 0, "provider_list 不得读取 Keychain");
        assert!(listed.iter().any(|p| p.id == id && p.has_secret), "已登记凭据的 provider 应标记 has_secret");
    }
}
