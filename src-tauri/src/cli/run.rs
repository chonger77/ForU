//! `foru run <模型>`：像 `ollama run` 一样在终端直接和本地模型对话。
//!
//! 与 `ollama` 的心智模型一致：模型由本机 ForU 服务加载一份，`run` 只是
//! 一个终端客户端（REPL）。服务未运行时会自动在后台拉起；退出 run 后
//! 服务继续常驻，下次 run 可秒开。这样既避免重复加载 8GB 模型，也让
//! foru serve / launch / run 共享同一份引擎与配置。
//!
//! 支持的交互：
//! - `>>> ` 提示符，逐字流式输出，思考过程以暗色显示并计时；
//! - `/help` `/models` `/use <模型>` `/think [on|off]` `/clear` `/bye`；
//! - `"""` 开始/结束的多行输入；
//! - Ctrl+D（EOF）或 `/bye` 退出。

use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use serde_json::{json, Value};

use crate::cli::line_edit::{LineEditor, ReadOutcome};
use crate::cli::{models, serve, ui};
use crate::error::{AppError, AppResult};

/// 对话历史上限（按内容字符数估算）。本地模型上下文有限，无限增长的
/// Vec 会让长会话越来越慢，最终把 prompt 撑爆；超出时丢弃最早的消息。
const MAX_HISTORY_CHARS: usize = 24_000;

/// `foru run` 参数。
#[derive(Debug, Default)]
pub struct RunArgs {
    /// 模型选择器：序号 / 模型ID / 名称 / .gguf 路径。
    pub model: Option<String>,
    /// 跳过交互（无 TTY 时从 stdin 逐行读，用于管道场景）。
    pub yes: bool,
    /// 服务端口覆盖。
    pub port: Option<u16>,
    /// 不显示模型思考过程（思考仍在服务端发生）。
    pub no_think: bool,
}

/// 解析 `foru run [模型] [--yes] [--no-think] [--port <PORT>]`。
pub fn parse_run(args: &[String]) -> AppResult<RunArgs> {
    let mut out = RunArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--yes" | "-y" => {
                out.yes = true;
                i += 1;
            }
            "--no-think" => {
                out.no_think = true;
                i += 1;
            }
            "--port" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| AppError::Config("--port 缺少值".into()))?;
                out.port = Some(value.parse().map_err(|_| AppError::Config(format!(
                    "无效的端口: {value}"
                )))?);
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(AppError::Config(format!(
                    "run 不支持参数 `{other}`。运行 `foru help` 查看用法。"
                )));
            }
            other => {
                if out.model.is_some() {
                    return Err(AppError::Config(
                        "run 只接受一个模型参数。运行 `foru models` 查看可用模型。".into(),
                    ));
                }
                out.model = Some(other.to_string());
                i += 1;
            }
        }
    }
    Ok(out)
}

/// 对话历史（OpenAI messages 格式）。
type History = Vec<Value>;

/// 复用的阻塞 HTTP 客户端：连接级超时避免服务无响应时永久挂起；
/// 总超时覆盖思考模型的长生成（10 分钟）。
fn http_client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(600))
            .build()
            .expect("创建终端 HTTP 客户端失败")
    })
}

/// `foru run` 主流程。
pub fn run(args: RunArgs) -> AppResult<()> {
    // 1. 选择模型：显式参数优先，否则弹菜单 / 沿用当前模型。
    let model = models::pick_interactive(args.model.as_deref(), args.yes)?;
    let model_id = model.id.clone();
    let target = models::target_for(&model);

    // 2. 读取端口与 Key，确保服务与模型都真正就绪。
    let (default_port, key) = serve::load_api_credentials()?;
    let port = args.port.unwrap_or(default_port);
    if !serve::is_service_running(port) {
        if serve::port_is_open(port) {
            return Err(AppError::Engine(format!(
                "端口 {port} 被其他程序占用，且不是 ForU 服务。请用 --port 换端口，或关闭占用该端口的程序。"
            )));
        }
        println!("本机服务未运行，正在后台启动并加载模型…");
        serve::spawn_background_serve(port, key.clone(), &model_id)?;
        serve::wait_for_service(port)?;
        let spinner = ui::Spinner::start(format!("正在加载模型 {model_id}"));
        models::wait_until_ready(port, &key, Some(&model_id), |msg| spinner.set_label(msg))?;
        let elapsed = spinner.finish();
        println!(
            "模型已就绪（{:.1}s）：http://127.0.0.1:{port}/v1",
            elapsed.as_secs_f64()
        );
    } else {
        let spinner = ui::Spinner::start(format!("正在准备模型 {model_id}"));
        models::ensure_model(port, &key, &model_id, &target, |msg| spinner.set_label(msg))?;
        spinner.finish();
    }

    // 3. 进入 REPL。
    println!("\nForU · {model_id}");
    println!(
        "输入 /help 查看命令；左右方向键移动光标，上下方向键查历史，Ctrl+D 或 /bye 退出。{}",
        if args.no_think {
            "当前不显示思考过程（/think on 开启）。"
        } else {
            "思考过程以暗色显示。"
        }
    );
    println!();
    let mut active_model = model_id;
    repl(port, &key, &mut active_model, args.no_think)
}

