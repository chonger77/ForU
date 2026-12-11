//! sidecar：spawn / stdout 解析端口 / 日志刷盘 / 优雅关闭（M1.1）。
//! 铁律 3：只绑 127.0.0.1；铁律 4：端口从 stdout 解析。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::constants::{BIND_HOST, SIDECAR_SHUTDOWN_TIMEOUT_SECS, SIDECAR_START_TIMEOUT_SECS};
use crate::error::{AppError, AppResult};

/// 引擎日志的固定长度环形缓冲上限（启动期错误诊断 + UI 日志尾）。
const LOG_RING_CAPACITY: usize = 200;

/// 预分配一个回环端口供 sidecar 显式绑定。
///
/// 某些运行时（如 mlx_lm.server）收到 `--port 0` 时只会把请求的 0 原样打印出来
/// （`Starting httpd at 127.0.0.1 on port 0...`），不报告内核实际分配的端口，
/// 导致本应用无法得知真实监听地址、启动永远超时。由本应用先占端口再显式传入，
/// 即可保证引擎打印的端口就是真实端口。
pub fn allocate_loopback_port() -> AppResult<u16> {
    // TOCTOU 缓解：bind 取端口 → 释放 → 立刻二次 bind 确认。若该端口在释放
    // 窗口内被其它进程抢占，二次 bind 会失败，换一个端口重试。真正的原子性
    // 需要子进程继承 listener fd（外部推理二进制不支持），故配合上层
    // relaunch/watchdog 的「启动失败重新分配端口」形成双保险。
    for _ in 0..5 {
        let listener = std::net::TcpListener::bind((BIND_HOST, 0))
            .map_err(|e| AppError::Engine(format!("分配本地端口失败: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| AppError::Engine(format!("读取本地端口失败: {e}")))?
            .port();
        drop(listener);
        // 释放后确认端口仍可独占绑定；失败说明窗口内被抢占，重试下一个。
        if std::net::TcpListener::bind((BIND_HOST, port)).is_ok() {
            return Ok(port);
        }
    }
    Err(AppError::Engine("连续 5 次分配端口均被抢占，请稍后重试".into()))
}

pub struct SidecarProcess {
    /// Option 以便 stop()/Drop 用 take() 取走句柄，避免重复 kill。
    child: Option<Child>,
    pub port: u16,
    #[allow(dead_code)]
    pub pid: u32,
    #[allow(dead_code)]
    pub program: String,
    #[allow(dead_code)]
    pub api_key: String,
    pid_file: PathBuf,
}

/// 最后兜底：SidecarProcess 被丢弃时只发 SIGTERM，不阻塞等待。
/// 等待进程真正退出交给显式 `stop().await`；Drop 里 sleep 5s 会卡住
/// 调用方线程（在 Tokio worker 上就是整个 worker 停摆数秒）。
impl Drop for SidecarProcess {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if let Some(pid) = child.id() {
                send_signal(pid, "TERM");
            }
            // kill_on_drop(true) 会在句柄 drop 时补 SIGKILL，无需在这里等待。
        }
        let _ = std::fs::remove_file(&self.pid_file);
    }
}

/// 从日志行中解析端口（兼容 llama-server / uvicorn / mlx_lm.server / 自定义输出）。
///
/// 两种格式：
/// - `127.0.0.1:PORT`（llama-server 的 `listening on http://127.0.0.1:PORT`）
/// - `127.0.0.1 on port PORT`（mlx_lm.server 的 `Starting httpd at 127.0.0.1 on port PORT...`）
///
/// 只接受回环地址（铁律 3：仅绑 127.0.0.1）：`127.0.0.1` / `localhost` / `[::1]`。
/// 不接受 `0.0.0.0`，那意味着监听所有网卡。端口排除 0（未分配的占位）。
pub fn parse_port(line: &str) -> Option<u16> {
    // 正则只编译一次：sidecar 启动期逐行解析，逐行 Regex::new 是纯浪费。
    static RE_COLON: OnceLock<Regex> = OnceLock::new();
    static RE_MLX: OnceLock<Regex> = OnceLock::new();
    let re_colon = RE_COLON.get_or_init(|| {
        Regex::new(r"(?:127\.0\.0\.1|localhost|\[::1\]):(\d{1,5})").expect("valid port regex")
    });
    let re_mlx = RE_MLX.get_or_init(|| {
        Regex::new(r"(?:127\.0\.0\.1|localhost|\[::1\])\s+on port\s+(\d{1,5})").expect("valid mlx port regex")
    });
    let caps = re_colon
        .captures(line)
        .or_else(|| re_mlx.captures(line))?;
    let port = caps.get(1)?.as_str().parse::<u16>().ok()?;
    (port > 0).then_some(port)
}

/// 去掉 mistral.rs 等运行时输出里的 ANSI 颜色码，避免错误提示里出现乱码转义序列。
fn strip_ansi(line: &str) -> String {
    static RE_ANSI: OnceLock<Regex> = OnceLock::new();
    RE_ANSI
        .get_or_init(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("valid ansi regex"))
        .replace_all(line, "")
        .trim()
        .to_string()
}

/// 把最近捕获的引擎输出附到错误信息里，便于定位真正的退出原因
/// （如模型架构不被 llama.cpp 支持、Metal 报错、GGUF 版本过旧等）。
fn with_recent_output(message: String, recent: &VecDeque<String>) -> String {
    if recent.is_empty() {
        return message;
    }
    let mut out = message;
    out.push_str("\n--- 引擎最后输出 ---\n");
    let start = recent.len().saturating_sub(10);
    for line in recent.iter().skip(start) {
        let clean = strip_ansi(line);
        let clipped: String = clean.chars().take(240).collect();
        out.push_str(&clipped);
        out.push('\n');
    }
    out
}

/// 从最近输出里找出真正的错误行，作为错误标题。
/// 否则用户只会看到「未在输出中报告监听端口」，误以为是端口解析坏了。
fn extract_engine_error(recent: &VecDeque<String>) -> Option<String> {
    recent.iter().rev().find_map(|line| {
        let clean = strip_ansi(line);
        let lower = clean.to_ascii_lowercase();
        if lower.starts_with("error:")
            || lower.contains("error:")
            || lower.contains("panicked at")
            || lower.contains("failed to ")
        {
            Some(clean.chars().take(300).collect())
        } else {
            None
        }
    })
}

pub struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub api_key: String,
    pub pid_file: PathBuf,
    pub display_name: String,
    pub log_tail: Arc<Mutex<VecDeque<String>>>,
}

