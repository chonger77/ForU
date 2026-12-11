//! `foru launch <agent>`：一键把 agent 的 provider 指向本机 ForU 并启动。
//!
//! 流程对齐 `ollama launch`：
//! 1. 解析 agent 与参数；
//! 2. 确保本机 API 服务在运行（可选自动拉起）；
//! 3. 确定模型名（显式 --model > 当前已加载模型）；
//! 4. 生成 agent 配置/环境变量；
//! 5. 启动 agent 并把 stdin/stdout/stderr 交给它。

use std::process::{Command, Stdio};

use crate::cli::agents::{self, LaunchPlan};
use crate::cli::models;
use crate::cli::serve;
use crate::cli::ui;
use crate::error::{AppError, AppResult};

/// `foru launch` 参数。
#[derive(Debug, Default)]
pub struct LaunchArgs {
    pub agent: String,
    pub model: Option<String>,
    pub port: Option<u16>,
    pub key: Option<String>,
    pub config_only: bool,
    pub yes: bool,
    pub no_serve: bool,
    /// 透传给 agent 的参数。
    pub passthrough: Vec<String>,
}

pub fn parse_launch(args: &[String]) -> AppResult<LaunchArgs> {
    let mut out = LaunchArgs::default();
    let mut i = 0;
    let mut seen_agent = false;

    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                out.passthrough.extend_from_slice(&args[i + 1..]);
                break;
            }
            "--model" => {
                out.model = Some(
                    args.get(i + 1)
                        .ok_or_else(|| AppError::Config("--model 缺少值".into()))?
                        .clone(),
                );
                i += 2;
            }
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
                out.key = Some(
                    args.get(i + 1)
                        .ok_or_else(|| AppError::Config("--key 缺少值".into()))?
                        .clone(),
                );
                i += 2;
            }
            "--config-only" => {
                out.config_only = true;
                i += 1;
            }
            "--yes" | "-y" => {
                out.yes = true;
                i += 1;
            }
            "--no-serve" => {
                out.no_serve = true;
                i += 1;
            }
            flag if flag.starts_with('-') => {
                return Err(AppError::Config(format!(
                    "launch 不支持参数 `{flag}`。运行 `foru help` 查看用法。"
                )));
            }
            value if !seen_agent => {
                out.agent = value.to_string();
                seen_agent = true;
                i += 1;
            }
            _ => {
                return Err(AppError::Config("只能指定一个 agent".into()));
            }
        }
    }

    if !seen_agent {
        return Err(AppError::Config(
            "缺少 agent 名称。运行 `foru agents` 查看支持的 agent。".into(),
        ));
    }
    Ok(out)
}