/// 终端交互循环。
fn repl(port: u16, key: &str, model: &mut String, no_think: bool) -> AppResult<()> {
    let stdin = io::stdin();
    // 样式与提示符取决于 stdout：stdin 是管道但 stdout 是终端时，仍应显示提示符。
    let tty = ui::is_tty();
    let interactive = stdin.is_terminal() && tty;
    // 参数语义是「不显示思考」，这里维护的是「是否显示」，注意取反。
    let mut think = !no_think;
    let mut history: History = Vec::new();
    let mut editor = LineEditor::new();

    // Ctrl+C 时先清掉进度动画残留行再退出；tokio 的信号监听是进程级的，
    // 只在这个线程里等待，不影响主循环里的阻塞 stdin / SSE 读取。
    if tty {
        std::thread::spawn(|| {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async {
                if tokio::signal::ctrl_c().await.is_ok() {
                    print!("\r\x1b[2K");
                    let _ = io::stdout().flush();
                    std::process::exit(130);
                }
            });
        });
    }

    loop {
        let input = match editor.read(if interactive { ">>> " } else { "" })? {
            ReadOutcome::Line(line) => line,
            ReadOutcome::Eof | ReadOutcome::Interrupted => return Ok(()),
        };

        // 多行输入：以 """ 开始，读到下一个 """ 结束。
        let mut input = input;
        if input.trim() == "\"\"\"" {
            let mut lines = Vec::new();
            loop {
                match editor.read("... ")? {
                    ReadOutcome::Line(line) if line.trim() == "\"\"\"" => break,
                    ReadOutcome::Line(line) => lines.push(line),
                    ReadOutcome::Eof | ReadOutcome::Interrupted => return Ok(()),
                }
            }
            input = lines.join("\n");
        }

        let trimmed = input.trim().to_string();
        if trimmed.is_empty() {
            continue;
        }

        // 斜杠命令：不发送给模型。
        if trimmed.starts_with('/') {
            match handle_command(&trimmed, port, key, &mut history, model, &mut think)? {
                Control::Continue => continue,
                Control::Exit => return Ok(()),
            }
        }

        history.push(json!({ "role": "user", "content": input }));
        let mut assistant = String::new();
        match stream_chat(
            http_client(),
            port,
            key,
            model,
            &history,
            &mut assistant,
            think,
        ) {
            Ok(()) => {
                println!();
                history.push(json!({ "role": "assistant", "content": assistant }));
                if trim_history(&mut history) {
                    println!("{}", ui::dim("（已裁剪早期上下文以控制长度）", tty));
                }
            }
            Err(err) => {
                println!("\n错误: {}", err.message());
                // 请求失败时回滚本轮 user 消息，避免历史里留下没有回复的提问。
                history.pop();
                if !interactive {
                    return Err(err);
                }
            }
        }
    }
}

enum Control {
    Continue,
    Exit,
}

