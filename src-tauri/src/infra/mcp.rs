//! MCP（Model Context Protocol）stdio 客户端。
//!
//! 设计取舍：
//! - 只接 stdio 传输：第三方 MCP 工具绝大多数以本地子进程提供，用户显式配置后才启用，
//!   不会静默连远端服务；stdio 天然继承本机权限边界，也无需开放额外端口。
//! - 每个服务器持一条长连接（initialize → tools/list → tools/call），进程随客户端退出而回收；
//!   调用失败时丢弃连接，下一轮自动重建，不把半死的连接留给后续轮次。
//! - 所有对模型暴露的名字统一为 `mcp__<server>__<tool>`，并在白名单/审批分类中按内置工具对待。
//! - 配置由用户自己编辑（设置页或 `~/.foru/mcp_servers.json`），模型永远不能新增服务器。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::error::{AppError, AppResult};

/// 握手协议版本。服务端可回自己支持的版本，我们不强制校验，只要求握手成功。
const PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_TOOLS: usize = 200;
const MAX_PAGES: usize = 8;
const MAX_TOOL_NAME: usize = 80;
const MAX_DESCRIPTION: usize = 1200;
const MAX_SCHEMA_BYTES: usize = 16_384;
/// 单次 tools/call 返回给模型的文本上限，防止恶意/异常 MCP 服务刷爆上下文。
const MAX_CALL_CHARS: usize = 24_000;
const INIT_TIMEOUT_SECS: u64 = 15;
const LIST_TIMEOUT_SECS: u64 = 20;
const CALL_TIMEOUT_SECS: u64 = 60;

const CONFIG_FILE: &str = "mcp_servers.json";

/// 测试可覆盖数据目录；正式运行时由 AppState 启动时设置为 `~/.foru`。
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

fn data_dir() -> PathBuf {
    DATA_DIR
        .get()
        .cloned()
        .or_else(|| dirs::home_dir().map(|home| home.join(".foru")))
        .unwrap_or_else(std::env::temp_dir)
}

/// 由应用启动流程调用，让配置路径与 AppState 实际使用的数据目录一致。
pub fn set_data_dir(path: &Path) {
    let _ = DATA_DIR.set(path.to_path_buf());
}

#[cfg(test)]
pub fn set_data_dir_for_test(path: &Path) {
    // 测试进程里可能多次设置：先写后读无法覆盖 OnceLock，改用进程内可写槽位。
    TEST_DATA_DIR
        .lock()
        .unwrap()
        .replace(path.to_path_buf());
}

#[cfg(test)]
static TEST_DATA_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// MCP 的测试会改写进程级缓存；用同一把锁串行化，避免并行测试互相踩工具清单。
#[cfg(test)]
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn resolved_data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = TEST_DATA_DIR.lock().unwrap().clone() {
        return path;
    }
    data_dir()
}

pub fn config_path() -> PathBuf {
    resolved_data_dir().join(CONFIG_FILE)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

impl McpServerConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_server_name(&self.name) {
            return Err("服务器名称只能包含字母、数字、下划线和短横线，且不超过 40 字符".into());
        }
        if self.command.trim().is_empty() {
            return Err("启动命令不能为空".into());
        }
        if self.args.len() > 64 || self.env.len() > 64 {
            return Err("参数或环境变量过多（各上限 64 项）".into());
        }
        Ok(())
    }
}

fn valid_server_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 40
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// MCP 工具在 Agent 里的暴露信息。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpToolInfo {
    pub server: String,
    pub name: String,
    pub full_name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
}

/// UI 展示用的服务器健康状态。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatus {
    pub name: String,
    pub enabled: bool,
    pub ok: bool,
    pub tool_count: usize,
    pub error: String,
}

static TOOLS: OnceLock<std::sync::RwLock<Vec<McpToolInfo>>> = OnceLock::new();
static STATUSES: OnceLock<std::sync::RwLock<Vec<McpServerStatus>>> = OnceLock::new();
static CLIENTS: OnceLock<tokio::sync::Mutex<HashMap<String, Client>>> = OnceLock::new();

