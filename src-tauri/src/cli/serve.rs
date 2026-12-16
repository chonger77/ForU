//! `foru serve`：无 GUI 启动 OpenAI 兼容 API 服务。
//!
//! 与 GUI 的 setup 流程共用同一套组件（EngineManager / ApiServer / DB），
//! 只是不构建 Tauri 窗口、不注册 IPC 命令。AppHandle 传 None，事件推送被跳过。

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use crate::api_server::{ApiConfig, ApiServer};
use crate::cli::agents;
use crate::cli::models;
use crate::constants::USER_AGENT;
use crate::engine::manager::EngineManager;
use crate::engine::registry;
use crate::error::{AppError, AppResult};
use crate::infra::db::{self, Db};
use crate::infra::migrations;
use crate::platform;
use crate::state::AppPaths;

/// `foru serve` 参数。
#[derive(Debug, Default)]
pub struct ServeArgs {
    pub port: Option<u16>,
    pub key: Option<String>,
    pub model: Option<String>,
    pub no_warm: bool,
}

/// 手写参数解析：只需支持少量 flag，避免引入 clap 依赖。
pub fn parse_serve(args: &[String]) -> AppResult<ServeArgs> {
    let mut out = ServeArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| AppError::Config("--port 缺少数值".into()))?;
                out.port = Some(
                    value
                        .parse::<u16>()
                        .map_err(|_| AppError::Config(format!("无效的端口: {value}")))?,
                );
                i += 2;
            }
            "--key" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| AppError::Config("--key 缺少值".into()))?;
                out.key = Some(value.clone());
                i += 2;
            }
            "--model" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| AppError::Config("--model 缺少值".into()))?;
                out.model = Some(value.clone());
                i += 2;
            }
            "--no-warm" => {
                out.no_warm = true;
                i += 1;
            }
            other => {
                return Err(AppError::Config(format!(
                    "serve 不支持参数 `{other}`。运行 `foru help` 查看用法。"
                )));
            }
        }
    }
    Ok(out)
}

/// 构造 CLI 需要的引擎运行时（无 AppHandle）。
pub(crate) struct CliRuntime {
    pub db: Db,
    pub engine: Arc<EngineManager>,
}

/// 供 serve 与 launch 共用的运行时初始化。
pub(crate) fn init_runtime() -> AppResult<CliRuntime> {
    let paths = AppPaths::resolve_headless()?;

    // 让引擎能定位内置运行时（llama-server / MLX）。
    // CLI 二进制与 GUI 二进制同在 Contents/MacOS/ 时，exe 相对路径候选命中。
    if let Ok(exe) = std::env::current_exe() {
        // macOS 上 current_exe() 可能是 ~/.local/bin/foru 这样的软链；
        // 解析到真实二进制后再定位资源目录，避免内置引擎查找失败。
        let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
        if let Some(exe_dir) = exe.parent() {
            registry::set_resource_dir(exe_dir.to_path_buf());
        }
    }

    let mut conn = db::open(&paths.db_path)?;
    migrations::run(&mut conn)?;

    // 运行时中心配置（镜像源 / 固定版本），与 GUI 启动流程一致。
    let runtime_config = registry::load_runtime_config(&conn);
    registry::set_runtime_config(runtime_config);

    let db: Db = Arc::new(std::sync::Mutex::new(conn));
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .http2_keep_alive_interval(std::time::Duration::from_secs(20))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(10))
        .pool_max_idle_per_host(crate::constants::DOWNLOAD_SEGMENTS * 2)
        .pool_idle_timeout(std::time::Duration::from_secs(90))
        .tcp_keepalive(std::time::Duration::from_secs(30))
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| AppError::Http(format!("HTTP 客户端初始化失败: {e}")))?;
    let hw = platform::probe();
    let engine = EngineManager::new(None, db.clone(), http, paths.clone(), hw);

    Ok(CliRuntime { db, engine })
}

/// CLI 专用 API Key 在 Secret Service 中的作用域与名称。
const CLI_KEY_SCOPE: &str = "user";
const CLI_KEY_NAME: &str = "cliApiKey";