#[tracing::instrument(name = "engine.sidecar.spawn", skip_all, fields(backend = %spec.display_name))]
pub async fn spawn(spec: SpawnSpec) -> AppResult<SidecarProcess> {
    let started = Instant::now();
    let fail = |stage: &str, message: String| {
        tracing::warn!(
            stage,
            backend = %spec.display_name,
            elapsed_ms = started.elapsed().as_millis(),
            error = %message
        );
        AppError::Engine(message)
    };
    if !spec.program.exists() {
        return Err(fail("validate_program", format!(
            "未找到 {} 可执行文件（{}）。请安装 llama.cpp / MLX / mistral.rs / ONNX runtime，或在设置中改用 Ollama。",
            spec.display_name,
            spec.program.display()
        )));
    }
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // 双保险：句柄意外 drop 时 tokio 也尝试 kill；主路径仍靠显式 stop/Drop 同步回收。
        .kill_on_drop(true);

    let mut child = command.spawn().map_err(|e| {
        fail(
            "spawn_process",
            format!("启动 {} 失败: {e}", spec.program.display()),
        )
    })?;
    tracing::info!(stage = "spawn_process", backend = %spec.display_name, elapsed_ms = started.elapsed().as_millis());
    let pid = child
        .id()
        .ok_or_else(|| fail("read_pid", "sidecar 未返回 pid".into()))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| fail("open_stdout", "无法读取 sidecar stdout".into()))?;
    let stderr = child.stderr.take();

    // 关键：llama-server 把「listening on http://127.0.0.1:PORT」写到 stderr，
    // 其它运行时可能写 stdout。必须同时监听两个流，否则会一直等到启动超时，
    // 随后引擎进入 error 状态、聊天又回退到上次保存的 Ollama 目标。
    let mut stdout_lines = Some(BufReader::new(stdout).lines());
    let mut stderr_lines = stderr.map(|s| BufReader::new(s).lines());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(SIDECAR_START_TIMEOUT_SECS);
    // 收集启动阶段的输出，失败时附到错误信息里——否则像「未报告端口」这种
    // 笼统提示会吞掉 llama-server/stderr 里真正的失败原因，无法诊断。
    let mut recent: VecDeque<String> = VecDeque::with_capacity(LOG_RING_CAPACITY);
    let port: Option<u16>;

    enum StreamEvent {
        Stdout(std::io::Result<Option<String>>),
        Stderr(std::io::Result<Option<String>>),
        Timeout,
    }

    'read: loop {
        if stdout_lines.is_none() && stderr_lines.is_none() {
            // 两个输出流都 EOF 且始终没报端口：通常是引擎加载失败后退出。
            // 此时 recent 已收齐全部输出，直接把真实错误放进标题。
            let status = child.try_wait().ok().flatten();
            let headline = extract_engine_error(&recent).unwrap_or_else(|| {
                match status {
                    Some(status) => format!(
                        "{} 启动失败，进程提前退出（{status}）",
                        spec.display_name
                    ),
                    None => format!("{} 未在输出中报告监听端口，已终止", spec.display_name),
                }
            });
            return Err(fail(
                "await_port",
                with_recent_output(headline, &recent),
            ));
        }
        let event = tokio::select! {
            _ = tokio::time::sleep_until(deadline) => StreamEvent::Timeout,
            res = async { stdout_lines.as_mut().unwrap().next_line().await },
                if stdout_lines.is_some() => StreamEvent::Stdout(res),
            res = async { stderr_lines.as_mut().unwrap().next_line().await },
                if stderr_lines.is_some() => StreamEvent::Stderr(res),
        };

        let line = match event {
            StreamEvent::Timeout => {
                terminate(&mut child).await;
                let headline = extract_engine_error(&recent).unwrap_or_else(|| {
                    format!(
                        "{} 启动超时（{}s）",
                        spec.display_name, SIDECAR_START_TIMEOUT_SECS
                    )
                });
                return Err(fail(
                    "await_port_timeout",
                    with_recent_output(headline, &recent),
                ));
            }
            StreamEvent::Stdout(Ok(Some(line))) | StreamEvent::Stderr(Ok(Some(line))) => line,
            StreamEvent::Stdout(Ok(None)) => {
                stdout_lines = None;
                continue;
            }
            StreamEvent::Stderr(Ok(None)) => {
                stderr_lines = None;
                continue;
            }
            StreamEvent::Stdout(Err(e)) | StreamEvent::Stderr(Err(e)) => {
                terminate(&mut child).await;
                return Err(fail(
                    "read_output",
                    with_recent_output(format!("读取 sidecar 输出失败: {e}"), &recent),
                ));
            }
        };

        let trimmed = line.trim().to_string();
        push_tail(&spec.log_tail, format!("[{}] {}", spec.display_name, trimmed));
        if recent.len() >= LOG_RING_CAPACITY {
            recent.pop_front();
        }
        recent.push_back(trimmed);
        if let Some(p) = parse_port(&line) {
            port = Some(p);
            break 'read;
        }
    }

    let Some(port) = port else {
        terminate(&mut child).await;
        let headline = extract_engine_error(&recent).unwrap_or_else(|| {
            format!("{} 未在输出中报告监听端口，已终止", spec.display_name)
        });
        return Err(fail(
            "await_port",
            with_recent_output(headline, &recent),
        ));
    };
    tracing::info!(
        stage = "port_ready",
        backend = %spec.display_name,
        port,
        elapsed_ms = started.elapsed().as_millis()
    );

    // 继续把两个流的后续日志排空，否则管道满会阻塞子进程。
    let tail = spec.log_tail.clone();
    let name = spec.display_name.clone();
    if let Some(mut reader) = stdout_lines {
        let tail = tail.clone();
        let name = name.clone();
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                push_tail(&tail, format!("[{name}] {line}"));
            }
        });
    }
    if let Some(mut reader) = stderr_lines {
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                push_tail(&tail, format!("[{name}] {line}"));
            }
        });
    }

    if let Some(parent) = spec.pid_file.parent() {
        if let Err(err) = tokio::fs::create_dir_all(parent).await {
            tracing::warn!(stage = "persist_pid", error = %err);
        }
    }
    if let Err(err) = tokio::fs::write(&spec.pid_file, pid.to_string()).await {
        tracing::warn!(stage = "persist_pid", error = %err);
    }
    tracing::info!(stage = "persist_pid", backend = %spec.display_name, elapsed_ms = started.elapsed().as_millis());

    Ok(SidecarProcess {
        child: Some(child),
        port,
        pid,
        program: spec.display_name,
        api_key: spec.api_key,
        pid_file: spec.pid_file,
    })
}

