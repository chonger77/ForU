//! 外部服务进程管理：在应用内启动/停止 Ollama 与 LM Studio 本地服务。
//!
//! 方案（已评估）：
//! - 优先用 CLI 启动（`ollama serve` / `lms server start`），进程由本应用持有，
//!   可精确停止；启动后轮询端口直到健康检查通过。
//! - CLI 不存在时回退到 `open -a` 唤起 GUI App，由用户在 App 内开启服务。
//! - 全程只访问 127.0.0.1，不引入任何付费/凭证依赖。

use std::collections::HashMap;
use std::process::Child;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::Client;
use tauri::{AppHandle, Emitter};

use crate::constants::{
    LMSTUDIO_PORT, OLLAMA_PORT, SERVICE_POLL_INTERVAL_MS, SERVICE_START_TIMEOUT_SECS,
};
use crate::error::{AppError, AppResult};
use crate::types::ServiceStatus;

/// 记录由本应用 spawn 的服务子进程，供精确停止。
pub struct ServicePool {
    children: Mutex<HashMap<String, Child>>,
}

impl ServicePool {
    pub fn new() -> Self {
        Self {
            children: Mutex::new(HashMap::new()),
        }
    }

    pub fn has(&self, kind: &str) -> bool {
        self.is_running(kind)
    }

    fn is_running(&self, kind: &str) -> bool {
        self.children
            .lock()
            .map(|m| m.get(kind).is_some())
            .unwrap_or(false)
    }

    pub fn insert(&self, kind: &str, child: Child) {
        if let Ok(mut m) = self.children.lock() {
            // 旧进程先尝试回收，避免僵尸。
            if let Some(mut old) = m.remove(kind) {
                let _ = old.kill();
                let _ = old.wait();
            }
            m.insert(kind.to_string(), child);
        }
    }

    pub fn stop(&self, kind: &str) -> bool {
        if let Ok(mut m) = self.children.lock() {
            if let Some(mut child) = m.remove(kind) {
                let _ = child.kill();
                let _ = child.wait();
                return true;
            }
        }
        false
    }

    /// 退出时的服务收尾：**只回收由本应用自己 spawn 的服务进程**。
    ///
    /// 严格不终止用户独立启动的外部服务（Ollama / LM Studio / 其它 OpenAI
    /// Compatible 服务）——这些进程不是 ForU 创建的，应用退出时无权杀掉它们。
    /// 旧实现在此调用 terminate_external() 用 `pkill -x ollama` 杀掉所有 ollama
    /// 进程，属于误杀用户外部服务，已移除。
    ///
    /// 区分口径：
    /// - `children` 里是 ForU 自己 spawn 的服务进程 → 退出时必须回收；
    /// - 外部服务不在 `children` 里 → 退出时完全不碰（既不 kill 也不卸载其模型）；
    /// - 用户主动在设置页点「停止并卸载」时，才走 providers::stop() 那条显式
    ///   授权路径去 terminate_external()，与本退出路径无关。
    pub fn stop_all_on_exit(&self, timeout: Duration) {
        self.stop_owned_children_with_timeout(timeout);
    }