/// 处理斜杠命令。
fn handle_command(
    line: &str,
    port: u16,
    key: &str,
    history: &mut History,
    model: &mut String,
    think: &mut bool,
) -> AppResult<Control> {
    let mut parts = line.split_whitespace();
    let command = parts.next().unwrap_or("");
    let rest = parts.collect::<Vec<_>>().join(" ");
    match command {
        "/bye" | "/exit" | "/quit" => return Ok(Control::Exit),
        "/help" => {
            println!("可用命令：");
            println!("  /help            显示本帮助");
            println!("  /models          列出本机模型");
            println!("  /use <模型>      切换模型（序号 / 模型ID），并记住选择");
            println!("  /think [on|off]  显示/隐藏思考过程（不带参数切换）");
            println!("  /model           显示当前会话使用的模型");
            println!("  /status          显示服务端实际加载的模型与状态");
            println!("  /unload          卸载模型（服务继续运行）");
            println!("  /stop            停止服务并退出（释放模型内存）");
            println!("  /clear           清空当前对话上下文");
            println!("  /bye             退出（服务保持运行）");
            println!("  \"\"\" ... \"\"\"    多行输入");
        }
        "/clear" => {
            history.clear();
            println!("上下文已清空。");
        }
        "/models" => {
            models::print_models()?;
        }
        "/use" => {
            if rest.is_empty() {
                println!("用法：/use <序号或模型ID>。运行 /models 查看可用模型。");
            } else {
                let target_model = models::resolve(&rest)?;
                let target = models::target_for(&target_model);
                let spinner = ui::Spinner::start(format!("正在切换模型到 {}", target_model.id));
                let status = models::ensure_model(port, key, &target_model.id, &target, |msg| {
                    spinner.set_label(msg)
                })?;
                spinner.finish();
                models::persist_target(&target)?;
                *model = target_model.id.clone();
                history.clear();
                println!(
                    "已切换到 {}（引擎：{}），上下文已清空。",
                    target_model.id, status.engine
                );
            }
        }
        "/think" => {
            match rest.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" => *think = true,
                "off" | "false" | "0" => *think = false,
                "" => *think = !*think,
                other => {
                    println!("用法：/think on|off（收到 `{other}`）。");
                    return Ok(Control::Continue);
                }
            }
            println!(
                "思考过程显示：{}{}",
                if *think { "开启" } else { "关闭" },
                if *think { "" } else { "（模型仍在服务端思考）" }
            );
        }
        "/model" => {
            println!("当前会话模型：{model}");
        }
        "/status" => {
            let state = models::service_state(port)?;
            println!(
                "服务状态：{}；当前加载：{}",
                state.engine,
                state
                    .model_id
                    .or_else(|| state.model.clone())
                    .unwrap_or_else(|| "未加载".into())
            );
            if let Some(message) = state.message.filter(|m| !m.trim().is_empty()) {
                println!("引擎消息：{message}");
            }
        }
        "/unload" => {
            models::control_unload(port, key)?;
            println!("模型已卸载，服务仍在运行；下一条提问会重新加载。");
        }
        "/stop" => {
            models::control_stop(port, key)?;
            println!("正在停止 ForU 服务…");
            return Ok(Control::Exit);
        }
        other => {
            println!("未知命令 `{other}`。输入 /help 查看可用命令。");
        }
    }
    Ok(Control::Continue)
}

fn history_chars(history: &[Value]) -> usize {
    history
        .iter()
        .map(|m| {
            m.get("content")
                .and_then(|v| v.as_str())
                .map_or(0, |s| s.chars().count())
        })
        .sum()
}

/// 按字符数裁剪对话历史，返回是否发生了裁剪。
///
/// 必须按 user+assistant 成对删除，且保留开头的 system 指令：单条删除会
/// 留下孤立的 assistant 回复或丢掉角色设定，导致后续请求被模型误读。
fn trim_history(history: &mut History) -> bool {
    if history_chars(history) <= MAX_HISTORY_CHARS {
        return false;
    }
    let system = history
        .first()
        .filter(|m| m.get("role").and_then(|v| v.as_str()) == Some("system"))
        .cloned();
    let skip = usize::from(system.is_some());
    let mut tail: History = history.iter().skip(skip).cloned().collect();
    // 落单的第一条（例如请求失败回滚后）先丢掉，保证成对裁剪。
    if tail.len() % 2 == 1 {
        tail.remove(0);
    }
    let system_chars = system
        .as_ref()
        .map_or(0, |m| history_chars(std::slice::from_ref(m)));
    while tail.len() > 2 && system_chars + history_chars(&tail) > MAX_HISTORY_CHARS {
        tail.drain(0..2);
    }
    *history = system.into_iter().chain(tail).collect();
    true
}