fn push_tail(tail: &Arc<Mutex<VecDeque<String>>>, line: String) {
    if let Ok(mut buffer) = tail.lock() {
        if buffer.len() >= LOG_RING_CAPACITY {
            buffer.pop_front();
        }
        buffer.push_back(line);
    }
}

impl SidecarProcess {
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// SIGTERM → 最多等 5s → SIGKILL（异步路径，正常引擎停止用）。
    pub async fn stop(mut self) -> AppResult<()> {
        if let Some(mut child) = self.child.take() {
            terminate(&mut child).await;
        }
        // 只有确认进程已退出后才删 pid 文件；提前删会让启动时的 reaper 失去线索。
        let _ = std::fs::remove_file(&self.pid_file);
        Ok(())
    }

    /// 同步停止，供退出钩子与 Drop 兜底调用（不依赖 tokio runtime）。
    pub fn stop_sync(&mut self) {
        if let Some(mut child) = self.child.take() {
            terminate_sync(&mut child);
        }
        let _ = std::fs::remove_file(&self.pid_file);
    }

    pub fn is_running(&mut self) -> bool {
        self.child
            .as_mut()
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false)
    }
}

/// 同步版 terminate：SIGTERM → 轮询最多 5s → SIGKILL。
/// 不使用 tokio 的 wait()，因此应用退出、runtime 已关闭时依然可靠。
fn terminate_sync(child: &mut Child) {
    let Some(pid) = child.id() else {
        let _ = child.start_kill();
        return;
    };
    send_signal(pid, "TERM");
    let deadline = std::time::Instant::now()
        + Duration::from_secs(SIDECAR_SHUTDOWN_TIMEOUT_SECS);
    while std::time::Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return, // 已正常退出
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    send_signal(pid, "KILL");
    let _ = child.start_kill();
    let _ = child.try_wait();
}

