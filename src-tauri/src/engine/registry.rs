//! 后端注册表：可下载模型目录、推荐规则、sidecar 二进制解析（M2.4）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::Instant;

use serde::Serialize;
use tauri::ipc::Channel;

use crate::constants::{
    LLAMACPP_DEFAULT_TAG, LLAMACPP_MIN_QWEN4_BUILD, MLX_VLM_VERSION, MISTRALRS_VERSION,
    ONNX_GENAI_VERSION, RUNTIME_PROBE_TIMEOUT_SECS, RUNTIME_VERSION_CHECK_TIMEOUT_SECS,
};
use crate::error::{AppError, AppResult};
use crate::platform::HardwareProfile;
use crate::types::{RuntimeConfig, RuntimeInstallEvent, RuntimeVersionOption};

pub const RUNTIME_CONFIG_KEY: &str = "runtime.config";

static RUNTIME_CONFIG: std::sync::OnceLock<RwLock<RuntimeConfig>> = std::sync::OnceLock::new();

/// 运行时配置的内存副本。加载模型时（manager）会读它，避免每次都查库。
pub fn runtime_config() -> &'static RwLock<RuntimeConfig> {
    RUNTIME_CONFIG.get_or_init(|| RwLock::new(RuntimeConfig::default()))
}

pub fn set_runtime_config(config: RuntimeConfig) {
    if let Ok(mut guard) = runtime_config().write() {
        *guard = config;
    }
}

/// 运行时版本/体积快照。
///
/// 「运行时中心」页打开时会对全部 5 个运行时做版本探测：Python 运行时要起
/// `python -c "import importlib.metadata..."` 子进程，体积还要递归 stat 整个
/// venv（数千个文件）。这些结果只有「安装/升级运行时」之后才会变，因此缓存在
/// 进程内存里，避免每次开页都重算一遍。
#[derive(Debug, Clone, Default)]
pub struct RuntimeProbe {
    /// 已安装版本号；未安装或探测失败为空串。
    pub version: String,
    /// 运行时体积（字节）；未安装为 0。
    pub size_bytes: u64,
    /// Python 运行时的 venv 解释器版本（形如 "3.11"），非 Python 运行时为空串。
    pub python_version: String,
    /// 外部服务的安装方式（homebrew | standalone | unknown），其余运行时为空串。
    pub install_method: String,
}

/// 探测缓存。键为运行时 id —— 进程内数据目录唯一（AppState 启动时解析一次），
/// 所以同一个 id 只可能对应一份运行时。
static RUNTIME_PROBE_CACHE: std::sync::OnceLock<Mutex<HashMap<String, RuntimeProbe>>> =
    std::sync::OnceLock::new();

fn probe_cache() -> &'static Mutex<HashMap<String, RuntimeProbe>> {
    RUNTIME_PROBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 失效运行时探测缓存。
///
/// 失效条件：安装 / 升级运行时（含 venv 重建）前后调用一次，因为此时版本号与
/// venv 体积都可能已经变了。除此之外不需要别的失效点——缓存只存在于进程内，
/// 应用重启自然清空；用户手动 pip 升级属于外部行为，由 `ensure_*` 的实时比对兜底。
pub fn invalidate_runtime_probe(id: &str) {
    if let Ok(mut cache) = probe_cache().lock() {
        cache.remove(id);
    }
}

/// 从 KV 读取配置；字段缺省由 serde default 兜底，兼容旧版本。
pub fn load_runtime_config(conn: &rusqlite::Connection) -> RuntimeConfig {
    crate::infra::db::kv_get(conn, RUNTIME_CONFIG_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<RuntimeConfig>(&raw).ok())
        .unwrap_or_default()
}

/// pip 安装参数：默认 auto 同时给官方与清华源，国内外都可用。
///
/// 若用户配置了 GitHub 下载代理，说明当前网络访问海外站点不通畅；此时 auto
/// 把清华源放主源、官方源放备源，避免 pip 先在官方源上耗满超时，界面长时间
/// 停在「正在安装」却看不到任何反馈（与 llama.cpp 代理优先的策略一致）。
fn pip_index_args(config: &RuntimeConfig) -> Vec<String> {
    let official = "https://pypi.org/simple";
    let tsinghua = "https://pypi.tuna.tsinghua.edu.cn/simple";
    let prefer_domestic = !config.github_proxy.trim().is_empty();
    match config.pip_index.as_str() {
        "official" => vec!["--index-url".into(), official.into()],
        "tsinghua" => vec!["--index-url".into(), tsinghua.into()],
        "aliyun" => vec![
            "--index-url".into(),
            "https://mirrors.aliyun.com/pypi/simple/".into(),
        ],
        "custom" if !config.pip_custom.trim().is_empty() => {
            vec!["--index-url".into(), config.pip_custom.trim().to_string()]
        }
        // auto：未配代理时官方优先；配了代理时国内镜像优先，两边都保留兜底。
        _ if prefer_domestic => vec![
            "--index-url".into(),
            tsinghua.into(),
            "--extra-index-url".into(),
            official.into(),
        ],
        _ => vec![
            "--index-url".into(),
            official.into(),
            "--extra-index-url".into(),
            tsinghua.into(),
        ],
    }
}

/// 判断「版本锁定」输入框里填的是不是 pip 直接引用（URL / VCS），
/// 而不是普通的 PyPI 版本号。普通数字版本要拼成 `mlx-lm==x.y.z`；
/// 直接引用必须原样传给 pip，否则会拼出非法 spec。
fn is_pip_direct_reference(value: &str) -> bool {
    let v = value.trim();
    let lower = v.to_ascii_lowercase();
    // git+https:// / git+ssh:// / https://github.com/... / mlx-lm @ git+...
    lower.starts_with("git+")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.contains(" @ git+")
        || lower.contains(" @ https://")
}

/// 内置 GitHub 兜底代理：只用于 github.com 链接，不代理其它站点。
/// gh-proxy.com 官方文档使用完整 `https://github.com/...`；ghproxy.net 使用
/// 去掉 scheme 的旧格式。两者都保留，国内网络不必手动试错。
const FALLBACK_GITHUB_PROXIES: &[&str] = &["https://gh-proxy.com", "https://ghproxy.net"];

/// 按某个代理前缀生成候选 URL。不同公共网关的重写规则并不一致：
/// - gh-proxy.com / gh-proxy.org：文档要求 `{prefix}/https://github.com/...`
/// - ghproxy.net：只认 `{prefix}/github.com/...`
/// - 自定义代理：两种都试，按「完整 URL → 去掉 scheme」顺序。
fn proxied_github_urls(url: &str, proxy: &str) -> Vec<String> {
    let prefix = proxy.trim().trim_end_matches('/');
    if prefix.is_empty()
        || (!url.starts_with("https://github.com/") && !url.starts_with("http://github.com/"))
    {
        return Vec::new();
    }
    let full = format!("{prefix}/{url}");
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let legacy = format!("{prefix}/{without_scheme}");
    let lower = prefix.to_ascii_lowercase();
    if lower.contains("ghproxy.net") {
        vec![legacy]
    } else {
        vec![full, legacy]
    }
}

/// GitHub 直链 + 代理候选（去重）。
///
/// - 配置了代理：代理候选优先（显式配置意味着直连不通），内置兜底代理次之，直连最后；
/// - 未配置代理：直连优先，失败后自动回退内置代理。
/// 这样国内环境不会因为某一家网关改了 URL 规则就永久 404。
fn github_download_urls(url: &str, proxy: &str) -> Vec<String> {
    let configured = proxy.trim().trim_end_matches('/');
    let mut urls = Vec::new();
    if configured.is_empty() {
        urls.push(url.to_string());
    } else {
        urls.extend(proxied_github_urls(url, configured));
    }
    for fallback in FALLBACK_GITHUB_PROXIES {
        if !configured.eq_ignore_ascii_case(fallback) {
            urls.extend(proxied_github_urls(url, fallback));
        }
    }
    if !configured.is_empty() {
        urls.push(url.to_string());
    }
    let mut seen = std::collections::HashSet::new();
    urls.retain(|candidate| seen.insert(candidate.clone()));
    urls
}

fn http_client() -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(RUNTIME_PROBE_TIMEOUT_SECS))
        .timeout(std::time::Duration::from_secs(180))
        .user_agent(crate::constants::USER_AGENT)
        .build()
        .map_err(|e| AppError::Http(format!("HTTP 客户端初始化失败: {e}")))
}

/// 安装时写入的版本标记路径。与 llama.cpp 的 version.txt 同一思路：
/// 子进程版本探测失败时（动态库/沙箱/venv 异常）仍能显示刚装下去的版本。
fn version_marker_path(id: &str, data_dir: &Path) -> PathBuf {
    let sub = match id {
        "llamacpp" => "llama",
        "mlx" => "mlx",
        "mlx-vlm" => "mlx-vlm",
        "mistralrs" => "mistralrs",
        "onnx" => "onnx",
        _ => id,
    };
    data_dir.join("runtime").join(sub).join("version.txt")
}

fn write_version_marker(id: &str, data_dir: &Path, version: &str) {
    let version = version.trim();
    if version.is_empty() {
        return;
    }
    let path = version_marker_path(id, data_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = std::fs::write(&path, version.as_bytes()) {
        log::warn!("写入 {id} 版本标记失败: {error}");
    }
}

pub fn runtime_installed_version_marker(id: &str, data_dir: &Path) -> String {
    std::fs::read_to_string(version_marker_path(id, data_dir))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// 把 pip 的一段输出归一成单行提示，并尽量读出百分比。
/// pip 进度条用 `\r` 刷新，read_line 会把多次刷新塞进同一行，所以要拆开取最后一段。
fn pip_line(text: &str) -> (String, Option<f64>) {
    let last = text.split('\r').last().unwrap_or(text).trim();
    let percent = last
        .split_whitespace()
        .rev()
        .find_map(|word| word.strip_suffix('%').and_then(|v| v.parse::<f64>().ok()));
    (last.chars().take(160).collect(), percent)
}

/// 读取 pip 的一个输出流（stdout 或 stderr），把真实日志推给前端并留末尾若干行。
fn spawn_pip_reader<S>(
    stream: S,
    tail: std::sync::Arc<tokio::sync::Mutex<std::collections::VecDeque<String>>>,
    runtime_id: String,
    channel: Option<tauri::ipc::Channel<RuntimeInstallEvent>>,
) -> tokio::task::JoinHandle<()>
where
    S: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut reader = BufReader::new(stream);
        let mut raw = String::new();
        let mut last_emit = Instant::now();
        while reader.read_line(&mut raw).await.unwrap_or(0) > 0 {
            let (text, percent) = pip_line(&raw);
            raw.clear();
            if text.is_empty() {
                continue;
            }
            {
                let mut lines = tail.lock().await;
                if lines.len() >= 30 {
                    lines.pop_front();
                }
                lines.push_back(text.clone());
            }
            // 关键行（下载/安装/错误/完成）必报；进度行按 200ms 节流。
            let important = text.contains("Downloading")
                || text.contains("Installing")
                || text.contains("Successfully")
                || text.contains("ERROR")
                || text.contains("error");
            if important || last_emit.elapsed().as_millis() >= 200 {
                last_emit = Instant::now();
                if let Some(channel) = &channel {
                    let _ = channel.send(RuntimeInstallEvent::Progress {
                        runtime_id: runtime_id.clone(),
                        phase: "install".into(),
                        received: 0,
                        total: 0,
                        percent: percent.unwrap_or(0.0),
                        speed_bps: 0.0,
                        message: text,
                    });
                }
            }
        }
    })
}

/// 流式执行 pip 并把真实输出推给前端，替代「点了安装只有一个静止转圈」。
/// 输出同时保留末尾若干行用于失败详情；单条安装设置硬超时，避免网络异常时永久卡住。
async fn run_pip_streaming(
    python: &Path,
    args: &[&str],
    label: &str,
    runtime_id: &str,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<()> {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    // spawn 的任务要求 'static，把 Channel 克隆成 owned 值传进去。
    let channel = on_event.cloned();
    let mut child = tokio::process::Command::new(python)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| AppError::Engine(format!("安装 {label} 失败: {e}")))?;
    let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
    let mut readers = Vec::new();
    if let Some(stream) = child.stdout.take() {
        readers.push(spawn_pip_reader(
            stream,
            Arc::clone(&tail),
            runtime_id.to_string(),
            channel.clone(),
        ));
    }
    if let Some(stream) = child.stderr.take() {
        readers.push(spawn_pip_reader(
            stream,
            Arc::clone(&tail),
            runtime_id.to_string(),
            channel.clone(),
        ));
    }

    let status = match tokio::time::timeout(std::time::Duration::from_secs(900), child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => return Err(AppError::Engine(format!("等待 {label} 安装失败: {e}"))),
        Err(_) => {
            // 超时必须真正杀掉 pip 子进程，否则它会在后台继续占住 venv/网络。
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(AppError::Engine(format!(
                "安装 {label} 超过 15 分钟仍无结果，已终止。请检查 pip 源设置与网络后重试"
            )));
        }
    };
    for reader in readers {
        let _ = reader.await;
    }
    if !status.success() {
        let lines: Vec<String> = tail.lock().await.iter().cloned().collect();
        let message: Vec<String> = lines.iter().rev().take(12).cloned().collect();
        return Err(AppError::Engine(format!(
            "安装 {label} 失败：\n{}",
            if message.is_empty() {
                format!("{label} 未输出错误详情，请检查源设置与网络后重试")
            } else {
                message.into_iter().rev().collect::<Vec<_>>().join("\n")
            }
        )));
    }
    Ok(())
}

/// 判定 Ollama 的安装方式。
/// Homebrew 安装的 CLI 不含 `ollama update` 子命令（即便版本已到 0.40.x），
/// 必须走 `brew update && brew upgrade ollama`，不能误报「CLI 版本过旧」。
fn ollama_install_method_from_path(bin: Option<&Path>) -> Option<&'static str> {
    let path = bin?;
    let text = path.to_string_lossy().to_lowercase();
    if text.contains("homebrew") || text.contains("/cellar/") {
        return Some("homebrew");
    }
    if text.contains("ollama.app") || text.contains("/.ollama/") {
        return Some("standalone");
    }
    None
}

pub fn ollama_install_method(bin: Option<&Path>, data_dir: &Path) -> String {
    if let Some(method) = ollama_install_method_from_path(bin) {
        return method.into();
    }
    if let Some(brew) = resolve_binary(&["brew"], data_dir) {
        let listed = run_version(&brew, &["list", "--versions", "ollama"]);
        let mut parts = listed.split_whitespace();
        if parts.next() == Some("ollama")
            && parts
                .next()
                .is_some_and(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit()))
        {
            return "homebrew".into();
        }
    }
    if bin.is_some() {
        return "standalone".into();
    }
    "unknown".into()
}

/// 执行一条外部服务更新命令，把 stdout/stderr 实时推到安装事件通道。
async fn run_external_update_cmd(
    program: &Path,
    args: &[&str],
    label: &str,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<()> {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    let mut child = tokio::process::Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| AppError::Engine(format!("执行 {label} 失败: {e}")))?;
    let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
    let mut readers = Vec::new();
    if let Some(stream) = child.stdout.take() {
        readers.push(spawn_pip_reader(
            stream,
            Arc::clone(&tail),
            "ollama".to_string(),
            on_event.cloned(),
        ));
    }
    if let Some(stream) = child.stderr.take() {
        readers.push(spawn_pip_reader(
            stream,
            Arc::clone(&tail),
            "ollama".to_string(),
            on_event.cloned(),
        ));
    }
    let status = match tokio::time::timeout(std::time::Duration::from_secs(900), child.wait()).await
    {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => return Err(AppError::Engine(format!("等待 {label} 失败: {e}"))),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(AppError::Engine(format!(
                "{label} 超过 15 分钟仍无结果，已终止"
            )));
        }
    };
    for reader in readers {
        let _ = reader.await;
    }
    if !status.success() {
        let lines: Vec<String> = tail.lock().await.iter().rev().take(8).cloned().collect();
        let detail = if lines.is_empty() {
            format!("{label} 未输出错误详情，请检查网络或权限后重试")
        } else {
            lines.join("\n")
        };
        return Err(AppError::Engine(format!("{label} 失败：\n{detail}")));
    }
    Ok(())
}

/// 从 `brew services list` 输出判断 ollama 是否由 Homebrew 托管且已启动。
fn brew_service_started(list: &str) -> bool {
    list.lines().any(|line| {
        let mut parts = line.split_whitespace();
        parts.next() == Some("ollama") && parts.next() == Some("started")
    })
}

/// 读取运行中 Ollama 服务的 `/api/version`，读不到返回 None。
async fn ollama_service_version(client: &reqwest::Client) -> Option<String> {
    let json = client
        .get("http://127.0.0.1:11434/api/version")
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
        .ok()?
        .json::<serde_json::Value>()
        .await
        .ok()?;
    let version = json.get("version")?.as_str()?.trim().to_string();
    (!version.is_empty()).then_some(version)
}

