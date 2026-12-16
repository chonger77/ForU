//! AI Agent 注册表与接入元数据。
//!
//! 每个 agent 的接入分两类：
//! - `Direct`：原生支持 OpenAI Chat Completions / 自定义 base URL，写入其配置即可。
//! - `Gateway`：需要协议转换（Anthropic Messages / OpenAI Responses / Gemini），
//!   由 ForU 内置网关承接（见 api_server.rs 的兼容端点）。

use std::path::PathBuf;

use crate::error::{AppError, AppResult};
use crate::infra::{db, migrations};
use crate::state::AppPaths;

/// 接入方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// 原生 OpenAI Chat Completions（/v1/chat/completions）。
    OpenAiChat,
    /// Anthropic Messages API（/v1/messages），由 ForU 网关转换。
    AnthropicMessages,
    /// OpenAI Responses API（/v1/responses），由 ForU 网关转换。
    OpenAiResponses,
    /// Gemini generateContent，由 ForU 网关转换。
    Gemini,
}

impl Transport {
    pub fn label(self) -> &'static str {
        match self {
            Transport::OpenAiChat => "原生直连",
            Transport::AnthropicMessages => "Anthropic 网关",
            Transport::OpenAiResponses => "Responses 网关",
            Transport::Gemini => "Gemini 网关",
        }
    }
}

/// Agent 定义。
#[derive(Debug, Clone, Copy)]
pub struct AgentDef {
    pub key: &'static str,
    pub display: &'static str,
    pub binary: &'static str,
    pub transport: Transport,
    /// 非交互启动参数模板。`{PROMPT}` 会被替换为实际 prompt（若有）。
    pub run_hint: &'static str,
}

pub const AGENTS: &[AgentDef] = &[
    AgentDef {
        key: "claude",
        display: "Claude Code",
        binary: "claude",
        transport: Transport::AnthropicMessages,
        run_hint: "ANTHROPIC_BASE_URL / ANTHROPIC_AUTH_TOKEN / ANTHROPIC_MODEL",
    },
    AgentDef {
        key: "codex",
        display: "OpenAI Codex CLI",
        binary: "codex",
        transport: Transport::OpenAiResponses,
        run_hint: "~/.codex/config.toml → [model_providers.foru]",
    },
    AgentDef {
        key: "qwen",
        display: "Qwen Code",
        binary: "qwen",
        transport: Transport::OpenAiChat,
        run_hint: "OPENAI_BASE_URL / OPENAI_API_KEY / OPENAI_MODEL",
    },
    AgentDef {
        key: "gemini",
        display: "Gemini CLI",
        binary: "gemini",
        transport: Transport::Gemini,
        run_hint: "GOOGLE_GEMINI_BASE_URL / GEMINI_MODEL / GEMINI_API_KEY",
    },
    AgentDef {
        key: "opencode",
        display: "OpenCode",
        binary: "opencode",
        transport: Transport::OpenAiChat,
        run_hint: "~/.config/opencode/opencode.json → providers.foru",
    },
    AgentDef {
        key: "mimo",
        display: "MiMo Code",
        binary: "mimo",
        transport: Transport::OpenAiChat,
        run_hint: "~/.config/mimocode/mimocode.jsonc → provider.custom",
    },
    AgentDef {
        key: "kimi",
        display: "Kimi Code CLI",
        binary: "kimi",
        transport: Transport::OpenAiChat,
        run_hint: "~/.kimi-code/config.toml → [providers.foru]",
    },
    AgentDef {
        key: "grok",
        display: "Grok Build",
        binary: "grok",
        transport: Transport::OpenAiChat,
        run_hint: "~/.grok/config.toml → [model.foru]",
    },
    AgentDef {
        key: "muse",
        display: "Muse Code",
        binary: "muse",
        transport: Transport::OpenAiResponses,
        run_hint: "~/.config/muse/settings.json → endpoint_transport",
    },
    AgentDef {
        key: "pi",
        display: "Pi coding agent",
        binary: "pi",
        transport: Transport::OpenAiChat,
        run_hint: "~/.pi/agent/models.json → providers.foru",
    },
    AgentDef {
        key: "hermes",
        display: "Hermes Agent",
        binary: "hermes",
        transport: Transport::OpenAiChat,
        run_hint: "~/.hermes/config.yaml → model.provider: custom",
    },
    AgentDef {
        key: "goose",
        display: "Goose",
        binary: "goose",
        transport: Transport::OpenAiChat,
        run_hint: "~/.config/goose/config.yaml → GOOSE_PROVIDER: foru",
    },
];