async fn terminate(child: &mut Child) {
    let Some(pid) = child.id() else {
        let _ = child.kill().await;
        return;
    };
    send_signal(pid, "TERM");
    let waited = tokio::time::timeout(
        Duration::from_secs(SIDECAR_SHUTDOWN_TIMEOUT_SECS),
        child.wait(),
    )
    .await;
    if waited.is_err() {
        send_signal(pid, "KILL");
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

/// 使用系统 kill，避免额外 libc 依赖。
pub fn send_signal(pid: u32, signal: &str) -> bool {
    std::process::Command::new("/bin/kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn process_alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn process_command(pid: u32) -> String {
    let output = std::process::Command::new("/bin/ps")
        .arg("-p")
        .arg(pid.to_string())
        .arg("-o")
        .arg("comm=")
        .output();
    match output {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_port_variants() {
        assert_eq!(
            parse_port("INFO: Uvicorn running on http://127.0.0.1:52341 (Press CTRL+C to quit)"),
            Some(52341)
        );
        assert_eq!(
            parse_port("main: server is listening on 127.0.0.1:8080 - starting HTTP server"),
            Some(8080)
        );
        assert_eq!(parse_port("listening on 0.0.0.0:8080"), None);
        assert_eq!(parse_port("no port here"), None);
        // 兼容 localhost / IPv6 回环 / 单数字端口 / 端口 0 占位。
        assert_eq!(
            parse_port("server listening on http://localhost:9123 (Press CTRL+C)"),
            Some(9123)
        );
        assert_eq!(parse_port("[::1]:7654 - ready"), Some(7654));
        assert_eq!(parse_port("listening on http://127.0.0.1:9"), Some(9));
        assert_eq!(parse_port("127.0.0.1:0 (not assigned)"), None);
        // 0.0.0.0 仍不接受（铁律 4）。
        assert_eq!(parse_port("http://0.0.0.0:8080"), None);
    }

    #[test]
    fn parses_mlx_server_port_line() {
        // mlx_lm.server 的格式是 `host on port N`，不是 `host:N`。
        // 曾因只认冒号格式 + --port 0 回显 0，导致 MLX 模型启动永远超时。
        assert_eq!(
            parse_port("2026-11-26 15:08:12,606 - INFO - Starting httpd at 127.0.0.1 on port 18765..."),
            Some(18765)
        );
        assert_eq!(
            parse_port("Starting httpd at localhost on port 9..."),
            Some(9)
        );
        assert_eq!(
            parse_port("Starting httpd at [::1] on port 5432..."),
            Some(5432)
        );
        // --port 0 的回显仍是占位，必须拒绝，不能当成真实端口。
        assert_eq!(
            parse_port("Starting httpd at 127.0.0.1 on port 0..."),
            None
        );
        // 非回环地址即使 on port 格式也不接受。
        assert_eq!(
            parse_port("Starting httpd at 0.0.0.0 on port 8080..."),
            None
        );
    }

    #[test]
    fn allocates_loopback_port_in_valid_range() {
        let port = allocate_loopback_port().unwrap();
        assert!((1..=65535).contains(&port), "分配端口应在合法范围: {port}");
        // 连续分配应可用且通常不同（端口释放后可被复用，故不强制 !=）。
        let port2 = allocate_loopback_port().unwrap();
        assert!((1..=65535).contains(&port2));
    }

    #[test]
    fn error_message_keeps_engine_tail() {
        let recent = VecDeque::from(vec!["error: model arch unsupported".to_string(), "loading failed".to_string()]);
        let msg = with_recent_output("测试运行时 未在输出中报告监听端口，已终止".into(), &recent);
        assert!(msg.contains("未在输出中报告监听端口"));
        assert!(msg.contains("error: model arch unsupported"));
        assert!(msg.contains("--- 引擎最后输出 ---"));
        assert_eq!(with_recent_output("空".into(), &VecDeque::new()), "空");
    }

    #[test]
    fn extracts_real_engine_error_and_strips_ansi() {
        let recent = VecDeque::from(vec![
            "\u{1b}[2m2026-11-26T08:32:38Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m loading".to_string(),
            "Error: This model does not fit on the devices, exceeds total capacity by 2310MB"
                .to_string(),
        ]);
        let headline = extract_engine_error(&recent).expect("应提取真实错误");
        assert!(headline.contains("This model does not fit"));
        assert!(!headline.contains('\u{1b}'));
        let msg = with_recent_output(headline, &recent);
        assert!(!msg.contains('\u{1b}'));
    }

    #[tokio::test]
    async fn early_exit_reports_real_error_instead_of_missing_port() {
        let spec = SpawnSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "echo 'Error: 模型装不下'; exit 3".into()],
            api_key: String::new(),
            pid_file: std::env::temp_dir().join("foru-sidecar-early-exit-test.pid"),
            display_name: "测试运行时".into(),
            log_tail: Arc::new(Mutex::new(VecDeque::new())),
        };
        let err = match spawn(spec).await {
            Ok(_) => panic!("进程提前退出应报错"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(text.contains("模型装不下"), "错误标题应包含真实原因: {text}");
        assert!(!text.contains("未在输出中报告监听端口"), "不应再显示笼统错误: {text}");
    }

    #[test]
    fn parses_llama_server_real_stderr_line() {
        // llama.cpp b12728 把监听行写到 stderr，格式如下（曾导致只读 stdout 的启动逻辑超时）。
        assert_eq!(
            parse_port("0.00.265.368 I srv  server_on_li: listening on http://127.0.0.1:64742"),
            Some(64742)
        );
    }

    #[tokio::test]
    async fn reads_port_written_only_to_stderr() {
        // 端到端锁定修复：模拟只在 stderr 报端口的运行时（llama-server 的实际行为）。
        let spec = SpawnSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".into(),
                "echo 'listening on http://127.0.0.1:45678' 1>&2; sleep 30".into(),
            ],
            api_key: String::new(),
            pid_file: std::env::temp_dir().join("foru-sidecar-stderr-test.pid"),
            display_name: "测试运行时".into(),
            log_tail: Arc::new(Mutex::new(VecDeque::new())),
        };
        let process = spawn(spec).await.expect("应能从 stderr 解析出端口");
        assert_eq!(process.port, 45678);
    }
}