/// 从 Secret Service 读取 CLI 专用 Key（严格语义）。
/// NotFound → Ok(None)（从未配置）；其它错误 → 明确返回，绝不静默当空。
fn read_cli_key_strict(conn: &rusqlite::Connection) -> AppResult<Option<String>> {
    use crate::config::secrets::{get_secret_detailed, SecretErrorKind};
    match get_secret_detailed(conn, CLI_KEY_SCOPE, CLI_KEY_NAME) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind == SecretErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::Secret(error.kind.as_str().to_string())),
    }
}

/// 首次初始化 CLI Key：生成并写入 Secret Service（不写 KV）。
///
/// P1.1-C：只有「确无凭据、也无孤儿引用」时才允许首次生成。孤儿引用
/// （数据库有登记、钥匙串条目丢失）必须走用户重新配置流程，不能静默
/// 生成一个新 Key 冒充用户的原凭据。
fn init_cli_key(conn: &rusqlite::Connection) -> AppResult<String> {
    if crate::config::secrets::is_orphan_reference(conn, CLI_KEY_SCOPE, CLI_KEY_NAME) {
        return Err(AppError::Secret("missing_credential".into()));
    }
    let generated = uuid::Uuid::new_v4().simple().to_string();
    crate::config::secrets::set_secret(conn, CLI_KEY_SCOPE, CLI_KEY_NAME, &generated)?;
    Ok(generated)
}

/// 读取生效的 API 配置。CLI 参数优先于持久化设置。
///
/// P1.1-B：CLI Key 只从 Secret Service 读取，不再明文写回 SQLite；
/// 已有凭据读取失败（后端不可用/损坏）直接报错，不生成新 Key。
pub(crate) fn resolve_api_config(rt: &CliRuntime, args: &ServeArgs) -> AppResult<ApiConfig> {
    let settings = {
        let conn = rt
            .db
            .lock()
            .map_err(|_| AppError::Db("数据库锁已中毒".into()))?;
        crate::commands::settings::load(&conn)
    };

    let port = args.port.unwrap_or(settings.api_port);
    // 命令行显式 --key 优先；其次桌面 API Key；最后 CLI 专用 Key（Secret Service）。
    let explicit = args.key.clone().filter(|k| !k.trim().is_empty());
    let key = if let Some(k) = explicit {
        k
    } else if !settings.api_key.trim().is_empty() {
        settings.api_key.clone()
    } else {
        let mut conn = rt
            .db
            .lock()
            .map_err(|_| AppError::Db("数据库锁已中毒".into()))?;
        match read_cli_key_strict(&conn)? {
            Some(k) if !k.trim().is_empty() => k,
            // 明确首次初始化：无任何凭据时生成一个并安全存储。
            _ => init_cli_key(&conn)?,
        }
    };
    Ok(ApiConfig {
        port,
        key,
        max_tokens: settings.max_tokens,
    })
}