    /// 仅停止本应用自己 spawn 的子进程，不触碰任何外部服务状态。
    ///
    /// 优雅收尾：先请求正常退出（Unix SIGTERM），有界等待；超时后受控强制
    /// 终止（SIGKILL / Windows TerminateProcess）；最后 wait() 回收避免僵尸。
    pub fn stop_owned_children_with_timeout(&self, timeout: Duration) {
        if let Ok(mut m) = self.children.lock() {
            for (kind, mut child) in m.drain() {
                #[cfg(unix)]
                {
                    // 先礼后兵：TERM 让服务有机会释放监听端口与显存。
                    super::sidecar::send_signal(child.id(), "TERM");
                }
                let deadline = Instant::now() + timeout;
                while Instant::now() < deadline {
                    if child.try_wait().ok().flatten().is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                // 超时仍在：强制终止并回收。对已退出的进程重复 kill 是安全的空操作。
                if child.try_wait().ok().flatten().is_none() {
                    let _ = child.kill();
                }
                let _ = child.wait();
                log::info!("退出时已回收本应用服务进程: {kind}");
            }
        }
    }

    /// 用户主动「停止并卸载」单个外部服务时使用：先卸载驻留模型释放显存，
    /// 再停本应用 spawn 的同名服务。仅在显式授权路径调用，退出流程不得使用。
    pub fn stop_all_with_timeout(&self, timeout: Duration) {
        unload_ollama_models_sync_with_timeout(timeout);
        if let Ok(mut m) = self.children.lock() {
            for (_, mut child) in m.drain() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

/// 极简同步 HTTP（仅 127.0.0.1），供应用退出钩子使用——那里没有 tokio runtime。
fn sync_http(port: u16, path: &str, body: Option<&str>, deadline: Instant) -> Option<String> {
    use std::io::{Read, Write};

    let remaining = || deadline.saturating_duration_since(Instant::now());
    if remaining().is_zero() {
        return None;
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = std::net::TcpStream::connect_timeout(
        &addr,
        remaining().min(Duration::from_millis(800)),
    )
    .ok()?;
    stream
        .set_read_timeout(Some(remaining().min(Duration::from_secs(1))))
        .ok()?;
    stream
        .set_write_timeout(Some(remaining().min(Duration::from_secs(1))))
        .ok()?;
    let (method, headers) = match body {
        Some(b) => (
            "POST",
            format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()),
        ),
        None => ("GET", String::new()),
    };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{headers}\r\n{}",
        body.unwrap_or("")
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    let start = response.find("\r\n\r\n")? + 4;
    Some(response[start..].to_string())
}

/// 同步卸载本机 Ollama 的全部驻留模型，返回卸载数量。
fn unload_ollama_models_sync_with_timeout(timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    let Some(text) = sync_http(OLLAMA_PORT, "/api/ps", None, deadline) else {
        return 0;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return 0;
    };
    let Some(models) = value.get("models").and_then(|v| v.as_array()) else {
        return 0;
    };
    let names: Vec<String> = models
        .iter()
        .filter_map(|m| {
            m.get("name")
                .or_else(|| m.get("model"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    let mut unloaded = 0;
    for name in names {
        if Instant::now() >= deadline {
            break;
        }
        let body = serde_json::json!({ "model": name, "keep_alive": 0, "prompt": "" }).to_string();
        if sync_http(OLLAMA_PORT, "/api/generate", Some(&body), deadline).is_some() {
            unloaded += 1;
        }
    }
    if unloaded > 0 {
        log::info!("已卸载 {unloaded} 个 Ollama 驻留模型");
    }
    unloaded
}

/// GUI 应用（从 Dock/Finder/开始菜单启动）继承的 PATH 通常只有系统目录，不含
/// Homebrew（`/opt/homebrew/bin`、`/usr/local/bin`）等用户级 CLI 目录；而用户在终端里
/// 因 shell profile 追加了这些目录，所以能找到 `ollama` / `lms`。这会造成「终端能启动、
/// 软件内找不到 CLI」的不一致。这里把这些常见目录补进 PATH，供查找与子进程继承。
pub fn augmented_path() -> std::ffi::OsString {
    let base = std::env::var_os("PATH").unwrap_or_default();
    let mut paths: Vec<std::path::PathBuf> = std::env::split_paths(&base).collect();

    let mut extra: Vec<std::path::PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        extra.push(home.join(".local/bin"));
        extra.push(home.join(".cargo/bin"));
        // LM Studio CLI 的用户级安装位置
        extra.push(home.join(".lmstudio/bin"));
    }
    #[cfg(target_os = "macos")]
    {
        extra.push(std::path::PathBuf::from("/opt/homebrew/bin"));
        extra.push(std::path::PathBuf::from("/usr/local/bin"));
    }
    #[cfg(target_os = "linux")]
    {
        extra.push(std::path::PathBuf::from("/usr/local/bin"));
    }

    for dir in extra {
        if dir.is_dir() && !paths.contains(&dir) {
            paths.push(dir);
        }
    }
    std::env::join_paths(paths).unwrap_or(base)
}

fn which(bin: &str) -> Option<std::path::PathBuf> {
    let path_var = augmented_path();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 本机是否安装了对应服务（CLI 或桌面 App）。供前端把「本地已有」的服务置顶展示。
pub fn is_installed(kind: &str) -> bool {
    match kind {
        "ollama" => which("ollama").is_some() || app_installed("Ollama"),
        "lmstudio" => which("lms").is_some() || app_installed("LM Studio"),
        _ => false,
    }
}

/// 停止由本应用在外部（终端 / GUI）已有服务：卸载驻留模型后，尝试终止服务进程。
///
/// 说明：用户主动点击「停止并卸载」即视为授权停止本机该服务。对内置 ollama/lmstudio
/// 使用平台相关的精确命令，避免误杀无关进程；自定义服务商仍走其自身的 stop_cmd。
/// 返回是否成功向进程发出停止信号。
pub fn terminate_external(kind: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        let image = if kind == "ollama" {
            "ollama.exe"
        } else {
            "LM Studio.exe"
        };
        std::process::Command::new("taskkill")
            .args(["/F", "/IM", image])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "windows"))]
    {
        // macOS / Linux：ollama 进程名精确匹配，不会误杀 shell 自身；
        // LM Studio 用官方 CLI 停止 server，不影响 GUI 主程序。
        let ok = if kind == "ollama" {
            std::process::Command::new("pkill")
                .arg("-x")
                .arg("ollama")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        } else if kind == "lmstudio" {
            // 用增强 PATH 查找 lms，GUI 启动时 PATH 不含 Homebrew 也能停服务。
            let lms = which("lms").unwrap_or_else(|| std::path::PathBuf::from("lms"));
            std::process::Command::new(lms)
                .args(["server", "stop"])
                .env("PATH", augmented_path())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        } else {
            false
        };
        ok
    }
}

fn app_installed(app_name: &str) -> bool {
    if let Some(home) = dirs::home_dir() {
        let p = home.join("Applications").join(format!("{app_name}.app"));
        if p.exists() {
            return true;
        }
    }
    std::path::Path::new(&format!("/Applications/{app_name}.app")).exists()
}

pub async fn ollama_healthy(http: &Client) -> bool {
    let base = format!("http://127.0.0.1:{OLLAMA_PORT}");
    http.get(format!("{base}/api/tags"))
        .timeout(Duration::from_millis(1200))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

pub async fn lmstudio_healthy(http: &Client) -> bool {
    let base = format!("http://127.0.0.1:{LMSTUDIO_PORT}");
    http.get(format!("{base}/v1/models"))
        .timeout(Duration::from_millis(1200))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

pub async fn status(kind: &str, http: &Client, pool: &ServicePool) -> ServiceStatus {
    let (installed, launch_hint) = match kind {
        "ollama" => {
            let cli = which("ollama");
            let app = app_installed("Ollama");
            let installed = cli.is_some() || app;
            let hint = if let Some(p) = &cli {
                Some(p.to_string_lossy().to_string())
            } else if app {
                Some("/Applications/Ollama.app".into())
            } else {
                None
            };
            (installed, hint)
        }
        "lmstudio" => {
            let cli = which("lms");
            let app = app_installed("LM Studio");
            let installed = cli.is_some() || app;
            let hint = if let Some(p) = &cli {
                Some(p.to_string_lossy().to_string())
            } else if app {
                Some("/Applications/LM Studio.app".into())
            } else {
                None
            };
            (installed, hint)
        }
        _ => (false, None),
    };
    let running = match kind {
        "ollama" => ollama_healthy(http).await,
        "lmstudio" => lmstudio_healthy(http).await,
        _ => false,
    };
    // running 以实际端口健康检查为准（GUI 唤起的 `open` 子进程会立即退出，
    // 不能作为运行依据）；pool 仅记录由本应用启动、可供停止的进程。
    let _ = pool;
    ServiceStatus {
        kind: kind.to_string(),
        installed,
        running,
        launch_hint,
        message: None,
    }
}

async fn wait_until_healthy(http: &Client, kind: &str) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(SERVICE_START_TIMEOUT_SECS);
    loop {
        let ok = match kind {
            "ollama" => ollama_healthy(http).await,
            "lmstudio" => lmstudio_healthy(http).await,
            _ => false,
        };
        if ok {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(SERVICE_POLL_INTERVAL_MS)).await;
    }
}

/// 在应用内启动外部服务。返回最新的服务状态。
pub async fn start(
    kind: &str,
    http: &Client,
    pool: &ServicePool,
    app: &AppHandle,
) -> AppResult<ServiceStatus> {
    if !matches!(kind, "ollama" | "lmstudio") {
        return Err(AppError::Config("未知的服务类型".into()));
    }

    // 已经健康则直接返回。
    let healthy = match kind {
        "ollama" => ollama_healthy(http).await,
        _ => lmstudio_healthy(http).await,
    };
    if healthy {
        return Ok(status(kind, http, pool).await);
    }

    let _ = app.emit(
        "service:status",
        serde_json::json!({ "kind": kind, "phase": "starting" }),
    );

    let spawned = match kind {
        "ollama" => {
            if let Some(bin) = which("ollama") {
                std::process::Command::new(bin)
                    .arg("serve")
                    .env("PATH", augmented_path())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok()
            } else if app_installed("Ollama") {
                std::process::Command::new("/usr/bin/open")
                    .arg("-a")
                    .arg("Ollama")
                    .spawn()
                    .ok()
            } else {
                None
            }
        }
        _ => {
            if let Some(bin) = which("lms") {
                std::process::Command::new(bin)
                    .args(["server", "start"])
                    .env("PATH", augmented_path())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok()
            } else if app_installed("LM Studio") {
                std::process::Command::new("/usr/bin/open")
                    .arg("-a")
                    .arg("LM Studio")
                    .spawn()
                    .ok()
            } else {
                None
            }
        }
    };

    if let Some(child) = spawned {
        pool.insert(kind, child);
    } else {
        return Err(AppError::Engine(format!(
            "未在本机找到 {}。请先安装 {}，或在设置中配置启动命令。",
            if kind == "ollama" { "Ollama" } else { "LM Studio" },
            if kind == "ollama" { "Ollama" } else { "LM Studio" }
        )));
    }

    let ok = wait_until_healthy(http, kind).await;
    let st = status(kind, http, pool).await;
    let _ = app.emit(
        "service:status",
        serde_json::json!({
            "kind": kind,
            "phase": if ok { "ready" } else { "timeout" },
            "running": st.running,
        }),
    );
    if !ok {
        return Err(AppError::Engine(format!(
            "{} 已启动但服务未就绪，请在应用内开启 Local Server 后重试",
            if kind == "ollama" { "Ollama" } else { "LM Studio" }
        )));
    }
    Ok(st)
}

pub async fn stop(kind: &str, http: &Client, pool: &ServicePool) -> AppResult<ServiceStatus> {
    if !matches!(kind, "ollama" | "lmstudio") {
        return Err(AppError::Config("未知的服务类型".into()));
    }
    let base = format!("http://127.0.0.1:{OLLAMA_PORT}");
    // 无论服务由谁启动，先通过 API 卸载驻留模型——这是释放内存/显存的关键步骤。
    let report = if kind == "ollama" {
        match crate::engine::ollama::OllamaAdapter::unload_all(http, &base).await {
            Ok(report) => report,
            // 连驻留模型列表都查不到：不能报「已释放」，得说清楚失败原因。
            Err(err) => crate::engine::ollama::UnloadReport {
                unloaded: 0,
                failures: vec![err.message().to_string()],
            },
        }
    } else {
        crate::engine::ollama::UnloadReport::default()
    };
    // 停止由本应用启动的进程。
    let owned_stopped = pool.stop(kind);
    // 外部（终端 / GUI）启动的服务：用户主动停止即视为授权，尝试终止进程。
    // 即使进程保留，驻留模型已在上面卸载，内存/显存已释放。
    let external_stopped = terminate_external(kind);
    log::info!(
        "停止 {kind}：卸载 {} 个驻留模型；本应用进程={owned_stopped}，外部进程={external_stopped}",
        report.unloaded
    );
    let mut st = status(kind, http, pool).await;
    // 卸载失败必须让用户看见：服务虽然停了，但权重还占着内存——只写日志等于
    // 让用户以为内存已经释放。
    if !report.failures.is_empty() {
        st.message = Some(format!(
            "已卸载 {} 个驻留模型，但 {} 个卸载失败：{}（权重可能仍占用内存）",
            report.unloaded,
            report.failures.len(),
            report.failures.join("；")
        ));
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_cleanup_honors_zero_timeout() {
        let pool = ServicePool::new();
        let started = Instant::now();
        pool.stop_all_with_timeout(Duration::ZERO);
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(sync_http(OLLAMA_PORT, "/api/ps", None, Instant::now()).is_none());
    }

    /// 退出清理只回收本应用自己 spawn 的子进程。
    /// 这是「外部服务保护」的核心回归：退出路径绝不能 pkill 用户的
    /// Ollama / LM Studio。空 children 时 stop_all_on_exit 必须是纯空转，
    /// 不访问任何外部服务端口（否则等于在干预外部进程）。
    #[test]
    fn exit_cleanup_empty_pool_never_touches_external_services() {
        let pool = ServicePool::new();
        let started = Instant::now();
        pool.stop_all_on_exit(Duration::from_millis(200));
        // 空池应在远小于超时时间内返回：没有任何 HTTP/kill 外部动作。
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "空池退出清理耗时过长，疑似访问了外部服务: {:?}",
            started.elapsed()
        );
        // 确认 children 仍为空（没有被外部逻辑污染）。
        assert!(pool.children.lock().unwrap().is_empty());
    }

    /// 退出清理必须真正杀掉本应用 spawn 的子进程，并清空池。
    #[cfg(unix)]
    #[test]
    fn exit_cleanup_reaps_owned_child_process() {
        use std::process::{Command, Stdio};

        let pool = ServicePool::new();
        // 无害的长睡进程，模拟本应用 spawn 的服务子进程。
        let child = Command::new("/bin/sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        pool.insert("test-owned", child);
        assert!(pool.has("test-owned"));

        pool.stop_all_on_exit(Duration::from_secs(2));

        // 池已清空；进程已被回收（kill -0 失败）。
        assert!(!pool.has("test-owned"));
        let alive = Command::new("/bin/kill")
            .arg("-0")
            .arg(pid.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(!alive, "退出清理未回收本应用子进程 pid={pid}");
    }

    /// 未知服务类型的终止必须安全空转，不能误杀任何进程。
    /// （真正的 ollama/lmstudio 终止会 pkill，不在单测里跑，避免影响开发环境。）
    #[test]
    fn terminate_external_unknown_kind_is_noop() {
        assert!(!terminate_external("unknown-service"));
    }

    #[test]
    fn augmented_path_keeps_original_entries() {
        let original = std::env::var_os("PATH").unwrap_or_default();
        let original_dirs: Vec<_> = std::env::split_paths(&original).collect();
        let augmented = augmented_path();
        let augmented_dirs: Vec<_> = std::env::split_paths(&augmented).collect();
        // 原有 PATH 每一项都必须保留，顺序不变。
        for dir in original_dirs {
            assert!(
                augmented_dirs.contains(&dir),
                "增强 PATH 丢失了原有目录：{}",
                dir.display()
            );
        }
    }

    #[test]
    fn augmented_path_adds_homebrew_on_macos() {
        let augmented = augmented_path();
        let dirs: Vec<_> = std::env::split_paths(&augmented).collect();
        #[cfg(target_os = "macos")]
        {
            // 只有该目录真实存在时才应被加入（避免污染不存在的路径）。
            if std::path::Path::new("/opt/homebrew/bin").is_dir() {
                assert!(
                    dirs.contains(&std::path::PathBuf::from("/opt/homebrew/bin")),
                    "增强 PATH 未包含 Homebrew CLI 目录"
                );
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = dirs;
        }
    }

    #[test]
    fn which_finds_binary_in_augmented_dirs() {
        // 用 augmented_path 查找系统一定存在的 `sh`，验证查找链路可用。
        let found = which("sh");
        assert!(found.is_some(), "增强 PATH 下应能找到 sh");
        assert!(found.unwrap().is_file());
    }
}