/// 执行 launch。
pub fn run_launch(args: LaunchArgs) -> AppResult<()> {
    let agent = agents::find(&args.agent).ok_or_else(|| {
        AppError::Config(format!(
            "未知的 agent `{}`。运行 `foru agents` 查看支持的 agent。",
            args.agent
        ))
    })?;

    // 1. 读取端口/Key（CLI 参数优先）。
    let (default_port, default_key) = serve::load_api_credentials()?;
    let port = args.port.unwrap_or(default_port);
    let key = args.key.clone().unwrap_or(default_key);

    // 2. 确定模型：没给 --model 时弹一个编号菜单，像 ollama 一样先选再启动。
    //    --yes / 非 TTY 时沿用当前模型或首个模型，保证脚本可无人值守运行。
    let model_record = models::pick_interactive(args.model.as_deref(), args.yes)?;
    let model = model_record.id.clone();
    let target = models::target_for(&model_record);
    models::persist_target(&target)?;

    // 3. 生成配置。
    let plan = agents::build_plan(agent, port, &key, &model, &args.passthrough)?;

    // 4. config-only：只写配置，不碰服务、不启动 agent。
    if args.config_only {
        write_plan(&plan)?;
        println!("已为 {} 写入配置（--config-only，未启动）。", agent.display);
        print_plan_summary(&plan);
        return Ok(());
    }

    // 5. 确保服务与模型都就绪（写配置之前完成，避免 agent 启动时拿到 503 重连）。
    let was_running = serve::is_service_running(port);
    if !was_running {
        if serve::port_is_open(port) {
            return Err(AppError::Engine(format!(
                "端口 {port} 被其他程序占用，且不是 ForU 服务。请用 `--port` 换端口，或关闭占用该端口的程序。"
            )));
        }
        if args.no_serve {
            return Err(AppError::Engine(format!(
                "本机 API 服务未在端口 {port} 运行。请先执行 `foru serve`，或去掉 --no-serve 让 launch 自动拉起。"
            )));
        }
        println!("本机 API 服务未运行，正在后台启动并加载模型…");
        serve::spawn_background_serve(port, key.clone(), &model)?;
        serve::wait_for_service(port)?;
    }

    // 通过 /health 轮询而不是让 /foru/ready 挂起：模型加载/切换期间持续显示进度。
    let spinner = ui::Spinner::start(format!("正在准备模型 {model}"));
    let status = models::ensure_model(port, &key, &model, &target, |msg| {
        spinner.set_label(msg)
    })?;
    let elapsed = spinner.finish();
    println!(
        "服务与模型已就绪: http://127.0.0.1:{port}/v1（引擎：{}，模型：{}，耗时 {:.1}s）",
        status.engine,
        status.model_id.unwrap_or_else(|| model.clone()),
        elapsed.as_secs_f64()
    );

    // 6. 确认提示（除非 --yes）。
    if !args.yes {
        println!("即将启动 {}，使用模型 `{}`。", agent.display, model);
        print_plan_summary(&plan);
        println!("\n继续？[Y/n] ");
        use std::io::BufRead;
        let stdin = std::io::stdin();
        let mut line = String::new();
        let _ = stdin.lock().read_line(&mut line);
        let answer = line.trim().to_ascii_lowercase();
        if answer.starts_with('n') {
            println!("已取消。");
            return Ok(());
        }
    }

    write_plan(&plan)?;

    // 7. 启动 agent。
    let mut command = Command::new(&plan.command);
    command
        .args(&plan.args)
        .envs(plan.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    match command.status() {
        Ok(status) => {
            if !status.success() {
                return Err(AppError::Engine(format!(
                    "{} 退出码: {}",
                    agent.display, status
                )));
            }
            Ok(())
        }
        Err(err) => Err(AppError::Engine(format!(
            "无法启动 `{}`：{err}。请确认已安装该 agent（运行 `which {}`）。",
            agent.binary, agent.binary
        ))),
    }
}

/// 写入配置计划中的文件。
fn write_plan(plan: &LaunchPlan) -> AppResult<()> {
    for (path, content) in &plan.files {
        agents::ensure_parent(path)?;
        if let Some(backup) = backup_existing(path)? {
            println!("  备份原配置: {}", backup.display());
            restrict_permissions(&backup);
        }
        std::fs::write(path, content)?;
        // 配置里内联了本机 API Key，不能让同机其它用户读取。
        restrict_permissions(path);
        println!("  写入配置: {}", path.display());
    }
    Ok(())
}

/// 收紧 ForU 写入的文件权限到仅当前用户可读写。
/// 失败只告警，不阻断启动——部分文件系统不支持权限位。
fn restrict_permissions(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            eprintln!("警告: 无法收紧 {} 的权限: {err}", path.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// 覆盖前留一份 `.foru-backup`：只有 Codex 做了内容级合并，其余 agent
/// 的配置文件会被整体替换；这是用户配置丢失的高风险点，必须可回退。
fn backup_existing(path: &std::path::Path) -> AppResult<Option<std::path::PathBuf>> {
    if !path.is_file() {
        return Ok(None);
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config".into());
    let backup = path.with_file_name(format!("{name}.foru-backup"));
    if backup.exists() {
        // 旧版本写入的备份可能含明文 Key 且权限过宽，每次 launch 顺手修正。
        restrict_permissions(&backup);
        return Ok(None);
    }
    std::fs::copy(path, &backup)
        .map_err(|e| AppError::Io(format!("备份配置 {} 失败: {e}", path.display())))?;
    Ok(Some(backup))
}

/// 打印配置摘要（环境变量 + 文件）。
fn print_plan_summary(plan: &LaunchPlan) {
    if !plan.files.is_empty() {
        println!("配置文件:");
        for (path, _) in &plan.files {
            println!("  - {}", path.display());
        }
    }
    println!("启动命令: {} {}", plan.command, plan.args.join(" "));
    for (key, value) in &plan.env {
        if matches!(
            key.as_str(),
            "FORU_API_KEY"
                | "FORU_BASE_URL"
                | "FORU_MODEL"
                | "ANTHROPIC_BASE_URL"
                | "ANTHROPIC_AUTH_TOKEN"
                | "ANTHROPIC_MODEL"
                | "OPENAI_BASE_URL"
                | "OPENAI_MODEL"
                | "GOOGLE_GEMINI_BASE_URL"
                | "GEMINI_MODEL"
        ) {
            println!("  {key}={value}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_existing_keeps_first_copy_only() {
        let dir = std::env::temp_dir().join(format!("foru-backup-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");
        std::fs::write(&path, "user = true").unwrap();

        let backup = backup_existing(&path).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "user = true");
        std::fs::write(&path, "changed").unwrap();
        assert!(backup_existing(&path).unwrap().is_none(), "备份不应被覆盖");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "user = true");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
