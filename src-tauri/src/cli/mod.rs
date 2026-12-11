//! ForU 命令行入口：`foru serve` / `foru launch <agent>` / `foru agents` / `foru models`。
//!
//! 设计目标：对齐 `ollama serve` / `ollama launch` 的心智模型——
//! - `serve`：无 GUI 的 headless 进程，对外提供 OpenAI 兼容 API（仅 127.0.0.1）。
//! - `launch`：一键把某个 AI Agent 的 provider 配置指向本机 ForU，再启动它。
//!
//! CLI 与 GUI 共享同一份 `~/.foru/local.db` 配置与模型状态：CLI 不另起配置体系。

pub mod agents;
pub mod models;
mod launch;
mod line_edit;
mod run;
mod serve;
pub(crate) mod ui;

use std::path::PathBuf;

use crate::error::{AppError, AppResult};

/// CLI 参数解析结果。
#[derive(Debug)]
pub enum Command {
    /// 启动 headless API 服务。
    Serve(serve::ServeArgs),
    /// 在终端直接和本地模型对话（ollama run 风格）。
    Run(run::RunArgs),
    /// 配置并启动某个 agent。
    Launch(launch::LaunchArgs),
    /// 列出受支持的 agent 及其接入方式。
    Agents,
    /// 列出本机模型库并标出当前模型。
    Models,
    /// 选择并切换本机模型。
    Use { selector: String },
    /// 查看服务运行状态（含当前真实加载的模型）。
    Status { port: Option<u16> },
    /// 停止服务并卸载模型。
    Stop { port: Option<u16> },
    /// 只卸载模型，保留服务进程。
    Unload { port: Option<u16> },
    /// 打印可直接 eval 的环境变量（给不通过 foru launch 启动的 Agent 用）。
    Env,
    /// 打印帮助。
    Help,
    /// 打印版本。
    Version,
}

const HELP: &str = "\
ForU — 本地大模型工作台命令行工具

用法:
  foru <command> [options]

命令:
  serve                    启动 OpenAI 兼容 API 服务（headless，仅监听 127.0.0.1）
    --port <PORT>          覆盖配置中的端口（默认 13300）
    --key <KEY>            覆盖配置中的 API Key
    --model <MODEL>        选择并加载模型（序号 / 模型ID / .gguf 路径；默认用上次模型）
    --no-warm              不预热模型，等首个请求到达再加载

  run [模型]               在终端直接和本地模型对话（对齐 ollama run）
    --yes                  跳过选择菜单，沿用当前模型
    --no-think             不显示思考过程（进入后可用 /think on 开启）
    --port <PORT>          指定 ForU 服务端口（默认 13300）

  launch <agent>           一键配置并启动 AI Agent（对齐 ollama launch）
    --model <MODEL>        指定模型（序号 / 模型ID / .gguf 路径；省略时显示选择菜单）
    --port <PORT>          服务端口（默认取配置）
    --key <KEY>            API Key（默认取配置）
    --config-only          只写入配置，不启动 agent
    --yes                  跳过交互确认（非交互/CI 场景）
    --no-serve             不自动拉起服务（要求服务已在运行）
    -- <ARGS>              透传给 agent 的额外参数

  agents                   列出受支持的 agent 及接入方式
  models                   列出本机模型库（标出当前模型）
  use <模型>               选择模型（序号 / 模型ID / .gguf 路径）
  status                   查看服务状态与当前真正加载的模型
  stop                     停止服务并卸载模型（释放内存）
  unload                   只卸载模型，服务继续运行
  env                      输出 export 语句（eval \"$(foru env)\" 后可直接运行 Agent）
  help                     显示本帮助
  version                  显示版本

受支持的 agent:
  claude, codex, qwen, gemini, opencode, mimo, kimi, grok, muse, pi, hermes, goose

示例:
  foru models
  foru use 1
  foru run 1                  # 终端直接对话（无参数时弹菜单）
  foru serve
  foru status                  # 当前服务正在运行哪个模型
  foru stop                    # 停止服务并释放模型内存
  foru launch codex            # 不带 --model 时弹出模型选择菜单
  foru launch qwen --yes       # 非交互：沿用当前模型
  foru launch opencode --config-only
  eval \"$(foru env)\" && codex
";

/// 解析命令行参数。第一个参数为子命令。
pub fn parse(args: &[String]) -> AppResult<Command> {
    let Some(sub) = args.first() else {
        return Ok(Command::Help);
    };
    let rest = &args[1..];
    match sub.as_str() {
        "serve" => Ok(Command::Serve(serve::parse_serve(rest)?)),
        "run" => Ok(Command::Run(run::parse_run(rest)?)),
        "launch" => Ok(Command::Launch(launch::parse_launch(rest)?)),
        "agents" => Ok(Command::Agents),
        "models" => Ok(Command::Models),
        "use" => {
            let selector = rest
                .first()
                .ok_or_else(|| AppError::Config("use 缺少模型参数。运行 `foru models` 查看。".into()))?
                .clone();
            Ok(Command::Use { selector })
        }
        "status" => Ok(Command::Status { port: parse_port_only(rest, "status")? }),
        "stop" => Ok(Command::Stop { port: parse_port_only(rest, "stop")? }),
        "unload" => Ok(Command::Unload { port: parse_port_only(rest, "unload")? }),
        "env" => Ok(Command::Env),
        "help" | "--help" | "-h" => Ok(Command::Help),
        "version" | "--version" | "-V" => Ok(Command::Version),
        other => Err(AppError::Config(format!(
            "未知命令 `{other}`。运行 `foru help` 查看用法。\n\n{HELP}"
        ))),
    }
}