/// 启动 headless 服务并阻塞直到 Ctrl+C。
pub fn run_serve(mut args: ServeArgs) -> AppResult<()> {
    // 后台启动时由环境变量传 Key，避免 API Key 出现在 `ps` 的命令行参数里。
    // 显式 --key 仍优先；`foru env` 导出的 FORU_API_KEY 也能被这里直接复用。
    if args.key.as_deref().map(str::trim).unwrap_or("").is_empty() {
        if let Ok(env_key) = std::env::var("FORU_API_KEY") {
            if !env_key.trim().is_empty() {
                args.key = Some(env_key);
            }
        }
    }

    // 先探测端口：重复启动是常见操作（忘记上一个终端里的 serve），
    // 直接抛 "Address already in use" 对用户毫无帮助。
    let (configured_port, stored_key) = load_api_credentials()?;
    let port = args.port.unwrap_or(configured_port);
    let effective_key = args.key.clone().unwrap_or(stored_key);

    let running = probe_service(port);

    // 只是重复执行 serve：不要为了打印状态又弹一次模型菜单。
    if running && args.model.is_none() {
        println!("ForU API 服务已在端口 {port} 运行，无需重复启动。");
        println!("  Base URL:  http://127.0.0.1:{port}/v1");
        println!("  API Key:   {}", display_key(&effective_key));
        println!("  模型列表:  http://127.0.0.1:{port}/v1/models");
        println!("  健康检查:  http://127.0.0.1:{port}/health");
        println!("  如需第二个实例: foru serve --port {}", next_port(port));
        println!("  若这是桌面端内置服务，可在「设置 → API 服务」关闭后再占用该端口。");
        return Ok(());
    }
    if !running && port_is_open(port) {
        return Err(AppError::Config(format!(
            "端口 {port} 已被其他程序占用。请用 `foru serve --port <其他端口>` 换端口，或关闭占用该端口的程序。"
        )));
    }

    // 选择模型：显式 --model 优先；有 TTY 且有多个模型时弹菜单；非交互沿用当前/首个。
    // 选中后立即持久化 active_target，服务启动和首次请求都靠它自动加载。
    let selected = models::pick_interactive(args.model.as_deref(), false)?;
    let target = models::target_for(&selected);
    models::persist_target(&target)?;
    let selected_model = target.model_id.clone();

    if running {
        let current = models::control_ready(port, &effective_key)?;
        if current.model_id.as_deref() == Some(selected_model.as_str()) {
            println!("运行中的服务已加载目标模型：{}", selected_model);
        } else {
            let status = models::control_use(port, &effective_key, &target)?;
            println!("运行中的服务已切换模型：{}（状态：{}）", selected_model, status.state);
        }
        println!("  Base URL:  http://127.0.0.1:{port}/v1");
        println!("  API Key:   {}", display_key(&effective_key));
        return Ok(());
    }

    let rt = init_runtime()?;
    let config = resolve_api_config(&rt, &args)?;
    let serve_port = config.port;
    // 记录真正启动服务的进程，供 `foru stop` 在控制端点不可用时兜底。
    let _ = write_pid_file(serve_port, std::process::id());

    // tokio runtime：ApiServer::start 内部使用 tokio::spawn / TcpListener::bind。
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::Engine(format!("创建异步运行时失败: {e}")))?;

    let result = runtime.block_on(async move {
        let api = Arc::new(ApiServer::new());
        api.start(rt.engine.clone(), config.clone()).await?;

        println!("ForU API 服务已启动");
        println!("  Base URL:  http://127.0.0.1:{}/v1", config.port);
        println!("  API Key:   {}", display_key(&config.key));
        println!("  模型列表:  http://127.0.0.1:{}/v1/models", config.port);
        println!("  健康检查:  http://127.0.0.1:{}/health", config.port);
        println!("按 Ctrl+C 停止服务");

        // 同步加载模型：加载完成前不报告「服务已就绪」，避免 Agent 一连上来就 503。
        if !args.no_warm {
            println!("正在加载模型 {}（首次加载可能需要几十秒）…", selected_model);
            if let Err(err) = rt.engine.ensure_ready().await {
                api.stop().await;
                rt.engine.shutdown_all();
                return Err(err);
            }
            println!("模型已就绪：{}", selected_model);
        } else {
            println!("已跳过预热；首个请求到达时会自动加载模型 {}。", selected_model);
        }

        // 阻塞等待 Ctrl+C / SIGTERM。
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm =
                signal(SignalKind::terminate()).map_err(|e| AppError::Io(e.to_string()))?;
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = sigterm.recv() => {},
            }
        }
        #[cfg(not(unix))]
        {
            tokio::signal::ctrl_c()
                .await
                .map_err(|e| AppError::Io(e.to_string()))?;
        }

        println!("\n正在停止 ForU API 服务…");
        api.stop().await;
        rt.engine.shutdown_all();
        println!("服务已停止");
        Ok(())
    });
    clear_pid_file(serve_port, std::process::id());
    // tokio 里可能还有 reaper / 连接清理任务；给两秒优雅退出，避免
    // `foru stop` 后端口已关但进程仍挂在后台（用户会以为没停掉）。
    runtime.shutdown_timeout(Duration::from_secs(2));
    result
}

