//! 终端模型库：列出本机模型、交互式选择、持久化 active_target，
//! 以及通过本地控制端点操作「已经在运行」的 ForU 服务。
//!
//! 这一层刻意不依赖 Tauri AppHandle：CLI 与 headless serve 都能用。

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;

use crate::commands::settings;
use crate::engine::manager::{EngineStatus, SwitchTarget};
use crate::error::{AppError, AppResult};
use crate::infra::{db, migrations, scanner, store};
use crate::state::AppPaths;
use crate::types::ModelRecord;

/// 打开与 GUI 共享的数据库，并确保表结构存在。
fn with_db<T>(f: impl FnOnce(&mut Connection) -> AppResult<T>) -> AppResult<T> {
    let paths = AppPaths::resolve_headless()?;
    let mut conn = db::open(&paths.db_path)?;
    migrations::run(&mut conn)?;
    f(&mut conn)
}

/// 当前生效的模型目录：设置页自定义路径优先，非法路径回退默认目录。
fn models_dir(conn: &Connection, default_dir: &Path) -> PathBuf {
    // 只读模型目录，不需要 API Key 明文。
    let configured = settings::load_config(conn).models_dir;
    if configured.trim().is_empty() {
        return default_dir.to_path_buf();
    }
    let path = PathBuf::from(&configured);
    if path.is_absolute() { path } else { default_dir.to_path_buf() }
}

/// 列出本机可用模型。库为空时自动扫一次模型目录，保证纯终端首次使用也有模型可选。
pub fn available() -> AppResult<Vec<ModelRecord>> {
    let paths = AppPaths::resolve_headless()?;
    with_db(|conn| {
        let dir = models_dir(conn, &paths.models_dir);
        let mut models = store::list_models(conn)?;
        if models.is_empty() {
            scanner::sync(conn, &dir)?;
            models = store::list_models(conn)?;
        }
        Ok(models)
    })
}

/// 读取当前持久化的切换目标（GUI / CLI 共用）。
pub fn current_target() -> AppResult<Option<SwitchTarget>> {
    with_db(|conn| {
        let Some(raw) = db::kv_get(conn, "active_target")? else {
            return Ok(None);
        };
        Ok(serde_json::from_str::<SwitchTarget>(&raw).ok())
    })
}

/// 持久化目标，供服务启动/首个请求时 `ensure_ready()` 自动加载。
pub fn persist_target(target: &SwitchTarget) -> AppResult<()> {
    let json = serde_json::to_string(target)?;
    with_db(|conn| {
        db::kv_set(conn, "active_model_id", &target.model_id)?;
        db::kv_set(conn, "active_target", &json)
    })
}

/// 构造与前端 `toTarget()` 完全一致的 SwitchTarget。
pub fn target_for(model: &ModelRecord) -> SwitchTarget {
    let source = if matches!(model.source.as_str(), "ollama" | "lmstudio") {
        model.source.clone()
    } else {
        "local".to_string()
    };
    let is_local = source == "local";
    SwitchTarget {
        model_id: model.id.clone(),
        source,
        path: if is_local { model.path.clone() } else { None },
        format: if is_local { Some(model.format.clone()) } else { None },
        size_bytes: if is_local { model.size_bytes.map(|v| v as u64) } else { None },
        params_b: if is_local { model.params_b } else { None },
        repo: if is_local { model.repo.clone() } else { None },
        provider: None,
        force_reload: None,
        ctx_override: None,
        launch: None,
    }
}

/// 纯函数：按序号（1 起）、完整 id 或名称匹配模型。
fn select<'a>(models: &'a [ModelRecord], selector: &str) -> Option<&'a ModelRecord> {
    if let Ok(index) = selector.parse::<usize>() {
        return models.get(index.checked_sub(1)?);
    }
    models
        .iter()
        .find(|m| m.id == selector)
        .or_else(|| models.iter().find(|m| m.name == selector))
}