/// 按 key 查找 agent。
pub fn find(key: &str) -> Option<&'static AgentDef> {
    let key_lower = key.to_ascii_lowercase();
    AGENTS.iter().find(|a| a.key == key_lower)
}

/// 打印 agent 支持表。
pub fn print_table() -> AppResult<()> {
    println!("受支持的 AI Agent（ForU 本机 API 接入）\n");
    println!(
        "{:<12} {:<20} {:<16} {}",
        "命令", "名称", "接入方式", "配置入口"
    );
    println!("{}", "-".repeat(78));
    for agent in AGENTS {
        println!(
            "{:<12} {:<20} {:<16} {}",
            agent.key, agent.display, agent.transport.label(), agent.run_hint
        );
    }
    println!(
        "\n用法: foru launch <命令> [--model <模型名>] [--config-only] [-- <agent 参数>]"
    );
    Ok(())
}

/// 读取当前可调用的模型名：优先 `active_target.model_id`，回退 `active_model_id`。
/// 与 `/v1/models` 的口径保持一致。
pub fn current_model_name() -> AppResult<Option<String>> {
    let paths = AppPaths::resolve_headless()?;
    let mut conn = db::open(&paths.db_path)?;
    migrations::run(&mut conn)?;

    // engine.ensure_ready 实际用的是 active_target，优先级最高。
    if let Some(raw) = db::kv_get(&conn, "active_target")? {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(id) = value.get("model_id").and_then(|v| v.as_str()) {
                if !id.trim().is_empty() {
                    return Ok(Some(id.to_string()));
                }
            }
        }
    }
    // 只读 active_model_id，不需要 API Key 明文。
    let settings = crate::commands::settings::load_config(&conn);
    Ok(settings.active_model_id.filter(|s| !s.trim().is_empty()))
}

/// 注入通用的 API Key / Base URL / 模型环境变量。
/// 优先在配置文件中内联 Key（Codex / Pi / OpenCode / MiMo 等），
/// 只有仍使用 `env_key` 的 agent 才依赖这里的 `FORU_API_KEY`。
/// 用户想直接运行这些 agent 时可执行 `eval "$(foru env)"`。
pub(crate) fn base_env(port: u16, key: &str, model: &str) -> Vec<(String, String)> {
    let base = format!("http://127.0.0.1:{port}/v1");
    vec![
        ("FORU_API_KEY".into(), key.to_string()),
        ("FORU_BASE_URL".into(), base.clone()),
        ("FORU_MODEL".into(), model.to_string()),
        // Claude Code：Bearer 鉴权走 AUTH_TOKEN，模型名走 ANTHROPIC_MODEL。
        // Base URL 不带 /v1 后缀——Claude Code 自己拼接 /v1/messages。
        (
            "ANTHROPIC_BASE_URL".into(),
            format!("http://127.0.0.1:{port}"),
        ),
        ("ANTHROPIC_AUTH_TOKEN".into(), key.to_string()),
        ("ANTHROPIC_MODEL".into(), model.to_string()),
        // Qwen Code / 多数 OpenAI 兼容 agent 的通用环境变量。
        ("OPENAI_API_KEY".into(), key.to_string()),
        ("OPENAI_BASE_URL".into(), base.clone()),
        ("OPENAI_MODEL".into(), model.to_string()),
        // Gemini CLI：网关走 generateContent。
        (
            "GOOGLE_GEMINI_BASE_URL".into(),
            format!("http://127.0.0.1:{port}"),
        ),
        ("GEMINI_API_KEY".into(), key.to_string()),
        ("GEMINI_MODEL".into(), model.to_string()),
        // Goose：环境变量优先于 config.yaml，无需改写用户配置文件。
        ("GOOSE_PROVIDER".into(), "foru".to_string()),
        ("GOOSE_MODEL".into(), model.to_string()),
    ]
}