fn tools_cache() -> &'static std::sync::RwLock<Vec<McpToolInfo>> {
    TOOLS.get_or_init(|| std::sync::RwLock::new(Vec::new()))
}

fn statuses_cache() -> &'static std::sync::RwLock<Vec<McpServerStatus>> {
    STATUSES.get_or_init(|| std::sync::RwLock::new(Vec::new()))
}

fn clients() -> &'static tokio::sync::Mutex<HashMap<String, Client>> {
    CLIENTS.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

pub fn cached_tools() -> Vec<McpToolInfo> {
    tools_cache().read().map(|v| v.clone()).unwrap_or_default()
}

pub fn cached_statuses() -> Vec<McpServerStatus> {
    statuses_cache().read().map(|v| v.clone()).unwrap_or_default()
}

pub fn is_known_tool(name: &str) -> bool {
    tools_cache()
        .read()
        .map(|tools| tools.iter().any(|tool| tool.full_name == name))
        .unwrap_or(false)
}

pub fn is_read_only_tool(name: &str) -> bool {
    tools_cache()
        .read()
        .map(|tools| tools.iter().any(|tool| tool.full_name == name && tool.read_only))
        .unwrap_or(false)
}

/// 生成 Agent 工具定义。写能力的 MCP 工具只在可改写/完整权限下暴露。
pub fn tool_definitions(can_write: bool) -> Vec<Value> {
    cached_tools()
        .into_iter()
        .filter(|tool| tool.read_only || can_write)
        .map(|tool| {
            let description = format!(
                "MCP 工具（服务器 {}）：{}",
                tool.server,
                if tool.description.trim().is_empty() {
                    tool.name.as_str()
                } else {
                    tool.description.as_str()
                }
            );
            json!({
                "type": "function",
                "function": {
                    "name": tool.full_name,
                    "description": description.chars().take(MAX_DESCRIPTION).collect::<String>(),
                    "parameters": tool.input_schema,
                }
            })
        })
        .collect()
}

fn sanitize_part(raw: &str) -> String {
    let out: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let out = out.trim_matches('_');
    if out.is_empty() {
        "unnamed".to_string()
    } else {
        out.chars().take(MAX_TOOL_NAME).collect()
    }
}

pub fn full_tool_name(server: &str, tool: &str) -> String {
    format!("mcp__{}__{}", sanitize_part(server), sanitize_part(tool))
}

/// 没有 annotations 时按名字保守推断只读。宁可把写工具当写（多一次审批），
/// 也不能把写工具标成只读而绕过用户确认。
/// 判断 MCP 工具是否可跳过写审批。
///
/// 安全原则：宁可多问一次，不可漏问一次。只有两种情况才判为只读：
/// 1. 服务端明确声明 `readOnlyHint=true`（可信来源）；
/// 2. 工具名以强只读动词开头，且不含任何写动词、参数里没有写类字段。
///
/// 像 `search_notes`、`fetch_data` 这类名字看似查询、实则可能写索引/缓存的工具，
/// 一律按写工具对待——旧实现把它们判为只读会跳过审批，是真实的越权风险。
fn infer_read_only(raw_name: &str, schema: &Value, annotations: Option<&Value>) -> bool {
    // 明确声明优先：readOnlyHint=false 时无论名字如何都不可跳过审批。
    if let Some(hint) = annotations.and_then(|a| a.get("readOnlyHint")).and_then(Value::as_bool) {
        return hint;
    }
    let lower = raw_name.to_ascii_lowercase();

    // 写动词黑名单：出现任一即判为写。
    const WRITE_MARKERS: &[&str] = &[
        "write", "edit", "update", "delete", "remove", "create", "add", "insert",
        "set", "put", "post", "patch", "move", "copy", "rename", "send", "upload",
        "exec", "run", "apply", "install", "publish", "commit", "push", "save", "mutate",
    ];
    if WRITE_MARKERS.iter().any(|verb| lower.contains(verb)) {
        return false;
    }

    // 写类参数黑名单。
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .any(|s| matches!(s, "content" | "body" | "source" | "from" | "to" | "path" | "command" | "data" | "input"))
        })
        .unwrap_or(false);
    if required {
        return false;
    }

    // 只用强只读动词的前缀匹配；search/find/query/fetch 已从白名单移除。
    ["read", "list", "get", "status", "info", "describe", "stat"]
        .iter()
        .any(|verb| lower.starts_with(verb) || lower.contains(&format!("_{verb}")))
}