fn size_label(bytes: Option<i64>) -> String {
    match bytes {
        Some(v) if v > 0 => format!("{:.1} GB", v as f64 / 1024.0 / 1024.0 / 1024.0),
        _ => "未知大小".into(),
    }
}

/// 按 id / 序号 / 名称 / 本地 gguf 路径解析模型。
pub fn resolve(selector: &str) -> AppResult<ModelRecord> {
    let models = available()?;
    if let Some(found) = select(&models, selector) {
        return Ok(found.clone());
    }

    // 支持直接给一个本地 .gguf 路径（先注册到模型库，再返回）。
    let path = Path::new(selector);
    if path.is_file() && path.extension().and_then(|e| e.to_str())
        == Some("gguf")
    {
        return with_db(|conn| scanner::register_single_file(conn, path, None));
    }

    Err(AppError::Config(format!(
        "找不到模型 `{selector}`。运行 `foru models` 查看可用模型，再用 `foru use <序号或模型ID>` 选择。"
    )))
}

/// `foru models`：打印本机模型库，标出当前目标。
pub fn print_models() -> AppResult<()> {
    let models = available()?;
    let active = current_target()?.map(|t| t.model_id);
    println!("本机可用模型：");
    if models.is_empty() {
        println!("  （无）请先在桌面端下载模型，或把 .gguf 放到 ~/.foru/models 后执行 `foru models`。");
        return Ok(());
    }
    for (index, model) in models.iter().enumerate() {
        let marker = if active.as_deref() == Some(model.id.as_str()) { "*" } else { " " };
        println!(
            " {}{:>2}) {:<48} {:>9}  {:<6} {}",
            marker,
            index + 1,
            model.id,
            size_label(model.size_bytes),
            model.quant.clone().unwrap_or_else(|| "-".into()),
            model.source
        );
    }
    println!("\n选择模型：foru use <序号或模型ID>   启动服务：foru serve --model <序号或模型ID>");
    Ok(())
}

/// 选择要使用的模型。
///
/// - 显式 `--model`：直接解析，不打扰用户；
/// - 未指定且有 TTY 且未传 `--yes`：给出编号菜单；
/// - 非交互（`--yes` / 管道 / 后台）：沿用当前目标，否则选第一个。
pub fn pick_interactive(explicit: Option<&str>, yes: bool) -> AppResult<ModelRecord> {
    if let Some(selector) = explicit {
        return resolve(selector);
    }

    let models = available()?;
    if models.is_empty() {
        return Err(AppError::Config(
            "本机还没有可用模型。请先在桌面端下载模型，或把 .gguf 放到 ~/.foru/models 后执行 `foru models`。".into(),
        ));
    }

    let active = current_target()?.map(|t| t.model_id);
    let default_index = active
        .as_ref()
        .and_then(|id| models.iter().position(|m| &m.id == id))
        .unwrap_or(0);

    if models.len() == 1 || yes || !io::stdin().is_terminal() {
        let chosen = models[default_index].clone();
        println!("使用模型：{}（可用 `foru use <模型ID>` 更换）", chosen.id);
        return Ok(chosen);
    }

    println!("\n请选择要使用的本地模型：");
    for (index, model) in models.iter().enumerate() {
        let marker = if index == default_index { "当前" } else { "    " };
        println!(
            "  {:>2}) {:<48} {:>9}  {:<6} {}",
            index + 1,
            model.id,
            size_label(model.size_bytes),
            model.quant.clone().unwrap_or_else(|| "-".into()),
            marker
        );
    }
    print!("\n输入序号 [1-{}，直接回车使用当前模型]：", models.len());
    io::stdout().flush()?;

    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let answer = line.trim();
    if answer.is_empty() {
        return Ok(models[default_index].clone());
    }
    if let Some(found) = select(&models, answer) {
        return Ok(found.clone());
    }
    resolve(answer)
}

/// 复用的阻塞 HTTP 客户端：避免每次状态轮询/切换都重建连接池与 TLS 上下文。
fn shared_client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(360))
            .build()
            .expect("创建本机 HTTP 客户端失败")
    })
}