/// 写入配置文件前的通用工具：确保父目录存在。
pub(crate) fn ensure_parent(path: &PathBuf) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// 读取 HOME 目录。
pub(crate) fn home() -> AppResult<PathBuf> {
    dirs::home_dir().ok_or_else(|| AppError::Config("无法定位用户主目录".into()))
}

/// 跨平台 CLI（opencode / MiMo / Muse / Goose 等）普遍遵循 XDG 规范：
/// macOS 上也是 `~/.config/<app>`，而不是 `dirs::config_dir()` 返回的
/// `~/Library/Application Support/<app>`。后者会让配置写了却完全不生效。
pub(crate) fn xdg_config_dir(app: &str) -> AppResult<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return Ok(PathBuf::from(xdg).join(app));
        }
    }
    Ok(home()?.join(".config").join(app))
}

/// 配置生成结果：需要写入的文件及启动命令。
#[derive(Debug)]
pub struct LaunchPlan {
    pub files: Vec<(PathBuf, String)>,
    pub env: Vec<(String, String)>,
    pub command: String,
    pub args: Vec<String>,
}

/// 为各 agent 生成配置。集中在此函数由 launch 模块调用。
pub(crate) fn build_plan(
    agent: &AgentDef,
    port: u16,
    key: &str,
    model: &str,
    extra_args: &[String],
) -> AppResult<LaunchPlan> {
    let env = base_env(port, key, model);
    let mut plan = LaunchPlan {
        files: Vec::new(),
        env,
        command: agent.binary.to_string(),
        args: Vec::new(),
    };
    plan.args.extend_from_slice(extra_args);

    match agent.key {
        "qwen" => {
            // 纯环境变量即可，无需写文件。
        }
        "pi" => {
            let dir = home()?.join(".pi/agent");
            plan.files.push((
                dir.join("models.json"),
                format!(
                    r#"{{
  "$schema": "https://pi.dev/schemas/models.schema.json",
  "providers": {{
    "foru": {{
      "baseUrl": "http://127.0.0.1:{port}/v1",
      "api": "openai-completions",
      "apiKey": "{key}",
      "models": [{{ "id": "{model}" }}]
    }}
  }}
}}
"#
                ),
            ));
            plan.files.push((
                dir.join("settings.json"),
                format!(
                    "{{\n  \"defaultProvider\": \"foru\",\n  \"defaultModel\": \"{model}\"\n}}\n"
                ),
            ));
            plan.args.extend(["--provider".into(), "foru".into()]);
        }
        "opencode" => {
            let dir = xdg_config_dir("opencode")?;
            plan.files.push((
                dir.join("opencode.json"),
                format!(
                    r#"{{
  "$schema": "https://opencode.ai/config.json",
  "model": "foru/{model}",
  "provider": {{
    "foru": {{
      "npm": "@ai-sdk/openai-compatible",
      "name": "ForU Local",
      "options": {{
        "baseURL": "http://127.0.0.1:{port}/v1",
        "apiKey": "{key}"
      }},
      "models": {{ "{model}": {{ "name": "ForU {model}" }} }}
    }}
  }}
}}
"#
                ),
            ));
            if !extra_args.iter().any(|a| a == "-m" || a == "--model") {
                plan.args.extend(["-m".into(), format!("foru/{model}")]);
            }
        }
        "mimo" => {
            let path = xdg_config_dir("mimocode")?.join("mimocode.jsonc");
            let managed = format!(
                r#"{{
  "$schema": "https://mimo.xiaomi.com/mimocode/config.json",
  "model": "custom/{model}",
  "small_model": "custom/{model}",
  "provider": {{
    "custom": {{
      "name": "ForU Local",
      "npm": "@ai-sdk/openai-compatible",
      "only_configured_models": true,
      "models": {{ "{model}": {{ "name": "ForU {model}" }} }},
      "options": {{
        "baseURL": "http://127.0.0.1:{port}/v1",
        "apiKey": "{key}"
      }}
    }}
  }}
}}
"#
            );
            // 用户可能在 mimocode.jsonc 里放了自己的 provider / 权限 / MCP 配置，
            // 只替换 ForU 管理的键，其余原样保留（含注释时回退为完整配置，launch 层会备份）。
            let content = match std::fs::read_to_string(&path) {
                Ok(existing) => merge_json_config(&existing, &managed),
                Err(_) => managed,
            };
            plan.files.push((path, content));
            // 显式指定模型，避免 TUI 顶部仍显示内置 MiMo 模型；
            // 用户已透传 -m/--model 时以用户为准。
            if !extra_args.iter().any(|a| a == "-m" || a == "--model") {
                plan.args.extend([
                    "-m".into(),
                    format!("custom/{model}"),
                ]);
            }
        }
        "kimi" => {
            let dir = home()?.join(".kimi-code");
            plan.files.push((
                dir.join("config.toml"),
                format!(
                    r#"default_model = "foru/{model}"

[providers.foru]
type = "openai"
base_url = "http://127.0.0.1:{port}/v1"
api_key_env = "FORU_API_KEY"

[models."foru/{model}"]
provider = "foru"
model = "{model}"
max_context_size = 128000
capabilities = ["tool_use"]
"#
                ),
            ));
        }
        "grok" => {
            let dir = home()?.join(".grok");
            plan.files.push((
                dir.join("config.toml"),
                format!(
                    r#"[models]
default = "foru"
web_search = "foru"

[model.foru]
model = "{model}"
base_url = "http://127.0.0.1:{port}/v1"
name = "ForU Local"
env_key = "FORU_API_KEY"
api_backend = "chat_completions"
context_window = 32768
supports_backend_search = false
"#
                ),
            ));
        }
        "hermes" => {
            let dir = home()?.join(".hermes");
            plan.files.push((
                dir.join("config.yaml"),
                format!(
                    r#"model:
  provider: "custom"
  base_url: "http://127.0.0.1:{port}/v1"
  default: "{model}"
  context_length: 32768
"#
                ),
            ));
            plan.files.push((
                dir.join(".env"),
                format!("OPENAI_API_KEY={key}\n"),
            ));
        }
        "goose" => {
            // 只写自定义 provider 描述文件；GOOSE_PROVIDER / GOOSE_MODEL 由环境变量
            // 注入（优先级高于 config.yaml），这样不会覆盖用户已有的 extensions 等配置。
            // Goose 会自行在 base_url 后拼 /chat/completions，这里不能带完整路径。
            let dir = xdg_config_dir("goose")?;
            plan.files.push((
                dir.join("custom_providers/foru.json"),
                format!(
                    r#"{{
  "name": "foru",
  "engine": "openai",
  "display_name": "ForU Local",
  "api_key_env": "FORU_API_KEY",
  "base_url": "http://127.0.0.1:{port}/v1",
  "models": [{{ "name": "{model}", "context_limit": 128000 }}],
  "supports_streaming": true,
  "requires_auth": true
}}
"#
                ),
            ));
        }
        "claude" => {
            // 环境变量已经注入（ANTHROPIC_*），无需写文件。
            // 关掉实验性 beta，避免网关无法透传的字段导致报错。
            plan.env.push((
                "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS".into(),
                "1".into(),
            ));
        }
        "codex" => {
            let dir = dirs::home_dir()
                .unwrap()
                .join(".codex");
            let path = dir.join("config.toml");
            let managed = format!(
                r#"model = "{model}"
model_provider = "foru"

[model_providers.foru]
name = "ForU Local"
base_url = "http://127.0.0.1:{port}/v1"
wire_api = "responses"
# 内联 Key：直接运行 codex 也能鉴权，不再要求 FORU_API_KEY 环境变量。
experimental_bearer_token = "{key}"
"#
            );
            // 用户可能在 config.toml 里放了 [tui]、项目信任等自定义段。
            // 只替换我们管理的顶层和 [model_providers.foru]，其余原样保留。
            let content = match std::fs::read_to_string(&path) {
                Ok(existing) => merge_codex_config(&existing, &managed),
                Err(_) => managed,
            };
            plan.files.push((path, content));
        }
        "gemini" => {
            // GOOGLE_GEMINI_BASE_URL 已注入，指向网关的 generateContent 端点。
        }
        "muse" => {
            // Muse 向 base_url 下的 /responses 发流式请求，必须带 /v1 前缀。
            let path = xdg_config_dir("muse")?.join("settings.json");
            let managed = format!(
                r#"{{
  "schema_version": 1,
  "endpoint_transport": {{
    "base_url": "http://127.0.0.1:{port}/v1",
    "auth": "none"
  }},
  "model": "{model}"
}}
"#
            );
            // Muse 的 settings.json 还承载 TUI/权限/MCP 等配置，必须合并而非覆盖。
            let content = match std::fs::read_to_string(&path) {
                Ok(existing) => merge_json_config(&existing, &managed),
                Err(_) => managed,
            };
            plan.files.push((path, content));
        }
        other => {
            return Err(AppError::Config(format!("暂不支持的 agent: {other}")));
        }
    }

    Ok(plan)
}