// ---------- 配置读写 ----------

pub fn load_config() -> AppResult<Vec<McpServerConfig>> {
    let path = config_path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Io(format!("读取 MCP 配置失败：{e}")))?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let servers: Vec<McpServerConfig> = serde_json::from_str(&text)
        .map_err(|e| AppError::Config(format!("MCP 配置格式无效：{e}")))?;
    for server in &servers {
        server
            .validate()
            .map_err(|e| AppError::Config(format!("服务器 {}：{e}", server.name)))?;
    }
    Ok(servers)
}

pub fn save_config(servers: &[McpServerConfig]) -> AppResult<()> {
    for server in servers {
        server
            .validate()
            .map_err(|e| AppError::Config(format!("服务器 {}：{e}", server.name)))?;
    }
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Io(format!("创建配置目录失败：{e}")))?;
    }
    let text = serde_json::to_string_pretty(servers)
        .map_err(|e| AppError::Config(format!("序列化 MCP 配置失败：{e}")))?;
    std::fs::write(&path, text).map_err(|e| AppError::Io(format!("写入 MCP 配置失败：{e}")))
}

// ---------- stdio JSON-RPC 客户端 ----------

struct Client {
    _child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::io::BufReader<tokio::process::ChildStdout>,
    next_id: u64,
    initialized: bool,
}

impl Client {
    async fn spawn(config: &McpServerConfig) -> AppResult<Self> {
        let mut child = tokio::process::Command::new(&config.command)
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                AppError::Engine(format!(
                    "启动 MCP 服务器 {} 失败：{e}（命令：{}）",
                    config.name, config.command
                ))
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppError::Engine("MCP 服务器没有可写 stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::Engine("MCP 服务器没有可读 stdout".into()))?;
        Ok(Self {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            initialized: false,
        })
    }

    async fn write_line(&mut self, value: &Value) -> AppResult<()> {
        use tokio::io::AsyncWriteExt;
        let mut line = serde_json::to_string(value)
            .map_err(|e| AppError::Config(format!("MCP 请求序列化失败：{e}")))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| AppError::Engine(format!("写入 MCP 请求失败：{e}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| AppError::Engine(format!("刷新 MCP 请求失败：{e}")))?;
        Ok(())
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout_secs: u64,
    ) -> AppResult<Value> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.write_line(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await?;
        let read = async {
            loop {
                let mut line = String::new();
                let n = self
                    .stdout
                    .read_line(&mut line)
                    .await
                    .map_err(|e| AppError::Engine(format!("读取 MCP 响应失败：{e}")))?;
                if n == 0 {
                    return Err(AppError::Engine(format!(
                        "MCP 服务器在执行 {method} 时提前退出"
                    )));
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(trimmed).map_err(|_| {
                    AppError::Engine(format!(
                        "MCP 服务器返回了非 JSON 行（前 120 字）：{}",
                        trimmed.chars().take(120).collect::<String>()
                    ))
                })?;
                // 通知（无 id）与别人的响应都跳过，只认本次请求的 id。
                if value.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(error) = value.get("error") {
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("未知错误");
                    return Err(AppError::Engine(format!("MCP {method} 失败：{message}")));
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
        };
        tokio::time::timeout(Duration::from_secs(timeout_secs), read)
            .await
            .map_err(|_| AppError::Engine(format!("MCP {method} 超过 {timeout_secs} 秒未响应")))?
    }

    async fn initialize(&mut self) -> AppResult<()> {
        if self.initialized {
            return Ok(());
        }
        self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "ForU", "version": "1.0.0" }
            }),
            INIT_TIMEOUT_SECS,
        )
        .await?;
        self.write_line(&json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}))
            .await?;
        self.initialized = true;
        Ok(())
    }
}