/// `status` / `stop` / `unload` 共用的可选端口解析。
fn parse_port_only(args: &[String], command: &str) -> AppResult<Option<u16>> {
    if args.is_empty() {
        return Ok(None);
    }
    let value = if args.len() == 2 && args[0] == "--port" {
        &args[1]
    } else if args.len() == 1 && args[0].starts_with("--port=") {
        args[0].trim_start_matches("--port=")
    } else {
        return Err(AppError::Config(format!(
            "{command} 只支持 --port <PORT>。运行 `foru help` 查看用法。"
        )));
    };
    value
        .parse::<u16>()
        .map(Some)
        .map_err(|_| AppError::Config(format!("无效的端口: {value}")))
}

/// CLI 进程入口：由 `src/bin/foru.rs` 调用。
/// 返回进程退出码，便于 main 直接 `process::exit`。
pub fn run(args: Vec<String>) -> i32 {
    let command = match parse(&args) {
        Ok(command) => command,
        Err(err) => {
            eprintln!("错误: {}", err.message());
            return 2;
        }
    };
    let result = match command {
        Command::Serve(args) => serve::run_serve(args),
        Command::Run(args) => run::run(args),
        Command::Launch(args) => launch::run_launch(args),
        Command::Agents => agents::print_table(),
        Command::Models => models::print_models(),
        Command::Use { selector } => run_use(&selector),
        Command::Status { port } => print_status(port),
        Command::Stop { port } => with_port(key_action_stop, port),
        Command::Unload { port } => with_port(key_action_unload, port),
        Command::Env => print_env(),
        Command::Help => {
            print!("{HELP}");
            Ok(())
        }
        Command::Version => {
            println!("ForU {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    };
    match result {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("错误: {}", err.message());
            1
        }
    }
}

fn print_status(port: Option<u16>) -> AppResult<()> {
    serve::print_status(port)
}

/// 读取凭据并调用需要 Key 的服务控制动作。
fn with_port(action: fn(u16, &str) -> AppResult<()>, port: Option<u16>) -> AppResult<()> {
    let (default_port, key) = serve::load_api_credentials()?;
    action(port.unwrap_or(default_port), &key)
}

fn key_action_stop(port: u16, key: &str) -> AppResult<()> {
    serve::stop_service(port, key)
}

fn key_action_unload(port: u16, key: &str) -> AppResult<()> {
    serve::unload_model(port, key)
}

/// `foru use <模型>`：持久化目标，并让运行中的服务立即切换。
fn run_use(selector: &str) -> AppResult<()> {
    let model = models::resolve(selector)?;
    let target = models::target_for(&model);
    models::persist_target(&target)?;

    let (port, key) = serve::load_api_credentials()?;
    if serve::is_service_running(port) {
        let already = models::service_state(port)?.model_id.as_deref() == Some(model.id.as_str());
        let spinner = ui::Spinner::start(format!("正在准备模型 {}", model.id));
        let status = models::ensure_model(port, &key, &model.id, &target, |msg| {
            spinner.set_label(msg)
        })?;
        spinner.finish();
        if already {
            println!("模型 {} 已在运行中的服务加载。", model.id);
        } else {
            println!("已切换模型：{}（服务状态：{}）", model.id, status.engine);
        }
    } else {
        println!("已选择模型：{}", model.id);
        println!("服务未运行，下次 `foru serve` 会自动加载该模型。");
    }
    Ok(())
}

/// 输出可直接 `eval` 的环境变量。用于用户自己启动 agent（不经过 `foru launch`）的场景。
fn print_env() -> AppResult<()> {
    let (port, key) = serve::load_api_credentials()?;
    let model = agents::current_model_name()?.unwrap_or_else(|| "foru".into());

    println!("# 执行 eval \"$(foru env)\" 后，可直接运行 codex / kimi / grok / goose 等 Agent");
    for (name, value) in agents::base_env(port, &key, &model) {
        println!("export {name}={}", shell_quote(&value));
    }
    Ok(())
}

/// 极简 shell 转义：安全字符原样输出，其余用单引号包裹。
fn shell_quote(value: &str) -> String {
    let safe = !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b':' | b'/' | b'.' | b'_' | b'-' | b'=')
        });
    if safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_keeps_simple_values() {
        assert_eq!(shell_quote("http://127.0.0.1:13300/v1"), "http://127.0.0.1:13300/v1");
        assert_eq!(shell_quote("abc123"), "abc123");
    }

    #[test]
    fn shell_quote_escapes_spaces_and_quotes() {
        assert_eq!(shell_quote("my model"), "'my model'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}

/// 定位数据目录（与 GUI 一致：`~/.foru`）。
pub(crate) fn data_dir() -> AppResult<PathBuf> {
    Ok(crate::state::AppPaths::resolve_headless()?.data_dir)
}