/// 合并 Codex 配置：保留用户自定义段，只替换 ForU 管理的键。
fn merge_codex_config(existing: &str, managed: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut in_section = false;
    let mut skip_foru_provider = false;

    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = true;
            skip_foru_provider = trimmed == "[model_providers.foru]";
            if !skip_foru_provider {
                kept.push(line);
            }
            continue;
        }
        if skip_foru_provider {
            continue;
        }
        if !in_section {
            let key = trimmed.split('=').next().unwrap_or("").trim();
            if key == "model" || key == "model_provider" {
                continue;
            }
        }
        kept.push(line);
    }

    let mut out = managed.trim_end().to_string();
    out.push_str("\n\n");
    let tail = kept.join("\n");
    if !tail.trim().is_empty() {
        out.push_str(tail.trim());
        out.push('\n');
    }
    out
}

/// 合并 JSON / JSONC 配置：保留用户已有的顶层字段与其它 provider，
/// 只覆盖 ForU 管理的键（如 `model`、`small_model`、`provider.custom`）。
/// 含注释无法被 serde_json 解析时回退为完整配置（launch 层会先备份）。
fn merge_json_config(existing: &str, managed: &str) -> String {
    let Ok(mut base) = serde_json::from_str::<serde_json::Value>(existing) else {
        return managed.to_string();
    };
    let Ok(next) = serde_json::from_str::<serde_json::Value>(managed) else {
        return managed.to_string();
    };
    let (Some(base_obj), Some(next_obj)) = (base.as_object_mut(), next.as_object()) else {
        return managed.to_string();
    };

    for (key, value) in next_obj {
        if key == "provider" {
            if let (Some(base_providers), Some(next_providers)) = (
                base_obj.get_mut("provider").and_then(|v| v.as_object_mut()),
                value.as_object(),
            ) {
                // 只覆盖 ForU 管理的 provider，保留用户配置的其它 provider。
                for (provider_id, provider_conf) in next_providers {
                    base_providers.insert(provider_id.clone(), provider_conf.clone());
                }
                continue;
            }
        }
        base_obj.insert(key.clone(), value.clone());
    }

    serde_json::to_string_pretty(&base)
        .map(|s| format!("{s}\n"))
        .unwrap_or_else(|_| managed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // XDG_CONFIG_HOME 是进程级状态，测试中串行访问避免相互干扰。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn merge_codex_config_preserves_user_sections() {
        let old = r#"model = "old"
model_provider = "old"

[model_providers.foru]
name = "Old"
env_key = "OLD"

[model_providers.other]
name = "Other"

[tui]
screen_reader_detection_done = true
"#;
        let managed = "model = \"new\"\nmodel_provider = \"foru\"\n\n[model_providers.foru]\nname = \"ForU\"\n";
        let merged = merge_codex_config(old, managed);
        assert!(merged.starts_with("model = \"new\""));
        assert!(merged.contains("[model_providers.foru]\nname = \"ForU\""));
        assert!(!merged.contains("env_key = \"OLD\""));
        assert!(merged.contains("[model_providers.other]\nname = \"Other\""));
        assert!(merged.contains("[tui]\nscreen_reader_detection_done = true"));
    }

    #[test]
    fn merge_codex_config_handles_empty_file() {
        let merged = merge_codex_config("", "model = \"new\"\n");
        assert_eq!(merged.trim(), "model = \"new\"");
    }

    #[test]
    fn merge_json_config_keeps_user_providers_and_fields() {
        let existing = r#"{
  "$schema": "https://mimo.xiaomi.com/mimocode/config.json",
  "model": "xiaomi/mimo-v2.6-flash",
  "username": "tester",
  "provider": {
    "xiaomi": { "options": { "timeout": 600000 } },
    "custom": { "name": "Old" }
  },
  "permission": { "*": "ask" }
}"#;
        let managed = r#"{
  "model": "custom/local-model",
  "small_model": "custom/local-model",
  "provider": {
    "custom": { "name": "ForU Local" }
  }
}"#;
        let merged = merge_json_config(existing, managed);
        let value: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(value["model"], "custom/local-model");
        assert_eq!(value["small_model"], "custom/local-model");
        assert_eq!(value["provider"]["custom"]["name"], "ForU Local");
        // 用户自己的字段与其它 provider 必须保留。
        assert_eq!(value["username"], "tester");
        assert_eq!(value["permission"]["*"], "ask");
        assert_eq!(value["provider"]["xiaomi"]["options"]["timeout"], 600000);
    }

    #[test]
    fn merge_json_config_falls_back_on_jsonc_comments() {
        let existing = "{\n  // 用户注释\n  \"model\": \"old\"\n}";
        let managed = "{\"model\": \"new\"}";
        assert_eq!(merge_json_config(existing, managed), managed);
    }

    #[test]
    fn node_agents_write_to_xdg_config_dir() {
        let _guard = ENV_LOCK.lock().unwrap();
        let temp = std::env::temp_dir().join(format!("foru-xdg-test-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &temp) };

        // agent 命令名与配置目录名不一定相同（mimo → mimocode）。
        for (key, dir_name) in [
            ("mimo", "mimocode"),
            ("opencode", "opencode"),
            ("muse", "muse"),
            ("goose", "goose"),
        ] {
            let agent = find(key).unwrap();
            let plan = build_plan(agent, 13300, "test-key", "local:test-model", &[]).unwrap();
            assert!(
                plan.files[0].0.starts_with(temp.join(dir_name)),
                "{key} 配置应写入 XDG 目录，实际为 {}",
                plan.files[0].0.display()
            );
        }

        unsafe { std::env::remove_var("XDG_CONFIG_HOME") };
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn muse_and_goose_point_at_correct_endpoints() {
        let _guard = ENV_LOCK.lock().unwrap();
        let temp = std::env::temp_dir().join(format!("foru-endpoint-test-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &temp) };

        let muse = build_plan(find("muse").unwrap(), 13300, "k", "local:m", &[]).unwrap();
        assert!(muse.files[0].1.contains("http://127.0.0.1:13300/v1\""));

        let goose = build_plan(find("goose").unwrap(), 13300, "k", "local:m", &[]).unwrap();
        assert!(goose.files[0].1.contains("http://127.0.0.1:13300/v1\""));
        assert!(!goose.files[0].1.contains("/chat/completions"));
        assert!(goose
            .env
            .iter()
            .any(|(k, v)| k == "GOOSE_PROVIDER" && v == "foru"));
        assert!(goose
            .env
            .iter()
            .any(|(k, v)| k == "GOOSE_MODEL" && v == "local:m"));

        unsafe { std::env::remove_var("XDG_CONFIG_HOME") };
        let _ = std::fs::remove_dir_all(&temp);
    }
}