async fn ensure_client(config: &McpServerConfig) -> AppResult<()> {
    let mut map = clients().lock().await;
    let needs_spawn = map.get(&config.name).is_none();
    if needs_spawn {
        map.insert(config.name.clone(), Client::spawn(config).await?);
    }
    let client = map.get_mut(&config.name).unwrap();
    if let Err(error) = client.initialize().await {
        map.remove(&config.name);
        return Err(error);
    }
    Ok(())
}

async fn drop_client(name: &str) {
    clients().lock().await.remove(name);
}

fn mcp_tool_from_value(server: &str, raw: &Value, seen: &mut HashSet<String>) -> Option<McpToolInfo> {
    let name = raw.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let full_name = full_tool_name(server, name);
    if !seen.insert(full_name.clone()) {
        return None;
    }
    let mut schema = raw
        .get("inputSchema")
        .cloned()
        .unwrap_or_else(|| json!({"type":"object","properties":{}}));
    if !schema.is_object() {
        schema = json!({"type":"object","properties":{}});
    }
    if schema.get("type").is_none() {
        schema["type"] = json!("object");
    }
    if serde_json::to_string(&schema).map(|s| s.len()).unwrap_or(usize::MAX) > MAX_SCHEMA_BYTES {
        schema = json!({"type":"object","properties":{},"description":"参数结构过大，已省略"});
    }
    let description = raw
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(MAX_DESCRIPTION)
        .collect();
    let annotations = raw.get("annotations");
    Some(McpToolInfo {
        server: server.to_string(),
        name: name.to_string(),
        full_name,
        description,
        read_only: infer_read_only(name, &schema, annotations),
        input_schema: schema,
    })
}

/// 连接所有启用的服务器、拉取工具清单并刷新缓存。单个服务器失败不影响其他服务器。
pub async fn refresh() -> AppResult<Vec<McpServerStatus>> {
    let servers = load_config()?;
    let enabled: HashSet<String> = servers
        .iter()
        .filter(|s| s.enabled)
        .map(|s| s.name.clone())
        .collect();
    // 先回收已删除/已停用的长连接。
    {
        let mut map = clients().lock().await;
        map.retain(|name, _| enabled.contains(name));
    }

    let mut discovered: Vec<McpToolInfo> = Vec::new();
    let mut seen = HashSet::new();
    let mut statuses = Vec::new();

    for server in servers.iter().filter(|s| s.enabled) {
        let result: AppResult<usize> = async {
            ensure_client(server).await?;
            let mut cursor: Option<String> = None;
            let mut count = 0usize;
            for _ in 0..MAX_PAGES {
                let mut params = json!({});
                if let Some(ref cursor) = cursor {
                    params["cursor"] = json!(cursor);
                }
                let result = {
                    let mut map = clients().lock().await;
                    let client = map.get_mut(&server.name).ok_or_else(|| {
                        AppError::Engine(format!("MCP 服务器 {} 连接已丢失", server.name))
                    })?;
                    client.request("tools/list", params, LIST_TIMEOUT_SECS).await
                };
                let result = match result {
                    Ok(value) => value,
                    Err(error) => {
                        drop_client(&server.name).await;
                        return Err(error);
                    }
                };
                if let Some(tools) = result.get("tools").and_then(Value::as_array) {
                    for raw in tools {
                        if discovered.len() >= 200 {
                            break;
                        }
                        if let Some(tool) = mcp_tool_from_value(&server.name, raw, &mut seen) {
                            discovered.push(tool);
                            count += 1;
                        }
                    }
                }
                cursor = result
                    .get("nextCursor")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if cursor.is_none() || count >= MAX_TOOLS {
                    break;
                }
            }
            Ok(count)
        }
        .await;

        match result {
            Ok(count) => statuses.push(McpServerStatus {
                name: server.name.clone(),
                enabled: true,
                ok: true,
                tool_count: count,
                error: String::new(),
            }),
            Err(error) => statuses.push(McpServerStatus {
                name: server.name.clone(),
                enabled: true,
                ok: false,
                tool_count: 0,
                error: error.message().chars().take(400).collect(),
            }),
        }
    }

    for server in servers.iter().filter(|s| !s.enabled) {
        statuses.push(McpServerStatus {
            name: server.name.clone(),
            enabled: false,
            ok: false,
            tool_count: 0,
            error: String::new(),
        });
    }

    if let Ok(mut tools) = tools_cache().write() {
        *tools = discovered;
    }
    if let Ok(mut cache) = statuses_cache().write() {
        *cache = statuses.clone();
    }
    Ok(statuses)
}