/// `/health` 的轻量状态；CLI 用它做非阻塞轮询，避免 `/foru/ready` 长时间挂起。
#[derive(Debug, Deserialize)]
pub struct ServiceState {
    pub engine: String,
    #[serde(default)]
    pub model: Option<String>,
    /// 旧版服务没有这些字段，default 保证 CLI 不会被旧进程卡住。
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// 读取服务当前状态。/health 无需鉴权（服务只绑 127.0.0.1）。
pub fn service_state(port: u16) -> AppResult<ServiceState> {
    let response = shared_client()
        .get(format!("http://127.0.0.1:{port}/health"))
        .timeout(Duration::from_secs(5))
        .send()
        .map_err(|e| AppError::Engine(format!("无法读取本机服务状态: {e}")))?;
    if !response.status().is_success() {
        return Err(AppError::Engine(format!(
            "本机服务 /health 返回 HTTP {}",
            response.status()
        )));
    }
    response
        .json()
        .map_err(|e| AppError::Engine(format!("解析本机服务状态失败: {e}")))
}

/// 判断状态是否指向目标模型。旧版服务的 /health 没有 model_id，
/// 退化为按 model_name（通常是 gguf 文件名）匹配，避免误判成「模型不一致」。
fn state_matches(state: &ServiceState, expected: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    if let Some(id) = state.model_id.as_deref() {
        return id == expected;
    }
    let Some(name) = state.model.as_deref() else {
        return false;
    };
    if name == expected {
        return true;
    }
    let base = expected
        .rsplit(|c| c == '/' || c == ':')
        .next()
        .unwrap_or(expected);
    base.len() >= 4 && name.ends_with(base)
}

/// 等待模型真正就绪（最多 5 分钟），定期把引擎消息交给调用方展示。
pub fn wait_until_ready(
    port: u16,
    key: &str,
    expected_model_id: Option<&str>,
    on_tick: impl Fn(&str),
) -> AppResult<ServiceState> {
    let deadline = Instant::now() + Duration::from_secs(300);
    // /foru/ready 会阻塞直到加载完成；放到线程里执行，主线程继续轮询
    // /health 更新进度，同时保留它的「引擎 idle 时自动加载」语义。
    let (error_tx, error_rx) = std::sync::mpsc::channel::<AppError>();
    let mut trigger_started = false;
    loop {
        let state = service_state(port)?;
        if state.engine == "ready" && state_matches(&state, expected_model_id) {
            return Ok(state);
        }
        if state.engine == "error" {
            return Err(AppError::Engine(format!(
                "模型加载失败：{}",
                state.message.unwrap_or_else(|| "未知错误".into())
            )));
        }
        if !trigger_started && state.engine != "loading" && state.engine != "ready" {
            trigger_started = true;
            let (port, key, error_tx) = (port, key.to_string(), error_tx.clone());
            std::thread::spawn(move || {
                if let Err(err) = control_ready(port, &key) {
                    let _ = error_tx.send(err);
                }
            });
        }
        if let Ok(err) = error_rx.try_recv() {
            return Err(err);
        }
        if Instant::now() >= deadline {
            return Err(AppError::Engine(
                "等待模型加载超时（5 分钟）。请查看 ~/.foru/cli-serve.log。".into(),
            ));
        }
        let detail = state
            .message
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "正在准备模型…".into());
        on_tick(&detail);
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// 确保运行中的服务已加载目标模型：同模型直接返回，不同模型才切换。
/// 这样 `run` / `launch` / `use` 不会因为先等旧模型加载完再切换而白白浪费几十秒。
pub fn ensure_model(
    port: u16,
    key: &str,
    model_id: &str,
    target: &SwitchTarget,
    on_tick: impl Fn(&str),
) -> AppResult<ServiceState> {
    let current = service_state(port)?;
    if current.engine == "ready" && state_matches(&current, Some(model_id)) {
        return Ok(current);
    }
    if !state_matches(&current, Some(model_id)) && current.model.is_some() {
        on_tick("正在切换模型…");
        control_use(port, key, target)?;
    }
    wait_until_ready(port, key, Some(model_id), on_tick)
}

/// 调用运行中服务的控制端点（仅回环 + Bearer Key）。
fn post(port: u16, key: &str, path: &str, body: &Value) -> AppResult<Value> {
    let response = shared_client()
        .post(format!("http://127.0.0.1:{port}{path}"))
        .bearer_auth(key)
        .json(body)
        .send()?;
    let status = response.status();
    let text = response.text()?;
    let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        let message = value
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or(&text);
        return Err(AppError::Engine(message.to_string()));
    }
    Ok(value)
}

/// 旧版服务没有控制端点，给出可操作的提示而不是让用户对着 404 发呆。
fn control_error(err: AppError) -> AppError {
    let message = err.message();
    if message.contains("404") || message.contains("Not Found") {
        AppError::Engine(format!(
            "{message}。端口上的 ForU 服务可能是旧版本，请在它所在的终端按 Ctrl+C 停止后重新执行 `foru serve`。"
        ))
    } else {
        AppError::Engine(format!(
            "{message}。若服务刚启动失败，请查看 ~/.foru/cli-serve.log。"
        ))
    }
}

/// 让运行中的服务切换到指定模型并等待加载完成。
pub fn control_use(port: u16, key: &str, target: &SwitchTarget) -> AppResult<EngineStatus> {
    let body = serde_json::to_value(target)?;
    let value = post(port, key, "/foru/use", &body).map_err(control_error)?;
    Ok(serde_json::from_value(value)?)
}

/// 让运行中的服务确保模型已加载（不重复切换相同目标）。
pub fn control_ready(port: u16, key: &str) -> AppResult<EngineStatus> {
    let value = post(port, key, "/foru/ready", &Value::Null).map_err(control_error)?;
    Ok(serde_json::from_value(value)?)
}

/// 请求运行中的服务停止（同时卸载模型）。
pub fn control_stop(port: u16, key: &str) -> AppResult<Value> {
    post(port, key, "/foru/stop", &Value::Null).map_err(control_error)
}

/// 只卸载模型，保留 API 服务。
pub fn control_unload(port: u16, key: &str) -> AppResult<Value> {
    post(port, key, "/foru/unload", &Value::Null).map_err(control_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, name: &str, source: &str) -> ModelRecord {
        ModelRecord {
            id: id.into(),
            name: name.into(),
            source: source.into(),
            path: Some("/tmp/model.gguf".into()),
            quant: Some("Q4_K_M".into()),
            params_b: Some(7.0),
            format: "gguf".into(),
            size_bytes: Some(4_000_000_000),
            sha256: None,
            added_at: 1,
            has_projector: false,
            repo: None,
            origin_url: None,
        }
    }

    #[test]
    fn select_supports_index_id_and_name() {
        let models = vec![record("local:one", "一号", "local"), record("local:two", "二号", "local")];
        assert_eq!(select(&models, "1").unwrap().id, "local:one");
        assert_eq!(select(&models, "2").unwrap().id, "local:two");
        assert_eq!(select(&models, "local:two").unwrap().id, "local:two");
        assert_eq!(select(&models, "二号").unwrap().id, "local:two");
        assert!(select(&models, "0").is_none());
        assert!(select(&models, "3").is_none());
        assert!(select(&models, "missing").is_none());
    }

    #[test]
    fn target_for_keeps_local_fields_and_external_source() {
        let local = target_for(&record("local:one", "一号", "download"));
        assert_eq!(local.source, "local");
        assert_eq!(local.path.as_deref(), Some("/tmp/model.gguf"));
        assert_eq!(local.format.as_deref(), Some("gguf"));

        let external = target_for(&record("qwen:7b", "qwen", "ollama"));
        assert_eq!(external.source, "ollama");
        assert_eq!(external.path, None);
        assert_eq!(external.format, None);
    }
}