/// 轮询 `/api/version`，直到与本机 CLI 版本对齐或超时。
async fn wait_for_ollama_version(
    client: &reqwest::Client,
    expected: &str,
    tries: usize,
) -> Option<String> {
    for _ in 0..tries {
        if let Some(version) = ollama_service_version(client).await {
            if version == expected {
                return Some(version);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    None
}

/// 升级后自动重启运行中的 Ollama 服务，让新二进制立即生效。
///
/// 背景：`brew upgrade ollama` / `ollama update` 只替换磁盘上的可执行文件，
/// 已在运行的 `ollama serve` 仍是旧进程，`/api/version` 会继续回报旧版本，
/// 用户必须手动重启服务才能在界面看到新版本。这里自动按安装方式重启并等待
/// 服务版本与本机 CLI 版本对齐；返回 `Ok(Some(version))` 表示已完成对齐。
/// 服务未运行或本机 CLI 版本未知时返回 `Ok(None)`（下次启动自然使用新版本）。
pub async fn restart_ollama_service(
    client: &reqwest::Client,
    data_dir: &Path,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<Option<String>> {
    let emit = |message: String| {
        if let Some(channel) = on_event {
            let _ = channel.send(RuntimeInstallEvent::Starting {
                runtime_id: "ollama".into(),
                version: String::new(),
                message,
            });
        }
    };
    let cli_version = runtime_version("ollama", data_dir);
    if cli_version.is_empty() {
        return Ok(None);
    }
    let Some(old_version) = ollama_service_version(client).await else {
        return Ok(None);
    };
    if old_version == cli_version {
        return Ok(None);
    }
    emit(format!("正在重启 Ollama 服务以启用 {cli_version} …"));

    // 先探测 Homebrew / launchd 托管方式，优先用系统服务管理器重启，
    // 保持进程归属与开机自启配置不变。
    let dir = data_dir.to_path_buf();
    let managed_plan: Option<(String, PathBuf, Vec<String>)> =
        tokio::task::spawn_blocking(move || {
            let brew = resolve_binary(&["brew"], &dir);
            let method = ollama_install_method(runtime_path("ollama", &dir).as_deref(), &dir);
            if method == "homebrew" {
                if let Some(brew) = &brew {
                    let listed = run_version(brew, &["services", "list"]);
                    if brew_service_started(&listed) {
                        return Some((
                            "Homebrew 重启 Ollama 服务".into(),
                            brew.clone(),
                            vec!["services".into(), "restart".into(), "ollama".into()],
                        ));
                    }
                }
                if let Some(home) = std::env::var_os("HOME") {
                    let plist = std::path::Path::new(&home)
                        .join("Library/LaunchAgents/homebrew.mxcl.ollama.plist");
                    if plist.is_file() {
                        let uid = run_version(Path::new("/usr/bin/id"), &["-u"]);
                        let uid = uid.trim();
                        if !uid.is_empty() {
                            return Some((
                                "launchd 重启 Ollama 服务".into(),
                                PathBuf::from("/bin/launchctl"),
                                vec!["kickstart".into(), "-k".into(), format!("gui/{uid}/homebrew.mxcl.ollama")],
                            ));
                        }
                    }
                }
            }
            None
        })
        .await
        .unwrap_or(None);

    // 第一优先：Homebrew / launchd 托管重启，保持进程归属与开机自启配置不变。
    // 只有接口版本真正对齐才算成功；否则继续走直接重启兜底。
    if let Some((label, program, args)) = managed_plan {
        emit(format!("正在{label} …"));
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        if run_external_update_cmd(&program, &arg_refs, &label, None)
            .await
            .is_ok()
        {
            if let Some(version) = wait_for_ollama_version(client, &cli_version, 20).await {
                emit(format!("Ollama 服务已重启，当前运行 {version}"));
                return Ok(Some(version));
            }
        }
        emit(format!("{label} 未使新版本生效，尝试直接重启服务进程 …"));
    }

    // 兜底：停掉旧进程；若 launchd 会自动拉起则直接复用，否则分离式启动新二进制。
    let bin = runtime_path("ollama", data_dir);
    tokio::task::spawn_blocking(move || {
        crate::engine::services::terminate_external("ollama");
        std::thread::sleep(std::time::Duration::from_millis(800));
        if let Some(bin) = bin {
            #[cfg(unix)]
            {
                let _ = std::process::Command::new("nohup")
                    .arg(&bin)
                    .arg("serve")
                    .env("PATH", crate::engine::services::augmented_path())
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const DETACHED_PROCESS: u32 = 0x0000_0008;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
                let _ = std::process::Command::new(&bin)
                    .arg("serve")
                    .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                    .env("PATH", crate::engine::services::augmented_path())
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
            }
        }
    })
    .await
    .ok();

    if let Some(version) = wait_for_ollama_version(client, &cli_version, 30).await {
        emit(format!("Ollama 服务已重启，当前运行 {version}"));
        return Ok(Some(version));
    }
    Err(AppError::Engine(format!(
        "已尝试自动重启 Ollama 服务，但接口仍回报旧版本 {old_version}（本机 CLI 为 {cli_version}）。请在终端执行 `brew services restart ollama` 后点「重新探测」。"
    )))
}

/// 更新 Ollama 外部服务本体。
///
/// 策略按安装方式排列，逐级兜底：
///   Homebrew → `brew update`（刷新 tap）→ `brew upgrade ollama` → `ollama update`（若支持）→ 手动命令/官网
///   独立安装 → `ollama update`（若支持）→ `brew upgrade ollama`（若由 brew 安装）→ 手动命令/官网
/// 每步都把真实输出推送到界面，失败时保留最后一条真实错误与可执行的兜底命令。
/// 升级成功后会自动重启运行中的服务，避免界面仍显示旧版本。
pub async fn update_ollama(
    client: &reqwest::Client,
    data_dir: &Path,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<()> {
    let dir = data_dir.to_path_buf();
    let (bin, brew, method, supports_update, brew_has_ollama) =
        tokio::task::spawn_blocking(move || {
            let bin = runtime_path("ollama", &dir);
            let brew = resolve_binary(&["brew"], &dir);
            let method = ollama_install_method(bin.as_deref(), &dir);
            let supports_update = bin.as_ref().is_some_and(|b| {
                let help = run_version(b, &["update", "--help"]).to_lowercase();
                !help.contains("unknown command")
                    && !help.contains("unknown subcommand")
                    && !help.contains("unrecognized")
            });
            let brew_has_ollama = brew.as_ref().is_some_and(|b| {
                let listed = run_version(b, &["list", "--versions", "ollama"]);
                listed.split_whitespace().next() == Some("ollama")
            });
            (bin, brew, method, supports_update, brew_has_ollama)
        })
        .await
        .unwrap_or((None, None, "unknown".into(), false, false));

    let mut attempts: Vec<(String, PathBuf, Vec<String>)> = Vec::new();
    if method == "homebrew" {
        if let Some(brew) = &brew {
            attempts.push((
                "Homebrew 刷新索引".into(),
                brew.clone(),
                vec!["update".into()],
            ));
            attempts.push((
                "Homebrew 升级 Ollama".into(),
                brew.clone(),
                vec!["upgrade".into(), "ollama".into()],
            ));
        }
    }
    if supports_update {
        if let Some(bin) = &bin {
            attempts.push((
                "Ollama 自带更新".into(),
                bin.clone(),
                vec!["update".into()],
            ));
        }
    }
    if method != "homebrew" && brew_has_ollama {
        if let Some(brew) = &brew {
            attempts.push((
                "Homebrew 升级 Ollama".into(),
                brew.clone(),
                vec!["upgrade".into(), "ollama".into()],
            ));
        }
    }
    if attempts.is_empty() {
        return Err(AppError::Engine(match method.as_str() {
            "homebrew" => "检测到 Homebrew 安装，但未找到 brew 命令。请执行 /opt/homebrew/bin/brew update && /opt/homebrew/bin/brew upgrade ollama，或从 https://ollama.com/download 下载安装。".into(),
            _ => "未在 PATH 或常见安装位置找到可用的 Ollama 更新方式，请从 https://ollama.com/download 下载安装最新版。".into(),
        }));
    }

    invalidate_runtime_probe("ollama");
    let mut errors: Vec<String> = Vec::new();
    for (label, program, args) in &attempts {
        if let Some(channel) = on_event {
            let _ = channel.send(RuntimeInstallEvent::Starting {
                runtime_id: "ollama".into(),
                version: "最新".into(),
                message: format!("正在{label} …"),
            });
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match run_external_update_cmd(program, &arg_refs, label, on_event).await {
            Ok(()) => {
                // 刷新索引只更新 tap，还需继续执行 upgrade。
                if label == "Homebrew 刷新索引" {
                    continue;
                }
                invalidate_runtime_probe("ollama");
                restart_ollama_service(client, data_dir, on_event).await?;
                return Ok(());
            }
            Err(error) => {
                errors.push(error.to_string());
                // tap 刷新失败不阻断 upgrade：本地缓存可能已足以升级。
                if label == "Homebrew 刷新索引" {
                    continue;
                }
            }
        }
    }
    invalidate_runtime_probe("ollama");
    let detail = errors
        .last()
        .cloned()
        .unwrap_or_else(|| "未知错误".into());
    let manual = if method == "homebrew" {
        "可手动执行：brew update && brew upgrade ollama；升级后应用会自动重启 Ollama 服务使新版本生效，也可从 https://ollama.com/download 下载安装。"
    } else {
        "可前往 https://ollama.com/download 下载安装最新版，或执行 brew install ollama 改用 Homebrew 管理。"
    };
    Err(AppError::Engine(format!(
        "自动更新未成功：\n{detail}\n\n{manual}"
    )))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub file: String,
    pub size_gb: f64,
    pub quant: String,
    pub params_b: f64,
    pub description: String,
    pub tier_gb: f64,
    pub expected_sha256: Option<String>,
}

pub fn catalog() -> Vec<CatalogModel> {
    vec![
        CatalogModel {
            id: "qwen2.5-1.5b-q4".into(),
            name: "Qwen2.5 1.5B Instruct".into(),
            repo: "bartowski/Qwen2.5-1.5B-Instruct-GGUF".into(),
            file: "Qwen2.5-1.5B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 0.99,
            quant: "Q4_K_M".into(),
            params_b: 1.5,
            description: "轻量快速，适合 8GB 内存机器日常问答".into(),
            tier_gb: 1.0,
            expected_sha256: None,
        },
        CatalogModel {
            id: "qwen2.5-7b-q4".into(),
            name: "Qwen2.5 7B Instruct".into(),
            repo: "bartowski/Qwen2.5-7B-Instruct-GGUF".into(),
            file: "Qwen2.5-7B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 4.68,
            quant: "Q4_K_M".into(),
            params_b: 7.0,
            description: "综合体验与体积的最佳平衡，推荐首选".into(),
            tier_gb: 4.7,
            expected_sha256: None,
        },
        CatalogModel {
            id: "llama3.1-8b-q4".into(),
            name: "Llama 3.1 8B Instruct".into(),
            repo: "bartowski/Meta-Llama-3.1-8B-Instruct-GGUF".into(),
            file: "Meta-Llama-3.1-8B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 4.92,
            quant: "Q4_K_M".into(),
            params_b: 8.0,
            description: "英文写作与通用任务表现稳定".into(),
            tier_gb: 4.7,
            expected_sha256: None,
        },
        CatalogModel {
            id: "qwen2.5-14b-q4".into(),
            name: "Qwen2.5 14B Instruct".into(),
            repo: "bartowski/Qwen2.5-14B-Instruct-GGUF".into(),
            file: "Qwen2.5-14B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 8.99,
            quant: "Q4_K_M".into(),
            params_b: 14.0,
            description: "更强的推理与长文能力，适合 24GB+ 内存".into(),
            tier_gb: 8.5,
            expected_sha256: None,
        },
        CatalogModel {
            id: "qwen2.5-32b-q4".into(),
            name: "Qwen2.5 32B Instruct".into(),
            repo: "bartowski/Qwen2.5-32B-Instruct-GGUF".into(),
            file: "Qwen2.5-32B-Instruct-Q4_K_M.gguf".into(),
            size_gb: 19.85,
            quant: "Q4_K_M".into(),
            params_b: 32.0,
            description: "本地旗舰体验，需要 48GB 以上统一内存".into(),
            tier_gb: 14.5,
            expected_sha256: None,
        },
    ]
}

pub fn recommend(profile: &HardwareProfile) -> CatalogModel {
    let usable_gb = profile.usable_memory_bytes as f64 / 1024.0 / 1024.0 / 1024.0;
    let mut choice = catalog()[0].clone();
    for item in catalog() {
        if item.size_gb * 1.3 <= usable_gb * 0.9 {
            choice = item;
        }
    }
    choice
}

/// 应用内置资源根目录（由 AppState 初始化时设置）。
/// dev 模式 = src-tauri/，打包模式 = Contents/Resources/。
static RESOURCE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_resource_dir(path: PathBuf) {
    let _ = RESOURCE_DIR.set(path);
}

fn resource_dir() -> Option<&'static Path> {
    RESOURCE_DIR.get().map(|p| p.as_path())
}

/// 生成内置运行时的候选路径。Tauri 在 macOS 上会把 `bundle.resources` 的
/// `resources/engine` 原样放到 `Contents/Resources/resources/engine`，
/// 因此 release 与 dev 的层级不同，这里统一列出，避免漏掉任一种布局。
fn bundled_candidates(root: Option<&Path>, exe_dir: Option<&Path>, subdir: &str, name: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = root {
        // dev: resource_dir = src-tauri/
        candidates.push(root.join("resources/engine").join(subdir).join(name));
        // 若 Tauri 未来改写成扁平布局，也兼容。
        candidates.push(root.join("engine").join(subdir).join(name));
    }
    if let Some(exe_dir) = exe_dir {
        // dev 模式：Tauri 把 bundle.resources 复制到 target/<profile>/resources/engine/，
        // 而 resource_dir() 在 dev 下可能返回 Err（set_resource_dir 未被调用）。
        // 缺这条候选时 dev 会误报「未找到 llama-server」，必须每次打包才能测。
        candidates.push(exe_dir.join("resources/engine").join(subdir).join(name));
        candidates.push(exe_dir.join("engine").join(subdir).join(name));
        candidates.push(exe_dir.join("../Resources/engine").join(subdir).join(name));
        // 实际 release 布局：Contents/Resources/resources/engine/
        candidates.push(exe_dir.join("../Resources/resources/engine").join(subdir).join(name));
    }
    candidates
}

/// 应用内置资源中的任意路径（相对 `engine/`），兼容 dev / release 两种布局。
fn bundled_runtime_candidates(relative: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = resource_dir() {
        candidates.push(root.join("resources/engine").join(relative));
        candidates.push(root.join("engine").join(relative));
    }
    for exe_dir in current_exe_dirs() {
        candidates.push(exe_dir.join("resources/engine").join(relative));
        candidates.push(exe_dir.join("engine").join(relative));
        candidates.push(exe_dir.join("../Resources/engine").join(relative));
        candidates.push(exe_dir.join("../Resources/resources/engine").join(relative));
    }
    candidates
}

fn bundled_runtime_file(relative: &str) -> Option<PathBuf> {
    bundled_runtime_candidates(relative)
        .into_iter()
        .find(|path| path.is_file())
}

fn bundled_runtime_dir(relative: &str) -> Option<PathBuf> {
    bundled_runtime_candidates(relative)
        .into_iter()
        .find(|path| path.is_dir())
}

/// 内置 MLX 独立 Python（不是 venv）；用户更新过的本地副本优先在调用处处理。
fn bundled_mlx_python() -> Option<PathBuf> {
    bundled_runtime_file("mlx/python/bin/python")
}

/// 内置运行时版本标记：llama 直接读构建号，MLX 读 key=value 清单。
fn bundled_runtime_version(id: &str) -> String {
    let relative = match id {
        "llamacpp" => "llama/version.txt",
        "mlx" => "mlx/version.txt",
        "mlx-vlm" => "mlx/version.txt",
        _ => return String::new(),
    };
    let Some(path) = bundled_runtime_file(relative) else {
        return String::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    if id == "llamacpp" {
        return text.trim().to_string();
    }
    let key = if id == "mlx" { "mlx-lm" } else { "mlx-vlm" };
    text.lines()
        .find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name.trim() == key).then(|| value.trim().to_string())
        })
        .unwrap_or_default()
}

/// 递归复制内置 MLX runtime 到用户目录，供「更新」使用。
/// 内置的是可重定位的独立 Python，整目录复制到 runtime/mlx-venv 后即可
/// 直接 pip 升级；沿用旧目录名，避免已有软链和版本标记失效。
fn seed_mlx_runtime_from_bundle(data_dir: &Path) -> AppResult<()> {
    let local_venv = data_dir.join("runtime/mlx-venv");
    if venv_python(&local_venv).is_file() {
        return Ok(());
    }
    let Some(bundle) = bundled_runtime_dir("mlx") else {
        return Ok(());
    };
    copy_dir_recursive(&bundle.join("python"), &local_venv)?;
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> AppResult<()> {
    std::fs::create_dir_all(dst)
        .map_err(|e| AppError::Engine(format!("创建运行时目录失败: {e}")))?;
    for entry in std::fs::read_dir(src)
        .map_err(|e| AppError::Engine(format!("读取内置运行时失败: {e}")))?
    {
        let entry = entry.map_err(|e| AppError::Engine(format!("读取内置运行时失败: {e}")))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ty = entry
            .file_type()
            .map_err(|e| AppError::Engine(format!("读取运行时文件类型失败: {e}")))?;
        if ty.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if ty.is_symlink() {
            #[cfg(unix)]
            {
                let target = std::fs::read_link(&from)
                    .map_err(|e| AppError::Engine(format!("读取运行时软链失败: {e}")))?;
                let _ = std::fs::remove_file(&to);
                std::os::unix::fs::symlink(target, &to)
                    .map_err(|e| AppError::Engine(format!("复制运行时软链失败: {e}")))?;
            }
            #[cfg(not(unix))]
            {
                let _ = std::fs::copy(&from, &to);
            }
        } else if ty.is_file() {
            std::fs::copy(&from, &to)
                .map_err(|e| AppError::Engine(format!("复制运行时文件失败: {e}")))?;
        }
    }
    Ok(())
}

/// 解析可执行文件：环境变量 → 应用内置资源 → 应用数据目录 → Homebrew → PATH。
///
/// 内置资源目录（打包后由 bundle.resources 放入）：
/// - macOS: ForU.app/Contents/Resources/resources/engine/llama/
/// - 开发模式: 项目 src-tauri/resources/engine/llama/
/// llama-server 用 @rpath 依赖同目录的 dylib，因此必须整体打包、就地运行。
pub fn resolve_binary(names: &[&str], data_dir: &Path) -> Option<PathBuf> {
    for name in names {
        let env_key = format!("LOCAL_LLM_{}", name.to_ascii_uppercase().replace(['-', '.'], "_"));
        if let Ok(value) = std::env::var(&env_key) {
            let path = PathBuf::from(value);
            if path.exists() {
                return Some(path);
            }
        }
        let mut candidates = Vec::new();

        // llama-server 的 @rpath dylib 必须与其同目录，故放入 engine/llama/ 子目录。
        let bundled_subdir = if name.contains("llama") {
            "llama"
        } else if name.contains("mistral") {
            "mistralrs"
        } else {
            "mlx"
        };
        // 应用内「一键安装/升级」的版本放在内置之前：用户在运行时中心升级后必须真正
        // 用上新二进制，否则会出现「显示已升级、实际仍跑内置旧版」的错觉。dylib 同目录
        // 一起安装，@rpath 才能解析。注意这只对 llama.cpp 生效，避免影响其它运行时。
        if name.contains("llama") {
            let user_installed = data_dir.join("runtime/llama").join(name);
            if user_installed.is_file() {
                return Some(user_installed);
            }
        }
        candidates.extend(bundled_candidates(resource_dir(), None, bundled_subdir, name));
        // 兜底：可执行文件同目录及其 Resources/（release 与 dev target 目录均适用）。
        // macOS 上 current_exe() 返回的是启动路径；若通过 ~/.local/bin/foru 软链
        // 启动，资源实际在真实二进制旁边，因此软链目录与 canonical 目录都要找。
        for exe_dir in current_exe_dirs() {
            candidates.extend(bundled_candidates(None, Some(&exe_dir), bundled_subdir, name));
        }
        // 原有候选：应用数据目录（用户自装 / MLX 自动安装）→ 系统路径。
        candidates.push(data_dir.join("runtime").join(name));
        candidates.push(PathBuf::from("/opt/homebrew/bin").join(name));
        candidates.push(PathBuf::from("/usr/local/bin").join(name));
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".local/bin").join(name));
        }
        for candidate in candidates {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        if let Some(path) = which(name) {
            return Some(path);
        }
    }
    None
}

fn which(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 当前可执行文件所在目录列表：原始启动目录 + 解析软链后的真实目录。
/// macOS `current_exe()` 不会解析软链；`~/.local/bin/foru` 这种安装方式会让
/// 资源查找落在 `~/.local/bin` 而漏掉真实二进制旁的 `resources/engine`。
fn current_exe_dirs() -> Vec<PathBuf> {
    match std::env::current_exe() {
        Ok(exe) => exe_dirs_for(&exe),
        Err(_) => Vec::new(),
    }
}

fn exe_dirs_for(exe: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = exe.parent() {
        dirs.push(parent.to_path_buf());
    }
    if let Ok(canonical) = std::fs::canonicalize(exe) {
        if let Some(parent) = canonical.parent() {
            let real = parent.to_path_buf();
            if !dirs.contains(&real) {
                dirs.push(real);
            }
        }
    }
    dirs
}

pub fn llama_server_binary(data_dir: &Path) -> Option<PathBuf> {
    let found = resolve_binary(&["llama-server"], data_dir);
    log::info!(
        "llama-server 查找: resource_dir={:?}, 结果={:?}",
        resource_dir(),
        found
    );
    found
}

pub fn mlx_server_binary(data_dir: &Path) -> Option<PathBuf> {
    // 用户在运行时中心更新过的版本必须优先，否则会一直跑内置旧版。
    let local = data_dir.join("runtime/mlx-venv/bin/mlx_lm.server");
    if local.is_file() {
        return Some(local);
    }
    if let Some(bundled) = bundled_runtime_file("mlx/python/bin/mlx_lm.server") {
        return Some(bundled);
    }
    resolve_binary(&["mlx_lm.server"], data_dir).or_else(|| {
        // 开发环境的本地 venv 兜底（uv / pip 安装的 mlx-lm）。
        let cwd = std::env::current_dir().ok()?;
        for candidate in [
            cwd.join(".venv-mlx/bin/mlx_lm.server"),
            cwd.join(".venv/bin/mlx_lm.server"),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    })
}

/// mlx-vlm 与 mlx-lm 共用 venv：本地更新优先，其次内置，最后 PATH。
pub fn mlx_vlm_server_binary(data_dir: &Path) -> Option<PathBuf> {
    let local = venv_mlx_vlm_server(data_dir);
    if local.is_file() {
        return Some(local);
    }
    if let Some(bundled) = bundled_runtime_file("mlx/python/bin/mlx_vlm.server") {
        return Some(bundled);
    }
    resolve_binary(&["mlx_vlm.server"], data_dir)
}

/// 当前实际使用的 MLX venv Python：本地更新版优先，否则内置版。
fn active_mlx_python(data_dir: &Path) -> PathBuf {
    let local = venv_python(&data_dir.join("runtime/mlx-venv"));
    if local.is_file() {
        return local;
    }
    bundled_mlx_python().unwrap_or(local)
}

/// 读取解释器的 (major, minor)。用于判断既有 venv 是否满足新包要求。
fn python_version(program: &Path) -> Option<(u32, u32)> {
    let output = std::process::Command::new(program)
        .args(["-c", "import sys; print(sys.version_info[0], sys.version_info[1])"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace();
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// 候选解释器：版本化优先，其次 PATH / Homebrew 的 python3，最后系统 python3。
/// 同一路径只保留一次。
fn python_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_file() && !out.contains(&p) {
            out.push(p);
        }
    };
    for name in ["python3.13", "python3.12", "python3.11", "python3.10", "python3"] {
        if let Some(p) = which(name) {
            push(p);
        }
        for base in ["/opt/homebrew/bin", "/usr/local/bin"] {
            push(PathBuf::from(base).join(name));
        }
    }
    push(PathBuf::from("/opt/homebrew/bin/python3"));
    push(PathBuf::from("/usr/local/bin/python3"));
    push(PathBuf::from("/usr/bin/python3"));
    out
}

/// 找一个可用且带 venv、且版本不低于 min 的 Python 解释器。
/// 旧逻辑只看 `-m venv --help`，会把 macOS 自带的 Python 3.9 当成可用解释器，
/// 导致 mlx-lm 0.30+（要求 >=3.11）永远装不上。
fn python_with_venv_min(min: (u32, u32)) -> Option<PathBuf> {
    python_candidates().into_iter().find(|p| {
        if !python_version(p).map(|v| v >= min).unwrap_or(false) {
            return false;
        }
        std::process::Command::new(p)
            .args(["-m", "venv", "--help"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// 取子进程输出末尾几行作为错误详情；pip 的 "No matching distribution"
/// 等关键信息通常就在最后两行，此前用 `.status()` 把它们全丢了。
fn output_tail(output: &std::process::Output) -> String {
    let bytes = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let lines: Vec<String> = String::from_utf8_lossy(bytes)
        .lines()
        .map(|line| line.trim().chars().take(240).collect())
        .filter(|line: &String| !line.is_empty())
        .collect();
    let start = lines.len().saturating_sub(12);
    lines[start..].join("\n")
}

/// venv 内的 Python 解释器路径（跨平台）。
fn venv_python(venv_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        venv_dir.join("Scripts/python.exe")
    } else {
        venv_dir.join("bin/python")
    }
}

/// 确保 venv 里能通过 `python -m pip` 调用 pip。
///
/// uv 创建的 venv 默认没有 pip（既没有 `bin/pip`，也没有 pip 模块），
/// 直接执行 `bin/pip` 会得到 "No such file or directory (os error 2)"。
/// 这里统一走 `python -m pip`，缺失时用标准库 ensurepip 引导。
/// 同步调用，必须在 spawn_blocking 里执行。
fn ensure_pip(python: &Path, label: &str) -> AppResult<()> {
    let pip_ready = || {
        std::process::Command::new(python)
            .args(["-m", "pip", "--version"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    if pip_ready() {
        return Ok(());
    }
    log::info!("{label} venv 缺少 pip，尝试 ensurepip 引导: {:?}", python);
    let output = std::process::Command::new(python)
        .args(["-m", "ensurepip", "--upgrade"])
        .output()
        .map_err(|e| AppError::Engine(format!("引导 pip 失败: {e}")))?;
    if !output.status.success() || !pip_ready() {
        let detail = output_tail(&output);
        return Err(AppError::Engine(format!(
            "{label} venv 缺少可用的 pip，ensurepip 引导也失败：\n{}",
            if detail.is_empty() {
                "请安装带 ensurepip 的 Python 后重试".to_string()
            } else {
                detail
            }
        )));
    }
    Ok(())
}

/// 内置运行时是独立 Python，带 EXTERNALLY-MANAGED 标记；pip 升级时必须显式放行。
/// 真正的 venv 没有这个标记，不加参数，兼容旧版 pip。
fn pip_break_system_packages_needed(data_dir: &Path) -> bool {
    let root = data_dir.join("runtime/mlx-venv");
    let Ok(entries) = std::fs::read_dir(root.join("lib")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_type().map(|ty| ty.is_dir()).unwrap_or(false)
            && entry.path().join("EXTERNALLY-MANAGED").is_file()
    })
}

/// 确保 venv 存在且 Python 版本满足要求；不满足时重建（保留同一路径，
/// 所以 runtime 根目录下的 mlx_lm.server symlink 无需改动）。
fn ensure_venv(
    data_dir: &Path,
    venv_dir: &Path,
    min: (u32, u32),
    label: &str,
) -> AppResult<PathBuf> {
    let python = venv_python(venv_dir);
    if venv_dir.is_dir() {
        let compatible = python_version(&python).map(|v| v >= min).unwrap_or(false);
        if compatible {
            ensure_pip(&python, label)?;
            return Ok(python);
        }
        match python_version(&python) {
            Some((major, minor)) => log::info!(
                "{label} 现有 venv 使用 Python {major}.{minor}，低于要求的 {}.{}，将重建 venv",
                min.0,
                min.1
            ),
            None => log::warn!("{label} 现有 venv 缺少可用 Python，将重建 venv"),
        }
        std::fs::remove_dir_all(venv_dir)
            .map_err(|e| AppError::Engine(format!("清理旧 {label} venv 失败: {e}")))?;
    }
    let base = python_with_venv_min(min).ok_or_else(|| {
        AppError::Engine(format!(
            "自动安装 {label} 需要 Python {}.{} 或更新版本（含 venv）。请先安装较新的 Python",
            min.0, min.1
        ))
    })?;
    std::fs::create_dir_all(data_dir.join("runtime"))
        .map_err(|e| AppError::Engine(format!("创建运行时目录失败: {e}")))?;
    let output = std::process::Command::new(&base)
        .args(["-m", "venv"])
        .arg(venv_dir)
        .output()
        .map_err(|e| AppError::Engine(format!("创建 Python venv 失败: {e}")))?;
    if !output.status.success() {
        return Err(AppError::Engine(format!(
            "创建 Python venv 失败：\n{}",
            output_tail(&output)
        )));
    }
    ensure_pip(&python, label)?;
    Ok(python)
}

/// MLX runtime 安装/升级。version 为空表示跟最新版；force=true 时强制 --upgrade。
/// pip 源由运行时中心配置决定（auto 时官方 + 清华双源）。
///
/// pip 安装要跑 1~3 分钟，是典型的阻塞重活：venv 准备阶段（建目录、起 python
/// 子进程校验版本、必要时重建 venv）整体放进 `spawn_blocking`，pip 本身改用
/// `tokio::process` 以便 await（可被取消），两种情况都不会再冻结 tokio worker。
pub async fn install_mlx(
    data_dir: &Path,
    version: Option<&str>,
    force: bool,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<PathBuf> {
    let pip_args = runtime_config()
        .read()
        .map(|c| pip_index_args(&c))
        .unwrap_or_else(|_| pip_index_args(&RuntimeConfig::default()));

    let runtime_dir = data_dir.join("runtime");
    let venv_dir = runtime_dir.join("mlx-venv");
    let server = venv_dir.join("bin/mlx_lm.server");

    // 准备阶段全是同步重活，放阻塞线程池执行，避免占住 tokio worker 线程。
    let prepared = tokio::task::spawn_blocking({
        let data_dir = data_dir.to_path_buf();
        let runtime_dir = runtime_dir.clone();
        let venv_dir = venv_dir.clone();
        move || -> AppResult<Option<PathBuf>> {
            std::fs::create_dir_all(&runtime_dir)
                .map_err(|e| AppError::Engine(format!("创建运行时目录失败: {e}")))?;
            // 用户点击更新时，若本地还没有 venv，先从内置 runtime 复制一份，
            // 之后 pip 只升级变化的包，不再重新下载整个 Python 环境。
            seed_mlx_runtime_from_bundle(&data_dir)?;
            if !force {
                if let Some(path) = mlx_server_binary(&data_dir) {
                    return Ok(Some(path));
                }
            }
            // 接下来可能要重建 venv，缓存里的版本与体积随即失效。
            invalidate_runtime_probe("mlx");
            // mlx-lm 0.30+ 要求 Python >= 3.11；旧的 3.9 venv 会让 pip 找不到候选版本。
            ensure_venv(&data_dir, &venv_dir, (3, 11), "MLX")?;
            Ok(None)
        }
    })
    .await
    .map_err(|e| AppError::Engine(format!("准备 MLX venv 任务失败: {e}")))??;

    if let Some(path) = prepared {
        return Ok(path);
    }

    let spec = match version.map(str::trim).filter(|v| !v.is_empty()) {
        // 允许在「版本锁定」里直接填 GitHub 分支/仓库，用于安装尚未发版的新架构支持
        // （如 mlx-lm 上游 PR 中的 minicpm5_moe）。这类地址必须原样交给 pip，
        // 不能拼成 `mlx-lm==<地址>`。accept 三种写法：
        //   git+https://github.com/...          完整 pip VCS URL
        //   https://github.com/...@branch       pip 也能识别的 https VCS 简写
        //   mlx-lm @ git+https://...            PEP 508 direct reference
        Some(v) if is_pip_direct_reference(v) => v.to_string(),
        Some(v) => format!("mlx-lm=={v}"),
        None => "mlx-lm".to_string(),
    };
    // uv 创建的 venv 没有 bin/pip，统一用 `python -m pip`（ensure_venv 已引导 pip）。
    let python = venv_python(&venv_dir);
    let mut args: Vec<&str> = vec!["-m", "pip", "install", "--disable-pip-version-check"];
    if pip_break_system_packages_needed(data_dir) {
        args.push("--break-system-packages");
    }
    if force {
        args.push("--upgrade");
    }
    args.extend(pip_args.iter().map(String::as_str));
    args.push(&spec);
    log::info!("安装/升级 mlx-lm: {:?}", args);
    run_pip_streaming(&python, &args, "mlx-lm", "mlx", on_event).await?;
    // pip 装完（哪怕是装到一半失败）后版本与体积都可能变了，缓存必须失效。
    invalidate_runtime_probe("mlx");
    if !server.is_file() {
        return Err(AppError::Engine(
            "安装 mlx-lm 成功但未找到 mlx_lm.server，请检查 venv 是否完整".into(),
        ));
    }
    let installed = runtime_version_live("mlx", data_dir).await;
    let marker = if installed.is_empty() {
        version.unwrap_or_default().to_string()
    } else {
        installed
    };
    write_version_marker("mlx", data_dir, &marker);

    let link = runtime_dir.join("mlx_lm.server");
    #[cfg(unix)]
    if !link.exists() {
        let _ = std::os::unix::fs::symlink(&server, &link);
    }
    log::info!("MLX runtime 安装完成: {:?}", server);
    Ok(server)
}

/// 确保 MLX runtime 可用：缺失时自动安装；若运行时中心锁定了版本且不一致，则升级。
/// pip 源与版本都取自运行时中心配置。
pub async fn ensure_mlx_runtime(data_dir: &Path) -> AppResult<PathBuf> {
    let version = runtime_config()
        .read()
        .ok()
        .map(|c| c.mlx_version.trim().to_string())
        .unwrap_or_default();
    let installed = mlx_server_binary(data_dir);
    if let Some(path) = installed {
        // 版本比对必须用实时值：缓存可能落后于用户在应用外手动 pip 升级的结果。
        if version.is_empty() || runtime_version_live("mlx", data_dir).await == version {
            return Ok(path);
        }
        log::info!("MLX 已安装版本与运行时中心锁定版本不一致，开始升级到 {version}");
        return install_mlx(data_dir, Some(&version), true, None).await;
    }
    install_mlx(data_dir, Some(&version), false, None).await
}

/// 自带 venv 里的 mlx_vlm.server（不经 PATH 查找，保证版本可控）。
pub fn venv_mlx_vlm_server(data_dir: &Path) -> PathBuf {
    let venv = data_dir.join("runtime/mlx-venv");
    if cfg!(windows) {
        venv.join("Scripts/mlx_vlm.server.exe")
    } else {
        venv.join("bin/mlx_vlm.server")
    }
}

/// 读取自带 venv 内已安装的 mlx-vlm 版本；读不到返回空串。
///
/// 必须用实时值：用户在应用外手动 pip 升级过、或应用启动前缓存了旧版本，
/// 都会让「只判断二进制是否存在」的旧逻辑跳过升级，导致新架构加载失败。
async fn mlx_vlm_installed_version(data_dir: &Path) -> String {
    let python = active_mlx_python(data_dir);
    if !python.is_file() {
        return String::new();
    }
    tokio::task::spawn_blocking(move || {
        run_version(
            &python,
            &[
                "-c",
                "import importlib.metadata as m; print(m.version('mlx-vlm'))",
            ],
        )
    })
    .await
    .unwrap_or_default()
}

/// 版本比较：installed 是否 >= required。按数字段逐段比较，忽略后缀（rc1 等）。
fn version_at_least(installed: &str, required: &str) -> bool {
    let parse = |value: &str| -> Vec<u64> {
        value
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse::<u64>().ok())
            .collect()
    };
    let installed = parse(installed);
    let required = parse(required);
    for index in 0..installed.len().max(required.len()) {
        let left = installed.get(index).copied().unwrap_or(0);
        let right = required.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    true
}

/// 安装/升级 mlx-vlm 到自带 venv。version 为空表示跟最新版。
///
/// 与 mlx-lm 共用同一个 venv：pip 装 mlx-vlm 时若拉高了 mlx-lm 的下限，
/// 会顺带升级 mlx-lm，两个后端始终在同一套依赖里。
pub async fn install_mlx_vlm(
    data_dir: &Path,
    version: &str,
    force: bool,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<PathBuf> {
    let pip_args = runtime_config()
        .read()
        .map(|c| pip_index_args(&c))
        .unwrap_or_else(|_| pip_index_args(&RuntimeConfig::default()));
    let runtime_dir = data_dir.join("runtime");
    let venv_dir = runtime_dir.join("mlx-venv");
    let server = venv_dir.join("bin/mlx_vlm.server");
    // 视觉模型可能先于文本模型加载：这里直接准备 venv + pip，不再要求
    // 「先加载一次文本模型」。ensure_venv 对已兼容的 venv 只是快速校验。
    let data_dir_owned = data_dir.to_path_buf();
    let venv_dir_owned = venv_dir.clone();
    let python = tokio::task::spawn_blocking(move || {
        seed_mlx_runtime_from_bundle(&data_dir_owned)?;
        ensure_venv(&data_dir_owned, &venv_dir_owned, (3, 11), "MLX")
    })
    .await
    .map_err(|e| AppError::Engine(format!("准备 MLX venv 任务失败: {e}")))??;
    let spec = match version.trim() {
        // 允许在「版本锁定」里直接填 GitHub 分支/仓库，用于安装尚未发版的架构支持。
        // 这类地址必须原样交给 pip，不能拼成 `mlx-vlm==<地址>`。
        v if is_pip_direct_reference(v) => v.to_string(),
        v if v.is_empty() => "mlx-vlm".to_string(),
        v => format!("mlx-vlm=={v}"),
    };
    let mut args: Vec<&str> = vec!["-m", "pip", "install", "--disable-pip-version-check"];
    if pip_break_system_packages_needed(data_dir) {
        args.push("--break-system-packages");
    }
    if force {
        args.push("--upgrade");
    }
    args.extend(pip_args.iter().map(String::as_str));
    args.push(&spec);
    log::info!("安装/升级 mlx-vlm: {:?}", args);
    run_pip_streaming(&python, &args, "mlx-vlm", "mlx-vlm", on_event).await?;
    // pip 装完（哪怕是装到一半失败）后版本与体积都可能变了，缓存必须失效。
    // mlx-vlm 与 mlx-lm 共用同一个 venv：pip 可能顺带动了 mlx-lm，两个都要清。
    invalidate_runtime_probe("mlx-vlm");
    invalidate_runtime_probe("mlx");
    if !server.is_file() {
        return Err(AppError::Engine(
            "安装 mlx-vlm 成功但未找到 mlx_vlm.server，请检查 venv 是否完整".into(),
        ));
    }
    let installed = runtime_version_live("mlx-vlm", data_dir).await;
    let marker = if installed.is_empty() && !is_pip_direct_reference(version) {
        version.to_string()
    } else {
        installed
    };
    write_version_marker("mlx-vlm", data_dir, &marker);

    let link = runtime_dir.join("mlx_vlm.server");
    #[cfg(unix)]
    if !link.exists() {
        let _ = std::os::unix::fs::symlink(&server, &link);
    }
    Ok(server)
}

/// 确保 mlx-vlm 运行时可用：缺失时安装，版本低于要求时升级。
///
/// 版本下限是硬要求（`MLX_VLM_VERSION`）：MiniCPM5 MoE 这类新架构的实现
/// 只在 mlx-vlm 0.8.4+ 里，旧版本即使能启动服务也会在加载权重时找不到
/// `mlx_vlm.models.minicpm5_moe` 而失败。运行时中心里锁定的版本只在不低于
/// 该下限时才生效（GitHub 分支地址则原样交给 pip）。
pub async fn ensure_mlx_vlm_runtime(data_dir: &Path) -> AppResult<PathBuf> {
    let pinned = runtime_config()
        .read()
        .ok()
        .map(|c| c.mlx_vlm_version.trim().to_string())
        .unwrap_or_default();
    let required = resolve_required_mlx_vlm_version(&pinned);
    let installed = mlx_vlm_installed_version(data_dir).await;
    let server = mlx_vlm_server_binary(data_dir);
    if !installed.is_empty() && version_at_least(&installed, &required) {
        if let Some(server) = server {
            return Ok(server);
        }
    }
    if !installed.is_empty() && !version_at_least(&installed, &required) {
        log::info!("mlx-vlm 已安装 {installed}，低于所需 {required}，开始升级");
    }
    install_mlx_vlm(data_dir, &required, !installed.is_empty(), None).await
}

/// 实际要求的 mlx-vlm 版本：用户锁定版本与硬下限取更高者。
///
/// 锁定值可以是 GitHub 分支地址（pip direct reference），此时不做版本比较，
/// 原样透传给 pip——上游尚未发版的新架构支持只能这样装。
fn resolve_required_mlx_vlm_version(pinned: &str) -> String {
    let pinned = pinned.trim();
    if pinned.is_empty() {
        return MLX_VLM_VERSION.to_string();
    }
    if is_pip_direct_reference(pinned) {
        return pinned.to_string();
    }
    if version_at_least(pinned, MLX_VLM_VERSION) {
        pinned.to_string()
    } else {
        MLX_VLM_VERSION.to_string()
    }
}

pub fn mistralrs_binary(data_dir: &Path) -> Option<PathBuf> {
    resolve_binary(&["mistralrs", "mistralrs-server"], data_dir).or_else(|| {
        let local = data_dir.join("runtime/mistralrs/mistralrs");
        local.is_file().then_some(local)
    })
}

/// 根据平台选择 mistral.rs 官方 release 二进制包。
fn mistralrs_asset() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mistralrs-metal-aarch64-apple-darwin.tar.gz"),
        ("macos", "x86_64") => Some("mistralrs-metal-x86_64-apple-darwin.tar.gz"),
        ("linux", "x86_64") => Some("mistralrs-cpu-x86_64-unknown-linux-gnu.tar.gz"),
        ("linux", "aarch64") => Some("mistralrs-cpu-aarch64-unknown-linux-gnu.tar.gz"),
        _ => None,
    }
}

/// llama.cpp 官方 release 压缩包后缀（平台相关）。
fn llamacpp_asset_ext() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64" | "x86_64") => Some("tar.gz"),
        ("linux", "x86_64" | "aarch64") => Some("tar.gz"),
        ("windows", "x86_64") => Some("zip"),
        _ => None,
    }
}

/// llama.cpp 官方 release 平台标识，与 prepare-engines.sh 命名保持一致。
fn llamacpp_platform_tag() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("macos-arm64"),
        ("macos", "x86_64") => Some("macos-x64"),
        ("linux", "x86_64") => Some("ubuntu-x64"),
        ("linux", "aarch64") => Some("ubuntu-arm64"),
        ("windows", "x86_64") => Some("win-cpu-x64"),
        _ => None,
    }
}

/// 由 tag 拼出 llama.cpp 官方 release 资源名：llama-b12728-bin-macos-arm64.tar.gz。
fn llamacpp_asset(tag: &str) -> Option<String> {
    let platform = llamacpp_platform_tag()?;
    let ext = llamacpp_asset_ext()?;
    Some(format!("llama-{tag}-bin-{platform}.{ext}"))
}

/// GitHub latest 可能是没有预编译资产的源码标记（如 v1.1.1），不能拿去拼
/// `llama-<tag>-bin-<平台>`，否则一键升级永远 404。只接受 >= 最低可用构建的
/// `bNNNN`，其余回退到已验证基线。
fn installable_llamacpp_tag(tag: &str) -> String {
    let tag = tag.trim();
    let build = tag
        .strip_prefix('b')
        .or_else(|| tag.strip_prefix('B'))
        .and_then(|digits| digits.parse::<u64>().ok());
    match build {
        Some(value) if value >= LLAMACPP_MIN_QWEN4_BUILD => format!("b{value}"),
        _ => LLAMACPP_DEFAULT_TAG.to_string(),
    }
}

/// 规范化用户填写的 llama.cpp 版本号：接受 `b12728` / `12728`，统一成 `b12728`。
fn normalize_llamacpp_tag(version: Option<&str>) -> String {
    let raw = version
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(LLAMACPP_DEFAULT_TAG);
    let digits = raw.strip_prefix('b').or_else(|| raw.strip_prefix('B')).unwrap_or(raw);
    if digits.is_empty() {
        LLAMACPP_DEFAULT_TAG.to_string()
    } else {
        format!("b{digits}")
    }
}

/// 安装/升级 mistral.rs：从 GitHub Release 拉预编译包，直连失败可走代理镜像。
/// version 形如 `v0.9.5`；留空使用默认固定版本。
pub async fn install_mistralrs(
    data_dir: &Path,
    version: Option<&str>,
    force: bool,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<PathBuf> {
    let asset = mistralrs_asset().ok_or_else(|| {
        AppError::Engine(
            "当前平台暂无 mistral.rs 预编译包，请按 https://mistral.rs 的指引手动安装".into(),
        )
    })?;
    let tag = version
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .unwrap_or(MISTRALRS_VERSION);
    let url = format!(
        "https://github.com/EricLBuehler/mistral.rs/releases/download/{tag}/{asset}"
    );
    let proxy = runtime_config()
        .read()
        .ok()
        .map(|c| c.github_proxy.clone())
        .unwrap_or_default();
    let urls = github_download_urls(&url, &proxy);

    let install_dir = data_dir.join("runtime").join("mistralrs");
    let binary = install_dir.join("mistralrs");
    let archive = install_dir.join(asset);
    if binary.is_file() && !force {
        return Ok(binary);
    }
    std::fs::create_dir_all(&install_dir)
        .map_err(|e| AppError::Engine(format!("创建 mistral.rs 运行时目录失败: {e}")))?;

    let client = http_client()?;
    let mut last_error = String::new();
    let mut bytes: Option<Vec<u8>> = None;
    // 与 llama.cpp 一致：逐块下载并推进度，代理配置时代理优先。
    for candidate in &urls {
        log::info!("下载 mistral.rs: {candidate}");
        match client.get(candidate).send().await {
            Ok(resp) if resp.status().is_success() => {
                let total = resp.content_length().unwrap_or(0);
                let started = Instant::now();
                let mut last_emit = Instant::now();
                let mut received = 0u64;
                let mut buffer: Vec<u8> = Vec::with_capacity(total.min(64 * 1024 * 1024) as usize);
                let mut stream = resp.bytes_stream();
                let mut stream_error = None;
                while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
                    match chunk {
                        Ok(part) => {
                            received += part.len() as u64;
                            buffer.extend_from_slice(&part);
                            if last_emit.elapsed().as_millis() >= 150 {
                                last_emit = Instant::now();
                                let elapsed = started.elapsed().as_secs_f64();
                                if let Some(channel) = on_event {
                                    let _ = channel.send(RuntimeInstallEvent::Progress {
                                        runtime_id: "mistralrs".into(),
                                        phase: "download".into(),
                                        received,
                                        total,
                                        percent: if total > 0 {
                                            (received as f64 / total as f64 * 100.0).min(100.0)
                                        } else {
                                            0.0
                                        },
                                        speed_bps: if elapsed > 0.0 {
                                            received as f64 / elapsed
                                        } else {
                                            0.0
                                        },
                                        message: String::new(),
                                    });
                                }
                            }
                        }
                        Err(e) => {
                            stream_error = Some(e.to_string());
                            break;
                        }
                    }
                }
                if let Some(e) = stream_error {
                    last_error = format!("读取安装包失败: {e}");
                    continue;
                }
                if buffer.is_empty() {
                    last_error = "下载内容为空".into();
                    continue;
                }
                bytes = Some(buffer);
                break;
            }
            Ok(resp) => last_error = format!("HTTP {}", resp.status()),
            Err(e) => last_error = e.to_string(),
        }
    }
    let bytes = bytes.ok_or_else(|| {
        AppError::Engine(format!(
            "下载 mistral.rs 失败（已尝试 {} 个直连/代理端点，最后错误: {last_error}）。可在运行时中心配置 GitHub 代理后重试",
            urls.len()
        ))
    })?;
    std::fs::write(&archive, &bytes)
        .map_err(|e| AppError::Engine(format!("写入 mistral.rs 安装包失败: {e}")))?;
    if let Some(channel) = on_event {
        let _ = channel.send(RuntimeInstallEvent::Progress {
            runtime_id: "mistralrs".into(),
            phase: "extract".into(),
            received: 0,
            total: 0,
            percent: 0.0,
            speed_bps: 0.0,
            message: String::new(),
        });
    }

    // 解压是同步子进程，放阻塞线程池，避免占住 tokio worker 线程。
    let status = tokio::task::spawn_blocking({
        let archive = archive.clone();
        let install_dir = install_dir.clone();
        move || {
            std::process::Command::new("tar")
                .arg("-xzf")
                .arg(&archive)
                .current_dir(&install_dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .status()
        }
    })
    .await
    .map_err(|e| AppError::Engine(format!("解压 mistral.rs 任务失败: {e}")))?
    .map_err(|e| AppError::Engine(format!("解压 mistral.rs 失败: {e}")))?;
    // 解压后二进制版本与体积都变了，缓存必须失效。
    invalidate_runtime_probe("mistralrs");
    if !status.success() {
        return Err(AppError::Engine(
            "解压 mistral.rs 失败，请检查下载是否完整后重试".into(),
        ));
    }
    if !binary.is_file() {
        return Err(AppError::Engine(
            "mistral.rs 安装包中未找到 mistralrs 可执行文件".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755));
    }
    let _ = std::fs::remove_file(&archive);
    let installed = runtime_version_live("mistralrs", data_dir).await;
    let marker_version = if installed.is_empty() {
        tag.to_string()
    } else {
        installed
    };
    write_version_marker("mistralrs", data_dir, &marker_version);
    log::info!("mistral.rs 安装完成: {:?}", binary);
    Ok(binary)
}

/// 把 llama.cpp 官方包里的 llama-server 与全部动态库复制到目标目录。
///
/// macOS / Linux 包解压后是 `llama-bXXXX/` 目录，内含 `llama-server` 与一堆
/// `@rpath` dylib；Windows zip 里是 `llama-server.exe` + `*.dll`。两类都必须
/// 整体同目录拷贝，否则 llama-server 启动即因找不到动态库退出。
/// 返回真正的可执行文件路径。此函数是同步 IO，由调用方放进 spawn_blocking。
fn copy_llamacpp_bundle(extract_dir: &Path, install_dir: &Path) -> AppResult<PathBuf> {
    // 官方 release 包把文件放在 llama-bXXXX/ 子目录里；也兼容直接摊平的包。
    let mut source_root = extract_dir.to_path_buf();
    if let Ok(entries) = std::fs::read_dir(extract_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("llama-"))
            {
                source_root = path;
                break;
            }
        }
    }
    let exe_name = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
    let src_exe = source_root.join(exe_name);
    if !src_exe.is_file() {
        return Err(AppError::Engine(format!(
            "llama.cpp 安装包中未找到 {exe_name}（解压目录: {:?}）",
            source_root
        )));
    }
    std::fs::create_dir_all(install_dir)
        .map_err(|e| AppError::Engine(format!("创建 llama.cpp 运行时目录失败: {e}")))?;
    // 先清理旧版动态库，避免升级后新旧 dylib 混在同一目录导致加载错版本。
    if let Ok(entries) = std::fs::read_dir(install_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_lib = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".dylib") || n.ends_with(".dll"));
            if is_lib {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    let dst_exe = install_dir.join(exe_name);
    std::fs::copy(&src_exe, &dst_exe)
        .map_err(|e| AppError::Engine(format!("复制 llama-server 失败: {e}")))?;
    let mut copied_libs = 0usize;
    if let Ok(entries) = std::fs::read_dir(&source_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let is_lib = name.ends_with(".dylib") || name.ends_with(".dll");
            if is_lib && path.is_file() {
                std::fs::copy(&path, install_dir.join(name))
                    .map_err(|e| AppError::Engine(format!("复制依赖库 {name} 失败: {e}")))?;
                copied_libs += 1;
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dst_exe, std::fs::Permissions::from_mode(0o755));
    }
    log::info!(
        "llama.cpp 安装完成: {:?}（复制 {} 个依赖库）",
        dst_exe,
        copied_libs
    );
    Ok(dst_exe)
}

/// 应用内一键安装/升级 llama.cpp：从 GitHub Release 拉官方预编译包，直连失败走代理。
/// version 形如 `b12728` 或 `12728`；留空使用内置基线版本。安装到
/// `data_dir/runtime/llama/`，优先级高于随应用内置的副本（见 resolve_binary）。
/// 带进度事件的安装：把下载拆成流式，逐块回报字节数/速度；解压阶段单独上报。
/// `on_event` 传 None 时静默安装（供运行时中心之外的自动触发场景使用）。
pub async fn install_llamacpp_with_progress(
    data_dir: &Path,
    version: Option<&str>,
    force: bool,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<PathBuf> {
    let emit = |event: RuntimeInstallEvent| {
        if let Some(channel) = on_event {
            let _ = channel.send(event);
        }
    };
    let tag = normalize_llamacpp_tag(version);
    emit(RuntimeInstallEvent::Starting {
        runtime_id: "llamacpp".into(),
        version: tag.clone(),
        message: format!("正在准备 {tag} 安装包…"),
    });
    let asset = llamacpp_asset(&tag).ok_or_else(|| {
        AppError::Engine(
            "当前平台暂无 llama.cpp 预编译包；可用环境变量 LOCAL_LLM_LLAMA_SERVER 指定自编译二进制"
                .into(),
        )
    })?;
    let install_dir = data_dir.join("runtime/llama");
    let binary = install_dir.join(if cfg!(windows) { "llama-server.exe" } else { "llama-server" });
    if binary.is_file() && !force {
        return Ok(binary);
    }
    let url = format!(
        "https://github.com/ggml-org/llama.cpp/releases/download/{tag}/{asset}"
    );
    let proxy = runtime_config()
        .read()
        .ok()
        .map(|c| c.github_proxy.clone())
        .unwrap_or_default();
    let urls = github_download_urls(&url, &proxy);

    let client = http_client()?;
    let mut last_error = String::new();
    let mut bytes: Option<Vec<u8>> = None;
    for candidate in &urls {
        log::info!("下载 llama.cpp: {candidate}");
        match client.get(candidate).send().await {
            Ok(resp) if resp.status().is_success() => {
                let total = resp.content_length().unwrap_or(0);
                let started = Instant::now();
                let mut last_emit = Instant::now();
                let mut received = 0u64;
                let mut buf: Vec<u8> = Vec::with_capacity(total.min(64 * 1024 * 1024) as usize);
                let mut stream = resp.bytes_stream();
                let mut stream_error = None;
                while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
                    match chunk {
                        Ok(part) => {
                            received += part.len() as u64;
                            buf.extend_from_slice(&part);
                            // 每 150ms 至多一次进度事件，避免高频 IPC 冲垮界面。
                            if last_emit.elapsed().as_millis() >= 150 {
                                last_emit = Instant::now();
                                let elapsed = started.elapsed().as_secs_f64();
                                let percent = if total > 0 {
                                    (received as f64 / total as f64 * 100.0).min(100.0)
                                } else {
                                    0.0
                                };
                                emit(RuntimeInstallEvent::Progress {
                                    runtime_id: "llamacpp".into(),
                                    phase: "download".into(),
                                    received,
                                    total,
                                    percent,
                                    speed_bps: if elapsed > 0.0 { received as f64 / elapsed } else { 0.0 },
                                    message: String::new(),
                                });
                            }
                        }
                        Err(e) => { stream_error = Some(e.to_string()); break; }
                    }
                }
                if let Some(e) = stream_error {
                    last_error = format!("读取安装包失败: {e}");
                    continue;
                }
                if buf.is_empty() {
                    last_error = "下载内容为空".into();
                    continue;
                }
                // 收尾：明确推一次 100%，让用户看到「下载完成 → 解压」的转换。
                emit(RuntimeInstallEvent::Progress {
                    runtime_id: "llamacpp".into(),
                    phase: "download".into(),
                    received,
                    total: if total > 0 { total } else { received },
                    percent: 100.0,
                    speed_bps: 0.0,
                    message: String::new(),
                });
                bytes = Some(buf);
                break;
            }
            Ok(resp) => last_error = format!("HTTP {}", resp.status()),
            Err(e) => last_error = e.to_string(),
        }
    }
    let bytes = bytes.ok_or_else(|| {
        AppError::Engine(format!(
            "下载 llama.cpp 失败（已尝试 {} 个直连/代理端点，最后错误: {last_error}）。可在运行时中心配置 GitHub 代理后重试",
            urls.len()
        ))
    })?;

    emit(RuntimeInstallEvent::Progress {
        runtime_id: "llamacpp".into(),
        phase: "extract".into(),
        received: 0,
        total: 0,
        percent: 0.0,
        speed_bps: 0.0,
        message: String::new(),
    });
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let tmp = std::env::temp_dir().join(format!("foru-llamacpp-{}-{nonce}", tag));
    let archive = tmp.join(&asset);
    let extract_dir = tmp.join("extract");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| AppError::Engine(format!("创建临时目录失败: {e}")))?;
    std::fs::write(&archive, &bytes)
        .map_err(|e| AppError::Engine(format!("写入 llama.cpp 安装包失败: {e}")))?;
    // 解压与拷贝是同步 IO + 子进程，放阻塞线程池，避免占住 tokio worker。
    let archive_copy = archive.clone();
    let extract_copy = extract_dir.clone();
    let install_copy = install_dir.clone();
    let binary = tokio::task::spawn_blocking(move || {
        let is_zip = asset.ends_with(".zip");
        let status = if is_zip {
            // Windows 用 PowerShell Expand-Archive；macOS/Linux 的 unzip 也能解 zip。
            #[cfg(windows)]
            {
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", "Expand-Archive",
                        "-Force", "-Path"])
                    .arg(&archive_copy)
                    .arg("-DestinationPath")
                    .arg(&extract_copy)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .status()
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("unzip")
                    .arg("-o").arg(&archive_copy).arg("-d").arg(&extract_copy)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .status()
            }
        } else {
            std::process::Command::new("tar")
                .arg("-xzf").arg(&archive_copy).arg("-C").arg(&extract_copy)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .status()
        }
        .map_err(|e| AppError::Engine(format!("解压 llama.cpp 失败: {e}")))?;
        if !status.success() {
            return Err(AppError::Engine("解压 llama.cpp 失败，请检查下载是否完整后重试".into()));
        }
        copy_llamacpp_bundle(&extract_copy, &install_copy)
    })
    .await
    .map_err(|e| AppError::Engine(format!("解压 llama.cpp 任务失败: {e}")))??;
    let _ = std::fs::remove_dir_all(&tmp);
    // 写入安装标记：某些环境（动态库路径、企业安全软件拦截子进程）下，
    // 直接跑 `--version` 会失败，探测只能拿到空串。标记文件让「下载后版本
    // 还是显示未知」不再发生——它记录的是我们刚刚装下去的确切版本。
    let _ = std::fs::write(install_dir.join("version.txt"), tag.as_bytes());
    invalidate_runtime_probe("llamacpp");
    emit(RuntimeInstallEvent::Done {
        runtime_id: "llamacpp".into(),
        version: tag,
    });
    Ok(binary)
}

/// 读取安装时写入的版本标记（bNNNN）。探测 `--version` 失败时的兜底来源。
pub fn llamacpp_installed_tag(data_dir: &Path) -> String {
    std::fs::read_to_string(data_dir.join("runtime/llama/version.txt"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// 应用内置 llama-server 随包附带的构建号（`resources/engine/llama/version.txt`）。
/// 用户尚未安装、且 `--version` 在沙箱/动态库环境下探测失败时用它兜底，
/// 避免安装包明明内置了引擎却显示「版本未知」。
pub fn bundled_llamacpp_tag() -> String {
    bundled_runtime_version("llamacpp")
}

/// 确保 mistral.rs 可用：缺失时按运行时中心配置自动安装。
pub async fn ensure_mistralrs_runtime(data_dir: &Path) -> AppResult<PathBuf> {
    if let Some(path) = mistralrs_binary(data_dir) {
        return Ok(path);
    }
    let version = runtime_config()
        .read()
        .ok()
        .map(|c| c.mistralrs_version.clone())
        .unwrap_or_default();
    install_mistralrs(data_dir, Some(&version), false, None).await
}

const ONNX_BRIDGE_PY: &str = include_str!("../../resources/engine/onnx/onnx_bridge.py");

/// 安装/升级 ONNX Runtime GenAI 并写入 OpenAI 兼容桥接脚本。
///
/// 与 MLX 同样处理：venv 准备阶段放 `spawn_blocking`，pip 装包用
/// `tokio::process` await，长安装不会冻结 tokio worker。
pub async fn install_onnx(
    data_dir: &Path,
    version: Option<&str>,
    force: bool,
    on_event: Option<&Channel<RuntimeInstallEvent>>,
) -> AppResult<(PathBuf, PathBuf)> {
    let pip_args = runtime_config()
        .read()
        .map(|c| pip_index_args(&c))
        .unwrap_or_else(|_| pip_index_args(&RuntimeConfig::default()));

    let venv = data_dir.join("runtime/onnx-venv");
    let python = if cfg!(windows) {
        venv.join("Scripts/python.exe")
    } else {
        venv.join("bin/python")
    };
    let bridge = data_dir.join("runtime/onnx_bridge.py");

    // venv 校验/重建是同步重活，放阻塞线程池执行。
    tokio::task::spawn_blocking({
        let data_dir = data_dir.to_path_buf();
        let venv = venv.clone();
        move || -> AppResult<()> {
            // 即将校验/重建 venv，缓存里的版本与体积随即失效。
            invalidate_runtime_probe("onnx");
            // 已存在但 Python 过旧的 venv 会导致 pip 找不到匹配 wheel，这里统一校验。
            ensure_venv(&data_dir, &venv, (3, 10), "ONNX Runtime GenAI")?;
            Ok(())
        }
    })
    .await
    .map_err(|e| AppError::Engine(format!("准备 ONNX venv 任务失败: {e}")))??;

    let spec = match version {
        Some(v) if !v.trim().is_empty() => format!("onnxruntime-genai=={}", v.trim()),
        _ => format!("onnxruntime-genai=={ONNX_GENAI_VERSION}"),
    };
    if force || !python.is_file() {
        let mut args: Vec<&str> = vec!["-m", "pip", "install", "--disable-pip-version-check"];
        if force {
            args.push("--upgrade");
        }
        args.extend(pip_args.iter().map(String::as_str));
        args.push(&spec);
        log::info!("安装/升级 onnxruntime-genai: {:?}", args);
        run_pip_streaming(
            &python,
            &args,
            "onnxruntime-genai",
            "onnx",
            on_event,
        )
        .await?;
        // 装完（哪怕失败）后版本与体积都可能变了，缓存必须失效。
        invalidate_runtime_probe("onnx");
        if !python.is_file() {
            return Err(AppError::Engine(
                "安装 onnxruntime-genai 成功但未找到 venv Python".into(),
            ));
        }
        let installed = runtime_version_live("onnx", data_dir).await;
        let marker = if installed.is_empty() {
            version.unwrap_or_default().to_string()
        } else {
            installed
        };
        write_version_marker("onnx", data_dir, &marker);
    }

    let bridge_current = std::fs::read_to_string(&bridge)
        .map(|text| text == ONNX_BRIDGE_PY)
        .unwrap_or(false);
    if !bridge_current {
        std::fs::write(&bridge, ONNX_BRIDGE_PY)
            .map_err(|e| AppError::Engine(format!("写入 ONNX 桥接脚本失败: {e}")))?;
    }
    Ok((python, bridge))
}

/// 确保 ONNX Runtime GenAI 可用：缺失时按运行时中心配置自动安装。
pub async fn ensure_onnx_runtime(data_dir: &Path) -> AppResult<(PathBuf, PathBuf)> {
    let venv = data_dir.join("runtime/onnx-venv");
    let python = if cfg!(windows) {
        venv.join("Scripts/python.exe")
    } else {
        venv.join("bin/python")
    };
    let version = runtime_config()
        .read()
        .ok()
        .map(|c| c.onnx_version.clone())
        .unwrap_or_default();
    if python.is_file() {
        let bridge = data_dir.join("runtime/onnx_bridge.py");
        // 应用升级后桥接脚本可能变化，内容不一致时始终重写。
        let current = std::fs::read_to_string(&bridge)
            .map(|text| text == ONNX_BRIDGE_PY)
            .unwrap_or(false);
        if !current {
            std::fs::write(&bridge, ONNX_BRIDGE_PY)
                .map_err(|e| AppError::Engine(format!("写入 ONNX 桥接脚本失败: {e}")))?;
        }
        return Ok((python, bridge));
    }
    install_onnx(data_dir, Some(&version), false, None).await
}

/// Python 运行时的 venv 解释器版本，供运行时中心展示。
pub fn runtime_python_version(id: &str, data_dir: &Path) -> String {
    let python = match id {
        "mlx" | "mlx-vlm" => active_mlx_python(data_dir),
        "onnx" if cfg!(windows) => data_dir.join("runtime/onnx-venv/Scripts/python.exe"),
        "onnx" => data_dir.join("runtime/onnx-venv/bin/python"),
        _ => return String::new(),
    };
    python_version(&python)
        .map(|(major, minor)| format!("{major}.{minor}"))
        .unwrap_or_default()
}

/// 运行时中心：已安装路径。llama.cpp / Ollama 可能是系统安装或随包内置。
pub fn runtime_path(id: &str, data_dir: &Path) -> Option<PathBuf> {
    match id {
        "llamacpp" => llama_server_binary(data_dir),
        "mlx" => mlx_server_binary(data_dir),
        "mlx-vlm" => mlx_vlm_server_binary(data_dir),
        "mistralrs" => mistralrs_binary(data_dir),
        "onnx" => {
            let python = if cfg!(windows) {
                data_dir.join("runtime/onnx-venv/Scripts/python.exe")
            } else {
                data_dir.join("runtime/onnx-venv/bin/python")
            };
            python.is_file().then_some(python)
        }
        "ollama" => resolve_binary(&["ollama"], data_dir),
        _ => None,
    }
}

/// venv 里某个包的安装目录（site-packages/<package>）。
fn venv_package_dir(data_dir: &Path, package: &str) -> Option<PathBuf> {
    let local = data_dir.join("runtime/mlx-venv");
    let bundled = bundled_mlx_python()
        .and_then(|python| python.parent().map(Path::to_path_buf))
        .and_then(|bin| bin.parent().map(Path::to_path_buf));
    let mut roots = vec![local];
    if let Some(root) = bundled {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root.join("lib")) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("python") {
                continue;
            }
            let candidate = entry.path().join(format!("site-packages/{package}"));
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

/// 由 mlx_lm.server / mlx_vlm.server 路径反推 runtime 的 site-packages/<package>/models 目录。
///
/// 兼容标准 venv（bin/ → lib/pythonX.Y/site-packages）与嵌入式 Python。
///
/// 实际应用里 `~/.foru/runtime/mlx_lm.server` 是指向 `runtime/mlx-venv/bin/`
/// 的软链，直接取 parent 会落在 runtime/ 根目录而非 venv，因此两条路径都试：
/// 先原样，再 `canonicalize()` 解析软链后的真实路径。
pub fn mlx_models_dir(program: &Path, package: &str) -> Option<PathBuf> {
    let direct = find_models_under(program, package);
    if direct.is_some() {
        return direct;
    }
    let resolved = std::fs::canonicalize(program).ok()?;
    find_models_under(&resolved, package)
}

/// 给定一个 mlx_lm.server / mlx_vlm.server 路径，向上两级找 venv 的
/// site-packages/<package>/models。
fn find_models_under(program: &Path, package: &str) -> Option<PathBuf> {
    let venv = program.parent()?.parent()?;
    let lib = venv.join("lib");
    let entries = std::fs::read_dir(lib).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().ok()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("python") {
            continue;
        }
        let candidate = entry.path().join(format!("site-packages/{package}/models"));
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

/// 某个 MLX 运行时已实现的模型架构（model_type）清单。
///
/// 直接读运行时的 `models/` 目录：`.py` 模块与子包各算一个架构名。
/// 用于「运行时中心」的架构支持查询：用户输入 config.json 里的 model_type，
/// 立刻知道该装哪个运行时，而不必等加载失败。
pub fn mlx_supported_model_types(data_dir: &Path, package: &str) -> Vec<String> {
    let binary = match package {
        "mlx_vlm" => venv_mlx_vlm_server(data_dir),
        _ => mlx_server_binary(data_dir).unwrap_or_default(),
    };
    let Some(models_dir) = mlx_models_dir(&binary, package) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&models_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('_') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            names.push(name);
        } else if let Some(stem) = name.strip_suffix(".py") {
            names.push(stem.to_string());
        }
    }
    names.sort();
    names.dedup();
    names
}

fn run_version(program: &Path, args: &[&str]) -> String {
    let output = match std::process::Command::new(program).args(args).output() {
        Ok(out) => out,
        Err(_) => return String::new(),
    };
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    // llama-server / llama-cli 把 `--version` 写到 stderr 且退出码为 0；只按退出码
    // 挑 stdout 会读成空串，导致版本探测回退到可能已谎写的 version.txt，界面显示
    // b13358 而实际跑着 b12728（Qwen4 报 unknown pre-tokenizer）。优先 stdout，
    // 为空时查 stderr；失败路径同样兼容 stdout 有内容的情况。
    fn first_line(s: &str) -> Option<&str> {
        s.lines().map(str::trim).find(|line| !line.is_empty())
    }
    let line = if output.status.success() {
        first_line(&out).or_else(|| first_line(&err))
    } else {
        first_line(&err).or_else(|| first_line(&out))
    };
    line.unwrap_or("").chars().take(120).collect()
}

/// 运行时版本。Python 包用 importlib.metadata 读取，避免解析 pip freeze。
pub fn runtime_version(id: &str, data_dir: &Path) -> String {
    // 若用户曾更新过 MLX 但本地 venv 被清理，安装标记比内置版本更能代表
    // 用户实际选择；本地 venv 存在时仍以实时探测为准。
    if matches!(id, "mlx" | "mlx-vlm")
        && !venv_python(&data_dir.join("runtime/mlx-venv")).is_file()
    {
        let marker = runtime_installed_version_marker(id, data_dir);
        if !marker.is_empty() {
            return marker;
        }
    }
    let python_version = |venv_python: PathBuf, package: &str| -> String {
        if !venv_python.is_file() {
            return String::new();
        }
        run_version(
            &venv_python,
            &[
                "-c",
                &format!(
                    "import importlib.metadata as m; print(m.version('{package}'))"
                ),
            ],
        )
    };
    let live = match id {
        "llamacpp" | "mistralrs" | "ollama" => runtime_path(id, data_dir)
            .map(|p| run_version(&p, &["--version"]))
            .unwrap_or_default(),
        "mlx" => python_version(active_mlx_python(data_dir), "mlx-lm"),
        "mlx-vlm" => python_version(active_mlx_python(data_dir), "mlx-vlm"),
        "onnx" => python_version(
            if cfg!(windows) {
                data_dir.join("runtime/onnx-venv/Scripts/python.exe")
            } else {
                data_dir.join("runtime/onnx-venv/bin/python")
            },
            "onnxruntime-genai",
        ),
        _ => String::new(),
    };
    // 与 llama.cpp 同一策略：子进程探测失败时读安装时写入的标记，
    // 避免「明明装好了却显示版本未知」（pip venv 异常、动态库被拦截等）。
    if !live.is_empty() {
        return live;
    }
    let marker = runtime_installed_version_marker(id, data_dir);
    if marker.is_empty() {
        bundled_runtime_version(id)
    } else {
        marker
    }
}

pub fn runtime_size(id: &str, data_dir: &Path) -> u64 {
    // mlx-vlm 与 mlx-lm 共用同一个 venv：整体体积相同没有参考价值，
    // 这里只统计 mlx_vlm 这个包自己的占用。
    if id == "mlx-vlm" {
        return venv_package_dir(data_dir, "mlx_vlm")
            .map(|dir| crate::infra::scanner::dir_size(&dir))
            .unwrap_or(0);
    }
    let Some(path) = runtime_path(id, data_dir) else {
        return 0;
    };
    if path.is_file() {
        return std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    }
    match id {
        "mlx" => {
            let local = data_dir.join("runtime/mlx-venv");
            if local.is_dir() {
                crate::infra::scanner::dir_size(&local)
            } else {
                bundled_runtime_dir("mlx/python")
                    .map(|dir| crate::infra::scanner::dir_size(&dir))
                    .unwrap_or(0)
            }
        }
        "onnx" => crate::infra::scanner::dir_size(&data_dir.join("runtime/onnx-venv")),
        _ => 0,
    }
}

/// 取运行时版本/体积快照（带进程内缓存）。
///
/// 首次计算是同步重活（起 python 子进程读包版本 + 递归 stat 整个 venv），
/// 放进 `spawn_blocking` 以免占住 tokio worker 线程；之后命中缓存直接返回，
/// 打开「运行时中心」页不再重复付这份成本。
pub async fn runtime_probe(id: &str, data_dir: &Path) -> RuntimeProbe {
    if let Ok(cache) = probe_cache().lock() {
        if let Some(hit) = cache.get(id) {
            return hit.clone();
        }
    }
    let id_owned = id.to_string();
    let dir = data_dir.to_path_buf();
    let probe = tokio::task::spawn_blocking(move || compute_runtime_probe(&id_owned, &dir))
        .await
        .unwrap_or_default();
    if let Ok(mut cache) = probe_cache().lock() {
        cache.insert(id.to_string(), probe.clone());
    }
    probe
}

/// 同步计算探测结果（必须在 `spawn_blocking` 里调用）。
fn compute_runtime_probe(id: &str, data_dir: &Path) -> RuntimeProbe {
    RuntimeProbe {
        version: runtime_version(id, data_dir),
        size_bytes: runtime_size(id, data_dir),
        python_version: runtime_python_version(id, data_dir),
        install_method: if id == "ollama" {
            ollama_install_method(runtime_path("ollama", data_dir).as_deref(), data_dir)
        } else {
            String::new()
        },
    }
}

/// 实时读取运行时版本（不走缓存）。
///
/// `ensure_*` 要拿它和运行时中心锁定的版本比对，缓存可能落后于用户在应用外
/// 手动 pip 升级的结果，所以这里必须实时算，并放进 `spawn_blocking` 以免
/// 占住 tokio worker 线程。
async fn runtime_version_live(id: &str, data_dir: &Path) -> String {
    let id = id.to_string();
    let dir = data_dir.to_path_buf();
    tokio::task::spawn_blocking(move || runtime_version(&id, &dir))
        .await
        .unwrap_or_default()
}

/// llama.cpp 可安装版本列表的进程内缓存。
/// GitHub Releases JSON API 未认证时每小时仅 60 次，频繁点「检查更新」会触发限流，
/// 这正是「检查更新一直转圈」的根因。改用 releases.atom（静态、无 API 配额），
/// 再叠一层 10 分钟缓存，打开运行时中心/展开版本列表都不会重复打网络。
static LLAMACPP_VERSIONS_CACHE: OnceLock<Mutex<(Instant, Vec<RuntimeVersionOption>)>> =
    OnceLock::new();
const LLAMACPP_VERSIONS_TTL_SECS: u64 = 600;

/// 从 GitHub releases.atom 解析 llama.cpp 版本列表。
/// atom 每条 <entry> 形如：
///   <title>b13359</title> … <updated>2026-12-16T03:15:01Z</updated>
/// 只取 `bNNNN` 且构建号 >= 支持新模型门槛的条目，按构建号倒序，保留最近若干条。
fn parse_llamacpp_atom(xml: &str) -> Vec<RuntimeVersionOption> {
    let mut items: Vec<RuntimeVersionOption> = Vec::new();
    for chunk in xml.split("<entry>").skip(1) {
        let title = chunk
            .split("<title>")
            .nth(1)
            .and_then(|rest| rest.split("</title>").next())
            .unwrap_or("")
            .trim();
        let build = title
            .strip_prefix('b')
            .or_else(|| title.strip_prefix('B'))
            .and_then(|digits| digits.parse::<u64>().ok());
        let Some(build) = build else { continue };
        if build < LLAMACPP_MIN_QWEN4_BUILD {
            continue;
        }
        let released_at = chunk
            .split("<updated>")
            .nth(1)
            .and_then(|rest| rest.split("</updated>").next())
            .unwrap_or("")
            .trim()
            .chars()
            .take(10) // 2026-12-16T03:15:01Z → 2026-12-16
            .collect();
        items.push(RuntimeVersionOption {
            version: format!("b{build}"),
            build,
            released_at,
        });
    }
    items.sort_by(|a, b| b.build.cmp(&a.build));
    items.dedup_by(|a, b| a.build == b.build);
    items.truncate(12);
    items
}

/// 过滤掉「只有发布说明、预编译包尚未上传」的版本。
///
/// GitHub 的 atom feed 在 release 创建瞬间就出现条目，但二进制资产往往几分钟后
/// 才上传完。实测 b13359/b13360 出现过「列表里有、点安装 404」。这里对每个候选
/// 的资产 URL 做一次 HEAD（跟随代理、短超时），只保留返回成功或有重定向的版本。
/// 全部失败（离线/代理不通）时返回原列表，交由安装阶段的错误提示兜底。
async fn filter_installable_versions(
    client: &reqwest::Client,
    proxy: &str,
    items: Vec<RuntimeVersionOption>,
    id: &str,
) -> Vec<RuntimeVersionOption> {
    // 全被过滤（HEAD 被代理拦成 405 等）时退回原列表，交给安装阶段兜底报错。
    let original = items.clone();
    let mut handles = Vec::with_capacity(items.len());
    for item in &items {
        // llama.cpp 与 mistral.rs 都从 GitHub Release 下载预编译包，列表里可能
        // 出现「只有发布说明、资产还没上传」的 tag，必须逐个探测避免点安装 404。
        let asset = match id {
            "llamacpp" => llamacpp_asset(&item.version),
            "mistralrs" => mistralrs_asset().map(str::to_string),
            _ => None,
        };
        let Some(asset) = asset else {
            handles.push(None);
            continue;
        };
        let repo = if id == "mistralrs" {
            "EricLBuehler/mistral.rs"
        } else {
            "ggml-org/llama.cpp"
        };
        let url = format!(
            "https://github.com/{repo}/releases/download/{}/{asset}",
            item.version
        );
        let candidates = github_download_urls(&url, proxy);
        let client = client.clone();
        handles.push(Some(tokio::spawn(async move {
            for candidate in candidates {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(RUNTIME_VERSION_CHECK_TIMEOUT_SECS),
                    client.head(&candidate).send(),
                )
                .await
                {
                    // 200 直接有包；3xx 是 GitHub → objects.githubusercontent.com 的正常重定向。
                    Ok(Ok(resp)) if resp.status().is_success() || resp.status().is_redirection() => {
                        return true;
                    }
                    _ => continue,
                }
            }
            false
        })));
    }
    let mut result = Vec::new();
    for (item, handle) in items.into_iter().zip(handles) {
        let available = match handle {
            Some(h) => h.await.unwrap_or(true), // 任务异常时保守保留，交由安装兜底
            None => true,
        };
        if available {
            result.push(item);
        }
    }
    // 若全被过滤掉（例如 HEAD 被代理统一拦成 405），退回原列表，避免空列表。
    if result.is_empty() {
        return original;
    }
    result
}

/// 拉取 llama.cpp 实时版本列表（10 分钟缓存）。
/// `client` 用 AppState 共享客户端；atom 走 github.com，可套用户配置的下载代理。
pub async fn llamacpp_versions(client: &reqwest::Client) -> Vec<RuntimeVersionOption> {
    let cache = LLAMACPP_VERSIONS_CACHE.get_or_init(|| Mutex::new((Instant::now(), Vec::new())));
    {
        if let Ok(guard) = cache.lock() {
            let (fetched_at, items) = &*guard;
            if !items.is_empty() && fetched_at.elapsed().as_secs() < LLAMACPP_VERSIONS_TTL_SECS {
                return items.clone();
            }
        }
    }

    let proxy = runtime_config()
        .read()
        .ok()
        .map(|c| c.github_proxy.clone())
        .unwrap_or_default();
    let atom_url = "https://github.com/ggml-org/llama.cpp/releases.atom";
    for candidate in github_download_urls(atom_url, &proxy) {
        let resp = match tokio::time::timeout(
            std::time::Duration::from_secs(RUNTIME_VERSION_CHECK_TIMEOUT_SECS),
            client.get(&candidate).send(),
        )
        .await
        {
            Ok(Ok(resp)) if resp.status().is_success() => resp,
            _ => continue,
        };
        let Ok(xml) = resp.text().await else { continue };
        let items = parse_llamacpp_atom(&xml);
        if items.is_empty() {
            continue;
        }
        // atom 会在预编译包上传前就列出 tag（实测 b13359/b13360 只有发布说明、
        // 资产仍是 404）。逐个探测资产存在性，只把真正能装的展示给用户，
        // 避免「点安装最新版 → HTTP 404」。12 个版本并发探测，短超时。
        let items = filter_installable_versions(client, &proxy, items, "llamacpp").await;
        if items.is_empty() {
            continue;
        }
        if let Ok(mut guard) = cache.lock() {
            *guard = (Instant::now(), items.clone());
        }
        return items;
    }
    // 网络失败时退回缓存里的旧数据（过期总比空列表好，用户仍能看到版本并手动安装）。
    cache
        .lock()
        .ok()
        .map(|guard| guard.1.clone())
        .unwrap_or_default()
}

/// PyPI simple 索引地址（PEP 503）：跟随 pip 安装源配置。simple 索引是 pip
/// 真正读取并安装文件的入口，镜像站对它同步及时；而部分镜像的 JSON API 会长期
/// 停更（实测清华 mlx-lm 的 `/pypi/mlx-lm/json` 停在 2024-07 的 0.16.1，
/// 但 simple 索引已是 0.32.2）。版本列表必须同时参考两者，不能被停更的 JSON 拖住。
fn pypi_simple_urls(config: &RuntimeConfig, package: &str) -> Vec<String> {
    let official = format!("https://pypi.org/simple/{package}/");
    let tsinghua = format!("https://pypi.tuna.tsinghua.edu.cn/simple/{package}/");
    let aliyun = format!("https://mirrors.aliyun.com/pypi/simple/{package}/");
    let prefer_domestic = !config.github_proxy.trim().is_empty();
    match config.pip_index.as_str() {
        "official" => vec![official],
        "tsinghua" => vec![tsinghua, official],
        "aliyun" => vec![aliyun, official],
        "custom" if !config.pip_custom.trim().is_empty() => {
            let base = config.pip_custom.trim().trim_end_matches('/');
            vec![format!("{base}/{package}/"), official]
        }
        _ if prefer_domestic => vec![tsinghua, official, aliyun],
        _ => vec![official, tsinghua, aliyun],
    }
}

/// 通用版本排序键：把 `b13358` / `v0.9.5` / `0.32.2` 归一成可比较的整数，
/// 供非 llama.cpp 运行时按版本倒序展示、判定「当前/最新」。
/// llama.cpp 的 bNNNN 保持原有语义（build 号），与既有测试/UI 兼容。
fn version_sort_key(version: &str) -> u64 {
    let raw = version.trim();
    let first = raw.chars().next().unwrap_or(' ');
    if matches!(first, 'b' | 'B') {
        return raw[1..].trim().parse::<u64>().unwrap_or(0);
    }
    // 用户手填版本号时可能只写构建号（不带 b），与 bNNNN 等价。
    if let Ok(value) = raw.parse::<u64>() {
        return value;
    }
    let digits: Vec<u64> = raw
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse::<u64>().ok())
        .take(4)
        .collect();
    if digits.is_empty() {
        return 0;
    }
    let mut key = 0u64;
    for (index, part) in digits.iter().enumerate() {
        let shift = 3u32.saturating_sub(index as u32);
        key = key.saturating_add((*part).min(9999).saturating_mul(10_000u64.pow(shift)));
    }
    key
}

/// 解析 GitHub releases.atom 的 (标题, 发布日期) 列表，供各 GitHub 运行时复用。
fn parse_release_atom(xml: &str) -> Vec<(String, String)> {
    xml.split("<entry>")
        .skip(1)
        .map(|chunk| {
            let title = chunk
                .split("<title>")
                .nth(1)
                .and_then(|rest| rest.split("</title>").next())
                .unwrap_or("")
                .trim()
                .to_string();
            let date = chunk
                .split("<updated>")
                .nth(1)
                .and_then(|rest| rest.split("</updated>").next())
                .unwrap_or("")
                .trim()
                .chars()
                .take(10)
                .collect();
            (title, date)
        })
        .filter(|(title, _)| !title.is_empty())
        .collect()
}

/// mistral.rs 的可安装版本来自 GitHub releases.atom，避开未认证 JSON API 的限流。
fn parse_mistralrs_atom(xml: &str) -> Vec<RuntimeVersionOption> {
    let mut items: Vec<RuntimeVersionOption> = parse_release_atom(xml)
        .into_iter()
        .filter(|(title, _)| title.starts_with('v'))
        .map(|(title, released_at)| RuntimeVersionOption {
            build: version_sort_key(&title),
            version: title,
            released_at,
        })
        .filter(|item| item.build > 0)
        .collect();
    items.sort_by(|a, b| b.build.cmp(&a.build));
    items.dedup_by(|a, b| a.version == b.version);
    items.truncate(12);
    items
}

/// PyPI JSON 地址：跟随「pip 安装源」配置，让版本列表与实际安装走同一个源。
/// custom 填的是 simple 索引，去掉 /simple 后拼 JSON API；全部失败再回退官方源。
fn pypi_json_urls(config: &RuntimeConfig, package: &str) -> Vec<String> {
    let official = format!("https://pypi.org/pypi/{package}/json");
    let tsinghua = format!("https://pypi.tuna.tsinghua.edu.cn/pypi/{package}/json");
    let prefer_domestic = !config.github_proxy.trim().is_empty();
    match config.pip_index.as_str() {
        "official" => vec![official],
        "tsinghua" => vec![tsinghua, official],
        "aliyun" => vec![official, tsinghua],
        "custom" if !config.pip_custom.trim().is_empty() => {
            let base = config.pip_custom.trim().trim_end_matches('/');
            let base = base.strip_suffix("/simple").unwrap_or(base);
            vec![format!("{base}/pypi/{package}/json"), official]
        }
        _ if prefer_domestic => vec![tsinghua, official],
        _ => vec![official, tsinghua],
    }
}

/// 从 PyPI JSON 的 releases 里取最近的可安装版本。只看至少有一个未 yank 文件的版本，
/// 发布日期取第一个文件的 upload_time（PyPI 的 key 顺序即发布顺序近似）。
fn parse_pypi_versions(json: &serde_json::Value, limit: usize) -> Vec<RuntimeVersionOption> {
    let Some(releases) = json.get("releases").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for (version, files) in releases {
        let build = version_sort_key(version);
        if build == 0 {
            continue;
        }
        let files = files.as_array();
        let available = files
            .map(|list| {
                list.iter().any(|file| {
                    !file
                        .get("yanked")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if !available {
            continue;
        }
        let released_at = files
            .and_then(|list| list.first())
            .and_then(|file| {
                file.get("upload_time_iso_8601")
                    .or_else(|| file.get("upload_time"))
            })
            .and_then(|v| v.as_str())
            .map(|s| s.chars().take(10).collect())
            .unwrap_or_default();
        items.push(RuntimeVersionOption {
            version: version.clone(),
            build,
            released_at,
        });
    }
    items.sort_by(|a, b| b.build.cmp(&a.build));
    items.truncate(limit);
    items
}

/// 从 PEP 503 simple 索引页解析可安装版本。索引里每行是一个 `<a href="...">`，
/// 文件名形如 `mlx_lm-0.32.2-py3-none-any.whl` / `mlx_lm-0.32.2.tar.gz`。
/// simple 索引是 pip 真实安装时查询的入口，镜像同步通常比 JSON API 及时，
/// 用它兜住「JSON API 冻结在旧版本」的情况。发布日期索引里没有，留空由 JSON 补。
fn parse_pypi_simple_versions(html: &str, package: &str, limit: usize) -> Vec<RuntimeVersionOption> {
    // 包名归一化：PEP 503 把 `[-_.]+` 折叠成 `-`，simple 路径里通常是原名，
    // 但 wheel 文件名用 `_`。两种都接受。
    let dashed = package.to_ascii_lowercase().replace(['_', '.'], "-");
    let underscored = dashed.replace('-', "_");
    let mut items: Vec<RuntimeVersionOption> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 逐个 <a ...> 块处理，避免把 href 里的哈希串误当版本。
    for chunk in html.split("<a ").skip(1) {
        let link = chunk.split("</a>").next().unwrap_or("");
        // 链接文字即文件名；去掉 #sha256=... 片段。
        let filename = link
            .rsplit('>')
            .next()
            .unwrap_or("")
            .trim()
            .split('#')
            .next()
            .unwrap_or("")
            .trim();
        if filename.is_empty() {
            continue;
        }
        // 去掉扩展名，得到 `mlx_lm-0.32.2-py3-none-any` 之类的 stem。
        let stem = filename
            .strip_suffix(".whl")
            .or_else(|| filename.strip_suffix(".tar.gz"))
            .or_else(|| filename.strip_suffix(".zip"))
            .unwrap_or(filename);
        let stem_lower = stem.to_ascii_lowercase();
        let prefix = if stem_lower.starts_with(&format!("{underscored}-")) {
            format!("{underscored}-")
        } else if stem_lower.starts_with(&format!("{dashed}-")) {
            format!("{dashed}-")
        } else {
            continue;
        };
        let rest = &stem[prefix.len()..];
        // 版本是 prefix 后的第一段（以 '-' 分隔），如 0.32.2。
        let version = rest.split('-').next().unwrap_or("");
        if version.is_empty() {
            continue;
        }
        let build = version_sort_key(version);
        if build == 0 || !seen.insert(version.to_string()) {
            continue;
        }
        items.push(RuntimeVersionOption {
            version: version.to_string(),
            build,
            released_at: String::new(),
        });
    }
    items.sort_by(|a, b| b.build.cmp(&a.build));
    items.truncate(limit);
    items
}

/// 合并多个来源（JSON API / simple 索引）的版本列表：按版本号去重，
/// 发布日期取任一来源里非空的那个；按 build 倒序后截断。
fn merge_version_options(groups: Vec<Vec<RuntimeVersionOption>>, limit: usize) -> Vec<RuntimeVersionOption> {
    let mut by_version: std::collections::HashMap<String, RuntimeVersionOption> =
        std::collections::HashMap::new();
    for group in groups {
        for item in group {
            by_version
                .entry(item.version.clone())
                .and_modify(|existing| {
                    if existing.released_at.is_empty() {
                        existing.released_at = item.released_at.clone();
                    }
                    existing.build = existing.build.max(item.build);
                })
                .or_insert(item);
        }
    }
    let mut items: Vec<RuntimeVersionOption> = by_version.into_values().collect();
    items.sort_by(|a, b| b.build.cmp(&a.build));
    items.truncate(limit);
    items
}

/// 所有运行时的版本列表缓存（llama.cpp 单独用 atom 专用缓存）。
static RUNTIME_VERSIONS_CACHE: OnceLock<Mutex<HashMap<String, (Instant, Vec<RuntimeVersionOption>)>>> =
    OnceLock::new();

/// 统一的可安装版本入口：llama.cpp / mistral.rs 走 GitHub atom（带代理优先与
/// 资产存在性探测），Python 运行时走配置的 PyPI 镜像 JSON。失败返回空列表，
/// 前端给出「刷新版本 / 手动输入」提示，不再写死版本号。
pub async fn runtime_versions(client: &reqwest::Client, id: &str, force: bool) -> Vec<RuntimeVersionOption> {
    if id == "llamacpp" {
        return llamacpp_versions(client).await;
    }
    let cache = RUNTIME_VERSIONS_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()));
    // 手动点「刷新版本」时跳过 10 分钟缓存，重新拉取全部来源；
    // 否则直接用缓存，避免每次开页都打网络。
    if !force {
        if let Ok(guard) = cache.lock() {
            if let Some((fetched_at, items)) = guard.get(id) {
                if !items.is_empty() && fetched_at.elapsed().as_secs() < LLAMACPP_VERSIONS_TTL_SECS {
                    return items.clone();
                }
            }
        }
    }
    let proxy = runtime_config()
        .read()
        .ok()
        .map(|c| c.github_proxy.clone())
        .unwrap_or_default();
    let items = match id {
        "mistralrs" => {
            let atom = "https://github.com/EricLBuehler/mistral.rs/releases.atom";
            let mut found = Vec::new();
            for candidate in github_download_urls(atom, &proxy) {
                let resp = match tokio::time::timeout(
                    std::time::Duration::from_secs(RUNTIME_VERSION_CHECK_TIMEOUT_SECS),
                    client.get(&candidate).send(),
                )
                .await
                {
                    Ok(Ok(resp)) if resp.status().is_success() => resp,
                    _ => continue,
                };
                let Ok(xml) = resp.text().await else { continue };
                found = parse_mistralrs_atom(&xml);
                if !found.is_empty() {
                    break;
                }
            }
            filter_installable_versions(client, &proxy, found, "mistralrs").await
        }
        "mlx" | "mlx-vlm" | "onnx" => {
            let package = match id {
                "mlx" => "mlx-lm",
                "mlx-vlm" => "mlx-vlm",
                _ => "onnxruntime-genai",
            };
            let config = runtime_config()
                .read()
                .map(|c| c.clone())
                .unwrap_or_default();

            // JSON API 与 PEP 503 simple 索引同时探测：部分镜像的 JSON 长期停更
            // （清华 /pypi/mlx-lm/json 实测停在 2024-07 的 0.16.1），而 simple 索引
            // 与 pip 实际安装源同步（已是 0.32.2）。并发拉取所有候选源、合并去重，
            // 再按版本号倒序取最新，避免单个停更源把「最新」压成旧版本。
            let mut sources: Vec<(String, bool)> = Vec::new(); // (url, is_json)
            for url in pypi_json_urls(&config, package) {
                sources.push((url, true));
            }
            for url in pypi_simple_urls(&config, package) {
                sources.push((url, false));
            }
            let fetches = sources.into_iter().map(|(url, is_json)| {
                let client = client.clone();
                let package = package.to_string();
                async move {
                    let resp = match tokio::time::timeout(
                        std::time::Duration::from_secs(RUNTIME_VERSION_CHECK_TIMEOUT_SECS),
                        client.get(&url).send(),
                    )
                    .await
                    {
                        Ok(Ok(resp)) if resp.status().is_success() => resp,
                        _ => return Vec::new(),
                    };
                    let Ok(body) = resp.text().await else {
                        return Vec::new();
                    };
                    if is_json {
                        match serde_json::from_str::<serde_json::Value>(&body) {
                            Ok(json) => parse_pypi_versions(&json, 12),
                            Err(_) => Vec::new(),
                        }
                    } else {
                        parse_pypi_simple_versions(&body, &package, 12)
                    }
                }
            });
            let groups = futures_util::future::join_all(fetches).await;
            merge_version_options(groups, 10)
        }
        _ => Vec::new(),
    };
    if !items.is_empty() {
        if let Ok(mut guard) = cache.lock() {
            guard.insert(id.to_string(), (Instant::now(), items.clone()));
        }
    } else if let Ok(guard) = cache.lock() {
        // 网络失败时退回过期缓存，至少还能点已见过的版本安装。
        if let Some((_, old)) = guard.get(id) {
            return old.clone();
        }
    }
    items
}

/// 在线检查上游最新版本：GitHub Releases / PyPI JSON。
/// 失败时返回空串，界面显示「检查失败」而不是误报「已是最新」。
/// 归一化上游版本 tag：去掉前导 `v` 与预发布后缀，只保留数字版本段。
/// `v0.40.25` → `0.40.25`，`0.40.25-rc1` → `0.40.25`，非法值返回空串。
fn normalize_semver_tag(tag: &str) -> String {
    let trimmed = tag.trim().trim_start_matches(['v', 'V']);
    let end = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());
    let core = trimmed[..end].trim_matches('.');
    if core
        .split('.')
        .filter(|segment| !segment.is_empty() && segment.chars().all(|c| c.is_ascii_digit()))
        .count()
        >= 2
    {
        core.to_string()
    } else {
        String::new()
    }
}

/// 从 GitHub releases.atom 解析最新稳定版本号。
fn parse_ollama_atom_latest(xml: &str) -> String {
    for chunk in xml.split("<entry>").skip(1) {
        let title = chunk
            .split("<title>")
            .nth(1)
            .and_then(|rest| rest.split("</title>").next())
            .unwrap_or("");
        let version = normalize_semver_tag(title);
        if !version.is_empty() {
            return version;
        }
    }
    String::new()
}

/// Ollama 上游最新版本多源探测。
/// GitHub JSON API 未认证每小时只有 60 次配额，一旦 403 限流就不能让「上游最新」停在「尚未检查」：
///   Homebrew 安装优先读 formulae.brew.sh（与 `brew upgrade` 可装版本一致），
///   再走无配额的 releases.atom、GitHub API，最后回落本机 brew 缓存。
async fn ollama_latest(client: &reqwest::Client, data_dir: &Path) -> String {
    let dir = data_dir.to_path_buf();
    let method = tokio::task::spawn_blocking(move || {
        ollama_install_method(runtime_path("ollama", &dir).as_deref(), &dir)
    })
    .await
    .unwrap_or_else(|_| "unknown".into());
    let homebrew = method == "homebrew";
    let urls: Vec<&str> = if homebrew {
        vec![
            "https://formulae.brew.sh/api/formula/ollama.json",
            "https://github.com/ollama/ollama/releases.atom",
            "https://api.github.com/repos/ollama/ollama/releases/latest",
        ]
    } else {
        vec![
            "https://github.com/ollama/ollama/releases.atom",
            "https://api.github.com/repos/ollama/ollama/releases/latest",
            "https://formulae.brew.sh/api/formula/ollama.json",
        ]
    };
    for url in urls {
        let resp = match tokio::time::timeout(
            std::time::Duration::from_secs(RUNTIME_VERSION_CHECK_TIMEOUT_SECS),
            client.get(url).send(),
        )
        .await
        {
            Ok(Ok(resp)) if resp.status().is_success() => resp,
            _ => continue,
        };
        let Ok(text) = resp.text().await else { continue };
        let version = if url.contains("releases.atom") {
            parse_ollama_atom_latest(&text)
        } else {
            serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|json| {
                    if url.contains("api.github.com") {
                        json.get("tag_name")
                            .and_then(|v| v.as_str())
                            .map(normalize_semver_tag)
                    } else {
                        json.pointer("/versions/stable")
                            .and_then(|v| v.as_str())
                            .map(normalize_semver_tag)
                    }
                })
                .unwrap_or_default()
        };
        if !version.is_empty() {
            return version;
        }
    }
    // 网络受限时最后读本机 brew 缓存的 formula 版本，仍可能比当前已装版本新。
    if homebrew {
        let dir = data_dir.to_path_buf();
        let cached = tokio::task::spawn_blocking(move || {
            resolve_binary(&["brew"], &dir)
                .map(|brew| run_version(&brew, &["info", "--json=v2", "ollama"]))
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        let version = serde_json::from_str::<serde_json::Value>(&cached)
            .ok()
            .and_then(|json| {
                json.pointer("/formulae/0/versions/stable")
                    .and_then(|v| v.as_str())
                    .map(normalize_semver_tag)
            })
            .unwrap_or_default();
        if !version.is_empty() {
            return version;
        }
    }
    String::new()
}

pub async fn check_latest(client: &reqwest::Client, id: &str, data_dir: &Path) -> String {
    if id == "ollama" {
        return ollama_latest(client, data_dir).await;
    }
    // llama.cpp 走 releases.atom：GitHub JSON API 未认证限流会直接让「检查更新」失败/转圈，
    // 且 latest 常是无二进制资产的源码版 v1.1.1。atom 里的 bNNNN 才是真正可安装的构建。
    if id == "llamacpp" {
        return llamacpp_versions(client)
            .await
            .into_iter()
            .next()
            .map(|v| v.version)
            .unwrap_or_default();
    }
    // 其余运行时复用同一个版本列表入口：mistral.rs 避开 GitHub API 限流，
    // Python 运行时跟随用户配置的 pip 镜像，不再固定打官方 JSON。
    if matches!(id, "mistralrs" | "mlx" | "mlx-vlm" | "onnx") {
        let latest = runtime_versions(client, id, false)
            .await
            .into_iter()
            .next()
            .map(|v| v.version);
        if latest.is_some() {
            return latest.unwrap();
        }
    }
    let urls: Vec<String> = match id {
        "mistralrs" => vec![
            "https://api.github.com/repos/EricLBuehler/mistral.rs/releases/latest".into(),
        ],
        "mlx" => vec![
            "https://pypi.org/pypi/mlx-lm/json".into(),
            "https://pypi.tuna.tsinghua.edu.cn/pypi/mlx-lm/json".into(),
        ],
        "mlx-vlm" => vec![
            "https://pypi.org/pypi/mlx-vlm/json".into(),
            "https://pypi.tuna.tsinghua.edu.cn/pypi/mlx-vlm/json".into(),
        ],
        "onnx" => vec![
            "https://pypi.org/pypi/onnxruntime-genai/json".into(),
            "https://pypi.tuna.tsinghua.edu.cn/pypi/onnxruntime-genai/json".into(),
        ],
        "ollama" => vec!["https://api.github.com/repos/ollama/ollama/releases/latest".into()],
        _ => return String::new(),
    };
    for url in urls {
        // AppState.http 没有整体超时（下载大文件需要长连接），这里单独加短超时，
        // 避免版本检查时界面长时间卡住。版本检查只是一次 JSON 请求，用 4 秒即可。
        let resp = match tokio::time::timeout(
            std::time::Duration::from_secs(RUNTIME_VERSION_CHECK_TIMEOUT_SECS),
            client.get(&url).send(),
        )
        .await
        {
            Ok(Ok(resp)) => resp,
            _ => continue,
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        let version = if url.contains("api.github.com") {
            json.get("tag_name").and_then(|v| v.as_str())
        } else {
            json.pointer("/info/version").and_then(|v| v.as_str())
        };
        if let Some(v) = version {
            let tag = v.trim().to_string();
            if id == "llamacpp" {
                return installable_llamacpp_tag(&tag);
            }
            return tag;
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn run_version_reads_stderr_when_binary_prints_version_there() {
        // llama-server 把 --version 写到 stderr 且退出码为 0；只挑 stdout 会读成空串，
        // 版本徽标回退到可能谎写的 version.txt（b13358 vs 实际 b12728）。
        let sh = which("sh").expect("sh should exist on unix");
        let got = run_version(&sh, &["-c", "echo 'version: 1.0.0-dev (build 12728)' >&2"]);
        assert_eq!(got, "version: 1.0.0-dev (build 12728)");
        // stdout 优先：两边都有内容时取 stdout 的首行。
        let got = run_version(
            &sh,
            &["-c", "echo stdout-line; echo stderr-line >&2"],
        );
        assert_eq!(got, "stdout-line");
    }

    #[test]
    fn parse_llamacpp_atom_returns_live_sorted_installable_versions() {
        let xml = r#"<?xml version="1.0"?>
<feed><title>llama.cpp Releases</title>
<entry><id>b13359</id><updated>2026-12-16T03:15:01Z</updated><title>b13359</title></entry>
<entry><id>v1.1.1</id><updated>2026-12-15T01:00:00Z</updated><title>v1.1.1</title></entry>
<entry><id>b12728</id><updated>2026-11-01T01:00:00Z</updated><title>b12728</title></entry>
<entry><id>b13358</id><updated>2026-12-15T10:00:00Z</updated><title>b13358</title></entry>
</feed>"#;
        let versions = parse_llamacpp_atom(xml);
        // 源码版 v1.1.1 与低于 Qwen4 门槛的 b12728 都被过滤，按 build 倒序。
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].version, "b13359");
        assert_eq!(versions[0].released_at, "2026-12-16");
        assert_eq!(versions[1].version, "b13358");
    }

    #[test]
    fn llamacpp_tag_normalization_accepts_b_prefix_and_plain_digits() {
        assert_eq!(normalize_llamacpp_tag(Some("b12728")), "b12728");
        assert_eq!(normalize_llamacpp_tag(Some("12728")), "b12728");
        assert_eq!(normalize_llamacpp_tag(Some("  B13000 ")), "b13000");
        assert_eq!(normalize_llamacpp_tag(None), LLAMACPP_DEFAULT_TAG);
        assert_eq!(normalize_llamacpp_tag(Some("")), LLAMACPP_DEFAULT_TAG);
    }

    #[test]
    fn installable_llamacpp_tag_rejects_source_only_latest_release() {
        // GitHub latest 现在是 v1.1.1，但 release 里只有 nightly-tag.txt，
        // 拿它拼资产名会 404，必须回退到可安装基线。
        assert_eq!(installable_llamacpp_tag("v1.1.1"), LLAMACPP_DEFAULT_TAG);
        assert_eq!(installable_llamacpp_tag(" b12728 "), LLAMACPP_DEFAULT_TAG);
        assert_eq!(installable_llamacpp_tag("b12973"), "b12973");
        assert_eq!(installable_llamacpp_tag("B13358"), "b13358");
    }

    #[test]
    fn llamacpp_asset_matches_current_platform_when_supported() {
        // 支持的平台上能拼出资源名，且一定含 tag 与 bin 段；不支持的平台返回 None。
        if let Some(asset) = llamacpp_asset("b12728") {
            assert!(asset.starts_with("llama-b12728-bin-"));
            assert!(asset.ends_with(".tar.gz") || asset.ends_with(".zip"));
        } else {
            assert!(llamacpp_platform_tag().is_none());
        }
    }

    #[test]
    fn copy_llamacpp_bundle_keeps_server_and_libs_together() {
        let root = std::env::temp_dir().join(format!(
            "foru-llamacpp-bundle-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src = root.join("llama-b99999");
        let dst = root.join("installed");
        std::fs::create_dir_all(&src).unwrap();
        let exe = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
        std::fs::write(src.join(exe), b"fake-binary").unwrap();
        let lib = if cfg!(windows) { "ggml.dll" } else { "libggml.dylib" };
        std::fs::write(src.join(lib), b"fake-lib").unwrap();
        let result = copy_llamacpp_bundle(&root, &dst).unwrap();
        assert!(result.is_file(), "应返回安装后的可执行文件");
        assert!(dst.join(exe).is_file());
        assert!(dst.join(lib).is_file(), "依赖库必须与主程序同目录，@rpath 才能解析");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// mlx-vlm 版本比较：installed >= required 才算满足（按数字段逐段比较）。


    #[test]
    fn version_at_least_compares_numeric_segments() {
        assert!(version_at_least("0.8.4", "0.8.4"));
        assert!(version_at_least("0.8.5", "0.8.4"));
        assert!(version_at_least("0.9.0", "0.8.4"));
        assert!(version_at_least("1.0.0", "0.8.4"));
        assert!(!version_at_least("0.8.1", "0.8.4"));
        assert!(!version_at_least("0.7.9", "0.8.4"));
        assert!(!version_at_least("", "0.8.4"));
    }

    /// 版本锁定不能低于硬下限：mlx-vlm 0.8.1 没有 minicpm5_moe。
    #[test]
    fn required_mlx_vlm_version_never_below_floor() {
        // 未锁定 → 用内置下限。
        assert_eq!(resolve_required_mlx_vlm_version(""), MLX_VLM_VERSION);
        assert_eq!(resolve_required_mlx_vlm_version("   "), MLX_VLM_VERSION);
        // 锁到更高版本 → 用锁定值。
        assert_eq!(resolve_required_mlx_vlm_version("0.9.1"), "0.9.1");
        // 锁到低于下限 → 仍然用下限（否则新架构又加载不了）。
        assert_eq!(resolve_required_mlx_vlm_version("0.8.1"), MLX_VLM_VERSION);
        // GitHub 分支地址原样透传，不做版本比较。
        let branch = "git+https://github.com/Blaizzy/mlx-vlm@main";
        assert_eq!(resolve_required_mlx_vlm_version(branch), branch);
    }

    /// 架构清单：读运行时 models 目录里的 .py 与子包，合成 model_type 列表。
    #[test]
    fn models_dir_lists_modules_and_packages() {
        let root = std::env::temp_dir().join(format!("foru_arch_list_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("runtime/bin");
        let models = root.join("runtime/lib/python3.99/site-packages/mlx_lm/models");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(models.join("minicpm5_moe")).unwrap();
        std::fs::write(models.join("qwen3.py"), b"# stub\n").unwrap();
        std::fs::write(models.join("__init__.py"), b"# stub\n").unwrap();
        let program = bin.join("mlx_lm.server");
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();

        let dir = mlx_models_dir(&program, "mlx_lm").expect("应定位到 models 目录");
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert!(names.contains(&"qwen3.py".to_string()), "{names:?}");
        assert!(names.contains(&"minicpm5_moe".to_string()), "{names:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn venv_python_uses_scripts_dir_on_windows() {
        let venv = Path::new("/tmp/mlx-venv");
        let python = venv_python(venv);
        if cfg!(windows) {
            assert!(python.ends_with("Scripts/python.exe"));
        } else {
            assert!(python.ends_with("bin/python"));
        }
        // 回归：安装/升级不应再依赖 venv/bin/pip（uv 创建的 venv 没有该文件）。
        assert!(!python.ends_with("pip"));
    }

    #[cfg(unix)]
    #[test]
    fn ensure_pip_bootstraps_uv_style_venv_without_pip_script() {
        use std::os::unix::fs::PermissionsExt;
        let temp = std::env::temp_dir().join(format!(
            "foru-ensure-pip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin = temp.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let marker = temp.join("pip-ready");
        let python = bin.join("python");
        // 模拟 uv venv：没有 bin/pip；pip 模块在 ensurepip 前不可用。
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"pip\" ]; then\n  [ -f {} ]\n  exit $?\nfi\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"ensurepip\" ]; then\n  touch {}\n  exit 0\nfi\nexit 0\n",
            marker.display(),
            marker.display()
        );
        std::fs::write(&python, script).unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!temp.join("pip").exists(), "前置条件：uv venv 没有 bin/pip 脚本");

        ensure_pip(&python, "测试运行时").unwrap();
        assert!(marker.exists(), "pip 缺失时应自动执行 ensurepip 引导");

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn pip_line_keeps_last_carriage_return_progress() {
        // pip 用 \r 刷新进度条，read_line 会把多次刷新拼在一行里。
        let (text, percent) = pip_line("Downloading mlx_lm-0.30.1.whl\r  42% |█████     |\n");
        assert!(text.contains("42%"));
        assert_eq!(percent, Some(42.0));
        assert_eq!(pip_line("Successfully installed mlx-lm\n").1, None);
    }

    #[test]
    fn version_marker_falls_back_when_probe_fails() {
        let tmp = std::env::temp_dir().join(format!(
            "foru-version-marker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        write_version_marker("mlx-vlm", &tmp, "0.8.5");
        assert_eq!(runtime_installed_version_marker("mlx-vlm", &tmp), "0.8.5");
        assert_eq!(
            runtime_version("mlx-vlm", &tmp),
            "0.8.5",
            "没有可用 venv 时应回退到安装标记"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn version_sort_key_covers_llama_build_and_semver() {
        assert_eq!(version_sort_key("b13358"), 13358);
        assert_eq!(version_sort_key("13358"), 13358);
        assert!(version_sort_key("0.32.2") > version_sort_key("0.31.9"));
        assert!(version_sort_key("v0.9.5") > version_sort_key("v0.9.4"));
        assert_eq!(version_sort_key("not-a-version"), 0);
    }

    #[test]
    fn parse_pypi_versions_filters_yanked_and_sorts() {
        let json: serde_json::Value = serde_json::json!({
            "releases": {
                "0.30.1": [{"yanked": false, "upload_time_iso_8601": "2026-12-10T01:02:03Z"}],
                "0.31.0": [{"yanked": true, "upload_time": "2026-12-12T00:00:00Z"}],
                "0.29.9": [{"yanked": false, "upload_time": "2026-11-01T00:00:00Z"}]
            }
        });
        let items = parse_pypi_versions(&json, 10);
        assert_eq!(items.len(), 2, "全 yank 的版本不能被当作可安装版本");
        assert_eq!(items[0].version, "0.30.1");
        assert_eq!(items[0].released_at, "2026-12-10");
    }

    #[test]
    fn parse_pypi_simple_versions_reads_wheel_and_sdist_names() {
        // 真实 PEP 503 simple 索引：每行一个 <a>，链接文字是 wheel / sdist 文件名。
        let html = r#"<html><body>
<a href="../../packages/ab/mlx_lm-0.32.2-py3-none-any.whl#sha256=deadbeef" data-requires-python="&gt;=3.11">mlx_lm-0.32.2-py3-none-any.whl</a><br/>
<a href="../../packages/cd/mlx_lm-0.32.2.tar.gz#sha256=cafe">mlx_lm-0.32.2.tar.gz</a><br/>
<a href="../../packages/ef/mlx_lm-0.16.1-py3-none-any.whl#sha256=1234">mlx_lm-0.16.1-py3-none-any.whl</a><br/>
</body></html>"#;
        let items = parse_pypi_simple_versions(html, "mlx-lm", 12);
        // 0.32.2 的 wheel + sdist 去重，只剩两个版本，且按 build 倒序。
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].version, "0.32.2");
        assert!(items[0].build > items[1].build);
        assert_eq!(items[1].version, "0.16.1");
    }

    #[test]
    fn merge_version_options_prefers_freshest_and_keeps_release_date() {
        // 场景：官方 JSON 拿到最新版本+日期，停更的镜像 JSON / simple 只有旧版本。
        // 合并后必须保留最新版及其日期，不能被旧源覆盖。
        let official = vec![
            RuntimeVersionOption { version: "0.32.2".into(), build: version_sort_key("0.32.2"), released_at: "2026-12-10".into() },
            RuntimeVersionOption { version: "0.31.0".into(), build: version_sort_key("0.31.0"), released_at: "2026-11-01".into() },
        ];
        let stale_mirror = vec![
            RuntimeVersionOption { version: "0.16.1".into(), build: version_sort_key("0.16.1"), released_at: "2024-07-23".into() },
        ];
        let simple_no_date = vec![
            RuntimeVersionOption { version: "0.32.2".into(), build: version_sort_key("0.32.2"), released_at: String::new() },
        ];
        let merged = merge_version_options(vec![stale_mirror, simple_no_date, official], 10);
        assert_eq!(merged[0].version, "0.32.2");
        assert_eq!(merged[0].released_at, "2026-12-10", "发布日期取非空来源，不被无日期的 simple 索引抹掉");
        assert_eq!(merged.last().unwrap().version, "0.16.1", "旧版本仍在列表里，但不影响最新判定");
    }

    #[test]
    fn merge_version_options_stale_json_cannot_hide_new_simple_versions() {
        // 复现截图故障：清华 JSON 冻结在 0.16.1，但 simple 索引已有 0.32.2。
        // 合并后「最新」必须是 0.32.2，而不是陈旧的 0.16.1。
        let stale_json = vec![RuntimeVersionOption {
            version: "0.16.1".into(),
            build: version_sort_key("0.16.1"),
            released_at: "2024-07-23".into(),
        }];
        let fresh_simple = vec![RuntimeVersionOption {
            version: "0.32.2".into(),
            build: version_sort_key("0.32.2"),
            released_at: String::new(),
        }];
        let merged = merge_version_options(vec![stale_json, fresh_simple], 10);
        assert_eq!(merged[0].version, "0.32.2", "simple 索引的新鲜版本必须盖过停更 JSON 的旧版本");
    }

    #[test]
    fn pypi_simple_urls_follow_pip_source_config() {
        let auto = RuntimeConfig::default();
        let urls = pypi_simple_urls(&auto, "mlx-lm");
        assert!(urls.iter().any(|u| u == "https://pypi.org/simple/mlx-lm/"));
        assert!(urls.iter().any(|u| u.contains("tsinghua")));
        let custom = RuntimeConfig {
            pip_index: "custom".into(),
            pip_custom: "https://mirror.local/simple".into(),
            ..RuntimeConfig::default()
        };
        let urls = pypi_simple_urls(&custom, "mlx-lm");
        assert!(urls.iter().any(|u| u == "https://mirror.local/simple/mlx-lm/"));
    }

    #[test]
    fn parse_mistralrs_atom_keeps_semver_tags_only() {
        let xml = r#"<feed>
<entry><updated>2026-12-14T00:00:00Z</updated><title>v0.9.4</title></entry>
<entry><updated>2026-12-15T00:00:00Z</updated><title>v0.9.5</title></entry>
<entry><updated>2026-12-16T00:00:00Z</updated><title>nightly</title></entry>
</feed>"#;
        let items = parse_mistralrs_atom(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].version, "v0.9.5");
        assert_eq!(items[0].released_at, "2026-12-15");
    }

    #[test]
    fn pip_direct_reference_detection() {
        // 普通版本号：必须走 `mlx-lm==<版本>`，不能被误判成 URL。
        assert!(!is_pip_direct_reference("0.32.2"));
        assert!(!is_pip_direct_reference("0.32.2.dev1"));
        assert!(!is_pip_direct_reference(""));
        // GitHub / VCS 引用：必须原样传给 pip。
        assert!(is_pip_direct_reference("git+https://github.com/cyxu0401/mlx-lm.git@xcy/add-minicpm5-moe"));
        assert!(is_pip_direct_reference("https://github.com/ml-explore/mlx-lm@main"));
        assert!(is_pip_direct_reference("mlx-lm @ git+https://github.com/x/y.git@br"));
        // 带前后空格也能识别。
        assert!(is_pip_direct_reference("  git+https://github.com/x/y.git  "));
    }

    #[test]
    fn mistralrs_asset_exists_on_supported_platforms() {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64")
            | ("macos", "x86_64")
            | ("linux", "x86_64")
            | ("linux", "aarch64") => assert!(mistralrs_asset().is_some()),
            _ => assert!(mistralrs_asset().is_none()),
        }
    }

    #[test]
    fn runtime_pip_args_cover_domestic_and_overseas() {
        let auto = pip_index_args(&RuntimeConfig::default());
        assert!(auto.iter().any(|a| a == "https://pypi.org/simple"));
        assert!(auto.iter().any(|a| a.contains("tsinghua")));
        let cn = RuntimeConfig {
            pip_index: "tsinghua".into(),
            ..Default::default()
        };
        assert!(pip_index_args(&cn).iter().any(|a| a.contains("tsinghua")));
        let custom = RuntimeConfig {
            pip_index: "custom".into(),
            pip_custom: "https://mirror.local/simple".into(),
            ..Default::default()
        };
        assert!(pip_index_args(&custom).iter().any(|a| a == "https://mirror.local/simple"));
        // 配置了 GitHub 代理时应先走国内 pip 镜像，避免 pip 卡在官方源。
        let behind_proxy = RuntimeConfig {
            github_proxy: "https://ghproxy.net".into(),
            ..Default::default()
        };
        let args = pip_index_args(&behind_proxy);
        assert_eq!(args[1], "https://pypi.tuna.tsinghua.edu.cn/simple");
        assert!(args.contains(&"https://pypi.org/simple".to_string()));
    }

    #[test]
    fn python_candidates_reject_impossible_version() {
        // 旧逻辑只检查 `-m venv --help`，会把 Python 3.9 当成满足 mlx-lm 0.32 的解释器。
        assert!(python_with_venv_min((99, 0)).is_none());
        if let Some(python) = which("python3") {
            if let Some(version) = python_version(&python) {
                assert!(version.0 >= 3);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn output_tail_keeps_pip_error() {
        use std::os::unix::process::ExitStatusExt;
        let mut stderr = String::new();
        for i in 0..15 {
            stderr.push_str(&format!("noise {i}\n"));
        }
        stderr.push_str("ERROR: No matching distribution found for mlx-lm==0.32.2\n");
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: Vec::new(),
            stderr: stderr.into_bytes(),
        };
        let tail = output_tail(&output);
        assert!(tail.contains("No matching distribution found"));
        assert!(!tail.contains("noise 0"));
    }

    #[test]
    fn github_proxy_is_preferred_when_configured() {
        let url = "https://github.com/owner/repo/releases/download/v1/a.tar.gz";
        // ghproxy.net 旧格式优先；其余内置网关兜底；直连最后。
        let urls = github_download_urls(url, "https://ghproxy.net");
        assert_eq!(urls[0], "https://ghproxy.net/github.com/owner/repo/releases/download/v1/a.tar.gz");
        assert_eq!(urls[1], "https://gh-proxy.com/https://github.com/owner/repo/releases/download/v1/a.tar.gz");
        assert_eq!(urls.last().map(String::as_str), Some(url));
        assert_eq!(urls.len(), 4);

        // gh-proxy.com 官方文档使用完整 https:// 格式，旧格式也应兼容。
        let urls = github_download_urls(url, "https://gh-proxy.com/");
        assert_eq!(urls[0], "https://gh-proxy.com/https://github.com/owner/repo/releases/download/v1/a.tar.gz");
        assert_eq!(urls[1], "https://gh-proxy.com/github.com/owner/repo/releases/download/v1/a.tar.gz");
        assert!(urls.iter().any(|candidate| candidate.starts_with("https://ghproxy.net/")));

        // 未配置代理时直连优先，但失败后仍有内置代理兜底。
        let urls = github_download_urls(url, "  ");
        assert_eq!(urls[0], url);
        assert_eq!(urls.len(), 4);
    }

    #[test]
    fn catalog_is_sorted_by_size() {
        let items = catalog();
        for pair in items.windows(2) {
            assert!(pair[0].size_gb <= pair[1].size_gb);
        }
    }

    /// 探测缓存：命中时不再起子进程重算；安装/升级后失效缓存能读到新值。
    #[test]
    fn runtime_probe_cache_hits_and_invalidates() {
        let tmp = std::env::temp_dir().join(format!(
            "foru-probe-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin = tmp.join("runtime/mlx-venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let python = bin.join("python");
        // 假解释器：按参数区分「读包版本」与「读解释器版本」两种调用。
        let write_script = |version: &str| {
            std::fs::write(
                &python,
                format!(
                    "#!/bin/sh\ncase \"$*\" in\n*importlib*) echo \"{version}\" ;;\n*) echo \"3 12\" ;;\nesac\n"
                ),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        };
        write_script("9.9.9");

        let rt = tokio::runtime::Runtime::new().unwrap();
        let first = rt.block_on(runtime_probe("mlx", &tmp));
        assert_eq!(first.version, "9.9.9");
        assert_eq!(first.python_version, "3.12");

        // 底层脚本变了，但缓存未失效前仍应返回旧值（说明没有重新起子进程）。
        write_script("8.8.8");
        let cached = rt.block_on(runtime_probe("mlx", &tmp));
        assert_eq!(cached.version, "9.9.9", "命中缓存时不应重新探测");

        // 安装/升级后调用失效，必须重新计算并读到新版本。
        invalidate_runtime_probe("mlx");
        let fresh = rt.block_on(runtime_probe("mlx", &tmp));
        assert_eq!(fresh.version, "8.8.8");

        invalidate_runtime_probe("mlx");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 自动安装后的 venv 路径应被 mlx_server_binary 识别（无需真实安装）。
    #[test]
    fn mlx_binary_finds_auto_installed_venv() {
        let tmp = std::env::temp_dir().join(format!("foru-mlx-venv-test-{}", std::process::id()));
        let bin = tmp.join("runtime/mlx-venv/bin");
        std::fs::create_dir_all(&bin).ok();
        let server = bin.join("mlx_lm.server");
        std::fs::write(&server, b"#!/bin/sh\n").ok();
        // data_dir 就是 tmp；mlx_server_binary 会查 tmp/runtime/mlx-venv/bin/mlx_lm.server。
        let found = mlx_server_binary(&tmp);
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(found.is_some(), "应识别自动安装到 venv 的 mlx_lm.server");
        assert!(found.unwrap().ends_with("mlx_lm.server"));
    }

    /// 内置资源目录一旦设置，应优先于 data_dir / 系统路径被查找。
    /// 用真实项目资源目录（prepare-engines.sh 产物）验证；若资源未准备则跳过。
    #[test]
    fn bundled_llama_server_is_discoverable() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let bundled = manifest.join("resources/engine/llama/llama-server");
        if !bundled.is_file() {
            eprintln!("跳过：内置 llama-server 未准备，先运行 scripts/prepare-engines.sh");
            return;
        }
        set_resource_dir(manifest.to_path_buf());
        let found = llama_server_binary(Path::new("/nonexistent-data-dir"));
        assert!(found.is_some(), "应能从内置资源找到 llama-server");
        assert!(found.unwrap().ends_with("llama-server"));
    }

    #[test]
    fn symlink_exe_includes_real_binary_dir() {
        // macOS current_exe() 会返回软链路径，必须同时把软链解析后的真实目录
        // 加入候选，否则 ~/.local/bin/foru 启动时找不到内置 llama-server。
        let temp = std::env::temp_dir().join(format!(
            "foru-symlink-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let real = temp.join("real").join("foru");
        let link = temp.join("bin").join("foru");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::fs::write(&real, b"stub").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let dirs = exe_dirs_for(&link);
        // canonicalize 也会解析 /tmp -> /private/tmp，因此比较 canonical 后的真实目录。
        let real_dir = std::fs::canonicalize(real.parent().unwrap()).unwrap();
        assert!(dirs.contains(&real_dir));
        assert!(dirs.contains(&link.parent().unwrap().to_path_buf()));
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn release_bundle_path_is_in_candidates() {
        let resources = Path::new("/Applications/ForU.app/Contents/Resources");
        let candidates = bundled_candidates(Some(resources), None, "llama", "llama-server");
        assert!(candidates.iter().any(|p| p
            == Path::new("/Applications/ForU.app/Contents/Resources/resources/engine/llama/llama-server")));

        let macos = Path::new("/Applications/ForU.app/Contents/MacOS");
        let candidates = bundled_candidates(None, Some(macos), "llama", "llama-server");
        assert!(candidates.iter().any(|p| p
            == Path::new("/Applications/ForU.app/Contents/MacOS/../Resources/resources/engine/llama/llama-server")));
    }

    /// dev 模式：resource_dir 为空时，仍需从 target/<profile>/resources/engine 找到内置引擎，
    /// 否则每次改代码都要打包才能加载模型。
    #[test]
    fn dev_target_resources_path_is_in_candidates() {
        // 仅验证路径拼接逻辑，用一个中性的假 dev 目录即可，不指向真实编译产物。
        let exe_dir = Path::new("/fake/foru-dev/debug");
        let candidates = bundled_candidates(None, Some(exe_dir), "llama", "llama-server");
        assert!(candidates.iter().any(|p| p
            == Path::new("/fake/foru-dev/debug/resources/engine/llama/llama-server")));
    }

    #[test]
    fn normalize_semver_tag_strips_v_and_prerelease() {
        assert_eq!(normalize_semver_tag("v0.40.25"), "0.40.25");
        assert_eq!(normalize_semver_tag("  V0.40.25-rc1 "), "0.40.25");
        assert_eq!(normalize_semver_tag("0.40.25"), "0.40.25");
        assert_eq!(normalize_semver_tag("v1"), "");
        assert_eq!(normalize_semver_tag("not-a-version"), "");
    }

    #[test]
    fn parse_ollama_atom_latest_reads_first_stable_tag() {
        let xml = r#"<?xml version="1.0"?>
<feed>
  <entry><title>v0.40.25</title><updated>2026-12-25T00:00:00Z</updated></entry>
  <entry><title>v0.40.24</title><updated>2026-12-24T00:00:00Z</updated></entry>
</feed>"#;
        assert_eq!(parse_ollama_atom_latest(xml), "0.40.25");
        assert_eq!(parse_ollama_atom_latest("<feed></feed>"), "");
    }

    #[test]
    fn ollama_install_method_from_path_recognizes_homebrew_and_standalone() {
        assert_eq!(
            ollama_install_method_from_path(Some(Path::new("/opt/homebrew/bin/ollama"))),
            Some("homebrew")
        );
        assert_eq!(
            ollama_install_method_from_path(Some(Path::new(
                "/opt/homebrew/Cellar/ollama/0.40.19/bin/ollama"
            ))),
            Some("homebrew")
        );
        assert_eq!(
            ollama_install_method_from_path(Some(Path::new("/Users/demo/.ollama/bin/ollama"))),
            Some("standalone")
        );
        assert_eq!(ollama_install_method_from_path(Some(Path::new("/usr/local/bin/ollama"))), None);
        assert_eq!(ollama_install_method_from_path(None), None);
    }

    #[test]
    fn brew_service_started_detects_ollama_daemon_only() {
        assert!(brew_service_started(
            "Name       Status    User     File\nollama     started   demo     ~/Library/LaunchAgents/homebrew.mxcl.ollama.plist\n"
        ));
        assert!(!brew_service_started("ollama     stopped   demo\n"));
        assert!(!brew_service_started("ollama     none      demo\n"));
        assert!(!brew_service_started(""));
    }
}