/// 调用一个 MCP 工具，返回（给模型看的正文, 是否工具自报错误）。
pub async fn call_tool(full_name: &str, args: &Value) -> AppResult<(String, bool)> {
    if !full_name.starts_with("mcp__") {
        return Err(AppError::Config("不是 MCP 工具".into()));
    }
    let tool = cached_tools()
        .into_iter()
        .find(|tool| tool.full_name == full_name)
        .ok_or_else(|| AppError::Config(format!("MCP 工具 {full_name} 不在当前工具清单中")))?;
    let config = load_config()?
        .into_iter()
        .find(|server| server.name == tool.server && server.enabled)
        .ok_or_else(|| AppError::Config(format!("MCP 服务器 {} 已停用", tool.server)))?;

    let result = {
        let request = async {
            ensure_client(&config).await?;
            let mut map = clients().lock().await;
            let client = map.get_mut(&config.name).ok_or_else(|| {
                AppError::Engine(format!("MCP 服务器 {} 连接已丢失", config.name))
            })?;
            client
                .request(
                    "tools/call",
                    json!({"name": tool.name, "arguments": args}),
                    CALL_TIMEOUT_SECS,
                )
                .await
        };
        match request.await {
            Ok(value) => value,
            Err(error) => {
                drop_client(&config.name).await;
                return Err(error);
            }
        }
    };

    let is_error = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let mut parts = Vec::new();
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        for item in items {
            match item.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        parts.push(text.to_string());
                    }
                }
                "resource" => {
                    if let Some(text) = item.pointer("/resource/text").and_then(Value::as_str) {
                        parts.push(text.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    if parts.is_empty() && !is_error {
        parts.push("MCP 工具执行完成，但没有返回文本内容。".into());
    }
    let joined = parts.join("\n");
    let clipped: String = joined.chars().take(MAX_CALL_CHARS).collect();
    Ok((clipped, is_error))
}

// ---------- 测试 ----------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_tool_name_is_stable_and_sanitized() {
        assert_eq!(full_tool_name("Files", "read file"), "mcp__files__read_file");
        assert_eq!(full_tool_name("a/b", "x.y"), "mcp__a_b__x_y");
    }

    #[test]
    fn config_validates_names_and_commands() {
        let mut cfg = McpServerConfig {
            name: "bad name".into(),
            command: "node".into(),
            args: vec![],
            env: HashMap::new(),
            enabled: true,
        };
        assert!(cfg.validate().is_err());
        cfg.name = "good".into();
        assert!(cfg.validate().is_ok());
        cfg.command = "  ".into();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn read_only_inference_prefers_annotations_and_is_conservative() {
        let schema = json!({"type":"object","properties":{}});
        assert!(infer_read_only("list_things", &schema, None));
        assert!(!infer_read_only("write_file", &schema, None));
        assert!(!infer_read_only("get_something", &json!({"type":"object","required":["content"]}), None));
        assert!(!infer_read_only("read_something", &schema, Some(&json!({"readOnlyHint":false}))));
    }

    /// 设置 FORU_SMOKE_MCP_COMMAND / FORU_SMOKE_MCP_ARGS 后，用真实第三方 MCP 服务做握手与工具发现实测。
    /// 默认跳过：npx 首次拉取依赖可能较慢，不适合作常规单测。
    #[cfg(unix)]
    #[tokio::test]
    async fn smoke_real_mcp_server_if_configured() {
        let Ok(command) = std::env::var("FORU_SMOKE_MCP_COMMAND") else {
            eprintln!("[smoke] 跳过真实 MCP 服务：未设置 FORU_SMOKE_MCP_COMMAND");
            return;
        };
        let _guard = test_lock();
        let args: Vec<String> = std::env::var("FORU_SMOKE_MCP_ARGS")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_string)
            .collect();
        let dir = std::env::temp_dir().join(format!(
            "foru_mcp_real_{}_{}",
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        set_data_dir_for_test(&dir);
        save_config(&[McpServerConfig {
            name: "real".into(),
            command: command.clone(),
            args,
            env: HashMap::new(),
            enabled: true,
        }])
        .unwrap();
        let statuses = refresh().await.unwrap();
        assert!(statuses[0].ok, "真实 MCP 服务握手失败：{}", statuses[0].error);
        let tools = cached_tools();
        assert!(!tools.is_empty(), "真实 MCP 服务应至少暴露一个工具");
        println!(
            "[smoke] 真实 MCP 服务 {command} 握手成功，发现 {} 个工具：{}",
            tools.len(),
            tools.iter().take(12).map(|t| t.full_name.as_str()).collect::<Vec<_>>().join(", ")
        );
        // 实际调用一个只读工具，验证 tools/call 不只是能发现工具。
        let probe = std::path::PathBuf::from(format!("/tmp/foru-mcp-probe-{}.txt", std::process::id()));
        std::fs::write(&probe, "foru-mcp-probe").unwrap();
        if let Some(tool) = tools.iter().find(|tool| tool.name == "read_text_file") {
            let (text, is_error) = call_tool(
                &tool.full_name,
                &json!({"path": probe.to_string_lossy()}),
            )
            .await
            .unwrap();
            assert!(!is_error, "真实 MCP 工具返回错误：{text}");
            assert!(text.contains("foru-mcp-probe"), "真实 MCP 工具内容异常：{text}");
            println!("[smoke] 真实 MCP 工具调用成功：{}", tool.full_name);
        }
        let _ = std::fs::remove_file(&probe);
        drop_client("real").await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_discovers_and_calls_tool_over_stdio() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = test_lock();
        let dir = std::env::temp_dir().join(format!(
            "foru_mcp_test_{}_{}",
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        set_data_dir_for_test(&dir);

        let script = dir.join("fake-mcp.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1"}}}'
      ;;
    *'"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"回显文本","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}},"annotations":{"readOnlyHint":true}}]}}'
      ;;
    *'"tools/call"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"echo:ok"}],"isError":false}}'
      ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = McpServerConfig {
            name: "fake".into(),
            command: script.to_string_lossy().to_string(),
            args: vec![],
            env: HashMap::new(),
            enabled: true,
        };
        save_config(&[cfg]).unwrap();
        let statuses = refresh().await.unwrap();
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].ok, "握手失败：{}", statuses[0].error);
        assert_eq!(statuses[0].tool_count, 1);

        let full = "mcp__fake__echo";
        assert!(is_known_tool(full));
        assert!(is_read_only_tool(full));
        let defs = tool_definitions(false);
        assert!(defs.iter().any(|d| d["function"]["name"] == full));

        let (text, is_error) = call_tool(full, &json!({"text":"hi"})).await.unwrap();
        assert!(!is_error);
        assert_eq!(text, "echo:ok");

        drop_client("fake").await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