/// 通过 `/v1/chat/completions` 流式请求，把正文与思考增量写到 stdout。
///
/// 思考模型的 `reasoning_content` 已在服务端产生并随 SSE 下发；过去这里只
/// 读 `delta.content`，导致几秒钟的「假死」。现在按 ollama 的习惯以暗色
/// 显示思考文本，并在正文开始前打印思考耗时。`--no-think` 只影响显示。
fn stream_chat(
    client: &Client,
    port: u16,
    key: &str,
    model: &str,
    history: &History,
    output: &mut String,
    think: bool,
) -> AppResult<()> {
    let body = json!({
        "model": model,
        "messages": history,
        "stream": true,
    });
    let tty = ui::is_tty();
    // 从发出请求就开始等待提示：连接慢、首 token 慢、思考中都不会「假死」。
    let mut spinner = Some(ui::Spinner::start("等待模型响应"));
    let response = client
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .bearer_auth(key)
        .json(&body)
        .send()
        .map_err(|e| AppError::Engine(format!("请求本机服务失败: {e}")))?;
    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().unwrap_or_default();
        return Err(AppError::Engine(format!(
            "服务返回 HTTP {status}: {}",
            text.chars().take(300).collect::<String>()
        )));
    }

    let mut thinking_started: Option<Instant> = None;
    let mut thinking_shown = false;
    let mut saw_done = false;

    let reader = BufReader::new(response);
    for line in reader.lines() {
        let line = line.map_err(|e| AppError::Engine(format!("读取响应失败: {e}")))?;
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            saw_done = true;
            break;
        }
        if data.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(err) = value.get("error") {
            let message = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("未知错误");
            return Err(AppError::Engine(format!("引擎错误: {message}")));
        }
        let Some(delta) = value
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("delta"))
        else {
            continue;
        };
        let thinking = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let content = delta
            .get("content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());

        if thinking.is_some() || content.is_some() {
            if let Some(spinner) = spinner.take() {
                spinner.finish();
            }
        }

        if let Some(text) = thinking {
            if thinking_started.is_none() {
                thinking_started = Some(Instant::now());
            }
            if think {
                if !thinking_shown {
                    print!("{}", ui::dim("思考中：", tty));
                    let _ = io::stdout().flush();
                    thinking_shown = true;
                }
                print!("{}", ui::dim(text, tty));
                let _ = io::stdout().flush();
            }
        }

        if let Some(text) = content {
            if thinking_shown {
                let seconds = thinking_started
                    .map(|start| start.elapsed().as_secs_f64())
                    .unwrap_or(0.0);
                println!();
                println!("{}", ui::dim(&format!("（思考 {seconds:.1}s）"), tty));
                thinking_shown = false;
            }
            output.push_str(text);
            print!("{text}");
            let _ = io::stdout().flush();
        }
    }

    if let Some(spinner) = spinner.take() {
        spinner.finish();
    }
    if thinking_shown {
        println!();
    }
    if !saw_done {
        println!(
            "{}",
            ui::dim("（连接提前结束，本次回复可能不完整）", tty)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_run_accepts_model_and_options() {
        let args = vec![
            "qwen3:8b".to_string(),
            "--port".into(),
            "13301".into(),
            "--yes".into(),
        ];
        let parsed = parse_run(&args).unwrap();
        assert_eq!(parsed.model.as_deref(), Some("qwen3:8b"));
        assert_eq!(parsed.port, Some(13301));
        assert!(parsed.yes);
    }

    #[test]
    fn parse_run_accepts_no_think() {
        let parsed = parse_run(&["--no-think".to_string()]).unwrap();
        assert!(parsed.no_think);
    }

    #[test]
    fn parse_run_rejects_two_models() {
        let args = vec!["one".to_string(), "two".into()];
        assert!(parse_run(&args).is_err());
    }

    #[test]
    fn parse_run_rejects_unknown_flag() {
        let args = vec!["--bogus".to_string()];
        assert!(parse_run(&args).is_err());
    }

    #[test]
    fn trim_history_keeps_recent_messages() {
        let mut history: History = (0..12)
            .map(|i| json!({ "role": "user", "content": "x".repeat(3000 + i) }))
            .collect();
        assert!(trim_history(&mut history));
        assert!(history.len() <= 8);
        assert!(history.last().unwrap()["content"]
            .as_str()
            .unwrap()
            .starts_with(&"x".repeat(3011)));
    }

    #[test]
    fn trim_history_keeps_system_and_pairs() {
        let mut history: History = vec![json!({ "role": "system", "content": "你是律师助手" })];
        for i in 0..10 {
            history.push(json!({ "role": "user", "content": format!("{}{}", "问".repeat(2000), i) }));
            history.push(json!({ "role": "assistant", "content": "答".repeat(2000) }));
        }
        assert!(trim_history(&mut history));
        assert_eq!(history[0]["role"], "system");
        assert!(history.len() >= 3);
        for pair in history[1..].chunks(2) {
            assert_eq!(pair[0]["role"], "user");
            assert_eq!(pair[1]["role"], "assistant");
        }
    }

    #[test]
    fn trim_history_noop_for_short_history() {
        let mut history: History = vec![json!({ "role": "user", "content": "hi" })];
        assert!(!trim_history(&mut history));
        assert_eq!(history.len(), 1);
    }
}