/// 打印服务状态：探测本机端口是否在监听。
pub fn print_status(port_override: Option<u16>) -> AppResult<()> {
    let port = if let Some(port) = port_override {
        port
    } else {
        let (configured, _) = load_api_credentials()?;
        configured
    };
    if is_service_running(port) {
        // 以服务端 /health 为准，而不是本地 DB 里的"目标模型"：
        // 后者可能只是用户选过、尚未真正加载，误导性极强。
        let state = models::service_state(port)?;
        println!("ForU API 服务: 运行中");
        println!("  Base URL:   http://127.0.0.1:{port}/v1");
        println!("  引擎状态:   {}", state.engine);
        println!(
            "  当前模型:   {}",
            state
                .model_id
                .clone()
                .or_else(|| state.model.clone())
                .unwrap_or_else(|| "未加载（首次请求时自动加载）".into())
        );
        if let Some(message) = state.message.filter(|m| !m.trim().is_empty()) {
            println!("  引擎消息:   {message}");
        }
        if let Some(target) = agents::current_model_name().ok().flatten() {
            if state.model_id.as_deref() != Some(target.as_str()) {
                println!("  待加载模型: {target}（执行 `foru use <模型>` 切换）");
            }
        }
        println!("  卸载模型:   foru unload");
        println!("  停止服务:   foru stop");
    } else if port_is_open(port) {
        println!("ForU API 服务: 未运行（端口 {port} 被其他程序占用）");
        println!("  可用 `foru serve --port <其他端口>` 启动独立实例");
    } else {
        println!("ForU API 服务: 未运行");
        println!("  启动命令: foru serve");
    }
    Ok(())
}

/// 停止 ForU 服务：优先走鉴权控制端点；旧版服务/端点失效时用 pid 文件兜底。
pub fn stop_service(port: u16, key: &str) -> AppResult<()> {
    let mut stopped = false;
    if is_service_running(port) {
        if models::control_stop(port, key).is_ok() {
            stopped = wait_service_stopped(port, 10);
        }
    }
    if !stopped {
        if let Some(pid) = read_pid_file(port) {
            if pid_is_foru_serve(pid) {
                kill_process(pid)?;
                stopped = wait_service_stopped(port, 10);
            }
        }
    }
    if !stopped && !port_is_open(port) {
        // 服务已退出，只是探测时序差。
        stopped = true;
    }
    clear_pid_file(port, std::process::id());
    if stopped {
        if let Ok(path) = pid_file_path(port) {
            let _ = std::fs::remove_file(path);
        }
        println!("ForU API 服务已停止，模型已卸载。");
        Ok(())
    } else {
        Err(AppError::Engine(format!(
            "未能停止端口 {port} 上的服务。请到启动它的终端按 Ctrl+C，或运行 `lsof -i :{port}` 手动处理。"
        )))
    }
}

/// 只卸载模型，保留服务进程。
pub fn unload_model(port: u16, key: &str) -> AppResult<()> {
    if !is_service_running(port) {
        return Err(AppError::Engine(format!(
            "端口 {port} 上没有正在运行的 ForU 服务。"
        )));
    }
    models::control_unload(port, key)?;
    println!("模型已卸载，服务仍在运行（`foru status` 可查看状态）。");
    Ok(())
}

/// 等待端口关闭，返回是否真正停止。
pub(crate) fn wait_service_stopped(port: u16, timeout_secs: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);
    while std::time::Instant::now() < deadline {
        if !port_is_open(port) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    !port_is_open(port)
}

/// 按端口隔离 pid 文件，避免 `serve --port 13301` 的第二实例覆盖主实例记录。
fn pid_file_path(port: u16) -> AppResult<PathBuf> {
    Ok(crate::cli::data_dir()?.join(format!("cli-serve-{port}.pid")))
}

fn write_pid_file(port: u16, pid: u32) -> AppResult<()> {
    std::fs::write(pid_file_path(port)?, pid.to_string())
        .map_err(|e| AppError::Io(format!("写入服务 pid 失败: {e}")))
}

fn clear_pid_file(port: u16, pid: u32) {
    if read_pid_file(port) == Some(pid) {
        if let Ok(path) = pid_file_path(port) {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn read_pid_file(port: u16) -> Option<u32> {
    let text = std::fs::read_to_string(pid_file_path(port).ok()?).ok()?;
    text.trim().parse().ok()
}

/// pid 复用风险很高：只有命令行同时含 foru 与 serve 才允许发信号。
fn pid_is_foru_serve(pid: u32) -> bool {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output();
    let Ok(output) = output else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let command = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    command.contains("foru") && command.contains("serve")
}

#[cfg(unix)]
fn kill_process(pid: u32) -> AppResult<()> {
    // SAFETY: kill 只接受 pid 与信号常量，不会越界访问内存。
    if unsafe { libc::kill(pid as i32, libc::SIGTERM) } == 0 {
        Ok(())
    } else {
        Err(AppError::Io(format!("向进程 {pid} 发送停止信号失败")))
    }
}

#[cfg(not(unix))]
fn kill_process(_pid: u32) -> AppResult<()> {
    Err(AppError::Config("当前平台不支持按 pid 停止服务。".into()))
}

/// 供 launch 使用：探测 ForU 服务是否在指定端口运行。
/// 只看端口是否可连接会把别人的服务误判成 ForU，因此校验 /health 响应。
pub(crate) fn is_service_running(port: u16) -> bool {
    probe_service(port)
}

/// 端口是否有进程监听（不区分是不是 ForU）。
pub(crate) fn port_is_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
}

/// 向 /health 发一个最小 HTTP 请求，确认是 ForU 自己的服务。
fn probe_service(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(1000)) else {
        return false;
    };
    // 机器繁忙时 500ms 容易把自家服务误判成「未运行」，导致重复启动撞端口。
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));

    let request = "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = String::new();
    if stream.read_to_string(&mut response).is_err() {
        return false;
    }
    response.contains("\"status\"") && response.contains("\"ok\"") && response.contains("\"engine\"")
}

/// 控制台展示一律脱敏（P1.1-B：API Key 不输出到控制台或日志）。
/// 完整 Key 只能从应用内管理界面主动查看/复制。
fn display_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        return "••••".to_string();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 2..].iter().collect();
    format!("{head}…{tail}")
}

/// 给出换端口建议，避免 65535 溢出。
fn next_port(port: u16) -> u16 {
    if port >= 65535 { 13301 } else { port + 1 }
}

/// 供 launch 使用：读取端口与 API Key。
///
/// P1.1-B：不再明文写回 `kv['settings']`。桌面 API Key 由 `load()` 从
/// Secret Service 读回；确实为空时按「首次初始化」生成一个 CLI 专用 Key
/// 并安全存储，读取失败则明确报错。
pub(crate) fn load_api_credentials() -> AppResult<(u16, String)> {
    let paths = AppPaths::resolve_headless()?;
    let mut conn = db::open(&paths.db_path)?;
    migrations::run(&mut conn)?;
    let settings = crate::commands::settings::load(&conn);
    let key = if !settings.api_key.trim().is_empty() {
        settings.api_key.clone()
    } else {
        match read_cli_key_strict(&conn)? {
            Some(k) if !k.trim().is_empty() => k,
            _ => init_cli_key(&conn)?,
        }
    };
    Ok((settings.api_port, key))
}

/// 在后台拉起 `foru serve`（脱离当前进程，日志写入数据目录）。
/// launch 与 run 共用：模型只在 serve 进程里加载一份，避免重复占用内存。
pub(crate) fn spawn_background_serve(port: u16, key: String, model: &str) -> AppResult<()> {
    // 解析软链：从 ~/.local/bin/foru 启动时，真实二进制旁的 resources/engine
    // 才是内置引擎所在位置。
    let exe = std::fs::canonicalize(std::env::current_exe()?)?;
    let log_path = crate::cli::data_dir()?.join("cli-serve.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;

    let mut command = Command::new(exe);
    command
        .arg("serve")
        .arg("--port")
        .arg(port.to_string())
        .arg("--model")
        .arg(model)
        .env("FORU_API_KEY", key)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // 脱离父进程组，避免调用方退出时把 serve 一起带走。
        command.process_group(0);
    }

    let child = command
        .spawn()
        .map_err(|e| AppError::Engine(format!("后台启动服务失败: {e}")))?;
    // 供 `foru stop` 在控制端点不可用时兜底；服务自身退出时也会清理。
    let _ = write_pid_file(port, child.id());
    Ok(())
}

/// 等待服务就绪（最多 30 秒）。
pub(crate) fn wait_for_service(port: u16) -> AppResult<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if is_service_running(port) {
            // 端口已监听；再等一小段时间确保 axum 完成绑定。
            std::thread::sleep(Duration::from_millis(200));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(AppError::Engine(
        "等待服务启动超时。请查看 ~/.foru/cli-serve.log 排查。".into(),
    ))
}
